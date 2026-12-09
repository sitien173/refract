"""Admission: validate a request, plan it against the live catalog, and write the queued job row."""

from __future__ import annotations

import json
import math
import threading
from collections.abc import Callable, Mapping, Sequence
from dataclasses import replace
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

from refract.agents import AgentDefinition, AgentRenderError, load_catalog
from refract.config import inspection
from refract.config.catalog import Catalog
from refract.config.models import NAME_PATTERN
from refract.config.reasoning import BACKEND_REASONING_VALUES
from refract.models import (
    LEGACY_AGENT_NAMES,
    LIST_JOB_ID_ACTION,
    TERMINAL_STATES,
    UNKNOWN_JOB_MESSAGE,
    OrchestrationError,
    ProjectView,
)
from refract.runner.agy_catalog import (
    AgyCatalog,
    drop_missing_targets,
    resolve_target_variants,
    review_identity,
    run_with_catalog,
)
from refract.runner.attempts import TargetExecutor
from refract.runner.instructions import render_agent_instructions
from refract.runner.planning import (
    AgentUnroutedError,
    ExecutionPlan,
    PlanConfigError,
    execution_plan_data,
    resolve_execution_plan,
    target_execution_key,
)
from refract.scheduling.waiting import MAX_WAIT_JOBS
from refract.store.database import Database

COPYABLE_STATES = frozenset({"succeeded", "failed", "cancelled", "interrupted"})


def validate_agent_request(agent_name: str, prompt: str) -> tuple[str, str]:
    agent = agent_name.strip()
    if NAME_PATTERN.fullmatch(agent) is None:
        raise OrchestrationError(
            f"Invalid agent name {agent_name!r}",
            code="invalid_request",
            next_action="Correct the agent or prompt and call submit again.",
        )
    resolved_prompt = prompt.strip()
    if not resolved_prompt:
        raise OrchestrationError(
            "Prompt must contain text",
            code="invalid_request",
            next_action="Correct the agent or prompt and call submit again.",
        )
    return agent, resolved_prompt


AGENT_FILE_ACTION = "Fix the file named in loc."


def check_agent(home: Path, project_root: Path, name: str) -> dict[str, AgentDefinition]:
    """Fail unless `name` is a valid agent whose instruction text renders within the limit.

    Returns the valid agents, so routing can look up a fallback agent.
    """
    catalog = load_catalog(home, project_root)
    agent = catalog.agents.get(name)
    if agent is None:
        issue = next(
            (item for item in catalog.issues if item.path.parent.name == "agents" and item.path.stem == name), None
        )
        if issue is not None:
            loc = ".".join(str(part) for part in issue.loc[1:])
            raise OrchestrationError(
                f"{issue.msg} file={issue.path.as_posix()} loc={loc}", code="config_invalid", next_action=AGENT_FILE_ACTION
            )
        raise OrchestrationError(
            f"Unknown agent {name!r}.", code="unknown_agent", next_action="Call list and choose a listed agent."
        )
    try:
        render_agent_instructions(agent, catalog.rules, progress_steps=True)
    except AgentRenderError as exc:
        raise OrchestrationError(
            f"{exc} file={agent.path.as_posix()}", code="config_invalid", next_action="Shorten the agent or its rules."
        ) from exc
    return catalog.agents


def validate_review_of(review_of: Sequence[str]) -> tuple[str, ...]:
    """Return validated job IDs; empty is allowed, else 1 to `MAX_WAIT_JOBS` distinct non-empty IDs."""
    ids = tuple(review_of)
    if not ids:
        return ()
    if (
        len(ids) > MAX_WAIT_JOBS
        or any(not isinstance(item, str) or not item.strip() for item in ids)
        or len(set(ids)) != len(ids)
    ):
        raise OrchestrationError(
            f"review_of takes between 1 and {MAX_WAIT_JOBS} distinct non-empty job IDs.",
            code="invalid_request",
            next_action=f"Pass 1 to {MAX_WAIT_JOBS} distinct job IDs in review_of.",
        )
    return ids


def _plan_target_identities(plan_json: str, job_id: str) -> dict[str, tuple[str, str]]:
    try:
        data = json.loads(plan_json)
    except (TypeError, ValueError) as exc:
        raise OrchestrationError(
            f"Stored execution plan for job {job_id} in review_of is invalid.",
            code="config_invalid",
            next_action="Inspect the listed job before retrying.",
        ) from exc
    raw_targets = data.get("targets") if isinstance(data, dict) else None
    raw_overrides = data.get("model_overrides") if isinstance(data, dict) else None
    if not isinstance(raw_targets, list) or (raw_overrides is not None and not isinstance(raw_overrides, dict)):
        detail = "is missing targets" if not isinstance(raw_targets, list) else "has invalid model_overrides"
        raise OrchestrationError(
            f"Stored execution plan for job {job_id} in review_of {detail}.",
            code="config_invalid", next_action="Inspect the listed job before retrying.",
        )
    overrides = raw_overrides or {}
    identities: dict[str, tuple[str, str]] = {}
    for item in raw_targets:
        if not isinstance(item, dict):
            continue
        target_id, backend, model = item.get("id"), item.get("backend"), item.get("model", "")
        if isinstance(target_id, str) and target_id and isinstance(backend, str) and backend and isinstance(model, str):
            variant = overrides.get(target_id)
            effective_model = variant if isinstance(variant, str) and variant else model
            identities[target_id] = review_identity(backend, effective_model)
    return identities


def _load_plan_dict(plan_json: str, job_id: str) -> dict[str, Any]:
    if not plan_json:
        return {}
    try:
        data = json.loads(plan_json)
    except (TypeError, ValueError) as exc:
        raise OrchestrationError(
            f"Stored execution plan for job {job_id} is invalid.",
            code="config_invalid",
            next_action="Submit a new job instead of copying this one.",
        ) from exc
    return data if isinstance(data, dict) else {}


def _stored_review_of(plan_json: str, job_id: str) -> tuple[str, ...]:
    data = _load_plan_dict(plan_json, job_id)
    if "review_of" not in data:
        return ()
    raw = data["review_of"]
    if (
        not isinstance(raw, list)
        or not all(isinstance(item, str) and item.strip() for item in raw)
        or len(set(raw)) != len(raw)
    ):
        raise OrchestrationError(
            f"Stored review_of metadata for job {job_id} is invalid.",
            code="config_invalid",
            next_action="Submit a new job instead of copying this one.",
        )
    return tuple(raw)


def _stored_reasoning(plan_json: str, job_id: str) -> str:
    selection = _load_plan_dict(plan_json, job_id).get("selection")
    if not isinstance(selection, dict) or "reasoning" not in selection:
        return ""
    raw = selection["reasoning"]
    if not isinstance(raw, str):
        raise OrchestrationError(
            f"Stored reasoning metadata for job {job_id} is invalid.",
            code="config_invalid",
            next_action="Submit a new job instead of copying this one.",
        )
    return raw


def _has_pi_reasoning_suffix(model: str) -> bool:
    _prefix, sep, suffix = model.rpartition(":")
    return bool(sep and suffix in BACKEND_REASONING_VALUES["pi"])


def _validate_reasoning(
    plan: ExecutionPlan, override: str, agy_catalog: AgyCatalog | None,
) -> tuple[Mapping[str, str], frozenset[str]]:
    agy_pending: list[tuple[str, str, str]] = []
    for target in plan.targets:
        effective = (override or target.reasoning) if target.backend == "agy" else override
        if not effective:
            continue
        valid = BACKEND_REASONING_VALUES.get(target.backend, ())
        if effective not in valid:
            listed = ", ".join(valid)
            model_note = f", model {target.model!r}" if target.backend == "agy" else ""
            raise OrchestrationError(
                f"Invalid reasoning {effective!r} for target {target.id!r} "
                f"(backend {target.backend}{model_note}); valid values: {listed}.",
                code="invalid_request",
                next_action="Pick one of the listed reasoning values or choose another profile.",
            )
        if target.backend == "agy":
            agy_pending.append((target.id, target.model, effective))
        elif target.backend == "pi" and _has_pi_reasoning_suffix(target.model):
            raise OrchestrationError(
                f"Reasoning override {override!r} conflicts with pi target {target.id!r} "
                f"whose model {target.model!r} already carries a reasoning suffix.",
                code="invalid_request",
                next_action="Remove reasoning, remove the model suffix, or choose another profile.",
            )
    return resolve_target_variants(agy_pending, agy_catalog)


def plan_error(exc: ValueError) -> OrchestrationError:
    if isinstance(exc, PlanConfigError):
        return OrchestrationError(str(exc), code="config_invalid", next_action=exc.next_action)
    if isinstance(exc, AgentUnroutedError):
        return OrchestrationError(
            str(exc), code="agent_unrouted", next_action="Choose another profile, or add the agent to the profile."
        )
    if isinstance(exc, inspection.ConfigurationLoadError):
        return OrchestrationError(inspection.sanitize_config_error(exc), code="config_invalid", next_action=inspection.config_error_action(exc))
    code = "unknown_profile" if "Unknown profile" in str(exc) else "config_invalid"
    action = (
        "Call list and choose an available profile."
        if code == "unknown_profile"
        else "Fix the project configuration in .refract/config.toml."
    )
    return OrchestrationError(inspection.sanitize_config_error(exc), code=code, next_action=action)


class Admission:
    def __init__(
        self,
        database: Database,
        catalogs: Catalog,
        executor: TargetExecutor,
        lock: threading.RLock,
        is_closing: Callable[[], bool],
    ) -> None:
        self.database = database
        self.catalogs = catalogs
        self.executor = executor
        self.lock = lock
        self.is_closing = is_closing

    def prepare(self, job_id: str, project_id: str, agent_name: str, prompt: str, **options: Any) -> tuple[ProjectView, str, str]:
        # One critical section from the closing check to the job row, so that
        # shutdown_if_idle can never latch between admission and create_job.
        def run(agy_catalog: AgyCatalog | None) -> tuple[ProjectView, str, str]:
            with self.lock:
                return self._admit(job_id, project_id, agent_name, prompt, agy_catalog=agy_catalog, **options)

        return run_with_catalog(run)

    def admit(
        self, job_id: str, project_id: str, agent_name: str, prompt: str, *,
        session: str = "", profile: str = "", fresh: bool = False, from_job: str = "", target: str = "", after: str = "",
        review_of: Sequence[str] = (), reasoning: str = "",
    ) -> tuple[ProjectView, str, str]:
        return run_with_catalog(
            lambda agy_catalog: self._admit(
                job_id, project_id, agent_name, prompt, session=session, profile=profile,
                fresh=fresh, from_job=from_job, target=target, after=after,
                review_of=review_of, reasoning=reasoning, agy_catalog=agy_catalog,
            )
        )

    def _admit(
        self, job_id: str, project_id: str, agent_name: str, prompt: str, *,
        session: str = "", profile: str = "", fresh: bool = False, from_job: str = "", target: str = "", after: str = "",
        review_of: Sequence[str] = (), reasoning: str = "", next_target: str = "",
        agy_catalog: AgyCatalog | None = None,
    ) -> tuple[ProjectView, str, str]:
        if self.is_closing():
            raise OrchestrationError(
                "The daemon is stopping.",
                code="daemon_stopping",
                next_action="Wait, then call submit again.",
            )
        project = self.database.project(project_id)
        if project is None:
            raise OrchestrationError(
                "Project is not registered.",
                code="unknown_project",
                next_action="Call submit with a path inside a Git repository.",
            )
        agent, resolved_prompt = validate_agent_request(agent_name, prompt)
        agent = LEGACY_AGENT_NAMES.get(agent, agent)
        review_ids = validate_review_of(review_of)
        try:
            with self.lock:
                catalog = self.catalogs.project_catalog(Path(project.root), self.catalogs.reload_locked())
                agents = check_agent(catalog.home, Path(project.root), agent)
                selected_profile = profile.strip() or catalog.default_profile
                plan = resolve_execution_plan(agent, catalog, selected_profile, agents)
                if review_ids:
                    plan = self._exclude_review_targets(plan, review_ids)
                if from_job:
                    plan = self._pin_target(plan, selected_profile, target, after, next_target)
                override = reasoning if from_job else (reasoning or plan.selection.reasoning)
                model_overrides, missing = _validate_reasoning(plan, override, agy_catalog)
                if missing:
                    plan = drop_missing_targets(plan, missing)
                if override != plan.selection.reasoning or model_overrides:
                    plan = replace(
                        plan,
                        selection=replace(plan.selection, reasoning=override),
                        model_overrides=model_overrides,
                    )
                self.ensure_candidates_available(plan)
        except OrchestrationError:
            raise
        except ValueError as exc:
            raise plan_error(exc) from exc
        self.database.create_job(
            job_id=job_id,
            project_id=project.id,
            agent=plan.agent,
            profile=selected_profile,
            prompt=resolved_prompt,
            plan_json=json.dumps(execution_plan_data(plan), ensure_ascii=False),
            session=session.strip() or plan.agent,
            fresh=fresh,
            from_job=from_job,
        )
        return project, plan.agent, selected_profile

    def prepare_from_job(
        self, new_id: str, job_id: str, project_id: str, target: str, fresh: bool | None,
        reasoning: str | None = None,
    ) -> None:
        """Write a queued copy of a terminal job; only `target`, `fresh`, and `reasoning` may differ from the source."""
        job = self.database.job(job_id)
        if job is None or (project_id and job.project_id != project_id):
            raise OrchestrationError(UNKNOWN_JOB_MESSAGE, code="unknown_job", next_action=LIST_JOB_ID_ACTION)
        if job.state not in COPYABLE_STATES:
            raise OrchestrationError(
                f"Job cannot be copied from state {job.state}.",
                code="invalid_state",
                next_action="Call wait or submit a new job.",
            )
        record = self.database.job_record(job_id) or {}
        if record.get("content_pruned"):
            raise OrchestrationError(
                "The job's prompt was pruned and cannot be copied.",
                code="invalid_state",
                next_action="Call submit with a new prompt.",
            )
        plan_json = record.get("plan_json") or ""
        review_of = _stored_review_of(plan_json, job_id)
        resolved_reasoning = _stored_reasoning(plan_json, job_id) if reasoning is None else reasoning
        self.prepare(
            new_id, job.project_id, job.agent, str(record.get("prompt") or ""),
            session=job.session, profile=job.profile,
            fresh=bool(record.get("fresh", 0)) if fresh is None else fresh,
            from_job=job_id, target=target.strip(), after=job.target_id,
            next_target=job.result.next_target or "",
            review_of=review_of, reasoning=resolved_reasoning,
        )

    def _attempted_identities(self, review_of: tuple[str, ...]) -> set[tuple[str, str]]:
        identities: set[tuple[str, str]] = set()
        for source_id in review_of:
            record = self.database.job_record(source_id)
            if record is None:
                raise OrchestrationError(UNKNOWN_JOB_MESSAGE, code="unknown_job", next_action=LIST_JOB_ID_ACTION)
            if record["state"] not in TERMINAL_STATES:
                raise OrchestrationError(
                    f"Job {source_id} in review_of is in non-terminal state {record['state']}.",
                    code="invalid_state",
                    next_action="Wait for the listed job to finish before submitting the review.",
                )
            attempts = self.database.job_attempts(source_id)
            if not attempts:
                continue
            snapshots = _plan_target_identities(record.get("plan_json") or "", source_id)
            for attempt in attempts:
                attempt_target = attempt["target"]
                identity = snapshots.get(attempt_target)
                if identity is None:
                    raise OrchestrationError(
                        f"Attempt target {attempt_target!r} of job {source_id} in review_of is missing from its plan.",
                        code="config_invalid",
                        next_action="Inspect the listed job's stored plan before retrying.",
                    )
                identities.add(identity)
        return identities

    def _exclude_review_targets(
        self, plan: ExecutionPlan, review_of: tuple[str, ...],
    ) -> ExecutionPlan:
        excluded_identities = self._attempted_identities(review_of)
        excluded_ids = tuple(
            candidate.id
            for candidate in plan.targets
            if review_identity(candidate.backend, candidate.model) in excluded_identities
        )
        remaining = tuple(
            candidate
            for candidate in plan.targets
            if review_identity(candidate.backend, candidate.model) not in excluded_identities
        )
        if not remaining:
            excluded_names = ", ".join(excluded_ids)
            raise AgentUnroutedError(
                f"No independent target remains for agent {plan.agent!r} in profile {plan.profile!r} "
                f"after review_of excluded: {excluded_names}."
            )
        remaining_ids = tuple(candidate.id for candidate in remaining)
        remaining_set = frozenset(remaining_ids)
        return replace(
            plan,
            selection=replace(plan.selection, targets=remaining_ids),
            targets=remaining,
            environment_targets=tuple(value for value in plan.environment_targets if value in remaining_set),
            review_of=review_of,
            excluded_targets=excluded_ids,
        )

    def _pin_target(
        self, plan: ExecutionPlan, selected_profile: str, target: str, after: str, next_target: str = "",
    ) -> ExecutionPlan:
        names = ", ".join(candidate.id for candidate in plan.targets)
        ids = [candidate.id for candidate in plan.targets]
        target_id = target or (next_target if next_target in ids else "")
        if not target_id:
            following = plan.targets[ids.index(after) + 1:] if after in ids else plan.targets
            if not following:
                raise OrchestrationError(
                    "No target follows the job's target in profile order.",
                    code="targets_unavailable",
                    next_action=f"Call submit with from_job and target set to one of: {names}.",
                )
            self.ensure_candidates_available(replace(plan, targets=following))
            target_id = self.following_target(plan, after) or ""
        pinned = next((candidate for candidate in plan.targets if candidate.id == target_id), None)
        if pinned is None:
            raise OrchestrationError(
                f"Target {target_id!r} is not in profile {selected_profile}; profile targets: {names}.",
                code="invalid_request",
                next_action=f"Call submit with from_job and target set to one of: {names}.",
            )
        return replace(
            plan,
            selection=replace(plan.selection, targets=(pinned.id,)),
            targets=(pinned,),
            environment_targets=tuple(value for value in plan.environment_targets if value == pinned.id),
        )

    def following_target(self, plan: ExecutionPlan, after: str) -> str | None:
        """Return the next target after ``after`` in profile order whose circuit is closed."""
        ids = [target.id for target in plan.targets]
        start = ids.index(after) + 1 if after in ids else 0
        now = datetime.now(UTC)
        for target in plan.targets[start:]:
            health = self.database.target_health(target_execution_key(target))
            if not self.executor.is_circuit_open(health.get("circuit_open_until", ""), now, health.get("probe_job_id", "")):
                return target.id
        return None

    def ensure_candidates_available(self, plan: ExecutionPlan) -> None:
        now = datetime.now(UTC)
        opened = []
        for target in plan.targets:
            health = self.database.target_health(target_execution_key(target))
            if self.executor.is_circuit_open(health.get("circuit_open_until", ""), now, health.get("probe_job_id", "")):
                opened.append(health)
        if len(opened) != len(plan.targets):
            return
        cooldown = self.catalogs.current.breaker_base_cooldown_s
        delays = []
        for health in opened:
            until = health.get("circuit_open_until", "")
            try:
                delay = max(1, math.ceil((datetime.fromisoformat(until) - now).total_seconds())) if until and datetime.fromisoformat(until) > now else cooldown
            except ValueError:
                delay = cooldown
            delays.append(delay)
        raise OrchestrationError(
            "All candidate targets are temporarily unavailable.",
            code="targets_unavailable",
            next_action="Wait for a target to recover, then retry.",
            retry_after_s=min(delays),
        )
