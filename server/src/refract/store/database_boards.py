"""`BoardMethods`: the board, post, debt, checkpoint, workspace, and pull methods of `Database`."""

from __future__ import annotations

import sqlite3
from collections.abc import Sequence
from typing import Any

from refract.store import boards, journal, workspaces
from refract.store.boards import (
    AuthorKind,
    BoardStatus,
    BoardView,
    CheckpointSource,
    CheckpointView,
    DebtView,
    PostView,
    StorePostKind,
)
from refract.store.workspaces import StalePull, WorkspaceState, WorkspaceView


class BoardMethods:
    """Mixed into `Database`, which supplies the connection."""

    _connection: sqlite3.Connection

    def create_board(self, project_id: str, slug: str, phases: list[dict[str, Any]]) -> BoardView:
        return boards.create(self._connection, project_id, slug, phases)

    def board(self, project_id: str, slug: str) -> BoardView | None:
        return boards.get(self._connection, project_id, slug)

    def board_by_id(self, board_id: str) -> BoardView | None:
        return boards.get_by_id(self._connection, board_id)

    def boards(self, project_id: str | None = None) -> list[BoardView]:
        return boards.list_boards(self._connection, project_id)

    def write_board_state(
        self, board_id: str, expected_revision: int, *,
        status: BoardStatus | None = None, state: dict[str, Any] | None = None,
    ) -> BoardView:
        return boards.write_state(self._connection, board_id, expected_revision, status=status, state=state)

    def update_phase(self, board_id: str, expected_revision: int, number: int, fields: dict[str, Any]) -> BoardView:
        return boards.update_phase(self._connection, board_id, expected_revision, number, fields)

    def set_claims(
        self, board_id: str, expected_revision: int, claims: dict[int, list[str]], *, casefold: bool,
    ) -> BoardView:
        return boards.set_claims(self._connection, board_id, expected_revision, claims, casefold=casefold)

    def release_claims(self, board_id: str, expected_revision: int, phase: int) -> BoardView:
        return boards.release_claims(self._connection, board_id, expected_revision, phase)

    def add_debt(self, board_id: str, expected_revision: int, *, phase: int, item: str, owner: str) -> BoardView:
        return boards.add_debt(self._connection, board_id, expected_revision, phase=phase, item=item, owner=owner)

    def remove_debt(self, board_id: str, expected_revision: int, debt_id: int) -> BoardView:
        return boards.remove_debt(self._connection, board_id, expected_revision, debt_id)

    def debt(self, board_id: str) -> list[DebtView]:
        return boards.list_debt(self._connection, board_id)

    def add_post(
        self, board_id: str, *, phase: int | None, author_kind: AuthorKind, author_job_id: str | None,
        kind: StorePostKind, body: str, mentions: list[str],
    ) -> PostView:
        return boards.add_post(
            self._connection, board_id, phase=phase, author_kind=author_kind, author_job_id=author_job_id,
            kind=kind, body=body, mentions=mentions,
        )

    def posts(
        self, board_id: str, *, phase: int | None = None, after: int = 0, limit: int = 50,
        mention_targets: list[str] | None = None, kind: str | None = None,
    ) -> list[PostView]:
        return boards.list_posts(
            self._connection, board_id, phase=phase, after=after, limit=limit, mention_targets=mention_targets, kind=kind,
        )

    def context_posts(
        self, board_id: str, *, phase: int, depends_on: Sequence[int], targets: Sequence[str], after: int, limit: int,
    ) -> list[PostView]:
        return boards.context_posts(
            self._connection, board_id, phase=phase, depends_on=depends_on, targets=targets, after=after, limit=limit,
        )

    def phase_journal(self, board_id: str, phase: int) -> dict[str, Any]:
        return journal.phase_journal(self._connection, board_id, phase)

    def board_jobs(self, board_id: str) -> list[dict[str, Any]]:
        return journal.board_jobs(self._connection, board_id)

    def posts_by_id(self, board_id: str, ids: Sequence[int]) -> list[PostView]:
        return journal.posts_by_id(self._connection, board_id, ids)

    def project_mentions(
        self, project_id: str, target: str, after: int | None, limit: int = 50,
    ) -> tuple[list[tuple[str, PostView]], int]:
        return boards.project_mentions(self._connection, project_id, target, after, limit)

    def last_post(self, board_id: str, *, phase: int | None, kind: str) -> PostView | None:
        return boards.last_post(self._connection, board_id, phase=phase, kind=kind)

    def mark_read(self, board_id: str, reader: str, last_post_id: int) -> None:
        boards.mark_read(self._connection, board_id, reader, last_post_id)

    def last_read(self, board_id: str, reader: str) -> int:
        return boards.last_read(self._connection, board_id, reader)

    def add_checkpoint(
        self, board_id: str, *, phase: int | None, label: str, manifest_sha: str, files: int, bytes_: int,
        source: CheckpointSource = "checkout", paths: Sequence[str] | None = None,
    ) -> CheckpointView:
        return boards.add_checkpoint(
            self._connection, board_id, phase=phase, label=label, manifest_sha=manifest_sha, files=files, bytes_=bytes_,
            source=source, paths=paths,
        )

    def checkpoint(self, checkpoint_id: str) -> CheckpointView | None:
        return boards.get_checkpoint(self._connection, checkpoint_id)

    def checkpoints(self, board_id: str) -> list[CheckpointView]:
        return boards.list_checkpoints(self._connection, board_id)

    def create_workspace(
        self, board_id: str, phase: int, root: str, base_checkpoint: str,
    ) -> WorkspaceView:
        return workspaces.create(self._connection, board_id, phase, root, base_checkpoint)

    def workspace(self, board_id: str, phase: int) -> WorkspaceView | None:
        return workspaces.get(self._connection, board_id, phase)

    def workspaces(self, state: WorkspaceState | None = None) -> list[WorkspaceView]:
        return workspaces.list_workspaces(self._connection, state)

    def phase_has_active_job(self, board_id: str, phase: int) -> bool:
        """True when a queued or running job is bound to the board phase."""
        return workspaces.phase_has_active_job(self._connection, board_id, phase)

    def set_workspace_state(self, workspace_id: str, state: WorkspaceState) -> None:
        workspaces.set_state(self._connection, workspace_id, state)

    def set_workspace_base(self, workspace_id: str, base_checkpoint: str) -> None:
        workspaces.set_base(self._connection, workspace_id, base_checkpoint)

    def add_pull(
        self, board_id: str, consumer_phase: int, producer_phase: int, checkpoint_id: str,
    ) -> None:
        workspaces.add_pull(self._connection, board_id, consumer_phase, producer_phase, checkpoint_id)

    def stale_pulls(self, board_id: str) -> list[StalePull]:
        return workspaces.stale_pulls(self._connection, board_id)
