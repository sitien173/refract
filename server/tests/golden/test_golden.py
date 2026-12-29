"""Golden responses: replay the fixed scenario and compare each response structurally with the saved file.

The server under test is the one that `tests.harness.refract_command()` starts, so `REFRACT_BIN` selects it. To record the
saved files again, run `uv run python -m tests.golden.record`.

The comparison checks that each response has the same keys, the same list lengths, and the same JSON types, and that every value
is equal, except the values of the volatile keys. Volatile keys name identifiers, timestamps, durations, paths of files that
the server writes, and tokens. A volatile value must keep its JSON type. A missing key, an extra key, and a changed error `code`
always fail.
"""

from __future__ import annotations

import asyncio
import json
import re
from collections.abc import Iterator
from pathlib import Path
from typing import Any

import pytest

from tests.contract.conftest import ContractDaemon
from tests.golden.record import RESPONSES_DIR, step_document
from tests.golden.scenario import run_scenario

SERVER_DIR = Path(__file__).resolve().parents[2]
MCP_TOOLS = (
    "list", "submit", "wait", "cancel", "answer", "board_read", "board_write", "board_post",
    "checkpoint", "publish_progress",
)

# Identifiers (job, project, board, checkpoint, post, and log entries), timestamps, durations, files that the server writes, tokens, ports.
VOLATILE_KEYS = frozenset({
    "id", "job_id", "author_job_id", "project_id", "board_id", "entity_id", "parent_entity_id", "pre_restore",
    "base_checkpoint", "impl_checkpoint", "impl_job", "review_job",
    "created_at", "updated_at", "started_at", "finished_at", "first_seen_at", "attempt_started_at", "deadline_at",
    "expires_at", "fetched_at", "generated_at", "attempt_finished_at", "now", "since", "ts",
    "duration_ms", "elapsed_ms",
    "patch_path", "result_path",
    "token", "login_token", "port",
})


def _kind(value: Any) -> str:
    if value is None:
        return "null"
    if isinstance(value, bool):
        return "boolean"
    if isinstance(value, (int, float)):
        return "number"
    if isinstance(value, str):
        return "string"
    if isinstance(value, list):
        return "array"
    return "object"


def differences(expected: Any, actual: Any, path: str = "$", *, volatile: bool = False) -> list[str]:
    """List how `actual` differs from `expected`; the list is empty when they match structurally."""
    if _kind(expected) != _kind(actual):
        return [f"{path}: expected {_kind(expected)}, got {_kind(actual)}"]
    if isinstance(expected, dict):
        found = [f"{path}.{key}: key is missing" for key in expected if key not in actual]
        found += [f"{path}.{key}: key is not expected" for key in actual if key not in expected]
        for key in expected:
            if key in actual:
                found += differences(expected[key], actual[key], f"{path}.{key}", volatile=volatile or key in VOLATILE_KEYS)
        return found
    if isinstance(expected, list):
        if len(expected) != len(actual):
            return [f"{path}: expected {len(expected)} items, got {len(actual)}"]
        found = []
        for index, (left, right) in enumerate(zip(expected, actual, strict=True)):
            found += differences(left, right, f"{path}[{index}]", volatile=volatile)
        return found
    if volatile or expected == actual:
        return []
    return [f"{path}: expected {expected!r}, got {actual!r}"]


def assert_same(expected: Any, actual: Any) -> None:
    found = differences(expected, actual)
    assert not found, "\n".join(found[:20])


# The comparison itself ----------------------------------------------------------------------------------------------

ERROR = {"is_error": True, "body": {"code": "invalid_request", "message": "Phase 9 does not exist.", "next_action": "Pass a phase."}}
BOARD = {
    "is_error": False,
    "body": {"board": {"id": "a", "revision": 3, "created_at": "2026-12-24T01:00:00+00:00"}, "posts": [{"id": 1, "kind": "note"}]},
}


def test_the_comparison_accepts_an_equal_response() -> None:
    assert_same(ERROR, json.loads(json.dumps(ERROR)))


def test_the_comparison_fails_on_a_missing_key() -> None:
    actual = json.loads(json.dumps(ERROR))
    del actual["body"]["next_action"]
    with pytest.raises(AssertionError, match=r"\$\.body\.next_action: key is missing"):
        assert_same(ERROR, actual)


def test_the_comparison_fails_on_an_extra_key() -> None:
    actual = json.loads(json.dumps(ERROR))
    actual["body"]["detail"] = "more"
    with pytest.raises(AssertionError, match=r"\$\.body\.detail: key is not expected"):
        assert_same(ERROR, actual)


def test_the_comparison_fails_on_a_changed_error_code() -> None:
    actual = json.loads(json.dumps(ERROR))
    actual["body"]["code"] = "invalid_state"
    with pytest.raises(AssertionError, match=r"\$\.body\.code: expected 'invalid_request', got 'invalid_state'"):
        assert_same(ERROR, actual)


def test_the_comparison_fails_on_a_changed_message_and_on_a_changed_error_flag() -> None:
    actual = json.loads(json.dumps(ERROR))
    actual["body"]["message"] = "Another text."
    assert differences(ERROR, actual) == ["$.body.message: expected 'Phase 9 does not exist.', got 'Another text.'"]
    actual = json.loads(json.dumps(ERROR))
    actual["is_error"] = False
    assert differences(ERROR, actual) == ["$.is_error: expected True, got False"]


def test_the_comparison_ignores_the_value_of_a_volatile_key_but_not_its_type() -> None:
    actual = json.loads(json.dumps(BOARD))
    actual["body"]["board"]["id"] = "b"
    actual["body"]["board"]["created_at"] = "2027-01-01T00:00:00+00:00"
    actual["body"]["posts"][0]["id"] = 7
    assert differences(BOARD, actual) == []
    actual["body"]["board"]["id"] = 5
    actual["body"]["board"]["created_at"] = None
    assert differences(BOARD, actual) == [
        "$.body.board.id: expected string, got number",
        "$.body.board.created_at: expected string, got null",
    ]


def test_the_comparison_does_not_ignore_a_non_volatile_value_next_to_a_volatile_one() -> None:
    actual = json.loads(json.dumps(BOARD))
    actual["body"]["board"]["revision"] = 4
    actual["body"]["posts"][0]["kind"] = "journal"
    assert differences(BOARD, actual) == [
        "$.body.board.revision: expected 3, got 4",
        "$.body.posts[0].kind: expected 'note', got 'journal'",
    ]


def test_the_comparison_fails_on_a_list_length_and_on_a_boolean_that_became_a_number() -> None:
    assert differences({"items": [1, 2]}, {"items": [1]}) == ["$.items: expected 2 items, got 1"]
    assert differences({"truncated": False}, {"truncated": 0}) == ["$.truncated: expected boolean, got number"]


# The saved responses ------------------------------------------------------------------------------------------------


def _saved() -> dict[str, dict[str, Any]]:
    return {path.stem: json.loads(path.read_text(encoding="utf-8")) for path in sorted(RESPONSES_DIR.glob("*.json"))}


SAVED = _saved()


def _route_patterns() -> Iterator[re.Pattern[str]]:
    """The routes that `web/src/api.ts` builds with `${base}`, as regular expressions over the request path."""
    source = (SERVER_DIR / "web" / "src" / "api.ts").read_text(encoding="utf-8")
    templates = {match.group(1) for match in re.finditer(r"\$\{base\}(/[^`\"]*)", source)}
    assert templates, "web/src/api.ts has no route"
    for template in sorted(templates):
        pattern = "/dashboard/api"
        for segment in template.split("?")[0].split("/")[1:]:
            if segment.startswith("${") and segment.endswith("}"):
                pattern += "/[^/]+"
            elif "${" in segment:
                pattern += "/" + re.escape(segment.split("${")[0])
                break
            else:
                pattern += "/" + re.escape(segment)
        yield re.compile(pattern + "$")


def _saved_request_paths(kind: str) -> list[tuple[str, str]]:
    return [
        (item["request"]["method"], item["request"]["path"].split("?")[0])
        for item in SAVED.values()
        if item["kind"] == kind
    ]


def test_the_saved_responses_cover_each_mcp_tool_with_a_success_and_an_error() -> None:
    outcomes: dict[str, set[bool]] = {tool: set() for tool in MCP_TOOLS}
    for item in SAVED.values():
        if item["kind"] == "mcp":
            outcomes[item["request"]["tool"]].add(item["response"]["is_error"])
    assert {tool: sorted(found) for tool, found in outcomes.items()} == {tool: [False, True] for tool in MCP_TOOLS}


def test_the_saved_responses_cover_each_route_that_the_dashboard_calls() -> None:
    paths = [path for _method, path in _saved_request_paths("http")]
    uncovered = [pattern.pattern for pattern in _route_patterns() if not any(pattern.match(path) for path in paths)]
    assert uncovered == []
    assert ("GET", "/dashboard/api/events") in [(item["request"]["method"], item["request"]["path"]) for item in SAVED.values() if item["kind"] == "sse"]
    actions = {path.rsplit("/", 1)[-1] for method, path in _saved_request_paths("http") if method == "POST"}
    assert {"cancel", "answer", "dismiss", "close", "logout", "login", "jobs"} <= actions


def test_the_saved_responses_hold_no_machine_specific_text() -> None:
    text = "\n".join(path.read_text(encoding="utf-8") for path in RESPONSES_DIR.glob("*.json"))
    assert not re.search(r"[A-Za-z]:[\\/](Users|Windows|Temp)|/(home|tmp|Users)/|127\.0\.0\.1:\d{4,5}", text)


def _strings(value: Any, path: str = "$") -> Iterator[tuple[str, str]]:
    if isinstance(value, str):
        yield path, value
    elif isinstance(value, list):
        for index, item in enumerate(value):
            yield from _strings(item, f"{path}[{index}]")
    elif isinstance(value, dict):
        for key, item in value.items():
            yield from _strings(item, f"{path}.{key}")


def test_the_saved_responses_hold_no_carriage_return() -> None:
    """A carriage return in a patch or a file text means that a Windows line ending reached the saved file."""
    found = [f"{name} {path}" for name, item in SAVED.items() for path, text in _strings(item) if "\r" in text]
    assert found == []


# The replay ---------------------------------------------------------------------------------------------------------


@pytest.fixture(scope="module")
def replay(tmp_path_factory: pytest.TempPathFactory) -> dict[str, dict[str, Any]]:
    """Start the server under test, run the scenario once, and stop only that server."""
    daemon = ContractDaemon(tmp_path_factory.mktemp("golden"))
    daemon.start(timeout_s=120.0)
    try:
        steps = asyncio.run(run_scenario(daemon))
    finally:
        daemon.stop(kill=True)
    return {step.name: json.loads(json.dumps(step_document(step))) for step in steps}


# One xdist group: the replay is slow, and each worker that gets one of these tests runs it again.
@pytest.mark.xdist_group("golden_replay")
def test_the_replay_makes_the_saved_calls_in_order(replay: dict[str, dict[str, Any]]) -> None:
    assert list(replay) == list(SAVED)


@pytest.mark.xdist_group("golden_replay")
@pytest.mark.parametrize("name", list(SAVED))
def test_the_response_matches_the_saved_response(replay: dict[str, dict[str, Any]], name: str) -> None:
    assert name in replay, f"The scenario made no call {name}."
    assert replay[name]["kind"] == SAVED[name]["kind"]
    assert_same(SAVED[name]["response"], replay[name]["response"])
