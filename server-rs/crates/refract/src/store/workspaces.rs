//! Port of `server/src/refract/store/workspaces.py`: phase workspaces and dependency pull records for parallel workspace plans.

use rusqlite::{Connection, Transaction, params};
use serde::Serialize;

use super::board_schema::WORKSPACE_STATES;
use super::{Database, Row, StoreError, int_of, query_row, query_rows, repr_str, text_of};
use crate::config::utc_now;

/// One workspace row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkspaceView {
    pub id: String,
    pub board_id: String,
    pub phase: i64,
    pub root: String,
    pub base_checkpoint: String,
    /// One of `creating`, `ready`, `failed`, `removing`, `removed`.
    pub state: String,
    pub created_at: String,
    pub updated_at: String,
}

/// A pull whose producer phase has a newer `handoff` checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StalePull {
    pub consumer_phase: i64,
    pub producer_phase: i64,
    pub pulled_checkpoint: String,
    pub latest_handoff: String,
}

fn invalid(message: String, next_action: &str) -> StoreError {
    StoreError::invalid(message, next_action)
}

fn check_state(state: &str) -> Result<(), StoreError> {
    if WORKSPACE_STATES.contains(&state) {
        return Ok(());
    }
    Err(invalid(
        format!("Workspace state {} is invalid.", repr_str(state)),
        &format!("Use one of {}.", WORKSPACE_STATES.join(", ")),
    ))
}

fn workspace_view(row: &Row) -> WorkspaceView {
    WorkspaceView {
        id: text_of(row, "id").to_owned(),
        board_id: text_of(row, "board_id").to_owned(),
        phase: int_of(row, "phase").unwrap_or(0),
        root: text_of(row, "root").to_owned(),
        base_checkpoint: text_of(row, "base_checkpoint").to_owned(),
        state: text_of(row, "state").to_owned(),
        created_at: text_of(row, "created_at").to_owned(),
        updated_at: text_of(row, "updated_at").to_owned(),
    }
}

/// The connection-level functions. They join the transaction of the caller.
pub mod sync {
    use super::*;

    pub fn create(
        conn: &Transaction,
        board_id: &str,
        phase: i64,
        root: &str,
        base_checkpoint: &str,
    ) -> Result<WorkspaceView, StoreError> {
        let workspace_id = uuid::Uuid::new_v4().to_string();
        let now = utc_now();
        conn.execute(
            "INSERT INTO workspaces(id, board_id, phase, root, base_checkpoint, state, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, 'creating', ?6, ?7)",
            params![workspace_id, board_id, phase, root, base_checkpoint, now, now],
        )?;
        let row = query_row(
            conn,
            "SELECT * FROM workspaces WHERE id=?1",
            [workspace_id.as_str()],
        )?
        .ok_or_else(|| {
            StoreError::Invalid("The workspace vanished during its write.".to_owned())
        })?;
        Ok(workspace_view(&row))
    }

    pub fn get(
        conn: &Connection,
        board_id: &str,
        phase: i64,
    ) -> Result<Option<WorkspaceView>, StoreError> {
        let row = query_row(
            conn,
            "SELECT * FROM workspaces WHERE board_id=?1 AND phase=?2",
            params![board_id, phase],
        )?;
        Ok(row.as_ref().map(workspace_view))
    }

    pub fn list_workspaces(
        conn: &Connection,
        state: Option<&str>,
    ) -> Result<Vec<WorkspaceView>, StoreError> {
        let rows = match state {
            None => query_rows(
                conn,
                "SELECT * FROM workspaces ORDER BY created_at, rowid",
                [],
            )?,
            Some(state) => {
                check_state(state)?;
                query_rows(
                    conn,
                    "SELECT * FROM workspaces WHERE state=?1 ORDER BY created_at, rowid",
                    [state],
                )?
            }
        };
        Ok(rows.iter().map(workspace_view).collect())
    }

    pub fn set_state(
        conn: &Transaction,
        workspace_id: &str,
        state: &str,
    ) -> Result<(), StoreError> {
        check_state(state)?;
        let changed = conn.execute(
            "UPDATE workspaces SET state=?1, updated_at=?2 WHERE id=?3",
            params![state, utc_now(), workspace_id],
        )?;
        missing_check(changed, workspace_id)
    }

    pub fn set_base(
        conn: &Transaction,
        workspace_id: &str,
        base_checkpoint: &str,
    ) -> Result<(), StoreError> {
        let changed = conn.execute(
            "UPDATE workspaces SET base_checkpoint=?1, updated_at=?2 WHERE id=?3",
            params![base_checkpoint, utc_now(), workspace_id],
        )?;
        missing_check(changed, workspace_id)
    }

    fn missing_check(changed: usize, workspace_id: &str) -> Result<(), StoreError> {
        if changed == 0 {
            return Err(invalid(
                format!("Workspace {} does not exist.", repr_str(workspace_id)),
                "Pass a workspace ID from the store.",
            ));
        }
        Ok(())
    }

    pub fn add_pull(
        conn: &Transaction,
        board_id: &str,
        consumer_phase: i64,
        producer_phase: i64,
        checkpoint_id: &str,
    ) -> Result<(), StoreError> {
        conn.execute(
            "INSERT INTO pulls(board_id, consumer_phase, producer_phase, checkpoint_id, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5) \
             ON CONFLICT(board_id, consumer_phase, producer_phase) DO UPDATE SET \
             checkpoint_id=excluded.checkpoint_id, created_at=excluded.created_at",
            params![board_id, consumer_phase, producer_phase, checkpoint_id, utc_now()],
        )?;
        Ok(())
    }

    pub fn phase_has_active_job(
        conn: &Connection,
        board_id: &str,
        phase: i64,
    ) -> Result<bool, StoreError> {
        let row = query_row(
            conn,
            "SELECT 1 FROM jobs WHERE board_id=?1 AND phase=?2 AND state IN ('queued', 'running') LIMIT 1",
            params![board_id, phase],
        )?;
        Ok(row.is_some())
    }

    /// Return pulls whose producer phase has a newer checkpoint labeled `handoff`.
    pub fn stale_pulls(conn: &Connection, board_id: &str) -> Result<Vec<StalePull>, StoreError> {
        let rows = query_rows(
            conn,
            "SELECT p.consumer_phase, p.producer_phase, \
             p.checkpoint_id AS pulled_checkpoint, latest.id AS latest_handoff \
             FROM pulls p \
             JOIN checkpoints pulled ON pulled.id = p.checkpoint_id AND pulled.board_id = p.board_id \
             JOIN checkpoints latest ON latest.rowid = ( \
                 SELECT h.rowid FROM checkpoints h \
                 WHERE h.board_id = p.board_id AND h.phase = p.producer_phase AND h.label = 'handoff' \
                 ORDER BY h.created_at DESC, h.rowid DESC LIMIT 1 \
             ) \
             WHERE p.board_id = ?1 \
             AND (latest.created_at > pulled.created_at \
                  OR (latest.created_at = pulled.created_at AND latest.rowid > pulled.rowid)) \
             ORDER BY p.consumer_phase, p.producer_phase",
            [board_id],
        )?;
        Ok(rows
            .iter()
            .map(|row| StalePull {
                consumer_phase: int_of(row, "consumer_phase").unwrap_or(0),
                producer_phase: int_of(row, "producer_phase").unwrap_or(0),
                pulled_checkpoint: text_of(row, "pulled_checkpoint").to_owned(),
                latest_handoff: text_of(row, "latest_handoff").to_owned(),
            })
            .collect())
    }
}

pub async fn create(
    db: &Database,
    board_id: &str,
    phase: i64,
    root: &str,
    base_checkpoint: &str,
) -> Result<WorkspaceView, StoreError> {
    let (board_id, root, base_checkpoint) = (
        board_id.to_owned(),
        root.to_owned(),
        base_checkpoint.to_owned(),
    );
    super::write(db, move |conn| {
        sync::create(conn, &board_id, phase, &root, &base_checkpoint)
    })
    .await
}

pub async fn get(
    db: &Database,
    board_id: &str,
    phase: i64,
) -> Result<Option<WorkspaceView>, StoreError> {
    let board_id = board_id.to_owned();
    super::read(db, move |conn| sync::get(conn, &board_id, phase)).await
}

pub async fn list_workspaces(
    db: &Database,
    state: Option<&str>,
) -> Result<Vec<WorkspaceView>, StoreError> {
    let state = state.map(str::to_owned);
    super::read(db, move |conn| {
        sync::list_workspaces(conn, state.as_deref())
    })
    .await
}

pub async fn set_state(db: &Database, workspace_id: &str, state: &str) -> Result<(), StoreError> {
    let (workspace_id, state) = (workspace_id.to_owned(), state.to_owned());
    super::write(db, move |conn| sync::set_state(conn, &workspace_id, &state)).await
}

pub async fn set_base(
    db: &Database,
    workspace_id: &str,
    base_checkpoint: &str,
) -> Result<(), StoreError> {
    let (workspace_id, base_checkpoint) = (workspace_id.to_owned(), base_checkpoint.to_owned());
    super::write(db, move |conn| {
        sync::set_base(conn, &workspace_id, &base_checkpoint)
    })
    .await
}

pub async fn add_pull(
    db: &Database,
    board_id: &str,
    consumer_phase: i64,
    producer_phase: i64,
    checkpoint_id: &str,
) -> Result<(), StoreError> {
    let (board_id, checkpoint_id) = (board_id.to_owned(), checkpoint_id.to_owned());
    super::write(db, move |conn| {
        sync::add_pull(
            conn,
            &board_id,
            consumer_phase,
            producer_phase,
            &checkpoint_id,
        )
    })
    .await
}

pub async fn phase_has_active_job(
    db: &Database,
    board_id: &str,
    phase: i64,
) -> Result<bool, StoreError> {
    let board_id = board_id.to_owned();
    super::read(db, move |conn| {
        sync::phase_has_active_job(conn, &board_id, phase)
    })
    .await
}

pub async fn stale_pulls(db: &Database, board_id: &str) -> Result<Vec<StalePull>, StoreError> {
    let board_id = board_id.to_owned();
    super::read(db, move |conn| sync::stale_pulls(conn, &board_id)).await
}

#[cfg(test)]
mod tests {
    use super::super::boards::{self, NewCheckpoint, NewPost};
    use super::super::jobs;
    use super::super::testing::{add_job, db_with_project, error_code, plan_phases};
    use crate::models::ErrorCode;

    use super::*;

    fn checkpoint(label: &str, sha: char, source: &str) -> NewCheckpoint {
        NewCheckpoint {
            phase: Some(1),
            label: label.to_owned(),
            manifest_sha: sha.to_string().repeat(64),
            files: 1,
            bytes: 1,
            source: source.to_owned(),
            ..NewCheckpoint::default()
        }
    }

    /// An `add_checkpoint` with a fixed ID and time, so that rowid order decides ties.
    async fn checkpoint_at(
        db: &Database,
        board_id: &str,
        new: NewCheckpoint,
        id: &'static str,
        at: &'static str,
    ) -> String {
        let board_id = board_id.to_owned();
        super::super::write(db, move |tx| {
            boards::sync::add_checkpoint_at(tx, &board_id, &new, id, at).map(|view| view.id)
        })
        .await
        .unwrap()
    }

    async fn pull_rows(db: &Database) -> Vec<Row> {
        db.read(|c| {
            super::super::query_rows(
                c,
                "SELECT board_id, consumer_phase, producer_phase, checkpoint_id, created_at FROM pulls \
                 ORDER BY consumer_phase, producer_phase",
                [],
            )
        })
        .await
        .unwrap()
    }

    fn stale(consumer: i64, producer: i64, pulled: &str, latest: &str) -> StalePull {
        StalePull {
            consumer_phase: consumer,
            producer_phase: producer,
            pulled_checkpoint: pulled.to_owned(),
            latest_handoff: latest.to_owned(),
        }
    }

    #[tokio::test]
    async fn create_read_filter_and_update_workspace_state() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let board = db.create_board("p", "plan", plan_phases()).await.unwrap();
        assert!(db.workspace(&board.id, 1).await.unwrap().is_none());
        assert!(db.workspaces(None).await.unwrap().is_empty());

        let first = db
            .create_workspace(&board.id, 1, "/home/ws/aaa", "cp-base-1")
            .await
            .unwrap();
        let second = db
            .create_workspace(&board.id, 2, "/home/ws/bbb", "cp-base-2")
            .await
            .unwrap();

        assert_eq!(
            (
                first.board_id.as_str(),
                first.phase,
                first.root.as_str(),
                first.base_checkpoint.as_str(),
                first.state.as_str()
            ),
            (
                board.id.as_str(),
                1,
                "/home/ws/aaa",
                "cp-base-1",
                "creating"
            )
        );
        assert!(
            !first.id.is_empty() && !first.created_at.is_empty() && !first.updated_at.is_empty()
        );
        assert_eq!(
            db.workspace(&board.id, 1).await.unwrap(),
            Some(first.clone())
        );
        assert!(db.workspace(&board.id, 3).await.unwrap().is_none());
        assert_eq!(
            db.workspaces(None).await.unwrap(),
            [first.clone(), second.clone()]
        );
        assert_eq!(
            db.workspaces(Some("creating")).await.unwrap(),
            [first.clone(), second.clone()]
        );
        assert!(db.workspaces(Some("ready")).await.unwrap().is_empty());

        db.set_workspace_state(&first.id, "ready").await.unwrap();
        let updated = db.workspace(&board.id, 1).await.unwrap().unwrap();
        assert_eq!(updated.state, "ready");
        assert!(updated.updated_at >= first.updated_at);
        assert_eq!(db.workspaces(Some("ready")).await.unwrap(), [updated]);
        assert_eq!(db.workspaces(Some("creating")).await.unwrap(), [second]);

        for state in ["failed", "removing", "removed"] {
            db.set_workspace_state(&first.id, state).await.unwrap();
            assert_eq!(
                db.workspace(&board.id, 1).await.unwrap().unwrap().state,
                state
            );
        }
    }

    #[tokio::test]
    async fn a_workspace_stores_the_python_columns_and_a_new_base() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let board = db.create_board("p", "plan", plan_phases()).await.unwrap();
        let created = db
            .create_workspace(&board.id, 1, "/home/ws/aaa", "cp-base-1")
            .await
            .unwrap();
        assert_eq!(created.created_at, created.updated_at);
        // The Python form of the timestamp: 2026-12-22T19:30:49.787341+00:00.
        assert_eq!(created.created_at.len(), 32, "{}", created.created_at);
        assert!(created.created_at.ends_with("+00:00"));
        db.set_workspace_base(&created.id, "cp-base-2")
            .await
            .unwrap();
        let moved = db.workspace(&board.id, 1).await.unwrap().unwrap();
        assert_eq!(
            (moved.base_checkpoint.as_str(), moved.state.as_str()),
            ("cp-base-2", "creating")
        );
        assert_eq!(moved.created_at, created.created_at);
        let error = db.set_workspace_base("missing-id", "cp").await.unwrap_err();
        assert_eq!(error_code(&error), Some(ErrorCode::InvalidRequest));
    }

    #[tokio::test]
    async fn a_second_workspace_for_one_board_and_phase_breaks_the_unique_key() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let board = db.create_board("p", "plan", plan_phases()).await.unwrap();
        db.create_workspace(&board.id, 1, "/home/ws/aaa", "cp-base-1")
            .await
            .unwrap();
        let error = db
            .create_workspace(&board.id, 1, "/home/ws/bbb", "cp-base-2")
            .await
            .unwrap_err();
        assert!(matches!(error, StoreError::Sqlite(_)), "{error:?}");
        assert!(error.to_string().contains("UNIQUE"), "{error}");
        assert_eq!(db.workspaces(None).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn workspace_methods_reject_an_invalid_state_and_a_missing_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let board = db.create_board("p", "plan", plan_phases()).await.unwrap();
        let created = db
            .create_workspace(&board.id, 1, "/home/ws/aaa", "cp-base-1")
            .await
            .unwrap();

        let error = db
            .set_workspace_state(&created.id, "bogus")
            .await
            .unwrap_err();
        assert_eq!(error_code(&error), Some(ErrorCode::InvalidRequest));
        assert_eq!(
            error.api_error().unwrap().message,
            "Workspace state 'bogus' is invalid."
        );
        assert_eq!(
            error.api_error().unwrap().next_action,
            "Use one of creating, ready, failed, removing, removed."
        );
        let error = db
            .set_workspace_state("missing-id", "ready")
            .await
            .unwrap_err();
        assert_eq!(error_code(&error), Some(ErrorCode::InvalidRequest));
        assert_eq!(
            error.api_error().unwrap().message,
            "Workspace 'missing-id' does not exist."
        );
        let error = db.workspaces(Some("bogus")).await.unwrap_err();
        assert_eq!(error_code(&error), Some(ErrorCode::InvalidRequest));
        assert_eq!(
            db.workspace(&board.id, 1).await.unwrap().unwrap().state,
            "creating"
        );
    }

    #[tokio::test]
    async fn add_pull_records_and_updates_the_checkpoint_of_a_consumer_producer_pair() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let board = db.create_board("p", "plan", plan_phases()).await.unwrap();
        db.add_pull(&board.id, 2, 1, "cp-1").await.unwrap();
        let first = pull_rows(&db).await;
        assert_eq!(first.len(), 1);
        assert_eq!(
            (
                text_of(&first[0], "board_id"),
                int_of(&first[0], "consumer_phase"),
                int_of(&first[0], "producer_phase"),
                text_of(&first[0], "checkpoint_id")
            ),
            (board.id.as_str(), Some(2), Some(1), "cp-1")
        );
        assert!(!text_of(&first[0], "created_at").is_empty());

        db.add_pull(&board.id, 2, 1, "cp-2").await.unwrap();
        db.add_pull(&board.id, 3, 1, "cp-9").await.unwrap();
        let rows = pull_rows(&db).await;
        let view: Vec<(i64, i64, &str)> = rows
            .iter()
            .map(|row| {
                (
                    int_of(row, "consumer_phase").unwrap(),
                    int_of(row, "producer_phase").unwrap(),
                    text_of(row, "checkpoint_id"),
                )
            })
            .collect();
        assert_eq!(view, [(2, 1, "cp-2"), (3, 1, "cp-9")]);
    }

    #[tokio::test]
    async fn a_checkpoint_defaults_to_the_checkout_source_keeps_a_workspace_source_and_rejects_others()
     {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let board = db.create_board("p", "plan", plan_phases()).await.unwrap();
        let base = NewCheckpoint {
            phase: Some(1),
            label: "base".to_owned(),
            manifest_sha: "a".repeat(64),
            files: 1,
            bytes: 2,
            ..NewCheckpoint::default()
        };
        let checkout = db.add_checkpoint(&board.id, base).await.unwrap();
        let workspace = db
            .add_checkpoint(&board.id, checkpoint("handoff", 'b', "workspace"))
            .await
            .unwrap();

        assert_eq!(
            (checkout.source.as_str(), workspace.source.as_str()),
            ("checkout", "workspace")
        );
        assert_eq!(
            db.checkpoint(&checkout.id).await.unwrap(),
            Some(checkout.clone())
        );
        assert_eq!(
            db.checkpoint(&workspace.id).await.unwrap(),
            Some(workspace.clone())
        );
        let sources: Vec<String> = db
            .checkpoints(&board.id)
            .await
            .unwrap()
            .into_iter()
            .map(|item| item.source)
            .collect();
        assert_eq!(sources, ["checkout", "workspace"]);
        let error = db
            .add_checkpoint(&board.id, checkpoint("bad", 'c', "other"))
            .await
            .unwrap_err();
        assert_eq!(error_code(&error), Some(ErrorCode::InvalidRequest));
        assert_eq!(db.checkpoints(&board.id).await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_checkpoint_stores_its_path_scope_and_reads_a_missing_scope_as_none() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let board = db.create_board("p", "plan", plan_phases()).await.unwrap();
        let scoped = NewCheckpoint {
            paths: Some(vec!["src".to_owned(), "docs/guide.md".to_owned()]),
            ..checkpoint("handoff", 'a', "workspace")
        };
        let empty = NewCheckpoint {
            paths: Some(Vec::new()),
            ..checkpoint("handoff", 'b', "workspace")
        };
        let scoped = db.add_checkpoint(&board.id, scoped).await.unwrap();
        let empty = db.add_checkpoint(&board.id, empty).await.unwrap();
        let unscoped = db
            .add_checkpoint(&board.id, checkpoint("base", 'c', "checkout"))
            .await
            .unwrap();

        assert_eq!(
            scoped.paths,
            Some(vec!["src".to_owned(), "docs/guide.md".to_owned()])
        );
        assert_eq!(empty.paths, Some(Vec::new()));
        assert_eq!(unscoped.paths, None);
        let mut stored = Vec::new();
        for item in [&scoped, &empty, &unscoped] {
            stored.push(db.checkpoint(&item.id).await.unwrap().unwrap().paths);
        }
        assert_eq!(
            stored,
            [
                Some(vec!["src".to_owned(), "docs/guide.md".to_owned()]),
                Some(Vec::new()),
                None
            ]
        );
        // The stored column is the Python json.dumps form.
        let raw: Vec<Option<String>> = db
            .read(|c| {
                let mut statement = c.prepare("SELECT paths FROM checkpoints ORDER BY rowid")?;
                statement.query_map([], |row| row.get(0))?.collect()
            })
            .await
            .unwrap();
        assert_eq!(
            raw,
            [
                Some("[\"src\", \"docs/guide.md\"]".to_owned()),
                Some("[]".to_owned()),
                None
            ]
        );
    }

    #[tokio::test]
    async fn stale_pulls_report_only_pulls_with_a_newer_handoff_of_the_same_board_and_producer() {
        const TIE: &str = "2026-12-22T00:00:00+00:00";
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let board = db.create_board("p", "plan", plan_phases()).await.unwrap();
        let other = db.create_board("p", "other", plan_phases()).await.unwrap();

        // Every checkpoint gets the same timestamp, so rowid order decides.
        let base = checkpoint_at(
            &db,
            &board.id,
            checkpoint("base", '0', "checkout"),
            "cp-base",
            TIE,
        )
        .await;
        assert!(db.stale_pulls(&board.id).await.unwrap().is_empty());

        // Pulling before any handoff checkpoint exists is not stale until a handoff appears.
        db.add_pull(&board.id, 2, 1, &base).await.unwrap();
        assert!(db.stale_pulls(&board.id).await.unwrap().is_empty());

        let h1 = checkpoint_at(
            &db,
            &board.id,
            checkpoint("handoff", '1', "workspace"),
            "cp-h1",
            TIE,
        )
        .await;
        assert_eq!(
            db.stale_pulls(&board.id).await.unwrap(),
            [stale(2, 1, &base, &h1)]
        );

        db.add_pull(&board.id, 2, 1, &h1).await.unwrap();
        db.add_pull(&board.id, 3, 1, &h1).await.unwrap();
        assert!(db.stale_pulls(&board.id).await.unwrap().is_empty());

        // A newer non-handoff checkpoint does not make the pull stale.
        checkpoint_at(
            &db,
            &board.id,
            checkpoint("candidate", '2', "workspace"),
            "cp-c",
            TIE,
        )
        .await;
        assert!(db.stale_pulls(&board.id).await.unwrap().is_empty());

        // A newer handoff on another board does not affect this board.
        checkpoint_at(
            &db,
            &other.id,
            checkpoint("handoff", '3', "workspace"),
            "cp-other",
            TIE,
        )
        .await;
        assert!(db.stale_pulls(&board.id).await.unwrap().is_empty());

        // Two newer handoffs: the latest one is reported for each consumer, in a fixed order.
        checkpoint_at(
            &db,
            &board.id,
            checkpoint("handoff", '4', "workspace"),
            "cp-h2",
            TIE,
        )
        .await;
        let h3 = checkpoint_at(
            &db,
            &board.id,
            checkpoint("handoff", '5', "workspace"),
            "cp-h3",
            TIE,
        )
        .await;
        assert_eq!(
            db.stale_pulls(&board.id).await.unwrap(),
            [stale(2, 1, &h1, &h3), stale(3, 1, &h1, &h3)]
        );

        db.add_pull(&board.id, 2, 1, &h3).await.unwrap();
        assert_eq!(
            db.stale_pulls(&board.id).await.unwrap(),
            [stale(3, 1, &h1, &h3)]
        );
    }

    #[tokio::test]
    async fn a_handoff_with_an_older_time_is_not_the_newer_checkpoint() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let board = db.create_board("p", "plan", plan_phases()).await.unwrap();
        let pulled = checkpoint_at(
            &db,
            &board.id,
            checkpoint("handoff", '1', "workspace"),
            "cp-new",
            "2026-12-22T00:00:02+00:00",
        )
        .await;
        checkpoint_at(
            &db,
            &board.id,
            checkpoint("handoff", '2', "workspace"),
            "cp-old",
            "2026-12-22T00:00:01+00:00",
        )
        .await;
        db.add_pull(&board.id, 2, 1, &pulled).await.unwrap();
        // The row of cp-old has the higher rowid but the older time: the time decides first.
        assert!(db.stale_pulls(&board.id).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn the_store_accepts_a_handoff_post_and_the_waiting_and_accepted_phase_statuses() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let board = db.create_board("p", "plan", plan_phases()).await.unwrap();
        let post = db
            .add_post(
                &board.id,
                NewPost {
                    phase: Some(1),
                    author_kind: "job".to_owned(),
                    kind: "handoff".to_owned(),
                    body: "snapshot ready".to_owned(),
                    mentions: vec!["phase:2".to_owned(), "role:coordinator".to_owned()],
                    ..NewPost::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(post.kind, "handoff");
        let fields =
            |status: &str| serde_json::from_value(serde_json::json!({"status": status})).unwrap();
        let board = db
            .update_phase(&board.id, board.revision, 2, fields("waiting"))
            .await
            .unwrap();
        assert_eq!(board.phases[1].status, "waiting");
        let board = db
            .update_phase(&board.id, board.revision, 1, fields("accepted"))
            .await
            .unwrap();
        assert_eq!(board.phases[0].status, "accepted");
    }

    #[tokio::test]
    async fn a_phase_has_an_active_job_while_one_is_queued_or_running() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let board = db.create_board("p", "plan", plan_phases()).await.unwrap();
        assert!(!db.phase_has_active_job(&board.id, 1).await.unwrap());
        let new = jobs::NewJob {
            board_id: Some(board.id.clone()),
            phase: Some(1),
            ..super::super::testing::job("j")
        };
        jobs::create(&db, new).await.unwrap();
        assert!(db.phase_has_active_job(&board.id, 1).await.unwrap());
        assert!(!db.phase_has_active_job(&board.id, 2).await.unwrap());
        jobs::start(&db, "j").await.unwrap();
        assert!(db.phase_has_active_job(&board.id, 1).await.unwrap());
        jobs::finish(&db, "j", "succeeded", jobs::FinishJob::default())
            .await
            .unwrap();
        assert!(!db.phase_has_active_job(&board.id, 1).await.unwrap());
        add_job(&db, "other").await;
        assert!(!db.phase_has_active_job(&board.id, 1).await.unwrap());
    }
}
