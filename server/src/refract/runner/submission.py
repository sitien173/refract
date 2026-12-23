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

from refract.config import inspection
from refract.config.catalog import Catalog
from refract.config.models import NAME_PATTERN
from refract.config.reasoning import BACKEND_REASONING_VALUES
from refract.models import (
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
from refract.runner.planning import (
    AgentUnroutedError,
    ExecutionPlan,
    PlanConfigError,
    execution_plan_data,
    resolve_execution_plan,
    target_execution_key,
)
from refract.runner.stored_plan import plan_target_identities, stored_reasoning, stored_review_of
from refract.scheduling.waiting import MAX_WAIT_JOBS
from refract.store.attempts import HOST_TARGET
from refract.store.board_views import BoardView
from refract.store.database import Database
from refract.store.sessions import resolve_session_key

COPYABLE_STATES = frozenset({"succeeded", "failed", "cancelled", "interrupted"})
HOST_AGENTS = ("worker", "review")
HOST_BACKEND = "claude"
# `store.sessions` builds `<session>:phase:<N>` and `<session>:phase:*`; a caller session with this marker would share them.
PHASE_SESSION_MARKER = ":phase:"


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


def validate_session(session: str) -> str:
    """Return the stripped session; reject one that holds the marker `phase_session` adds to board phase jobs."""
    name = session.strip()
    if PHASE_SESSION_MARKER in name:
        raise OrchestrationError(
            f"Session {name!r} contains {PHASE_SESSION_MARKER!r}, which Refract reserves for board phase jobs.",
            code="invalid_request",
            next_action=f"Pass a session name that does not contain {PHASE_SESSION_MARKER!r}, then call submit again.",
        )
    return name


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
        is_restoring: Callable[[str], bool] = lambda _project_id: False,
    ) -> None:
        self.database = database
        self.catalogs = catalogs
        self.executor = executor
        self.lock = lock
        self.is_closing = is_closing
        self.is_restoring = is_restoring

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
        review_of: Sequence[str] = (), reasoning: str = "", next_target: str = "", phase: int | None = None,
        session_key: str | None = None, agy_catalog: AgyCatalog | None = None,
    ) -> tuple[ProjectView, str, str]:
        """Write the queued job row; a copy (`from_job`) stores the `session_key` of its source unchanged."""
        project = self._open_project(project_id)
        agent, resolved_prompt = validate_agent_request(agent_name, prompt)
        review_ids = validate_review_of(review_of)
        session = validate_session(session)
        board = None if phase is None else self._board_phase(project.id, session or agent, phase, host=False)
        board_id = None if board is None else board.id
        if not from_job:
            session_key = None if board is None else resolve_session_key(board.slug, phase, board.state)
        try:
            with self.lock:
                catalog = self.catalogs.project_catalog(Path(project.root), self.catalogs.reload_locked())
                selected_profile = profile.strip() or catalog.default_profile
                plan = resolve_execution_plan(agent, catalog, selected_profile)
                if review_ids:
                    plan = self._exclude_review_targets(plan, review_ids)
                if from_job:
                    plan = self._pin_target(plan, selected_profile, target, after, next_target)
                override = reasoning if from_job else (reasoning or plan.selection.reasoning)
                model_overrides, missing = _validate_reasoning(plan, override, agy_catalog)
                if missing:
                    plan = drop_missing_targets(plan, missing, agy_catalog)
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
            session=session or plan.agent,
            fresh=fresh,
            from_job=from_job,
            board_id=board_id,
            phase=phase,
            session_key=session_key,
        )
        return project, plan.agent, selected_profile

    def _open_project(self, project_id: str) -> ProjectView:
        """The registered project; raise while the daemon is stopping or a checkpoint restore runs in it."""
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
        if self.is_restoring(project.id):
            raise OrchestrationError(
                "A checkpoint restore is running in this project.",
                code="invalid_state",
                next_action="Wait for the restore to finish, then call submit again.",
            )
        return project

    def open_host(self, job_id: str, project_id: str, session: str, phase: int, agent: str, model: str, prompt: str) -> int:
        """Write a running host job, its attempt 1, and its plan entry in one transaction; returns the attempt ID.

        A host job skips profile routing, target health, and circuit checks. It shares the shutdown and restore
        guards and the board phase check with `submit`.
        """
        bad = next((name for name, value in (("model", model), ("prompt", prompt)) if not value.strip()), None)
        if bad is not None or agent not in HOST_AGENTS:
            raise OrchestrationError(
                f"Invalid {bad or 'agent'} for a host job.",
                code="invalid_request",
                next_action="Pass agent worker or review, a non-blank model alias, and a non-blank prompt.",
            )
        model = model.strip()
        plan = {
            "profile": "host",
            "agent": agent,
            "selection": {"targets": [HOST_TARGET], "timeout_s": 0, "reasoning": ""},
            "targets": [{"id": HOST_TARGET, "backend": HOST_BACKEND, "model": model}],
        }
        with self.lock:
            project = self._open_project(project_id)
            slug = session.strip()
            board_id = self._board_phase(project.id, slug, phase, host=True).id
            return self.database.open_host_job(
                job_id=job_id, project_id=project.id, agent=agent, session=slug, prompt=prompt.strip(),
                plan_json=json.dumps(plan, ensure_ascii=False), board_id=board_id, phase=phase, model=model,
            )

    def _board_phase(self, project_id: str, slug: str, phase: int, *, host: bool) -> BoardView:
        """Return the board named by the session slug; raise invalid_request without that board or phase.

        A `workspaces` board has no host jobs, and each of its phases needs a `base_checkpoint` to build its workspace.
        """
        board = self.database.board(project_id, slug)
        if board is None:
            raise OrchestrationError(
                f"No board named {slug!r} exists in this project.",
                code="invalid_request",
                next_action="Create the board with board_write op=create, then pass its slug as session.",
            )
        view = next((item for item in board.phases if item.number == phase), None)
        if view is None:
            raise OrchestrationError(
                f"Phase {phase} does not exist on board {slug!r}.",
                code="invalid_request",
                next_action="Pass a phase number from board_read.",
            )
        if board.state.get("parallel") == "workspaces":
            if host:
                raise OrchestrationError(
                    f"Board {slug!r} runs its phases in workspaces, which have no host jobs.",
                    code="invalid_request",
                    next_action="Call submit with phase for a job that the server runs in the phase workspace.",
                )
            if not view.base_checkpoint:
                raise OrchestrationError(
                    f"Phase {phase} of board {slug!r} has no base_checkpoint, so it has no workspace.",
                    code="invalid_request",
                    next_action="Capture a checkpoint and set base_checkpoint of the phase with board_write op=phase, then call submit again.",
                )
        return board

    def prepare_from_job(
        self, new_id: str, job_id: str, project_id: str, target: str, fresh: bool | None,
        reasoning: str | None = None,
    ) -> None:
        """Write a queued copy of a terminal job; only `target`, `fresh`, and `reasoning` may differ from the source."""
        job = self.database.job(job_id)
        if job is None or (project_id and job.project_id != project_id):
            raise OrchestrationError(UNKNOWN_JOB_MESSAGE, code="unknown_job", next_action=LIST_JOB_ID_ACTION)
        record = self.database.job_record(job_id) or {}
        if record.get("owner") == "host":
            raise OrchestrationError(
                "A host job cannot be copied.",
                code="invalid_request",
                next_action="Call open_host_job for a new sub-agent, or submit a new job with agent and prompt.",
            )
        if job.state not in COPYABLE_STATES:
            raise OrchestrationError(
                f"Job cannot be copied from state {job.state}.",
                code="invalid_state",
                next_action="Call wait or submit a new job.",
            )
        if record.get("content_pruned"):
            raise OrchestrationError(
                "The job's prompt was pruned and cannot be copied.",
                code="invalid_state",
                next_action="Call submit with a new prompt.",
            )
        plan_json = record.get("plan_json") or ""
        review_of = stored_review_of(plan_json, job_id)
        resolved_reasoning = stored_reasoning(plan_json, job_id) if reasoning is None else reasoning
        self.prepare(
            new_id, job.project_id, job.agent, str(record.get("prompt") or ""),
            session=job.session, profile=job.profile,
            fresh=bool(record.get("fresh", 0)) if fresh is None else fresh,
            from_job=job_id, target=target.strip(), after=job.target_id,
            next_target=job.result.next_target or "",
            review_of=review_of, reasoning=resolved_reasoning, phase=job.phase,
            session_key=record.get("session_key"),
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
            snapshots = plan_target_identities(record.get("plan_json") or "", source_id)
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
