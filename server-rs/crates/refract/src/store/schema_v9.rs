//! Port of `server/src/refract/store/schema_v9.py`: the schema v9 migration, where board debt and phase summaries become rows and posts gain the new kinds.

use std::collections::HashSet;
use std::path::Path;

use rusqlite::Connection;
use serde_json::{Map, Value};

use super::StoreError;
use super::board_schema::{
    BOARD_DEBT_DDL, JOB_OWNER_COLUMN, PHASE_V9_COLUMNS, POSTS_DDL, POSTS_INDEX_DDL,
};
use super::schema::{StepError, migrate_in_place};
use super::schema_support::{python_json_dumps, python_repr, utc_now};

const POST_COLUMNS: &str =
    "id, board_id, phase, author_kind, author_job_id, kind, body, created_at";

/// A v8 board state or database check that blocks the v9 migration.
fn bad_board_state(message: String) -> StepError {
    StepError::Check(message)
}

/// One board with its new state, its debt rows (phase, item, owner), and its phase summaries (phase, summary).
struct BoardRows {
    board_id: String,
    state: Map<String, Value>,
    debt: Vec<(i64, String, String)>,
    summaries: Vec<(i64, String)>,
}

/// Read each board's state, and return its new state with its debt rows and phase summaries.
/// A bad entry fails the migration.
fn board_state_rows(connection: &Connection) -> Result<Vec<BoardRows>, StepError> {
    let boards: Vec<(String, String)> = {
        let mut statement = connection.prepare("SELECT id, state_json FROM boards ORDER BY id")?;
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?
    };
    let mut result = Vec::new();
    for (board_id, raw) in boards {
        let parsed: Value =
            serde_json::from_str(&raw).map_err(|error| StepError::Other(Box::new(error)))?;
        let Value::Object(mut state) = parsed else {
            return Err(bad_board_state(format!(
                "Board {board_id} has a state that is not an object."
            )));
        };
        if !state.contains_key("debt") && !state.contains_key("completed_phases") {
            continue;
        }
        let numbers: HashSet<i64> = {
            let mut statement =
                connection.prepare("SELECT number FROM phases WHERE board_id = ?1")?;
            statement
                .query_map([&board_id], |row| row.get(0))?
                .collect::<Result<_, _>>()?
        };
        let debt = state_entries(&board_id, &mut state, "debt", &["item", "owner"], &numbers)?
            .into_iter()
            .map(|(phase, mut values)| {
                let owner = values.pop().unwrap_or_default();
                let item = values.pop().unwrap_or_default();
                (phase, item, owner)
            })
            .collect();
        let summaries = state_entries(
            &board_id,
            &mut state,
            "completed_phases",
            &["summary"],
            &numbers,
        )?
        .into_iter()
        .map(|(phase, mut values)| (phase, values.pop().unwrap_or_default()))
        .collect();
        result.push(BoardRows {
            board_id,
            state,
            debt,
            summaries,
        });
    }
    Ok(result)
}

/// Remove `key` from `state` and return its entries as (phase, field values). A bad entry fails the migration.
fn state_entries(
    board_id: &str,
    state: &mut Map<String, Value>,
    key: &str,
    fields: &[&str],
    numbers: &HashSet<i64>,
) -> Result<Vec<(i64, Vec<String>)>, StepError> {
    let entries = match state.shift_remove(key) {
        None => Vec::new(),
        Some(Value::Array(entries)) => entries,
        Some(_) => {
            return Err(bad_board_state(format!(
                "Board {board_id} state '{key}' is not a list."
            )));
        }
    };
    let mut rows = Vec::new();
    for entry in entries {
        let entry = match entry {
            Value::Object(entry) => entry,
            _ => Map::new(),
        };
        let phase_value = entry.get("phase");
        let phase = phase_value
            .and_then(Value::as_i64)
            .filter(|phase| numbers.contains(phase));
        let Some(phase) = phase else {
            let shown = phase_value.map_or_else(|| "None".to_string(), python_repr);
            return Err(bad_board_state(format!(
                "Board {board_id} state '{key}' has an entry with an unknown phase: {shown}."
            )));
        };
        let values: Vec<String> = fields
            .iter()
            .filter_map(|field| entry.get(*field).and_then(Value::as_str))
            .map(str::to_string)
            .collect();
        if values.len() != fields.len()
            || (key == "debt" && !values.iter().all(|value| !value.trim().is_empty()))
        {
            return Err(bad_board_state(format!(
                "Board {board_id} state '{key}' has an entry for phase {phase} without {} text.",
                fields.join(" and ")
            )));
        }
        rows.push((phase, values));
    }
    Ok(rows)
}

/// Back up a v8 database to `<name>.8.bak*` and migrate it to v9 in one transaction.
///
/// The job owner and phase columns are added in place. `posts` is rebuilt through a temporary table for the new kinds
/// and the one-result index. The table is not renamed, because a rename rewrites the `mentions.post_id` foreign key
/// text. Foreign keys stay off for the transaction so the drop deletes no mentions, and `foreign_key_check` runs before
/// the commit. State `debt` and `completed_phases` become rows, and the keys leave the state only after every row is in.
pub(crate) fn migrate_v8_to_v9(path: &Path) -> Result<(), StoreError> {
    migrate_in_place(path, 8, |connection| {
        connection.execute_batch(&format!(
            "ALTER TABLE jobs ADD COLUMN {}",
            *JOB_OWNER_COLUMN
        ))?;
        for column in PHASE_V9_COLUMNS.iter() {
            connection.execute_batch(&format!("ALTER TABLE phases ADD COLUMN {column}"))?;
        }
        connection.execute_batch(&format!(
            "CREATE TEMP TABLE posts_v8 AS SELECT {POST_COLUMNS} FROM posts"
        ))?;
        connection.execute_batch("DROP TABLE posts")?;
        connection.execute_batch(&POSTS_DDL)?;
        connection.execute_batch(&format!(
            "INSERT INTO posts({POST_COLUMNS}) SELECT {POST_COLUMNS} FROM posts_v8 ORDER BY id"
        ))?;
        connection.execute_batch("DROP TABLE posts_v8")?;
        for statement in POSTS_INDEX_DDL.iter().chain(BOARD_DEBT_DDL.iter()) {
            connection.execute_batch(statement)?;
        }
        let boards = board_state_rows(connection)?;
        let now = utc_now();
        for board in &boards {
            for (phase, item, owner) in &board.debt {
                connection.execute(
                    "INSERT INTO board_debt(board_id, phase, item, owner, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                    rusqlite::params![board.board_id, phase, item, owner, now],
                )?;
            }
            for (phase, summary) in &board.summaries {
                connection.execute(
                    "UPDATE phases SET summary = ?1 WHERE board_id = ?2 AND number = ?3",
                    rusqlite::params![summary, board.board_id, phase],
                )?;
            }
        }
        for board in &boards {
            connection.execute(
                "UPDATE boards SET state_json = ?1 WHERE id = ?2",
                rusqlite::params![
                    python_json_dumps(&Value::Object(board.state.clone())),
                    board.board_id
                ],
            )?;
        }
        let violations = foreign_key_violations(connection)?;
        if violations > 0 {
            return Err(bad_board_state(format!(
                "Foreign key check failed for {violations} rows."
            )));
        }
        Ok(())
    })
}

/// The number of rows that `PRAGMA foreign_key_check` reports.
pub(crate) fn foreign_key_violations(connection: &Connection) -> Result<usize, rusqlite::Error> {
    let mut statement = connection.prepare("PRAGMA foreign_key_check")?;
    let mut rows = statement.query([])?;
    let mut count = 0;
    while rows.next()?.is_some() {
        count += 1;
    }
    Ok(count)
}

#[cfg(test)]
pub(crate) const V8_FIXTURE: &str = r####"CREATE TABLE attempts (
        id INTEGER PRIMARY KEY,
        job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
        seq INTEGER NOT NULL CHECK (seq >= 1),
        reason TEXT NOT NULL CHECK (reason IN ('initial', 'retry', 'fresh_session', 'fallback', 'resume')),
        target TEXT NOT NULL,
        backend TEXT NOT NULL DEFAULT '',
        model TEXT,
        state TEXT NOT NULL CHECK (state IN ('queued', 'running', 'succeeded', 'failed', 'cancelled', 'interrupted')),
        failure_kind TEXT CHECK (failure_kind IS NULL OR failure_kind IN ('cancelled', 'circuit_open', 'context_overflow', 'request_fatal', 'target_fatal', 'transient')),
        replay_safe INTEGER NOT NULL DEFAULT 0 CHECK (replay_safe IN (0, 1)),
        started_at TEXT NOT NULL,
        finished_at TEXT,
        duration_ms INTEGER,
        tok_context_used INTEGER,
        tok_context_window INTEGER,
        tok_input INTEGER,
        tok_output INTEGER,
        tok_cache_read INTEGER,
        tok_cache_write INTEGER,
        steps TEXT,
        reasoning TEXT NOT NULL DEFAULT '', new_session INTEGER CHECK (new_session IS NULL OR new_session IN (0, 1)),
        UNIQUE (job_id, seq)
    );
INSERT INTO "attempts" VALUES(10,'j1',1,'initial','t1','claude','m1','failed',NULL,0,'now',NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,'high',NULL);
INSERT INTO "attempts" VALUES(11,'j1',2,'resume','t1','claude','m1','failed',NULL,0,'now',NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,'',NULL);
CREATE TABLE backend_sessions (
        project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        session TEXT NOT NULL,
        agent TEXT NOT NULL,
        target_key TEXT NOT NULL,
        backend_session_id TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        PRIMARY KEY (project_id, session, agent, target_key)
    );
CREATE TABLE board_reads (
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    reader TEXT NOT NULL,
    last_post_id INTEGER NOT NULL DEFAULT 0 CHECK (last_post_id >= 0),
    PRIMARY KEY (board_id, reader)
);
INSERT INTO "board_reads" VALUES('b1','job:j2',7);
INSERT INTO "board_reads" VALUES('b1','coordinator',12);
CREATE TABLE boards (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    slug TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('ACTIVE', 'BLOCKED', 'DONE')),
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
    state_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (project_id, slug)
);
INSERT INTO "boards" VALUES('b1','p1','plan','ACTIVE',4,'{"current_phase": 2, "next_action": "review phase 2", "completed_phases": [{"phase": 1, "summary": "Store landed"}, {"phase": 2, "summary": "Tools landed"}], "debt": [{"phase": 1, "item": "Add an index", "owner": "user"}, {"phase": 3, "item": "Document it", "owner": "coordinator"}]}','t0','t1');
INSERT INTO "boards" VALUES('b2','p1','other','ACTIVE',4,'{"next_action": "idle"}','t0','t1');
CREATE TABLE checkpoints (
    id TEXT PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER,
    label TEXT NOT NULL,
    manifest_sha TEXT NOT NULL,
    files INTEGER NOT NULL CHECK (files >= 0),
    bytes INTEGER NOT NULL CHECK (bytes >= 0),
    created_at TEXT NOT NULL
);
INSERT INTO "checkpoints" VALUES('c1','b1',1,'base','sha',1,2,'t1');
CREATE TABLE claims (
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER NOT NULL,
    path TEXT NOT NULL,
    path_key TEXT NOT NULL,
    PRIMARY KEY (board_id, phase, path_key)
);
INSERT INTO "claims" VALUES('b1',1,'src/a.py','src/a.py');
CREATE TABLE jobs (
        id TEXT PRIMARY KEY,
        project_id TEXT NOT NULL REFERENCES projects(id),
        agent TEXT NOT NULL,
        profile TEXT NOT NULL,
        target_pin TEXT NOT NULL DEFAULT '',
        session TEXT NOT NULL,
        fresh INTEGER NOT NULL DEFAULT 0 CHECK (fresh IN (0, 1)),
        from_job TEXT NOT NULL DEFAULT '',
        prompt TEXT,
        state TEXT NOT NULL CHECK (state IN ('queued', 'running', 'succeeded', 'failed', 'cancelled', 'interrupted')),
        failure_kind TEXT CHECK (failure_kind IS NULL OR failure_kind IN ('cancelled', 'circuit_open', 'context_overflow', 'request_fatal', 'target_fatal', 'transient')),
        error TEXT NOT NULL DEFAULT '',
        next_target TEXT NOT NULL DEFAULT '',
        result TEXT,
        events_committed INTEGER NOT NULL DEFAULT 0 CHECK (events_committed >= 0),
        content_pruned INTEGER NOT NULL DEFAULT 0 CHECK (content_pruned IN (0, 1)),
        pgid INTEGER,
        plan_json TEXT NOT NULL,
        created_at TEXT NOT NULL,
        started_at TEXT,
        finished_at TEXT,
        updated_at TEXT NOT NULL,
        dismissed INTEGER NOT NULL DEFAULT 0 CHECK (dismissed IN (0, 1))
    , board_id TEXT, phase INTEGER);
INSERT INTO "jobs" VALUES('j1','p1','worker','default','','s1',0,'','do work','failed',NULL,'','',NULL,0,0,NULL,'{"profile": "default", "agent": "worker", "selection": {"targets": ["t1"]}, "targets": []}','now',NULL,NULL,'now',1,NULL,NULL);
INSERT INTO "jobs" VALUES('j2','p1','worker','default','','s1',0,'','work','succeeded',NULL,'','',NULL,0,0,NULL,'{}','now',NULL,NULL,'now',0,'b1',1);
CREATE TABLE mentions (
    post_id INTEGER NOT NULL REFERENCES posts(id) ON DELETE CASCADE,
    target TEXT NOT NULL,
    PRIMARY KEY (post_id, target)
);
INSERT INTO "mentions" VALUES(7,'phase:2');
INSERT INTO "mentions" VALUES(7,'role:review');
INSERT INTO "mentions" VALUES(12,'all');
INSERT INTO "mentions" VALUES(20,'job:j2');
CREATE TABLE phases (
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    number INTEGER NOT NULL CHECK (number >= 1),
    title TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'todo' CHECK (status IN ('todo', 'implementing', 'implemented', 'reviewing', 'done', 'blocked', 'requeued')),
    files_json TEXT NOT NULL DEFAULT '[]',
    depends_json TEXT NOT NULL DEFAULT '[]',
    base_checkpoint TEXT,
    impl_checkpoint TEXT,
    impl_job TEXT,
    review_job TEXT,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (board_id, number)
);
INSERT INTO "phases" VALUES('b1',1,'Phase 1','todo','[]','[]',NULL,NULL,NULL,NULL,'t1');
INSERT INTO "phases" VALUES('b1',2,'Phase 2','todo','[]','[]',NULL,NULL,NULL,NULL,'t1');
INSERT INTO "phases" VALUES('b1',3,'Phase 3','todo','[]','[]',NULL,NULL,NULL,NULL,'t1');
INSERT INTO "phases" VALUES('b2',1,'Phase 1','todo','[]','[]',NULL,NULL,NULL,NULL,'t1');
CREATE TABLE posts (
    id INTEGER PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER,
    author_kind TEXT NOT NULL CHECK (author_kind IN ('coordinator', 'job', 'user')),
    author_job_id TEXT,
    kind TEXT NOT NULL CHECK (kind IN ('prompt', 'note', 'journal', 'review', 'message', 'decision')),
    body TEXT NOT NULL,
    created_at TEXT NOT NULL
);
INSERT INTO "posts" VALUES(3,'b1',1,'job','j2','prompt','body 3','t3');
INSERT INTO "posts" VALUES(7,'b1',1,'job','j2','note','body 7','t7');
INSERT INTO "posts" VALUES(12,'b1',NULL,'job','j2','journal','body 12','t12');
INSERT INTO "posts" VALUES(20,'b2',1,'job','j2','decision','body 20','t20');
CREATE TABLE projects (
        id TEXT PRIMARY KEY,
        root TEXT NOT NULL UNIQUE,
        created_at TEXT NOT NULL
    );
INSERT INTO "projects" VALUES('p1','/repo','now');
CREATE TABLE questions (
        id INTEGER PRIMARY KEY,
        job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
        attempt_id INTEGER REFERENCES attempts(id) ON DELETE SET NULL,
        text TEXT NOT NULL,
        state TEXT NOT NULL CHECK (state IN ('open', 'answered', 'expired')),
        answer TEXT,
        asked_at TEXT NOT NULL,
        answered_at TEXT
    );
INSERT INTO "questions" VALUES(20,'j1',10,'proceed?','open',NULL,'now',NULL);
CREATE TABLE session_routes (
        project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        session TEXT NOT NULL,
        agent TEXT NOT NULL,
        sticky_target TEXT NOT NULL DEFAULT '',
        updated_at TEXT NOT NULL,
        PRIMARY KEY (project_id, session, agent)
    );
CREATE TABLE target_health (
        target_id TEXT PRIMARY KEY,
        consecutive_failures INTEGER NOT NULL DEFAULT 0 CHECK (consecutive_failures >= 0),
        circuit_open_until TEXT NOT NULL DEFAULT '',
        last_success_at TEXT NOT NULL DEFAULT '',
        cooldown_s INTEGER NOT NULL DEFAULT 0 CHECK (cooldown_s >= 0),
        probe_job_id TEXT NOT NULL DEFAULT ''
    );
CREATE INDEX jobs_state_idx ON jobs(state, created_at);
CREATE INDEX jobs_state_finished_idx ON jobs(state, COALESCE(finished_at, updated_at));
CREATE INDEX jobs_project_idx ON jobs(project_id, updated_at);
CREATE INDEX attempts_job_idx ON attempts(job_id, seq);
CREATE INDEX questions_job_idx ON questions(job_id, state);
CREATE INDEX posts_board_idx ON posts(board_id, id);
CREATE INDEX mentions_target_idx ON mentions(target);
CREATE INDEX claims_path_idx ON claims(path_key);
CREATE INDEX checkpoints_board_idx ON checkpoints(board_id, created_at);
PRAGMA user_version = 8;
"####;

#[cfg(test)]
pub(crate) const V8_EXPECTED: &str = r####"user_version=12
[table attempts attempts]
CREATE TABLE attempts (
        id INTEGER PRIMARY KEY,
        job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
        seq INTEGER NOT NULL CHECK (seq >= 1),
        reason TEXT NOT NULL CHECK (reason IN ('initial', 'retry', 'fresh_session', 'fallback', 'resume')),
        target TEXT NOT NULL,
        backend TEXT NOT NULL DEFAULT '',
        model TEXT,
        state TEXT NOT NULL CHECK (state IN ('queued', 'running', 'succeeded', 'failed', 'cancelled', 'interrupted')),
        failure_kind TEXT CHECK (failure_kind IS NULL OR failure_kind IN ('cancelled', 'circuit_open', 'context_overflow', 'request_fatal', 'target_fatal', 'transient')),
        replay_safe INTEGER NOT NULL DEFAULT 0 CHECK (replay_safe IN (0, 1)),
        started_at TEXT NOT NULL,
        finished_at TEXT,
        duration_ms INTEGER,
        tok_context_used INTEGER,
        tok_context_window INTEGER,
        tok_input INTEGER,
        tok_output INTEGER,
        tok_cache_read INTEGER,
        tok_cache_write INTEGER,
        steps TEXT,
        reasoning TEXT NOT NULL DEFAULT '', new_session INTEGER CHECK (new_session IS NULL OR new_session IN (0, 1)), backend_session_id TEXT,
        UNIQUE (job_id, seq)
    )
[index attempts_job_idx attempts]
CREATE INDEX attempts_job_idx ON attempts(job_id, seq)
[table backend_sessions backend_sessions]
CREATE TABLE backend_sessions (
        project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        session TEXT NOT NULL,
        agent TEXT NOT NULL,
        target_key TEXT NOT NULL,
        backend_session_id TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        PRIMARY KEY (project_id, session, agent, target_key)
    )
[table board_debt board_debt]
CREATE TABLE board_debt (
    id INTEGER PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER NOT NULL,
    item TEXT NOT NULL,
    owner TEXT NOT NULL,
    created_at TEXT NOT NULL,
    FOREIGN KEY (board_id, phase) REFERENCES phases(board_id, number) ON DELETE CASCADE
)
[index board_debt_board_idx board_debt]
CREATE INDEX board_debt_board_idx ON board_debt(board_id, id)
[table board_reads board_reads]
CREATE TABLE board_reads (
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    reader TEXT NOT NULL,
    last_post_id INTEGER NOT NULL DEFAULT 0 CHECK (last_post_id >= 0),
    PRIMARY KEY (board_id, reader)
)
[table boards boards]
CREATE TABLE boards (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    slug TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('ACTIVE', 'BLOCKED', 'DONE')),
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
    state_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (project_id, slug)
)
[table checkpoints checkpoints]
CREATE TABLE checkpoints (
    id TEXT PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER,
    label TEXT NOT NULL,
    manifest_sha TEXT NOT NULL,
    files INTEGER NOT NULL CHECK (files >= 0),
    bytes INTEGER NOT NULL CHECK (bytes >= 0),
    created_at TEXT NOT NULL
, source TEXT NOT NULL DEFAULT 'checkout' CHECK (source IN ('checkout', 'workspace')), paths TEXT)
[index checkpoints_board_idx checkpoints]
CREATE INDEX checkpoints_board_idx ON checkpoints(board_id, created_at)
[table claims claims]
CREATE TABLE claims (
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER NOT NULL,
    path TEXT NOT NULL,
    path_key TEXT NOT NULL,
    PRIMARY KEY (board_id, phase, path_key)
)
[index claims_path_idx claims]
CREATE INDEX claims_path_idx ON claims(path_key)
[table jobs jobs]
CREATE TABLE jobs (
        id TEXT PRIMARY KEY,
        project_id TEXT NOT NULL REFERENCES projects(id),
        agent TEXT NOT NULL,
        profile TEXT NOT NULL,
        target_pin TEXT NOT NULL DEFAULT '',
        session TEXT NOT NULL,
        fresh INTEGER NOT NULL DEFAULT 0 CHECK (fresh IN (0, 1)),
        from_job TEXT NOT NULL DEFAULT '',
        prompt TEXT,
        state TEXT NOT NULL CHECK (state IN ('queued', 'running', 'succeeded', 'failed', 'cancelled', 'interrupted')),
        failure_kind TEXT CHECK (failure_kind IS NULL OR failure_kind IN ('cancelled', 'circuit_open', 'context_overflow', 'request_fatal', 'target_fatal', 'transient')),
        error TEXT NOT NULL DEFAULT '',
        next_target TEXT NOT NULL DEFAULT '',
        result TEXT,
        events_committed INTEGER NOT NULL DEFAULT 0 CHECK (events_committed >= 0),
        content_pruned INTEGER NOT NULL DEFAULT 0 CHECK (content_pruned IN (0, 1)),
        pgid INTEGER,
        plan_json TEXT NOT NULL,
        created_at TEXT NOT NULL,
        started_at TEXT,
        finished_at TEXT,
        updated_at TEXT NOT NULL,
        dismissed INTEGER NOT NULL DEFAULT 0 CHECK (dismissed IN (0, 1))
    , board_id TEXT, phase INTEGER, owner TEXT NOT NULL DEFAULT 'daemon' CHECK (owner IN ('daemon', 'host')), workspace_root TEXT, session_key TEXT)
[index jobs_project_idx jobs]
CREATE INDEX jobs_project_idx ON jobs(project_id, updated_at)
[index jobs_state_finished_idx jobs]
CREATE INDEX jobs_state_finished_idx ON jobs(state, COALESCE(finished_at, updated_at))
[index jobs_state_idx jobs]
CREATE INDEX jobs_state_idx ON jobs(state, created_at)
[table mentions mentions]
CREATE TABLE mentions (
    post_id INTEGER NOT NULL REFERENCES posts(id) ON DELETE CASCADE,
    target TEXT NOT NULL,
    PRIMARY KEY (post_id, target)
)
[index mentions_target_idx mentions]
CREATE INDEX mentions_target_idx ON mentions(target)
[table phases phases]
CREATE TABLE phases (
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    number INTEGER NOT NULL CHECK (number >= 1),
    title TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'todo' CHECK (status IN ('todo', 'implementing', 'implemented', 'reviewing', 'done', 'blocked', 'requeued', 'waiting', 'accepted')),
    files_json TEXT NOT NULL DEFAULT '[]',
    depends_json TEXT NOT NULL DEFAULT '[]',
    base_checkpoint TEXT,
    impl_checkpoint TEXT,
    impl_job TEXT,
    review_job TEXT,
    updated_at TEXT NOT NULL,
    summary TEXT,
    spec_status TEXT CHECK (spec_status IS NULL OR spec_status IN ('PASS', 'PASS_WITH_DEBT', 'FAIL')),
    quality_status TEXT CHECK (quality_status IS NULL OR quality_status IN ('PASS', 'PASS_WITH_DEBT', 'FAIL')),
    PRIMARY KEY (board_id, number)
)
[table posts posts]
CREATE TABLE posts (
    id INTEGER PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER,
    author_kind TEXT NOT NULL CHECK (author_kind IN ('coordinator', 'job', 'user')),
    author_job_id TEXT,
    kind TEXT NOT NULL CHECK (kind IN ('prompt', 'note', 'journal', 'review', 'message', 'decision', 'result', 'question', 'answer', 'handoff')),
    body TEXT NOT NULL,
    created_at TEXT NOT NULL
)
[index posts_board_idx posts]
CREATE INDEX posts_board_idx ON posts(board_id, id)
[index posts_result_job_idx posts]
CREATE UNIQUE INDEX posts_result_job_idx ON posts(author_job_id) WHERE kind = 'result'
[table projects projects]
CREATE TABLE projects (
        id TEXT PRIMARY KEY,
        root TEXT NOT NULL UNIQUE,
        created_at TEXT NOT NULL
    )
[table pulls pulls]
CREATE TABLE pulls (
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    consumer_phase INTEGER NOT NULL,
    producer_phase INTEGER NOT NULL,
    checkpoint_id TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (board_id, consumer_phase, producer_phase),
    FOREIGN KEY (board_id, consumer_phase) REFERENCES phases(board_id, number) ON DELETE CASCADE,
    FOREIGN KEY (board_id, producer_phase) REFERENCES phases(board_id, number) ON DELETE CASCADE
)
[table questions questions]
CREATE TABLE questions (
        id INTEGER PRIMARY KEY,
        job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
        attempt_id INTEGER REFERENCES attempts(id) ON DELETE SET NULL,
        text TEXT NOT NULL,
        state TEXT NOT NULL CHECK (state IN ('open', 'answered', 'expired')),
        answer TEXT,
        asked_at TEXT NOT NULL,
        answered_at TEXT
    )
[index questions_job_idx questions]
CREATE INDEX questions_job_idx ON questions(job_id, state)
[table session_routes session_routes]
CREATE TABLE session_routes (
        project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        session TEXT NOT NULL,
        agent TEXT NOT NULL,
        sticky_target TEXT NOT NULL DEFAULT '',
        updated_at TEXT NOT NULL,
        PRIMARY KEY (project_id, session, agent)
    )
[index sqlite_autoindex_attempts_1 attempts]
<null>
[index sqlite_autoindex_backend_sessions_1 backend_sessions]
<null>
[index sqlite_autoindex_board_reads_1 board_reads]
<null>
[index sqlite_autoindex_boards_1 boards]
<null>
[index sqlite_autoindex_boards_2 boards]
<null>
[index sqlite_autoindex_checkpoints_1 checkpoints]
<null>
[index sqlite_autoindex_claims_1 claims]
<null>
[index sqlite_autoindex_jobs_1 jobs]
<null>
[index sqlite_autoindex_mentions_1 mentions]
<null>
[index sqlite_autoindex_phases_1 phases]
<null>
[index sqlite_autoindex_projects_1 projects]
<null>
[index sqlite_autoindex_projects_2 projects]
<null>
[index sqlite_autoindex_pulls_1 pulls]
<null>
[index sqlite_autoindex_session_routes_1 session_routes]
<null>
[index sqlite_autoindex_target_health_1 target_health]
<null>
[index sqlite_autoindex_workspaces_1 workspaces]
<null>
[index sqlite_autoindex_workspaces_2 workspaces]
<null>
[table target_health target_health]
CREATE TABLE target_health (
        target_id TEXT PRIMARY KEY,
        consecutive_failures INTEGER NOT NULL DEFAULT 0 CHECK (consecutive_failures >= 0),
        circuit_open_until TEXT NOT NULL DEFAULT '',
        last_success_at TEXT NOT NULL DEFAULT '',
        cooldown_s INTEGER NOT NULL DEFAULT 0 CHECK (cooldown_s >= 0),
        probe_job_id TEXT NOT NULL DEFAULT ''
    )
[table workspaces workspaces]
CREATE TABLE workspaces (
    id TEXT PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER NOT NULL,
    root TEXT NOT NULL,
    base_checkpoint TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('creating', 'ready', 'failed', 'removing', 'removed')),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (board_id, phase),
    FOREIGN KEY (board_id, phase) REFERENCES phases(board_id, number) ON DELETE CASCADE
)
table attempts
10|'j1'|1|'initial'|'t1'|'claude'|'m1'|'failed'|NULL|0|'now'|NULL|NULL|NULL|NULL|NULL|NULL|NULL|NULL|NULL|'high'|NULL|NULL
11|'j1'|2|'resume'|'t1'|'claude'|'m1'|'failed'|NULL|0|'now'|NULL|NULL|NULL|NULL|NULL|NULL|NULL|NULL|NULL|''|NULL|NULL
table backend_sessions
table board_debt
1|'b1'|1|'Add an index'|'user'|'NOW'
2|'b1'|3|'Document it'|'coordinator'|'NOW'
table board_reads
'b1'|'job:j2'|7
'b1'|'coordinator'|12
table boards
'b1'|'p1'|'plan'|'ACTIVE'|4|'{"current_phase": 2, "next_action": "review phase 2"}'|'t0'|'t1'
'b2'|'p1'|'other'|'ACTIVE'|4|'{"next_action": "idle"}'|'t0'|'t1'
table checkpoints
'c1'|'b1'|1|'base'|'sha'|1|2|'t1'|'checkout'|NULL
table claims
'b1'|1|'src/a.py'|'src/a.py'
table jobs
'j1'|'p1'|'worker'|'default'|''|'s1'|0|''|'do work'|'failed'|NULL|''|''|NULL|0|0|NULL|'{"profile": "default", "agent": "worker", "selection": {"targets": ["t1"]}, "targets": []}'|'now'|NULL|NULL|'now'|1|NULL|NULL|'daemon'|NULL|NULL
'j2'|'p1'|'worker'|'default'|''|'s1'|0|''|'work'|'succeeded'|NULL|''|''|NULL|0|0|NULL|'{}'|'now'|NULL|NULL|'now'|0|'b1'|1|'daemon'|NULL|NULL
table mentions
7|'phase:2'
7|'role:review'
12|'all'
20|'job:j2'
table phases
'b1'|1|'Phase 1'|'todo'|'[]'|'[]'|NULL|NULL|NULL|NULL|'t1'|'Store landed'|NULL|NULL
'b1'|2|'Phase 2'|'todo'|'[]'|'[]'|NULL|NULL|NULL|NULL|'t1'|'Tools landed'|NULL|NULL
'b1'|3|'Phase 3'|'todo'|'[]'|'[]'|NULL|NULL|NULL|NULL|'t1'|NULL|NULL|NULL
'b2'|1|'Phase 1'|'todo'|'[]'|'[]'|NULL|NULL|NULL|NULL|'t1'|NULL|NULL|NULL
table posts
3|'b1'|1|'job'|'j2'|'prompt'|'body 3'|'t3'
7|'b1'|1|'job'|'j2'|'note'|'body 7'|'t7'
12|'b1'|NULL|'job'|'j2'|'journal'|'body 12'|'t12'
20|'b2'|1|'job'|'j2'|'decision'|'body 20'|'t20'
table projects
'p1'|'/repo'|'now'
table pulls
table questions
20|'j1'|10|'proceed?'|'open'|NULL|'now'|NULL
table session_routes
table target_health
table workspaces
"####;

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use rusqlite::Connection;

    use super::super::StoreError;
    use super::super::schema::testing::*;
    use super::super::schema::{SCHEMA_VERSION, V9_FIXTURE, initialize};
    use super::*;

    fn states(connection: &Connection) -> Vec<String> {
        rows(connection, &["id", "state_json"], "boards ORDER BY id")
    }

    fn v8(path: &Path) {
        load_fixture(path, V8_FIXTURE);
        assert_eq!(user_version(path), 8);
    }

    #[test]
    fn v8_database_migrates_to_v12_like_python_keeping_rows_and_moving_debt_and_summaries_into_rows()
     {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        v8(&path);
        let before = digest(&path);
        let (posts, mentions, jobs, phases) = {
            let connection = Connection::open(&path).unwrap();
            (
                rows(
                    &connection,
                    &[
                        "id",
                        "board_id",
                        "phase",
                        "author_kind",
                        "author_job_id",
                        "kind",
                        "body",
                        "created_at",
                    ],
                    "posts ORDER BY id",
                ),
                rows(
                    &connection,
                    &["post_id", "target"],
                    "mentions ORDER BY post_id, target",
                ),
                rows(
                    &connection,
                    &["id", "project_id", "agent", "state", "plan_json"],
                    "jobs ORDER BY id",
                ),
                rows(
                    &connection,
                    &["board_id", "number", "title", "status", "updated_at"],
                    "phases ORDER BY board_id, number",
                ),
            )
        };
        initialize(&path).unwrap();
        assert_eq!(digest(&dir.path().join("refract.db.8.bak")), before);
        for version in [9, 10, 11] {
            assert!(
                dir.path()
                    .join(format!("refract.db.{version}.bak"))
                    .exists()
            );
        }
        let connection = Connection::open(&path).unwrap();
        assert_eq!(count(&connection, "PRAGMA user_version"), SCHEMA_VERSION);
        assert_eq!(
            rows(
                &connection,
                &[
                    "id",
                    "board_id",
                    "phase",
                    "author_kind",
                    "author_job_id",
                    "kind",
                    "body",
                    "created_at"
                ],
                "posts ORDER BY id"
            ),
            posts
        );
        assert_eq!(
            rows(
                &connection,
                &["post_id", "target"],
                "mentions ORDER BY post_id, target"
            ),
            mentions
        );
        assert_eq!(
            rows(
                &connection,
                &["id", "project_id", "agent", "state", "plan_json"],
                "jobs ORDER BY id"
            ),
            jobs
        );
        assert_eq!(
            rows(
                &connection,
                &["board_id", "number", "title", "status", "updated_at"],
                "phases ORDER BY board_id, number"
            ),
            phases
        );
        assert_eq!(
            rows(
                &connection,
                &["owner", "workspace_root", "session_key"],
                "jobs ORDER BY id"
            ),
            ["'daemon'|NULL|NULL", "'daemon'|NULL|NULL"]
        );
        assert_eq!(
            rows(
                &connection,
                &[
                    "board_id",
                    "number",
                    "summary",
                    "spec_status",
                    "quality_status"
                ],
                "phases ORDER BY board_id, number"
            ),
            [
                "'b1'|1|'Store landed'|NULL|NULL",
                "'b1'|2|'Tools landed'|NULL|NULL",
                "'b1'|3|NULL|NULL|NULL",
                "'b2'|1|NULL|NULL|NULL"
            ]
        );
        assert_eq!(
            rows(
                &connection,
                &["id", "board_id", "phase", "item", "owner"],
                "board_debt ORDER BY id"
            ),
            [
                "1|'b1'|1|'Add an index'|'user'",
                "2|'b1'|3|'Document it'|'coordinator'"
            ]
        );
        assert_eq!(
            count(
                &connection,
                "SELECT COUNT(*) FROM board_debt WHERE created_at = ''"
            ),
            0
        );
        assert_eq!(
            states(&connection),
            [
                r#"'b1'|'{"current_phase": 2, "next_action": "review phase 2"}'"#,
                r#"'b2'|'{"next_action": "idle"}'"#
            ]
        );
        assert_eq!(foreign_key_violations(&connection).unwrap(), 0);
        assert_eq!(dump_state(&path), V8_EXPECTED);
        // The rebuilt posts table keeps appending after the highest ID, and the new index is live.
        connection
            .execute_batch("INSERT INTO posts(board_id, author_kind, author_job_id, kind, body, created_at) VALUES ('b1', 'job', 'j2', 'result', 'done', 't')")
            .unwrap();
        assert_eq!(count(&connection, "SELECT MAX(id) FROM posts"), 21);
        assert_rejected(
            &connection,
            "INSERT INTO posts(board_id, author_kind, author_job_id, kind, body, created_at) VALUES ('b1', 'job', 'j2', 'result', 'again', 't')",
            "UNIQUE",
        );
    }

    #[test]
    fn migrate_v8_to_v9_alone_gives_the_python_v9_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        v8(&path);
        migrate_v8_to_v9(&path).unwrap();
        assert_eq!(user_version(&path), 9);
        let python = dir.path().join("python-v9.db");
        load_fixture(&python, V9_FIXTURE);
        assert_eq!(dump_state(&path), dump_state(&python));
    }

    #[test]
    fn v8_migration_of_a_database_without_debt_keys_leaves_state_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        v8(&path);
        Connection::open(&path)
            .unwrap()
            .execute_batch("UPDATE boards SET state_json = '{}' WHERE id = 'b1'")
            .unwrap();
        initialize(&path).unwrap();
        let connection = Connection::open(&path).unwrap();
        assert_eq!(
            states(&connection),
            [r#"'b1'|'{}'"#, r#"'b2'|'{"next_action": "idle"}'"#]
        );
        assert_eq!(count(&connection, "SELECT COUNT(*) FROM board_debt"), 0);
    }

    #[test]
    fn v8_migration_with_a_bad_state_entry_rolls_back_everything_and_names_the_backup() {
        let cases = [
            (
                r#"{"debt": [{"phase": 9, "item": "Lost", "owner": "user"}]}"#,
                "unknown phase: 9",
            ),
            (r#"{"debt": ["not an object"]}"#, "unknown phase: None"),
            (
                r#"{"debt": [{"phase": 1, "item": "", "owner": "user"}]}"#,
                "for phase 1 without item and owner text",
            ),
            (r#"{"debt": "not a list"}"#, "state 'debt' is not a list"),
            (
                r#"{"completed_phases": [{"phase": 9, "summary": "Lost"}]}"#,
                "unknown phase: 9",
            ),
            (
                r#"{"completed_phases": [{"phase": 1}]}"#,
                "for phase 1 without summary text",
            ),
            (r#"[1]"#, "state that is not an object"),
        ];
        for (bad_state, reason) in cases {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("refract.db");
            v8(&path);
            let connection = Connection::open(&path).unwrap();
            connection
                .execute(
                    "UPDATE boards SET state_json = ?1 WHERE id = 'b2'",
                    [bad_state],
                )
                .unwrap();
            let original = states(&connection);
            drop(connection);
            let before = digest(&path);
            let error = initialize(&path).unwrap_err();
            let message = error.to_string();
            assert!(matches!(error, StoreError::Migration { .. }), "{message}");
            assert!(message.contains("refract.db.8.bak"), "{message}");
            assert!(
                message.starts_with("Database migration from v8 to v9 failed; backup at "),
                "{message}"
            );
            assert!(message.contains(reason), "{reason} in {message}");
            assert_eq!(digest(&path), before, "{bad_state}");
            assert!(dir.path().join("refract.db.8.bak").exists());
            assert_eq!(user_version(&path), 8);
            let connection = Connection::open(&path).unwrap();
            assert!(!tables(&connection).contains("board_debt"));
            assert_eq!(
                count(
                    &connection,
                    "SELECT COUNT(*) FROM pragma_table_info('jobs') WHERE name = 'owner'"
                ),
                0
            );
            assert_eq!(states(&connection), original);
            assert!(fs::metadata(&path).is_ok());
        }
    }

    #[test]
    fn v8_migration_of_an_unparsable_state_fails_without_a_reason_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        v8(&path);
        Connection::open(&path)
            .unwrap()
            .execute_batch("UPDATE boards SET state_json = 'not json' WHERE id = 'b2'")
            .unwrap();
        let error = initialize(&path).unwrap_err();
        assert!(error.to_string().ends_with(".8.bak"), "{error}");
        assert_eq!(user_version(&path), 8);
    }
}
