import re
from pathlib import Path

from refract.config.models import DEFAULT_PORT

REPO = Path(__file__).resolve().parents[2]
CONTRACT = (REPO / "server/TOOL_CONTRACT.md").read_text(encoding="utf-8")
CONTRACT_FLAT = " ".join(CONTRACT.split())

TOOL_ROWS = [
    ("submit", "`path`, `workflow`, `prompt`, `profile=\"\"`, `session=\"\"`, `fresh=null`, `from_job=\"\"`, `target=\"\"`", "`{job}`"),
    ("get", "`job_id`", "`{job, result, truncated, result_path, pending_question, failure_kind, next_target, model, duration_ms, tokens, attempts}`"),
    ("wait", "`job_ids`, `timeout_s=3600`", "`{job, result, truncated, result_path, pending_question, failure_kind, next_target, model, duration_ms, tokens}`"),
    ("cancel", "`job_id`", "`{job, cancel_status}`"),
    ("answer", "`job_id`, `answer`", "`{job}`"),
    ("list", "`path`", "`{active, recent, workflows, profiles, guidance}`"),
    ("card_create", "`path`, `title`, `body=\"\"`, `job_ids=()`", "`{card}`"),
    ("card_move", "`card_id`, `state`, `job_ids=()`, `note=\"\"`", "`{card, moved}`"),
    ("card_list", "`path`", "`{cards, truncated, omitted}`"),
]

CONTRACT_DETAILS = [
    "Call only these tools with only these parameters",
    "`job`: `id, project, workflow, profile, target_id, session, state, from_job, created_at, updated_at`.",
    "`result` is the job text. `truncated`, `result_path`, `pending_question`, `failure_kind`, `next_target`, `model`, `duration_ms`, and `tokens` sit beside `job` and `result`.",
    "`cancel_status` is `terminated` (queued), `requested` (running), or `already_terminal`, which `cancel` never changes.",
    "`tokens`: `context_used, context_window, input, output, cache_read, cache_write`, each an integer or null.",
    "Unknown tool arguments return `invalid_request`.",
    "`path` is any directory inside the project; Refract resolves its Git root. A path outside Git returns `invalid_path`.",
    "Jobs are admitted FIFO up to the global `max_jobs` capacity, and jobs in the same project may run concurrently. Concurrent jobs share the project checkout and can edit the same files. Jobs that share a project, `session`, workflow, and target run one at a time.",
    "`timeout_s` accepts 0..3600.",
    "`pending_question` (`{question_id, text}`)",
    "`answer` without a pending question, after the question expired, or on a terminal job returns `invalid_state`.",
    "A result that exceeds the byte limit is truncated. The response then carries `truncated: true` and `result_path`; when `truncated` is true, read the full text from `result_path`.",
    "`failure_kind` is null on success, else one of `cancelled`, `circuit_open`, `context_overflow`, `request_fatal`, `target_fatal`, `transient`.",
    "`submit(from_job=X)` copies a `succeeded`, `failed`, `cancelled`, or `interrupted` job and never changes it.",
    "It keeps the source job's `session`; `fresh` copies the source job unless set.",
    "`fresh` defaults to null. Without `from_job`, null means false. With `from_job`, omitting `fresh` copies the source job's value, and an explicit `fresh=false` overrides a source job that used `fresh=true`.",
    "When an attempt is `replay_safe`, the server retries on the same target, opens a fresh session on `context_overflow`, and falls back to the next target on its own, recording each step in `attempts`.",
    "`wait(job_ids)` takes 1 to 16 distinct IDs and returns the first ready job.",
    "Responses stay below 30,000 characters and 9,000 UTF-8 bytes.",
    "Capture `job.id` from returned envelopes.",
    "Honor the applied outcome and job ID",
    "Never blindly resubmit.",
    "Profiles may be",
    "`list` takes no phase argument",
    "3600-second default",
    "the newest terminal jobs",
    "`other` requires an explicit mapping",
]

REMOVED_NAMES = [
    "project_resolve", "task_guide", "job_list", "job_report_error",
    "result_offset", "next_offset", "context_key",
    "retryable", "project_id", "job_submit", "job_wait", "job_answer",
    "job_cancel", "job_retry", "project_register",
    "depends_on", "cancelled_dependents", "invalid_dependency", "dependency_failed",
]

APPROVED_ERRORS = {
    "invalid_path", "unknown_job", "unknown_profile", "invalid_state", "config_invalid",
    "daemon_stopping", "invalid_request", "targets_unavailable", "response_too_large", "internal_error",
    "unknown_card",
}


def _section(text: str, heading: str) -> str:
    return text.split(heading, 1)[1].split("## ", 1)[0]


def test_tool_table_lists_nine_tools_in_order() -> None:
    rows = re.findall(r"^\| `([a-z_]+)` \| (.*?) \| (.*?) \|$", _section(CONTRACT, "## Nine tools"), re.M)
    assert rows == TOOL_ROWS


def test_contract_states_each_detail() -> None:
    missing = [detail for detail in CONTRACT_DETAILS if detail not in CONTRACT_FLAT]
    assert missing == []


def test_contract_omits_removed_names() -> None:
    assert [name for name in REMOVED_NAMES if name in CONTRACT] == []


def test_error_table_lists_approved_codes() -> None:
    errors = _section(CONTRACT, "## Errors")
    assert set(re.findall(r"^\| `([a-z_]+)` \|", errors, re.M)) == APPROVED_ERRORS
    errors_flat = " ".join(errors.split())
    for detail in ("isError", "next_action", "request ID", "retry_after_s"):
        assert detail in errors_flat, detail


def test_contract_links_only_existing_files() -> None:
    for target in re.findall(r"\]\(([^)#:]+)(?:#[^)]*)?\)", CONTRACT):
        assert (REPO / "server" / target).is_file(), target


def test_versions_agree_across_server_files() -> None:
    server = re.search(r'^version = "([^"]+)"', (REPO / "server/pyproject.toml").read_text(encoding="utf-8"), re.M)
    sonar = re.search(r"^sonar\.projectVersion=(.+)$", (REPO / "sonar-project.properties").read_text(encoding="utf-8"), re.M)
    assert server
    assert sonar
    version = server.group(1)
    assert sonar.group(1).strip() == version
    assert (REPO / "README.md").read_text(encoding="utf-8").startswith(f"# Refract {version}\n")
    assert f"Refract {version} ·" in (REPO / "server/CLI_ARGUMENTS.md").read_text(encoding="utf-8")


def test_contract_documents_default_endpoint() -> None:
    assert f"http://127.0.0.1:{DEFAULT_PORT}/mcp" in CONTRACT


def test_server_readme_pins() -> None:
    readme = (REPO / "server/README.md").read_text(encoding="utf-8")
    assert "Nine self-describing MCP tools" in readme
    assert "### Recovery and Routing" in readme
    assert "### Diagnostic Reporting" not in readme
    assert "`result_path`" in readme
    assert "invalid_request" in readme
    assert "[`TOOL_CONTRACT.md`](TOOL_CONTRACT.md)" in readme
