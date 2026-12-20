"""Plan boards: state with a revision check, phases, file claims, append-only posts, mentions, and checkpoint rows."""

from __future__ import annotations

import json
import posixpath
import re
import sqlite3
import uuid
from collections.abc import Iterable, Mapping, Sequence
from dataclasses import dataclass
from typing import Any, Literal, get_args

from refract.models import OrchestrationError
from refract.store.board_schema import PHASE_STATUSES
from refract.store.pool import writes
from refract.store.schema import utc_now

BoardStatus = Literal["ACTIVE", "BLOCKED", "DONE"]
PostKind = Literal["prompt", "note", "journal", "review", "message", "decision"]
AuthorKind = Literal["coordinator", "job", "user"]
BOARD_STATUS_VALUES: tuple[str, ...] = get_args(BoardStatus)
POST_KIND_VALUES: tuple[str, ...] = get_args(PostKind)
SLUG = re.compile(r"[a-z0-9]+(?:-[a-z0-9]+)*\Z")
MAX_SLUG_LENGTH = 64
MAX_POST_BYTES = 64 * 1024
MENTION = re.compile(r"(?:phase:[1-9][0-9]{0,3}|job:[A-Za-z0-9-]{1,64}|role:[a-z0-9-]{1,32}|all)\Z")
_PHASE_FIELDS = frozenset({"title", "status", "files", "depends_on", "base_checkpoint", "impl_checkpoint", "impl_job", "review_job"})


@dataclass(frozen=True, slots=True)
class PhaseView:
    number: int
    title: str
    status: str
    files: tuple[str, ...]
    depends_on: tuple[int, ...]
    base_checkpoint: str | None
    impl_checkpoint: str | None
    impl_job: str | None
    review_job: str | None
    updated_at: str


@dataclass(frozen=True, slots=True)
class BoardView:
    id: str
    project_id: str
    slug: str
    status: str
    revision: int
    state: dict[str, Any]
    phases: tuple[PhaseView, ...]
    claims: dict[int, tuple[str, ...]]
    created_at: str
    updated_at: str


@dataclass(frozen=True, slots=True)
class PostView:
    id: int
    board_id: str
    phase: int | None
    author_kind: str
    author_job_id: str | None
    kind: str
    body: str
    mentions: tuple[str, ...]
    created_at: str


@dataclass(frozen=True, slots=True)
class CheckpointView:
    id: str
    board_id: str
    phase: int | None
    label: str
    manifest_sha: str
    files: int
    bytes: int
    created_at: str


class ClaimConflict(OrchestrationError):
    """A claimed path overlaps a path that another phase already claims."""

    def __init__(self, path: str, phase: int, other_path: str) -> None:
        super().__init__(
            f"Claim {path!r} overlaps {other_path!r}, which phase {phase} claims.",
            code="invalid_request",
            next_action="Run the overlapping phases one after the other, or claim disjoint paths.",
        )
        self.path = path
        self.phase = phase
        self.other_path = other_path


def _invalid(message: str, next_action: str) -> OrchestrationError:
    return OrchestrationError(message, code="invalid_request", next_action=next_action)


def _stale(revision: int) -> OrchestrationError:
    return OrchestrationError(
        f"Board revision is {revision}, not the expected revision.",
        code="invalid_state",
        next_action="Read the board again with board_read, then repeat the write with its revision.",
    )


def normalize_claim(path: str) -> str:
    """Return the POSIX relative form of a claimed path, or raise invalid_request."""
    if not isinstance(path, str) or not path.strip() or "\x00" in path:
        raise _invalid("A claimed path must be a non-empty string.", "Pass project-relative file or directory paths.")
    raw = path.strip().replace("\\", "/")
    if raw.startswith("/") or re.match(r"[A-Za-z]:", raw):
        raise _invalid(f"Claimed path {path!r} is absolute.", "Pass project-relative file or directory paths.")
    normalized = posixpath.normpath(raw)
    if normalized in ("", ".") or normalized == ".." or normalized.startswith("../"):
        raise _invalid(f"Claimed path {path!r} leaves the project.", "Pass project-relative file or directory paths.")
    return normalized


def claim_key(path: str, *, casefold: bool) -> str:
    return path.casefold() if casefold else path


def keys_overlap(left: str, right: str) -> bool:
    return left == right or left.startswith(right + "/") or right.startswith(left + "/")


def _phase_view(row: sqlite3.Row) -> PhaseView:
    return PhaseView(
        number=row["number"], title=row["title"], status=row["status"],
        files=tuple(json.loads(row["files_json"])), depends_on=tuple(json.loads(row["depends_json"])),
        base_checkpoint=row["base_checkpoint"], impl_checkpoint=row["impl_checkpoint"],
        impl_job=row["impl_job"], review_job=row["review_job"], updated_at=row["updated_at"],
    )


def _board_view(conn: sqlite3.Connection, row: sqlite3.Row) -> BoardView:
    phases = tuple(
        _phase_view(item)
        for item in conn.execute("SELECT * FROM phases WHERE board_id=? ORDER BY number", (row["id"],))
    )
    claims: dict[int, list[str]] = {}
    for item in conn.execute("SELECT phase, path FROM claims WHERE board_id=? ORDER BY phase, path", (row["id"],)):
        claims.setdefault(item["phase"], []).append(item["path"])
    return BoardView(
        id=row["id"], project_id=row["project_id"], slug=row["slug"], status=row["status"],
        revision=row["revision"], state=json.loads(row["state_json"]), phases=phases,
        claims={phase: tuple(paths) for phase, paths in claims.items()},
        created_at=row["created_at"], updated_at=row["updated_at"],
    )


def _phase_specs(phases: Sequence[dict[str, Any]]) -> list[dict[str, Any]]:
    specs: list[dict[str, Any]] = []
    numbers: set[int] = set()
    for item in phases:
        if not isinstance(item, dict):
            raise _invalid("Each phase must be an object.", "Pass phases as {number, title, files, depends_on}.")
        number = item.get("number")
        if not isinstance(number, int) or isinstance(number, bool) or number < 1 or number in numbers:
            raise _invalid("Phase numbers must be distinct integers from 1.", "Number the phases 1, 2, 3, and so on.")
        numbers.add(number)
        files = item.get("files", [])
        depends = item.get("depends_on", [])
        title = item.get("title", "")
        if not isinstance(title, str) or not isinstance(files, list) or not isinstance(depends, list):
            raise _invalid(f"Phase {number} has an invalid title, files, or depends_on.", "Pass a string title and two lists.")
        specs.append({"number": number, "title": title, "files": [normalize_claim(path) for path in files], "depends_on": depends})
    for spec in specs:
        for dependency in spec["depends_on"]:
            if not isinstance(dependency, int) or dependency not in numbers or dependency == spec["number"]:
                raise _invalid(
                    f"Phase {spec['number']} depends on an unknown phase {dependency!r}.",
                    "List only other phase numbers of this board in depends_on.",
                )
    return specs


@writes
def create(conn: sqlite3.Connection, project_id: str, slug: str, phases: Sequence[dict[str, Any]]) -> BoardView:
    if not isinstance(slug, str) or len(slug) > MAX_SLUG_LENGTH or not SLUG.fullmatch(slug):
        raise _invalid("Board slug must be lowercase kebab-case, at most 64 characters.", "Pass the plan slug, such as swarm-board.")
    specs = _phase_specs(phases)
    if conn.execute("SELECT 1 FROM boards WHERE project_id=? AND slug=?", (project_id, slug)).fetchone():
        raise OrchestrationError(
            f"Board {slug!r} already exists in this project.", code="invalid_state",
            next_action="Read it with board_read, or pick another slug.",
        )
    board_id = str(uuid.uuid4())
    now = utc_now()
    conn.execute(
        "INSERT INTO boards(id, project_id, slug, status, revision, state_json, created_at, updated_at) "
        "VALUES (?, ?, ?, 'ACTIVE', 1, '{}', ?, ?)",
        (board_id, project_id, slug, now, now),
    )
    for spec in specs:
        conn.execute(
            "INSERT INTO phases(board_id, number, title, files_json, depends_json, updated_at) VALUES (?, ?, ?, ?, ?, ?)",
            (board_id, spec["number"], spec["title"], json.dumps(spec["files"]), json.dumps(spec["depends_on"]), now),
        )
    found = get_by_id(conn, board_id)
    assert found is not None
    return found


def get(conn: sqlite3.Connection, project_id: str, slug: str) -> BoardView | None:
    row = conn.execute("SELECT * FROM boards WHERE project_id=? AND slug=?", (project_id, slug)).fetchone()
    return _board_view(conn, row) if row else None


def get_by_id(conn: sqlite3.Connection, board_id: str) -> BoardView | None:
    row = conn.execute("SELECT * FROM boards WHERE id=?", (board_id,)).fetchone()
    return _board_view(conn, row) if row else None


def list_boards(conn: sqlite3.Connection, project_id: str | None = None) -> list[BoardView]:
    if project_id is None:
        rows = conn.execute("SELECT * FROM boards ORDER BY updated_at DESC, id").fetchall()
    else:
        rows = conn.execute("SELECT * FROM boards WHERE project_id=? ORDER BY updated_at DESC, id", (project_id,)).fetchall()
    return [_board_view(conn, row) for row in rows]


def _bump(conn: sqlite3.Connection, board_id: str, expected_revision: int) -> None:
    row = conn.execute("SELECT revision FROM boards WHERE id=?", (board_id,)).fetchone()
    if row is None:
        raise OrchestrationError("Board does not exist.", code="invalid_request", next_action="List boards with board_read.")
    if row["revision"] != expected_revision:
        raise _stale(row["revision"])
    conn.execute("UPDATE boards SET revision=revision+1, updated_at=? WHERE id=?", (utc_now(), board_id))


@writes
def write_state(
    conn: sqlite3.Connection, board_id: str, expected_revision: int, *,
    status: str | None = None, state: dict[str, Any] | None = None,
) -> BoardView:
    if status is not None and status not in BOARD_STATUS_VALUES:
        raise _invalid(f"Board status {status!r} is invalid.", "Use ACTIVE, BLOCKED, or DONE.")
    if state is not None and not isinstance(state, dict):
        raise _invalid("Board state must be an object.", "Pass state as a JSON object.")
    _bump(conn, board_id, expected_revision)
    if status is not None:
        conn.execute("UPDATE boards SET status=? WHERE id=?", (status, board_id))
    if state is not None:
        conn.execute("UPDATE boards SET state_json=? WHERE id=?", (json.dumps(state), board_id))
    found = get_by_id(conn, board_id)
    assert found is not None
    return found


@writes
def update_phase(conn: sqlite3.Connection, board_id: str, expected_revision: int, number: int, fields: dict[str, Any]) -> BoardView:
    unknown = set(fields) - _PHASE_FIELDS
    if unknown:
        raise _invalid(f"Unknown phase fields: {', '.join(sorted(unknown))}.", f"Use only {', '.join(sorted(_PHASE_FIELDS))}.")
    if "status" in fields and fields["status"] not in PHASE_STATUSES:
        raise _invalid(f"Phase status {fields['status']!r} is invalid.", f"Use one of {', '.join(PHASE_STATUSES)}.")
    _bump(conn, board_id, expected_revision)
    if not conn.execute("SELECT 1 FROM phases WHERE board_id=? AND number=?", (board_id, number)).fetchone():
        raise _invalid(f"Phase {number} does not exist on this board.", "Pass a phase number from board_read.")
    columns: dict[str, Any] = {}
    for key, value in fields.items():
        if key == "files":
            columns["files_json"] = json.dumps([normalize_claim(path) for path in value])
        elif key == "depends_on":
            columns["depends_json"] = json.dumps(list(value))
        else:
            columns[key] = value
    columns["updated_at"] = utc_now()
    assignments = ", ".join(f"{column}=?" for column in columns)
    conn.execute(f"UPDATE phases SET {assignments} WHERE board_id=? AND number=?", (*columns.values(), board_id, number))
    found = get_by_id(conn, board_id)
    assert found is not None
    return found


def _phase_numbers(conn: sqlite3.Connection, board_id: str) -> set[int]:
    return {row["number"] for row in conn.execute("SELECT number FROM phases WHERE board_id=?", (board_id,))}


@writes
def set_claims(
    conn: sqlite3.Connection, board_id: str, expected_revision: int, claims: Mapping[int, Sequence[str]], *, casefold: bool,
) -> BoardView:
    """Replace the claims of each listed phase in one transaction; reject any overlap with another phase."""
    _bump(conn, board_id, expected_revision)
    numbers = _phase_numbers(conn, board_id)
    wanted: list[tuple[int, str, str]] = []
    for phase, paths in claims.items():
        if phase not in numbers:
            raise _invalid(f"Phase {phase} does not exist on this board.", "Pass phase numbers from board_read.")
        for path in paths:
            normalized = normalize_claim(path)
            wanted.append((phase, normalized, claim_key(normalized, casefold=casefold)))
    project = conn.execute("SELECT project_id FROM boards WHERE id=?", (board_id,)).fetchone()["project_id"]
    existing = conn.execute(
        "SELECT c.board_id, c.phase, c.path, c.path_key FROM claims c JOIN boards b ON b.id=c.board_id WHERE b.project_id=?",
        (project,),
    ).fetchall()
    held = [
        (row["phase"], row["path"], claim_key(row["path"], casefold=casefold))
        for row in existing
        if not (row["board_id"] == board_id and row["phase"] in claims)
    ]
    for index, (phase, path, key) in enumerate(wanted):
        for other_phase, other_path, other_key in held:
            if keys_overlap(key, other_key):
                raise ClaimConflict(path, other_phase, other_path)
        for other_phase, other_path, other_key in wanted[:index]:
            if other_phase != phase and keys_overlap(key, other_key):
                raise ClaimConflict(path, other_phase, other_path)
    for phase in claims:
        conn.execute("DELETE FROM claims WHERE board_id=? AND phase=?", (board_id, phase))
    for phase, path, key in wanted:
        conn.execute(
            "INSERT OR IGNORE INTO claims(board_id, phase, path, path_key) VALUES (?, ?, ?, ?)", (board_id, phase, path, key)
        )
    found = get_by_id(conn, board_id)
    assert found is not None
    return found


@writes
def release_claims(conn: sqlite3.Connection, board_id: str, expected_revision: int, phase: int) -> BoardView:
    _bump(conn, board_id, expected_revision)
    conn.execute("DELETE FROM claims WHERE board_id=? AND phase=?", (board_id, phase))
    found = get_by_id(conn, board_id)
    assert found is not None
    return found


def validate_mentions(conn: sqlite3.Connection, board_id: str, mentions: Iterable[str]) -> list[str]:
    numbers = _phase_numbers(conn, board_id)
    targets: list[str] = []
    for target in mentions:
        if not isinstance(target, str) or not MENTION.fullmatch(target):
            raise _invalid(f"Mention {target!r} is invalid.", "Use phase:<N>, job:<id>, role:<name>, or all.")
        if target.startswith("phase:") and int(target.split(":", 1)[1]) not in numbers:
            raise _invalid(f"Mention {target!r} names an unknown phase.", "Mention a phase number from board_read.")
        if target not in targets:
            targets.append(target)
    return targets


def _post_view(conn: sqlite3.Connection, row: sqlite3.Row) -> PostView:
    mentions = tuple(item["target"] for item in conn.execute("SELECT target FROM mentions WHERE post_id=? ORDER BY target", (row["id"],)))
    return PostView(
        id=row["id"], board_id=row["board_id"], phase=row["phase"], author_kind=row["author_kind"],
        author_job_id=row["author_job_id"], kind=row["kind"], body=row["body"], mentions=mentions, created_at=row["created_at"],
    )


@writes
def add_post(
    conn: sqlite3.Connection, board_id: str, *, phase: int | None, author_kind: str, author_job_id: str | None,
    kind: str, body: str, mentions: Sequence[str],
) -> PostView:
    if kind not in POST_KIND_VALUES:
        raise _invalid(f"Post kind {kind!r} is invalid.", f"Use one of {', '.join(POST_KIND_VALUES)}.")
    if not isinstance(body, str) or not body.strip():
        raise _invalid("Post body must not be empty.", "Pass a non-empty body.")
    if conn.execute("SELECT 1 FROM boards WHERE id=?", (board_id,)).fetchone() is None:
        raise _invalid("Board does not exist.", "List boards with board_read.")
    if phase is not None and phase not in _phase_numbers(conn, board_id):
        raise _invalid(f"Phase {phase} does not exist on this board.", "Pass a phase number from board_read.")
    targets = validate_mentions(conn, board_id, mentions)
    cursor = conn.execute(
        "INSERT INTO posts(board_id, phase, author_kind, author_job_id, kind, body, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
        (board_id, phase, author_kind, author_job_id, kind, body, utc_now()),
    )
    post_id = int(cursor.lastrowid or 0)
    conn.executemany("INSERT INTO mentions(post_id, target) VALUES (?, ?)", [(post_id, target) for target in targets])
    row = conn.execute("SELECT * FROM posts WHERE id=?", (post_id,)).fetchone()
    return _post_view(conn, row)


def list_posts(
    conn: sqlite3.Connection, board_id: str, *, phase: int | None = None, after: int = 0, limit: int = 50,
    mention_targets: Sequence[str] | None = None, kind: str | None = None,
) -> list[PostView]:
    clauses = ["p.board_id=?", "p.id>?"]
    params: list[Any] = [board_id, after]
    if phase is not None:
        clauses.append("p.phase=?")
        params.append(phase)
    if kind is not None:
        clauses.append("p.kind=?")
        params.append(kind)
    if mention_targets is not None:
        if not mention_targets:
            return []
        marks = ", ".join("?" for _ in mention_targets)
        clauses.append(f"EXISTS (SELECT 1 FROM mentions m WHERE m.post_id=p.id AND m.target IN ({marks}))")
        params.extend(mention_targets)
    params.append(max(1, min(limit, 500)))
    rows = conn.execute(f"SELECT p.* FROM posts p WHERE {' AND '.join(clauses)} ORDER BY p.id LIMIT ?", params).fetchall()
    return [_post_view(conn, row) for row in rows]


def project_mentions(
    conn: sqlite3.Connection, project_id: str, target: str, after: int | None, limit: int = 50,
) -> tuple[list[tuple[str, PostView]], int]:
    """Posts of the project's boards that mention target above after, each with its board slug, and the newest post ID.

    With after None, return no posts, so a new reader starts at the newest post.
    """
    newest = conn.execute(
        "SELECT COALESCE(MAX(p.id), 0) FROM posts p JOIN boards b ON b.id=p.board_id WHERE b.project_id=?", (project_id,)
    ).fetchone()[0]
    if after is None:
        return [], int(newest)
    rows = conn.execute(
        "SELECT p.*, b.slug AS board_slug FROM posts p JOIN boards b ON b.id=p.board_id "
        "WHERE b.project_id=? AND p.id>? AND EXISTS (SELECT 1 FROM mentions m WHERE m.post_id=p.id AND m.target=?) "
        "ORDER BY p.id LIMIT ?",
        (project_id, after, target, max(1, min(limit, 500))),
    ).fetchall()
    return [(row["board_slug"], _post_view(conn, row)) for row in rows], int(newest)


def last_post(conn: sqlite3.Connection, board_id: str, *, phase: int | None, kind: str) -> PostView | None:
    row = conn.execute(
        "SELECT * FROM posts WHERE board_id=? AND phase IS ? AND kind=? ORDER BY id DESC LIMIT 1", (board_id, phase, kind)
    ).fetchone()
    return _post_view(conn, row) if row else None


@writes
def mark_read(conn: sqlite3.Connection, board_id: str, reader: str, last_post_id: int) -> None:
    conn.execute(
        """INSERT INTO board_reads(board_id, reader, last_post_id) VALUES (?, ?, ?)
           ON CONFLICT(board_id, reader) DO UPDATE SET last_post_id=MAX(last_post_id, excluded.last_post_id)""",
        (board_id, reader, last_post_id),
    )


def last_read(conn: sqlite3.Connection, board_id: str, reader: str) -> int:
    row = conn.execute("SELECT last_post_id FROM board_reads WHERE board_id=? AND reader=?", (board_id, reader)).fetchone()
    return int(row["last_post_id"]) if row else 0


def _checkpoint_view(row: sqlite3.Row) -> CheckpointView:
    return CheckpointView(
        id=row["id"], board_id=row["board_id"], phase=row["phase"], label=row["label"],
        manifest_sha=row["manifest_sha"], files=row["files"], bytes=row["bytes"], created_at=row["created_at"],
    )


@writes
def add_checkpoint(
    conn: sqlite3.Connection, board_id: str, *, phase: int | None, label: str, manifest_sha: str, files: int, bytes_: int,
) -> CheckpointView:
    checkpoint_id = str(uuid.uuid4())
    conn.execute(
        "INSERT INTO checkpoints(id, board_id, phase, label, manifest_sha, files, bytes, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        (checkpoint_id, board_id, phase, label, manifest_sha, files, bytes_, utc_now()),
    )
    row = conn.execute("SELECT * FROM checkpoints WHERE id=?", (checkpoint_id,)).fetchone()
    return _checkpoint_view(row)


def get_checkpoint(conn: sqlite3.Connection, checkpoint_id: str) -> CheckpointView | None:
    row = conn.execute("SELECT * FROM checkpoints WHERE id=?", (checkpoint_id,)).fetchone()
    return _checkpoint_view(row) if row else None


def list_checkpoints(conn: sqlite3.Connection, board_id: str) -> list[CheckpointView]:
    rows = conn.execute("SELECT * FROM checkpoints WHERE board_id=? ORDER BY created_at, rowid", (board_id,)).fetchall()
    return [_checkpoint_view(row) for row in rows]
