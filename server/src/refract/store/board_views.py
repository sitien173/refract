"""Read-only views of a plan board: phases, posts, debt rows, and checkpoint rows."""

from __future__ import annotations

from dataclasses import dataclass
from typing import Any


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
    summary: str | None
    spec_status: str | None
    quality_status: str | None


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
class DebtView:
    id: int
    board_id: str
    phase: int
    item: str
    owner: str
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
    source: str = "checkout"
    # The paths that a workspace checkpoint covers; None when no scope was recorded.
    paths: tuple[str, ...] | None = None
