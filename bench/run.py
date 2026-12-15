"""Benchmark runner core: trial records, summary, regression comparison, and checks."""

from __future__ import annotations

import argparse
import contextlib
import fnmatch
import json
import os
import re
import shutil
import subprocess
import tarfile
import tempfile
from collections import defaultdict
from collections.abc import Mapping
from dataclasses import dataclass, replace
from datetime import UTC, datetime
from pathlib import Path
from typing import IO

REPO = Path(__file__).resolve().parent.parent
ARMS = ("arm-a-plain", "arm-b-inline", "arm-c-external")
UNIT_DROP = 0.33
AGGREGATE_DROP = 0.15
MAX_INFRA = 1


@dataclass(frozen=True)
class Trial:
    layer: str
    unit: str
    arm: str
    reward: float | None
    infra: bool
    tokens: int | None = None
    seconds: float | None = None
    turns: int | None = None
    quota: bool = False


@dataclass(frozen=True)
class Flag:
    layer: str
    unit: str
    arm: str
    baseline: float
    current: float


_SECRET_SUFFIXES = ("_TOKEN", "_KEY", "_SECRET")
_MIN_SECRET_LENGTH = 16
_SECRET_PATTERNS = {
    "sk-ant": re.compile(rb"sk-ant-[A-Za-z0-9_-]{20,}"),
    "bearer": re.compile(rb"Bearer [A-Za-z0-9._-]{20,}"),
}
_GAIN_ARMS = ("arm-b-inline", "arm-c-external")
_REQUIRED_TOOLS = {"layer1": ("claude",), "layer2": ("docker", "bench", "codex")}


def _mean(values: list[float]) -> float | None:
    return sum(values) / len(values) if values else None


def _kept(trials: list[Trial]) -> list[Trial]:
    return [t for t in trials if not t.infra and t.reward is not None]


def _metric(trials: list[Trial], field: str) -> float | None:
    return _mean([v for t in trials if (v := getattr(t, field)) is not None])


def normalized_gain(with_mean: float, without_mean: float) -> float | None:
    """Return the share of remaining headroom that the skill closes."""
    if with_mean is None or without_mean is None or without_mean == 1.0:
        return None
    return (with_mean - without_mean) / (1 - without_mean)


def _layer1(trials: list[Trial]) -> dict[str, object]:
    groups: dict[str, dict[str, list[Trial]]] = defaultdict(lambda: defaultdict(list))
    for trial in trials:
        groups[trial.unit][trial.arm].append(trial)
    result: dict[str, object] = {}
    for unit, arms in groups.items():
        with_kept = _kept(arms["with"])
        result[unit] = {
            "with": _mean([t.reward for t in with_kept]),
            "without": _mean([t.reward for t in _kept(arms["without"])]),
            "runs": len(with_kept),
            "infra": sum(t.infra for ts in arms.values() for t in ts),
        }
    return result


def _cell(trials: list[Trial]) -> dict[str, object]:
    kept = _kept(trials)
    return {
        "mean": _mean([t.reward for t in kept]),
        "pass_rate": _mean([float(t.reward == 1.0) for t in kept]),
        "trials": len(kept),
        "infra": sum(t.infra for t in trials),
        "tokens": _metric(kept, "tokens"),
        "seconds": _metric(kept, "seconds"),
        "turns": _metric(kept, "turns"),
    }


def summarize(trials: list[Trial], refract_sha: str, versions: dict[str, str]) -> dict[str, object]:
    """Build the summary dict. Means leave out infra trials."""
    layer1 = _layer1([t for t in trials if t.layer == "layer1"])
    groups: dict[str, dict[str, list[Trial]]] = defaultdict(lambda: defaultdict(list))
    for trial in trials:
        if trial.layer == "layer2":
            groups[trial.unit][trial.arm].append(trial)
    layer2 = {task: {arm: _cell(ts) for arm, ts in arms.items()} for task, arms in groups.items()}
    gain: dict[str, dict[str, float | None]] = {}
    for task, arms in layer2.items():
        plain = arms.get("arm-a-plain", {}).get("mean")
        gain[task] = {
            arm: None
            if plain is None or arms.get(arm, {}).get("mean") is None
            else normalized_gain(arms[arm]["mean"], plain)
            for arm in _GAIN_ARMS
        }
    aggregate = {
        arm: _mean(
            [m for arms in layer2.values() if (m := arms.get(arm, {}).get("mean")) is not None]
        )
        for arm in ARMS
    }
    return {
        "schema": 1,
        "created_at": datetime.now(UTC).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "refract_sha": refract_sha,
        "versions": dict(versions),
        "layer1": layer1,
        "layer2": layer2,
        "gain": gain,
        "aggregate": aggregate,
    }


def _dropped(baseline: object, current: object, limit: float) -> bool:
    if not isinstance(baseline, int | float) or not isinstance(current, int | float):
        return False
    return round(baseline - current, 4) >= limit


def _aggregate_dropped(baseline: object, current: object) -> bool:
    if not isinstance(baseline, int | float) or not isinstance(current, int | float):
        return False
    return baseline - current >= AGGREGATE_DROP - 1e-9


def _usable(baseline: Mapping[str, object], current: Mapping[str, object]) -> bool:
    return all(int(cell.get("infra") or 0) <= MAX_INFRA for cell in (baseline, current))


def layer2_drops(summary: dict[str, object], baseline: dict[str, object]) -> list[Flag]:
    """Return the Layer 2 cells whose mean fell by UNIT_DROP. They are rerun, not flagged."""
    flags: list[Flag] = []
    base_l2: Mapping[str, Mapping[str, Mapping[str, object]]] = baseline.get("layer2") or {}  # type: ignore[assignment]
    cur_l2: Mapping[str, Mapping[str, Mapping[str, object]]] = summary.get("layer2") or {}  # type: ignore[assignment]
    for task, arms in base_l2.items():
        for arm, base in arms.items():
            cur = cur_l2.get(task, {}).get(arm)
            if (
                cur
                and _usable(base, cur)
                and _dropped(base.get("mean"), cur.get("mean"), UNIT_DROP)
            ):
                flags.append(Flag("layer2", task, arm, base["mean"], cur["mean"]))  # type: ignore[arg-type]
    return flags


def compare(summary: dict[str, object], baseline: dict[str, object]) -> list[Flag]:
    """Return the Layer 1 cases and the arm aggregates whose scores fell past the drop limits.

    A Layer 2 cell alone is too noisy at 3 trials. Only an arm aggregate flags Layer 2.
    """
    flags: list[Flag] = []
    base_l1: Mapping[str, Mapping[str, object]] = baseline.get("layer1") or {}  # type: ignore[assignment]
    cur_l1: Mapping[str, Mapping[str, object]] = summary.get("layer1") or {}  # type: ignore[assignment]
    for unit, base in base_l1.items():
        cur = cur_l1.get(unit)
        if cur and _usable(base, cur) and _dropped(base.get("with"), cur.get("with"), UNIT_DROP):
            flags.append(Flag("layer1", unit, "with", base["with"], cur["with"]))  # type: ignore[arg-type]
    base_agg: Mapping[str, object] = baseline.get("aggregate") or {}  # type: ignore[assignment]
    cur_agg: Mapping[str, object] = summary.get("aggregate") or {}  # type: ignore[assignment]
    for arm in _GAIN_ARMS:
        if _aggregate_dropped(base_agg.get(arm), cur_agg.get(arm)):
            flags.append(Flag("aggregate", "aggregate", arm, base_agg[arm], cur_agg[arm]))  # type: ignore[arg-type]
    return flags


def scan_secrets(paths: list[Path], env: Mapping[str, str]) -> list[tuple[Path, str]]:
    """Return each file with the name of the secret it holds. Never return a value.

    The reason is a variable name, "sk-ant", or "bearer" when the file holds a secret.
    The reason "unreadable" means the file was not scanned. It does not mean a secret was found.
    """
    values = {
        name: value.encode("utf-8", "surrogateescape")
        for name, value in env.items()
        if name.endswith(_SECRET_SUFFIXES) and len(value) >= _MIN_SECRET_LENGTH
    }
    found: list[tuple[Path, str]] = []
    for path in paths:
        try:
            data = path.read_bytes()
        except OSError:
            found.append((path, "unreadable"))
            continue
        found.extend((path, name) for name, value in values.items() if value in data)
        found.extend((path, name) for name, rx in _SECRET_PATTERNS.items() if rx.search(data))
    return found


def check_prerequisites(layer: str, env: Mapping[str, str]) -> list[str]:
    """Return the names of the missing tools and variables for a layer."""
    missing = [
        tool for tool in _REQUIRED_TOOLS[layer] if shutil.which(tool, path=env.get("PATH")) is None
    ]
    if layer == "layer2" and not env.get("CLAUDE_CODE_OAUTH_TOKEN"):
        missing.append("CLAUDE_CODE_OAUTH_TOKEN")
    return missing


class RunStopped(Exception):
    """Raised when a run stops before it produces a usable result.

    `trials` holds the trials that finished before the stop. A caller writes them as a partial
    summary.
    """

    def __init__(self, message: str, trials: list[Trial] | None = None) -> None:
        super().__init__(message)
        self.trials = trials or []


def stage_plugin(repo: Path, cases: Path, dest: Path) -> Path:
    """Copy plugin/ to dest/plugin and the cases into it as evals/. Leave the source as it is."""
    staged = dest / "plugin"
    ignore = shutil.ignore_patterns("__pycache__")
    shutil.copytree(repo / "plugin", staged, symlinks=True, ignore=ignore)
    shutil.copytree(cases, staged / "evals", symlinks=True, ignore=ignore)
    return staged


def layer1_env(env: Mapping[str, str], refract_home: Path) -> dict[str, str]:
    """Return a copy of env without refract on PATH, with an isolated REFRACT_HOME."""
    result = dict(env)
    if "PATH" in result:
        entries = result["PATH"].split(os.pathsep)
        kept = [e for e in entries if shutil.which("refract", path=e) is None]
        result["PATH"] = os.pathsep.join(kept)
    result["REFRACT_HOME"] = str(refract_home)
    result["REFRACT_NO_UPDATE_CHECK"] = "1"
    return result


def _trial(unit: str, arm: str, run: Mapping[str, object]) -> Trial:
    score = run.get("score")
    reward = (
        float(score) if isinstance(score, int | float) and not isinstance(score, bool) else None
    )
    infra = reward is None or run.get("error") is not None or bool(run.get("skippedPaidGraders"))
    seconds, turns = run.get("durationSeconds"), run.get("turns")
    return Trial(
        "layer1",
        unit,
        arm,
        None if infra else reward,
        infra,
        None,
        float(seconds) if isinstance(seconds, int | float) else None,
        turns if isinstance(turns, int) else None,
    )


def parse_layer1(result: dict[str, object]) -> list[Trial]:
    """Turn the claude plugin eval JSON document into trials. A run error is an infra trial."""
    cases = result.get("cases")
    if not isinstance(cases, list):
        raise TypeError("eval result has no cases list")
    return [
        _trial(str(case["name"]), arm, run)
        for case in cases
        for arm in ("with", "without")
        for run in (case.get("arms") or {}).get(arm, [])
    ]


_PARTIAL_REASONS = ("cost_ceiling", "interrupted", "auth_failed")


def _checked_document(document: object, result_path: Path) -> dict[str, object]:
    """Return the result document, or raise RunStopped when it is not a complete result."""
    if not isinstance(document, dict):
        raise RunStopped(f"result at {result_path} is not a JSON object")
    if document.get("partial"):
        reason = document.get("partialReason")
        known = reason if isinstance(reason, str) and reason in _PARTIAL_REASONS else "unknown"
        raise RunStopped(f"partial result, reason: {known}")
    cases = document.get("cases")
    if not isinstance(cases, list) or not cases:
        raise RunStopped("result has no cases")
    for case in cases:
        arms = case.get("arms") if isinstance(case, dict) else None
        runs = arms.get("with") if isinstance(arms, dict) else None
        if not isinstance(runs, list) or not runs:
            raise RunStopped("result has a case with no runs")
    return document


def run_layer1(repo: Path, out_dir: Path, runs: int | None, case: str | None) -> list[Trial]:
    """Run claude plugin eval on a staged copy of plugin/ and return the trials."""
    result_path = out_dir.resolve() / "layer1.json"
    if result_path.exists():
        raise RunStopped(f"result path already exists: {result_path}")
    # Resolve claude on the original PATH. The isolated PATH can lack its directory.
    claude = shutil.which("claude", path=os.environ.get("PATH")) or "claude"
    try:
        out_dir.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix="refract-bench-") as tmp:
            staged = stage_plugin(repo, repo / "bench" / "layer1" / "cases", Path(tmp) / "stage")
            env = layer1_env(os.environ, Path(tmp) / "refract-home")
            cmd = [claude, "plugin", "eval", str(staged), "--trust-plugin", "--no-publish"]
            if runs is not None:
                cmd += ["--runs", str(runs)]
            cmd += ["--json", str(result_path)]
            if case:
                cmd += ["--case", case]
            cmd += ["--scaffold", "--allow-tools", "Bash", "Write", "Edit"]
            proc = subprocess.run(
                cmd, env=env, capture_output=True, text=True, errors="replace", check=False
            )
        log = (proc.stdout or "") + (proc.stderr or "")
        (out_dir / "layer1.log").write_text(log, encoding="utf-8", errors="replace")
    except OSError as exc:
        raise RunStopped(f"cannot stage or launch claude: {type(exc).__name__}") from exc
    if proc.returncode not in (0, 1):
        raise RunStopped(f"claude plugin eval exited with code {proc.returncode}")
    try:
        document = json.loads(result_path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        raise RunStopped(f"no usable result at {result_path}: {type(exc).__name__}") from exc
    document = _checked_document(document, result_path)
    try:
        return parse_layer1(document)
    except (KeyError, AttributeError, TypeError) as exc:
        raise RunStopped(f"unreadable result at {result_path}: {type(exc).__name__}") from exc


IMAGE_TAG = "refract-bench:current"
RERUN_TRIALS = 3
_QUOTA_STREAK = 2
_QUOTA_PATTERN = re.compile(r"rate[ _-]?limit|quota|usage limit|\b429\b", re.IGNORECASE)


_GIT_REDIRECTS = ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE")


def _git_env() -> dict[str, str]:
    """Return the environment without the variables that redirect a Git command."""
    return {k: v for k, v in os.environ.items() if k not in _GIT_REDIRECTS}


def _context_files(repo: Path) -> list[str]:
    """List the working tree files for the image context: tracked files plus untracked files that
    Git does not ignore. Skip a path that no longer exists, a plain directory, and a path below a
    symlinked directory."""
    listing = subprocess.run(
        ["git", "-C", str(repo), "ls-files", "-z", "--cached", "--others", "--exclude-standard"],
        capture_output=True,
        env=_git_env(),
        check=False,
    )
    if listing.returncode != 0:
        raise RunStopped("cannot list the working tree files")
    names = []
    for raw in sorted(set(listing.stdout.split(b"\0"))):
        name = os.fsdecode(raw)
        path = repo / name
        parents = Path(name).parents
        if not raw or any(os.path.islink(repo / parent) for parent in parents if parent.parts):
            continue
        if os.path.lexists(path) and (path.is_symlink() or not path.is_dir()):
            names.append(name)
    return names


def _write_context(repo: Path, fileobj: IO[bytes], names: list[str] | None = None) -> None:
    """Write a tar of the listed files to fileobj. A symlink is added as a symlink."""

    def plain(info: tarfile.TarInfo) -> tarfile.TarInfo:
        info.uid = info.gid = 0
        info.uname = info.gname = ""
        return info

    with tarfile.open(fileobj=fileobj, mode="w", format=tarfile.GNU_FORMAT) as archive:
        for name in _context_files(repo) if names is None else names:
            archive.add(repo / name, arcname=name, recursive=False, filter=plain)


def _archive_leaks(archive_file: IO[bytes]) -> tuple[list[str], list[str]]:
    """Scan the regular files of a tar. Return the member names that hold a secret and the member
    names that could not be scanned. A symlink member is not read. Each file is copied to a
    temporary name, so `scan_secrets` sees the archived bytes.
    """
    archive_file.seek(0)
    with tarfile.open(fileobj=archive_file) as archive, tempfile.TemporaryDirectory() as tmp:
        copies: dict[Path, str] = {}
        for index, member in enumerate(archive.getmembers()):
            source = archive.extractfile(member) if member.isreg() else None
            if source is not None:
                copy = Path(tmp) / str(index)
                copy.write_bytes(source.read())
                copies[copy] = member.name
        found = scan_secrets(list(copies), os.environ)
    leaks = {copies[path] for path, reason in found if reason != "unreadable"}
    unscanned = {copies[path] for path, reason in found if reason == "unreadable"}
    return sorted(leaks), sorted(unscanned)


def build_image(repo: Path) -> str:
    """Build the shared Layer 2 image from a filtered context. Return the image ID.

    The context is a tar of the tracked and the non-ignored untracked files, sent on stdin, so a
    Git-ignored file never reaches the build. The secret scan reads the regular files of that
    completed tar, and Docker gets the same tar. Raise RunStopped when the scan finds a secret, a
    file cannot be scanned, or the build fails.
    """
    repo = repo.resolve()
    try:
        sha = _tool_output(
            ["git", "-C", str(repo), "rev-parse", "--short=12", "HEAD"], env=_git_env()
        )
        names = _context_files(repo)
        tags = ["-t", IMAGE_TAG] + (["-t", f"refract-bench:{sha}"] if sha else [])
        cmd = ["docker", "build", *tags, "-f", "bench/layer2/image/Dockerfile", "-"]
        with tempfile.TemporaryFile() as context:
            _write_context(repo, context, names)
            leaks, unscanned = _archive_leaks(context)
            if leaks:
                raise RunStopped("secret found in the image context files: " + ", ".join(leaks))
            if unscanned:
                raise RunStopped(
                    "image context files that cannot be scanned: " + ", ".join(unscanned)
                )
            context.seek(0)
            proc = subprocess.run(
                cmd,
                cwd=repo,
                stdin=context,
                capture_output=True,
                text=True,
                errors="replace",
                check=False,
            )
        if proc.returncode != 0:
            raise RunStopped(f"image build exited with code {proc.returncode}")
        proc = subprocess.run(
            ["docker", "image", "inspect", "--format", "{{.Id}}", IMAGE_TAG],
            capture_output=True,
            text=True,
            check=False,
        )
    except OSError as exc:
        raise RunStopped(f"cannot build the image: {type(exc).__name__}") from exc
    digest = proc.stdout.strip() if proc.returncode == 0 else ""
    if not digest:
        raise RunStopped("cannot read the image digest")
    return digest


def _load_results(job_dir: Path) -> list[Mapping[str, object] | None]:
    """Read each result.json candidate below a job directory once. A file that does not decode to
    a JSON object gives None."""
    results: list[Mapping[str, object] | None] = []
    for path in sorted(job_dir.rglob("result.json")):
        try:
            document = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            document = None
        results.append(document if isinstance(document, dict) else None)
    return results


def _text(value: object) -> str:
    return "" if value is None else str(value)


def _error_text(result: Mapping[str, object]) -> str:
    return f"{_text(result.get('error'))} {_text(result.get('verifier_error'))}".strip()


def _is_quota(result: Mapping[str, object]) -> bool:
    return result.get("usage_limit_info") is not None or bool(
        _QUOTA_PATTERN.search(_error_text(result))
    )


def _timed_out(result: Mapping[str, object]) -> bool:
    return (
        result.get("agent_timeout_info") is not None or result.get("idle_timeout_info") is not None
    )


def _layer2_trial(task: str, arm: str, result: Mapping[str, object]) -> Trial:
    rewards = result.get("rewards")
    score = rewards.get("reward") if isinstance(rewards, dict) else None
    reward = (
        float(score) if isinstance(score, int | float) and not isinstance(score, bool) else None
    )
    quota = _is_quota(result)
    if _timed_out(result) and not quota:
        # A timeout is the agent's result: the verifier reward, or 0 when the verifier did not run.
        reward, infra = (0.0 if reward is None else reward), False
    else:
        infra = reward is None or quota or bool(_error_text(result))
    agent = result.get("agent_result")
    tokens = agent.get("total_tokens") if isinstance(agent, dict) else None
    timing = result.get("timing")
    seconds = timing.get("agent_execution") if isinstance(timing, dict) else None
    turns = result.get("n_tool_calls")
    return Trial(
        "layer2",
        task,
        arm,
        None if infra else reward,
        infra,
        tokens if _is_count(tokens) else None,
        float(seconds) if isinstance(seconds, int | float) else None,
        turns if _is_count(turns) else None,
        quota,
    )


def _classify(
    task: str, arm: str, results: list[Mapping[str, object] | None], output: str = ""
) -> Trial:
    """Classify one attempt once. Only a single valid result is scored.

    No file, more than one file, or one unusable file gives an infra trial. With no file, the quota
    words in the captured output decide the quota flag.
    """
    if len(results) == 1 and results[0] is not None:
        return _layer2_trial(task, arm, results[0])
    quota = not results and bool(_QUOTA_PATTERN.search(output))
    return replace(_infra(task, arm), quota=quota)


def parse_layer2(job_dir: Path, task: str, arm: str) -> list[Trial]:
    """Turn the result of one BenchFlow trial job into one trial.

    No result.json, more than one (a retry), or an unreadable one gives one infra trial.
    """
    return [_classify(task, arm, _load_results(job_dir))]


def _infra(task: str, arm: str) -> Trial:
    return Trial("layer2", task, arm, None, True)


def layer2_env(env: Mapping[str, str], agents_dir: Path) -> dict[str, str]:
    """Return a copy of env that points BenchFlow at the arm manifests."""
    result = dict(env)
    result["BENCHFLOW_AGENTS_DIR"] = str(agents_dir)
    return result


def _layer2_cmd(bench: str, tasks_dir: Path, task: str, arm: str, job_dir: Path) -> list[str]:
    return [
        bench,
        "eval",
        "run",
        "--tasks-dir",
        str(tasks_dir),
        "--include",
        task,
        "--agent",
        arm,
        "--sandbox",
        "docker",
        "--jobs-dir",
        str(job_dir),
        "--fresh",
        "--retry-attempts",
        "0",
        "--quiet",
    ]


def layer2_tasks(repo: Path, pattern: str | None) -> list[str]:
    """Return the Layer 2 task names that match the glob, in name order."""
    root = repo / "bench" / "layer2" / "tasks"
    names = sorted(p.name for p in root.glob("*") if (p / "task.md").is_file())
    return [n for n in names if pattern is None or fnmatch.fnmatchcase(n, pattern)]


def _run_cells(
    repo: Path,
    out_dir: Path,
    cells: list[tuple[str, str]],
    trials: int,
    first_index: int,
    done: list[Trial],
) -> None:
    """Run each (task, arm) cell for `trials` trials. Append one trial for each attempt to `done`.

    The quota streak counts the quota attempts at the end of `done`, so it spans the first pass and
    the reruns. Any other attempt resets it. Raise RunStopped when it reaches 2.
    """
    bench = shutil.which("bench", path=os.environ.get("PATH")) or "bench"
    env = layer2_env(os.environ, repo / "bench" / "layer2" / "agents")
    tasks_dir = repo / "bench" / "layer2" / "tasks"
    streak = next((i for i, t in enumerate(reversed(done)) if not t.quota), len(done))
    for task, arm in cells:
        for index in range(first_index, first_index + trials):
            job_dir = out_dir.resolve() / "layer2" / arm / task / f"trial-{index:02d}"
            try:
                job_dir.parent.mkdir(parents=True, exist_ok=True)
                job_dir.mkdir()
            except OSError as exc:
                raise RunStopped(
                    f"cannot create trial directory: {type(exc).__name__}", done
                ) from exc
            cmd = _layer2_cmd(bench, tasks_dir, task, arm, job_dir)
            try:
                proc = subprocess.run(
                    cmd, env=env, capture_output=True, text=True, errors="replace", check=False
                )
            except OSError:
                done.append(_infra(task, arm))
                streak = 0
                continue
            output = (proc.stdout or "") + (proc.stderr or "")
            trial = _classify(task, arm, _load_results(job_dir), output)
            done.append(trial)
            streak = streak + 1 if trial.quota else 0
            with contextlib.suppress(OSError):
                (job_dir / "bench.log").write_text(output, encoding="utf-8", errors="replace")
            if streak >= _QUOTA_STREAK:
                raise RunStopped("quota error in 2 trials in a row", done)


def _build_or_stop(repo: Path, names: list[str], trials: int) -> str:
    """Build the image and return its ID. A failed build raises RunStopped with infra trials."""
    try:
        return build_image(repo)
    except RunStopped as exc:
        planned = [_infra(name, arm) for name in names for arm in ARMS for _ in range(trials)]
        raise RunStopped(str(exc), planned) from exc


def run_layer2(
    repo: Path, out_dir: Path, trials: int, task: str | None, image: str | None = None
) -> list[Trial]:
    """Run each Layer 2 task in each arm and return the trials.

    Pass `image` when the caller built the image. A failed build raises RunStopped that holds one
    infra trial for each planned trial.
    """
    names = layer2_tasks(repo, task)
    if not names:
        raise RunStopped("no Layer 2 task matches")
    if image is None:
        _build_or_stop(repo, names, trials)
    done: list[Trial] = []
    cells = [(name, arm) for name in names for arm in ARMS]
    _run_cells(repo, out_dir, cells, trials, 1, done)
    return done


def rerun_flagged(repo: Path, out_dir: Path, trials: list[Trial], flags: list[Flag]) -> list[Trial]:
    """Run 3 more trials for each flagged Layer 2 task and arm. Return all trials."""
    cells = sorted({(f.unit, f.arm) for f in flags if f.layer == "layer2"})
    if not cells:
        return trials
    all_trials = list(trials)
    first = 1 + max(sum(t.unit == u and t.arm == a for t in trials) for u, a in cells)
    try:
        _run_cells(repo, out_dir, cells, RERUN_TRIALS, first, all_trials)
    except RunStopped as exc:
        raise RunStopped(str(exc), all_trials) from exc
    return all_trials


def default_baseline(directory: Path) -> Path | None:
    """Return the last baseline file in file name order, or None."""
    return max(directory.glob("*.json"), default=None, key=lambda p: p.name)


def default_out(now: datetime) -> Path:
    return REPO / "bench" / "results" / now.strftime("%Y%m%dT%H%M%SZ")


def _tool_output(argv: list[str], env: Mapping[str, str] | None = None) -> str:
    try:
        proc = subprocess.run(argv, cwd=REPO, capture_output=True, text=True, env=env, check=False)
    except OSError:
        return ""
    return proc.stdout.strip() if proc.returncode == 0 else ""


def _positive_int(text: str) -> int:
    value = int(text)
    if value < 1:
        raise argparse.ArgumentTypeError("must be 1 or more")
    return value


def _is_number(value: object) -> bool:
    return value is None or (isinstance(value, int | float) and not isinstance(value, bool))


def _is_count(value: object) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def _check_cell(cell: object, numbers: tuple[str, ...]) -> None:
    if not isinstance(cell, dict):
        raise TypeError("baseline cell is not an object")
    if not all(_is_number(cell[key]) for key in numbers if key in cell):
        raise TypeError("baseline score is not a number")
    if "infra" in cell and not _is_count(cell["infra"]):
        raise TypeError("baseline infra count is not an integer")


def _check_baseline(document: Mapping[str, object]) -> None:
    layer1, layer2, aggregate = (document.get(k) for k in ("layer1", "layer2", "aggregate"))
    for section in (layer1, layer2, aggregate):
        if section is not None and not isinstance(section, dict):
            raise TypeError("baseline section is not an object")
    for cell in (layer1 or {}).values():
        _check_cell(cell, ("with", "without"))
    for arms in (layer2 or {}).values():
        if not isinstance(arms, dict):
            raise TypeError("baseline task is not an object")
        for cell in arms.values():
            _check_cell(cell, ("mean", "pass_rate"))
    if not all(_is_number(value) for value in (aggregate or {}).values()):
        raise TypeError("baseline aggregate is not a number")


def _load_baseline(path: Path | None) -> dict[str, object] | None:
    if path is None:
        return None
    document = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(document, dict):
        raise TypeError("baseline is not a JSON object")
    _check_baseline(document)
    return document


def _prepare_out_dir(path: Path) -> str | None:
    """Create the run directory. Return the reason when it is not new or empty."""
    try:
        if path.is_symlink():
            return "out path is a symlink"
        if path.exists():
            if not path.is_dir():
                return "out path is not a directory"
            if any(path.iterdir()):
                return "out directory is not empty"
        else:
            path.mkdir(parents=True)
    except OSError as exc:
        return f"cannot use out directory: {type(exc).__name__}"
    return None


def _scan_and_clean(out_dir: Path) -> int:
    """Scan every file of this run. Delete each match. Return the number of matches."""
    paths = [p for p in sorted(out_dir.rglob("*")) if p.is_file()]
    found = scan_secrets(paths, os.environ)
    for path, reason in found:
        if reason == "unreadable":
            print(f"Not scanned: {path}")
    secrets = [(path, reason) for path, reason in found if reason != "unreadable"]
    for path, reason in secrets:
        try:
            path.unlink(missing_ok=True)
        except OSError:
            print(f"Secret match, file not deleted: {path} ({reason})")
        else:
            print(f"Secret match, file deleted: {path} ({reason})")
    return len(secrets)


def _versions(layer: str) -> dict[str, str]:
    versions: dict[str, str] = {}
    if layer in ("layer1", "all"):
        versions["claude"] = _tool_output(["claude", "--version"]) or "unknown"
    if layer in ("layer2", "all"):
        versions["bench"] = _tool_output(["bench", "--version"]) or "unknown"
        versions["codex"] = _tool_output(["codex", "--version"]) or "unknown"
    return versions


def _write_summary(
    out_dir: Path, trials: list[Trial], versions: dict[str, str]
) -> dict[str, object]:
    sha = _tool_output(["git", "rev-parse", "HEAD"]) or "unknown"
    summary = summarize(trials, sha, versions)
    (out_dir / "summary.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    return summary


def _execute(
    args: argparse.Namespace, out_dir: Path, baseline: dict[str, object] | None
) -> dict[str, object]:
    """Run the selected layers and write the summary. Apply the rerun rule to Layer 2."""
    versions = _versions(args.command)
    layer2_on = args.command in ("layer2", "all")
    names = layer2_tasks(REPO, args.task) if layer2_on else []
    if layer2_on and not names:
        raise RunStopped("no Layer 2 task matches")
    trials: list[Trial] = []
    if args.command in ("layer1", "all"):
        trials += run_layer1(REPO, out_dir, args.runs, args.case)
    if layer2_on:
        layer2: list[Trial] = []
        try:
            versions["image"] = _build_or_stop(REPO, names, args.trials)
            layer2 = run_layer2(REPO, out_dir, args.trials, args.task, image=versions["image"])
            if baseline is not None:
                drops = layer2_drops(summarize(trials + layer2, "", versions), baseline)
                layer2 = rerun_flagged(REPO, out_dir, layer2, drops)
        except RunStopped as exc:
            if trials or exc.trials:
                _write_summary(out_dir, trials + exc.trials, versions)
            raise
        trials += layer2
    return _write_summary(out_dir, trials, versions)


def _image_command() -> int:
    if shutil.which("docker", path=os.environ.get("PATH")) is None:
        print("Missing prerequisite: docker")
        return 2
    try:
        print(build_image(REPO))
    except RunStopped as exc:
        print(f"Run stopped: {exc}")
        return 2
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="run.py", description="Refract skill benchmark runner.")
    sub = parser.add_subparsers(dest="command", required=True)
    for name, text in (
        ("layer1", "run the Layer 1 eval cases"),
        ("layer2", "run the Layer 2 tasks in 3 arms"),
        ("all", "run both layers into one summary"),
        ("image", "build the Layer 2 image from a filtered context"),
    ):
        cmd = sub.add_parser(name, help=text)
        if name == "image":
            continue
        if name != "layer2":
            cmd.add_argument("--runs", type=_positive_int)
            cmd.add_argument("--case", metavar="GLOB")
        if name != "layer1":
            cmd.add_argument("--trials", type=_positive_int, default=3)
            cmd.add_argument("--task", metavar="GLOB")
        cmd.add_argument("--baseline", type=Path)
        cmd.add_argument("--out", type=Path)
    args = parser.parse_args(argv)

    if args.command == "image":
        return _image_command()

    missing = [] if args.command == "layer2" else check_prerequisites("layer1", os.environ)
    if args.command != "layer1":
        missing += [m for m in check_prerequisites("layer2", os.environ) if m not in missing]
    if missing:
        print(f"Missing prerequisite: {', '.join(missing)}")
        return 2
    baseline_path = args.baseline or default_baseline(REPO / "bench" / "baselines")
    try:
        baseline = _load_baseline(baseline_path)
    except (OSError, ValueError, TypeError) as exc:
        print(f"Cannot read baseline {baseline_path}: {type(exc).__name__}")
        return 2
    out_dir = args.out or default_out(datetime.now(UTC))
    problem = _prepare_out_dir(out_dir)
    if problem:
        print(f"Out directory rejected: {problem}")
        return 2
    summary: dict[str, object] | None = None
    stopped: str | None = None
    pending: BaseException | None = None
    try:
        summary = _execute(args, out_dir, baseline)
    except RunStopped as exc:
        stopped = str(exc)
    except OSError as exc:
        stopped = f"cannot write the summary: {type(exc).__name__}"
    except BaseException as exc:  # noqa: BLE001 - scan first, then re-raise unchanged
        pending = exc
    finally:
        secrets = _scan_and_clean(out_dir)
    if secrets:
        return 3
    if pending is not None:
        raise pending
    if stopped is not None or summary is None:
        print(f"Run stopped: {stopped}")
        return 2

    print(f"Results: {out_dir}")
    if baseline is None:
        print("No baseline. Nothing to compare.")
        return 0
    flags = compare(summary, baseline)
    for flag in flags:
        print(
            f"FLAG {flag.layer} {flag.unit} {flag.arm}: "
            f"baseline {flag.baseline:.2f}, current {flag.current:.2f}"
        )
    return 1 if flags else 0


if __name__ == "__main__":
    raise SystemExit(main())
