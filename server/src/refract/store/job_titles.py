"""Short dashboard labels for a job: the board phase it serves, else the first line of its prompt, and an error head."""

from __future__ import annotations

import re
from typing import Any

from refract.logging_setup import redact_text

MAX_TITLE_CHARS = 80
MAX_ERROR_HEAD_CHARS = 200
# Columns and joins that a query adds to read a title; `with_title` turns them into `title` and drops them.
TITLE_COLUMNS = "b.slug AS board_slug, ph.title AS phase_title, j.phase AS board_phase, substr(j.prompt, 1, 600) AS prompt_head"
TITLE_JOINS = " LEFT JOIN boards b ON b.id = j.board_id LEFT JOIN phases ph ON ph.board_id = j.board_id AND ph.number = j.phase"
_HELPER_KEYS = ("board_slug", "phase_title", "board_phase", "prompt_head")
_MARKUP = re.compile(r"^(?:[#>*\-]+\s*)+")
_SPACE = re.compile(r"\s+")


def _cut(text: str, limit: int) -> str:
    return text if len(text) <= limit else text[: limit - 1].rstrip() + "…"


def _first_line(text: str | None) -> str | None:
    for raw in (text or "").splitlines():
        line = raw.strip()
        if not line or line.startswith("```"):
            continue
        line = _SPACE.sub(" ", _MARKUP.sub("", line)).strip()
        if line:
            return line
    return None


def job_title(board_slug: str | None, phase: int | None, phase_title: str | None, prompt_head: str | None) -> str | None:
    """`<slug> · Phase <N>: <title>` for a board job, else the first prompt line without Markdown marks, or None."""
    if board_slug and phase is not None:
        label = f"Phase {phase}: {phase_title}" if phase_title else f"Phase {phase}"
        return _cut(f"{board_slug} · {label}", MAX_TITLE_CHARS)
    line = _first_line(prompt_head)
    return None if line is None else _cut(redact_text(line), MAX_TITLE_CHARS)


def with_title(row: dict[str, Any]) -> dict[str, Any]:
    """The row with `title` set and the helper columns from `TITLE_COLUMNS` removed."""
    values = {key: row.pop(key, None) for key in _HELPER_KEYS}
    row["title"] = job_title(values["board_slug"], values["board_phase"], values["phase_title"], values["prompt_head"])
    return row


def error_head(error: str | None) -> str | None:
    """The first non-empty line of a job error, redacted and cut, or None."""
    line = _first_line(error)
    return None if line is None else _cut(redact_text(line), MAX_ERROR_HEAD_CHARS)
