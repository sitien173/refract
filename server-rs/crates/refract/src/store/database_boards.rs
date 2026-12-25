//! Port of `server/src/refract/store/database_boards.py`: the board, post, debt, checkpoint, workspace, and pull methods of `Database`.

use serde_json::{Map, Value};

use super::board_views::{BoardView, CheckpointView, DebtView, PostView};
use super::boards::{self, ContextQuery, NewCheckpoint, NewPost, PostQuery};
use super::journal;
use super::workspaces::{self, StalePull, WorkspaceView};
use super::{Database, Row, StoreError};

impl Database {
    pub async fn create_board(
        &self,
        project_id: &str,
        slug: &str,
        phases: Vec<Value>,
    ) -> Result<BoardView, StoreError> {
        boards::create(self, project_id, slug, phases).await
    }

    pub async fn board(
        &self,
        project_id: &str,
        slug: &str,
    ) -> Result<Option<BoardView>, StoreError> {
        boards::get(self, project_id, slug).await
    }

    pub async fn board_by_id(&self, board_id: &str) -> Result<Option<BoardView>, StoreError> {
        boards::get_by_id(self, board_id).await
    }

    pub async fn boards(&self, project_id: Option<&str>) -> Result<Vec<BoardView>, StoreError> {
        boards::list_boards(self, project_id).await
    }

    pub async fn write_board_state(
        &self,
        board_id: &str,
        expected_revision: i64,
        status: Option<&str>,
        state: Option<Value>,
    ) -> Result<BoardView, StoreError> {
        boards::write_state(self, board_id, expected_revision, status, state).await
    }

    pub async fn update_phase(
        &self,
        board_id: &str,
        expected_revision: i64,
        number: i64,
        fields: Map<String, Value>,
    ) -> Result<BoardView, StoreError> {
        boards::update_phase(self, board_id, expected_revision, number, fields).await
    }

    pub async fn set_claims(
        &self,
        board_id: &str,
        expected_revision: i64,
        claims: Vec<(i64, Vec<String>)>,
        casefold: bool,
    ) -> Result<BoardView, StoreError> {
        boards::set_claims(self, board_id, expected_revision, claims, casefold).await
    }

    pub async fn release_claims(
        &self,
        board_id: &str,
        expected_revision: i64,
        phase: i64,
    ) -> Result<BoardView, StoreError> {
        boards::release_claims(self, board_id, expected_revision, phase).await
    }

    pub async fn add_debt(
        &self,
        board_id: &str,
        expected_revision: i64,
        phase: i64,
        item: &str,
        owner: &str,
    ) -> Result<BoardView, StoreError> {
        boards::add_debt(self, board_id, expected_revision, phase, item, owner).await
    }

    pub async fn remove_debt(
        &self,
        board_id: &str,
        expected_revision: i64,
        debt_id: i64,
    ) -> Result<BoardView, StoreError> {
        boards::remove_debt(self, board_id, expected_revision, debt_id).await
    }

    pub async fn debt(&self, board_id: &str) -> Result<Vec<DebtView>, StoreError> {
        boards::list_debt(self, board_id).await
    }

    pub async fn add_post(&self, board_id: &str, post: NewPost) -> Result<PostView, StoreError> {
        boards::add_post(self, board_id, post).await
    }

    pub async fn posts(
        &self,
        board_id: &str,
        query: PostQuery,
    ) -> Result<Vec<PostView>, StoreError> {
        boards::list_posts(self, board_id, query).await
    }

    pub async fn context_posts(
        &self,
        board_id: &str,
        query: ContextQuery,
    ) -> Result<Vec<PostView>, StoreError> {
        boards::context_posts(self, board_id, query).await
    }

    pub async fn phase_journal(&self, board_id: &str, phase: i64) -> Result<Row, StoreError> {
        journal::phase_journal(self, board_id, phase).await
    }

    pub async fn board_jobs(&self, board_id: &str) -> Result<Vec<Row>, StoreError> {
        journal::board_jobs(self, board_id).await
    }

    pub async fn posts_by_id(
        &self,
        board_id: &str,
        ids: Vec<i64>,
    ) -> Result<Vec<PostView>, StoreError> {
        journal::posts_by_id(self, board_id, ids).await
    }

    pub async fn project_mentions(
        &self,
        project_id: &str,
        target: &str,
        after: Option<i64>,
        limit: i64,
    ) -> Result<(Vec<(String, PostView)>, i64), StoreError> {
        boards::project_mentions(self, project_id, target, after, limit).await
    }

    pub async fn last_post(
        &self,
        board_id: &str,
        phase: Option<i64>,
        kind: &str,
    ) -> Result<Option<PostView>, StoreError> {
        boards::last_post(self, board_id, phase, kind).await
    }

    pub async fn mark_read(
        &self,
        board_id: &str,
        reader: &str,
        last_post_id: i64,
    ) -> Result<(), StoreError> {
        boards::mark_read(self, board_id, reader, last_post_id).await
    }

    pub async fn last_read(&self, board_id: &str, reader: &str) -> Result<i64, StoreError> {
        boards::last_read(self, board_id, reader).await
    }

    pub async fn add_checkpoint(
        &self,
        board_id: &str,
        checkpoint: NewCheckpoint,
    ) -> Result<CheckpointView, StoreError> {
        boards::add_checkpoint(self, board_id, checkpoint).await
    }

    pub async fn checkpoint(
        &self,
        checkpoint_id: &str,
    ) -> Result<Option<CheckpointView>, StoreError> {
        boards::get_checkpoint(self, checkpoint_id).await
    }

    pub async fn checkpoints(&self, board_id: &str) -> Result<Vec<CheckpointView>, StoreError> {
        boards::list_checkpoints(self, board_id).await
    }

    pub async fn create_workspace(
        &self,
        board_id: &str,
        phase: i64,
        root: &str,
        base_checkpoint: &str,
    ) -> Result<WorkspaceView, StoreError> {
        workspaces::create(self, board_id, phase, root, base_checkpoint).await
    }

    pub async fn workspace(
        &self,
        board_id: &str,
        phase: i64,
    ) -> Result<Option<WorkspaceView>, StoreError> {
        workspaces::get(self, board_id, phase).await
    }

    pub async fn workspaces(&self, state: Option<&str>) -> Result<Vec<WorkspaceView>, StoreError> {
        workspaces::list_workspaces(self, state).await
    }

    /// True when a queued or running job is bound to the board phase.
    pub async fn phase_has_active_job(
        &self,
        board_id: &str,
        phase: i64,
    ) -> Result<bool, StoreError> {
        workspaces::phase_has_active_job(self, board_id, phase).await
    }

    pub async fn set_workspace_state(
        &self,
        workspace_id: &str,
        state: &str,
    ) -> Result<(), StoreError> {
        workspaces::set_state(self, workspace_id, state).await
    }

    pub async fn set_workspace_base(
        &self,
        workspace_id: &str,
        base_checkpoint: &str,
    ) -> Result<(), StoreError> {
        workspaces::set_base(self, workspace_id, base_checkpoint).await
    }

    pub async fn add_pull(
        &self,
        board_id: &str,
        consumer_phase: i64,
        producer_phase: i64,
        checkpoint_id: &str,
    ) -> Result<(), StoreError> {
        workspaces::add_pull(
            self,
            board_id,
            consumer_phase,
            producer_phase,
            checkpoint_id,
        )
        .await
    }

    pub async fn stale_pulls(&self, board_id: &str) -> Result<Vec<StalePull>, StoreError> {
        workspaces::stale_pulls(self, board_id).await
    }
}
