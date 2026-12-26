//! The schema v13 migration: no workspaces, pulls, `jobs.workspace_root`, or checkpoint `source` and `paths`, narrower
//! phase and post checks, and the column `jobs.role`.

use std::path::Path;

use super::StoreError;
use super::board_schema::{JOB_ROLE_COLUMN, PHASES_DDL, POSTS_DDL, POSTS_INDEX_DDL};
use super::schema::{StepError, migrate_in_place};
use super::schema_v9::foreign_key_violations;

const PHASE_COLUMNS: &str = "board_id, number, title, status, files_json, depends_json, base_checkpoint, impl_checkpoint, \
impl_job, review_job, updated_at, summary, spec_status, quality_status";
const POST_COLUMNS: &str =
    "id, board_id, phase, author_kind, author_job_id, kind, body, created_at";

/// Back up a v12 database to `<name>.12.bak*` and migrate it to v13 in one transaction.
///
/// The phase statuses `waiting` and `accepted` become `blocked` and `reviewing`, and `handoff` posts become `message`
/// posts. `phases` and `posts` are rebuilt through temporary tables, because a rename rewrites foreign key text. Foreign
/// keys stay off for the transaction so the drops delete no child rows, and the check runs before the commit.
pub(crate) fn migrate_v12_to_v13(path: &Path) -> Result<(), StoreError> {
    migrate_in_place(path, 12, |connection| {
        connection.execute_batch(&format!(
            "DROP TABLE pulls;
             DROP TABLE workspaces;
             ALTER TABLE checkpoints DROP COLUMN source;
             ALTER TABLE checkpoints DROP COLUMN paths;
             ALTER TABLE jobs DROP COLUMN workspace_root;
             ALTER TABLE jobs ADD COLUMN {JOB_ROLE_COLUMN};
             UPDATE jobs SET role = agent WHERE owner = 'host' AND agent IN ('worker', 'review');"
        ))?;
        rebuild(
            connection,
            "phases",
            PHASE_COLUMNS,
            &PHASES_DDL,
            "status = CASE status WHEN 'waiting' THEN 'blocked' WHEN 'accepted' THEN 'reviewing' ELSE status END",
        )?;
        rebuild(
            connection,
            "posts",
            POST_COLUMNS,
            &POSTS_DDL,
            "kind = CASE kind WHEN 'handoff' THEN 'message' ELSE kind END",
        )?;
        for statement in POSTS_INDEX_DDL {
            connection.execute_batch(statement)?;
        }
        let violations = foreign_key_violations(connection)?;
        if violations > 0 {
            return Err(StepError::Check(format!(
                "Foreign key check failed for {violations} rows."
            )));
        }
        Ok(())
    })
}

/// Recreate `table` from `ddl` and keep its rows, after `mapping` runs on a temporary copy.
fn rebuild(
    connection: &rusqlite::Connection,
    table: &str,
    columns: &str,
    ddl: &str,
    mapping: &str,
) -> Result<(), StepError> {
    connection.execute_batch(&format!(
        "CREATE TEMP TABLE old_rows AS SELECT {columns} FROM {table};
         UPDATE old_rows SET {mapping};
         DROP TABLE {table};"
    ))?;
    connection.execute_batch(ddl)?;
    connection.execute_batch(&format!(
        "INSERT INTO {table}({columns}) SELECT {columns} FROM old_rows;
         DROP TABLE old_rows;"
    ))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;

    use super::super::schema::initialize;
    use super::super::schema::testing::*;
    use super::super::schema_v9::foreign_key_violations;

    const SCHEMA_12: &str = include_str!("../../../../../server/tests/e2e/schema12.sql");

    const ROWS: &str = "
INSERT INTO projects VALUES ('p', '/repo', 't');
INSERT INTO jobs(id, project_id, agent, profile, session, state, plan_json, created_at, updated_at, owner, workspace_root, session_key) VALUES
    ('hw', 'p', 'worker', 'default', 's', 'succeeded', '{}', 't', 't', 'host', NULL, 'k'),
    ('hr', 'p', 'review', 'default', 's', 'succeeded', '{}', 't', 't', 'host', NULL, NULL),
    ('ho', 'p', 'scout', 'default', 's', 'succeeded', '{}', 't', 't', 'host', NULL, NULL),
    ('dw', 'p', 'worker', 'default', 's', 'succeeded', '{}', 't', 't', 'daemon', '/ws/1', NULL);
INSERT INTO boards(id, project_id, slug, status, created_at, updated_at) VALUES ('b', 'p', 'plan', 'ACTIVE', 't', 't');
INSERT INTO phases(board_id, number, status, updated_at, summary) VALUES
    ('b', 1, 'waiting', 't', 'one'), ('b', 2, 'accepted', 't', NULL), ('b', 3, 'done', 't', NULL);
INSERT INTO posts(id, board_id, phase, author_kind, author_job_id, kind, body, created_at) VALUES
    (1, 'b', 1, 'job', 'dw', 'handoff', 'snapshot', 't'), (2, 'b', 2, 'job', 'hw', 'result', 'done', 't');
INSERT INTO mentions VALUES (1, 'phase:2');
INSERT INTO board_debt VALUES (1, 'b', 1, 'item', 'user', 't');
INSERT INTO checkpoints(id, board_id, phase, label, manifest_sha, files, bytes, created_at, source, paths) VALUES
    ('c1', 'b', 1, 'base', 'sha1', 1, 2, 't', 'checkout', NULL),
    ('c2', 'b', 1, 'handoff', 'sha2', 3, 4, 't', 'workspace', '[\"a\"]');
INSERT INTO workspaces VALUES ('w', 'b', 1, '/ws/1', 'c1', 'ready', 't', 't');
INSERT INTO pulls VALUES ('b', 2, 1, 'c2', 't');
";

    #[test]
    fn a_v12_database_with_workspace_rows_migrates_to_v13_with_every_kept_row() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        load_fixture(&path, SCHEMA_12);
        Connection::open(&path)
            .unwrap()
            .execute_batch(ROWS)
            .unwrap();
        let before = digest(&path);

        initialize(&path).unwrap();

        assert_eq!(user_version(&path), 13);
        assert_eq!(digest(&dir.path().join("refract.db.12.bak")), before);
        let connection = Connection::open(&path).unwrap();
        assert!(!tables(&connection).contains("workspaces"));
        assert!(!tables(&connection).contains("pulls"));
        assert_eq!(
            rows(
                &connection,
                &["id", "role", "session_key"],
                "jobs ORDER BY id"
            ),
            [
                "'dw'|NULL|NULL",
                "'ho'|NULL|NULL",
                "'hr'|'review'|NULL",
                "'hw'|'worker'|'k'"
            ]
        );
        assert_eq!(
            rows(
                &connection,
                &["number", "status", "summary"],
                "phases ORDER BY number"
            ),
            ["1|'blocked'|'one'", "2|'reviewing'|NULL", "3|'done'|NULL"]
        );
        assert_eq!(
            rows(&connection, &["id", "kind", "body"], "posts ORDER BY id"),
            ["1|'message'|'snapshot'", "2|'result'|'done'"]
        );
        assert_eq!(
            rows(
                &connection,
                &["id", "label", "manifest_sha", "files", "bytes"],
                "checkpoints ORDER BY id"
            ),
            ["'c1'|'base'|'sha1'|1|2", "'c2'|'handoff'|'sha2'|3|4"]
        );
        assert_eq!(count(&connection, "SELECT COUNT(*) FROM mentions"), 1);
        assert_eq!(count(&connection, "SELECT COUNT(*) FROM board_debt"), 1);
        assert_eq!(foreign_key_violations(&connection).unwrap(), 0);
        assert_rejected(&connection, "UPDATE phases SET status = 'waiting'", "CHECK");
        assert_rejected(&connection, "UPDATE posts SET kind = 'handoff'", "CHECK");
        assert_rejected(&connection, "UPDATE jobs SET role = 'scout'", "CHECK");
        drop(connection);
        assert_matches_fresh_schema(&path);
    }
}
