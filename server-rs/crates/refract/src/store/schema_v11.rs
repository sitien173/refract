//! Port of `server/src/refract/store/schema_v11.py`: the schema v11 migration with workspaces, pulls, `jobs.workspace_root`, `checkpoints.source` and `paths`, and the new post and phase checks.

use std::path::Path;

use super::StoreError;
use super::board_schema::{
    CHECKPOINT_PATHS_COLUMN, CHECKPOINT_SOURCE_COLUMN, JOB_WORKSPACE_ROOT_COLUMN, PHASES_DDL,
    POSTS_DDL_V11, POSTS_INDEX_DDL, PULLS_DDL, WORKSPACES_DDL,
};
use super::schema::{StepError, migrate_in_place};
use super::schema_v9::foreign_key_violations;

const PHASE_COLUMNS: &str = "board_id, number, title, status, files_json, depends_json, base_checkpoint, impl_checkpoint, \
impl_job, review_job, updated_at, summary, spec_status, quality_status";
const POST_COLUMNS: &str =
    "id, board_id, phase, author_kind, author_job_id, kind, body, created_at";

/// Back up a v10 database to `<name>.10.bak*` and migrate it to v11 in one transaction.
///
/// `phases` and `posts` are rebuilt through temporary tables so their CHECK constraints accept `waiting`, `accepted`,
/// and `handoff`. Neither table is renamed, because a rename rewrites foreign key text in `mentions` and `board_debt`.
/// Foreign keys stay off for the transaction so the drops delete no child rows, and `foreign_key_check` runs before the
/// commit.
pub(crate) fn migrate_v10_to_v11(path: &Path) -> Result<(), StoreError> {
    migrate_in_place(path, 10, |connection| {
        connection.execute_batch(&format!(
            "ALTER TABLE jobs ADD COLUMN {JOB_WORKSPACE_ROOT_COLUMN}"
        ))?;
        connection.execute_batch(&format!(
            "ALTER TABLE checkpoints ADD COLUMN {}",
            *CHECKPOINT_SOURCE_COLUMN
        ))?;
        connection.execute_batch(&format!(
            "ALTER TABLE checkpoints ADD COLUMN {CHECKPOINT_PATHS_COLUMN}"
        ))?;
        connection.execute_batch(&format!(
            "CREATE TEMP TABLE phases_v10 AS SELECT {PHASE_COLUMNS} FROM phases"
        ))?;
        connection.execute_batch("DROP TABLE phases")?;
        connection.execute_batch(&PHASES_DDL)?;
        connection.execute_batch(&format!(
            "INSERT INTO phases({PHASE_COLUMNS}) SELECT {PHASE_COLUMNS} FROM phases_v10 ORDER BY board_id, number"
        ))?;
        connection.execute_batch("DROP TABLE phases_v10")?;
        connection.execute_batch(&format!(
            "CREATE TEMP TABLE posts_v10 AS SELECT {POST_COLUMNS} FROM posts"
        ))?;
        connection.execute_batch("DROP TABLE posts")?;
        connection.execute_batch(&POSTS_DDL_V11)?;
        connection.execute_batch(&format!(
            "INSERT INTO posts({POST_COLUMNS}) SELECT {POST_COLUMNS} FROM posts_v10 ORDER BY id"
        ))?;
        connection.execute_batch("DROP TABLE posts_v10")?;
        for statement in POSTS_INDEX_DDL
            .iter()
            .copied()
            .chain([&*WORKSPACES_DDL as &str, PULLS_DDL])
        {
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

#[cfg(test)]
pub(crate) const V10_FIXTURE: &str = r####"CREATE TABLE attempts (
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
    );
INSERT INTO "attempts" VALUES(10,'j1',1,'initial','t1','claude','m1','failed',NULL,0,'now',NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,'high',NULL,NULL);
INSERT INTO "attempts" VALUES(11,'j1',2,'resume','t1','claude','m1','failed',NULL,0,'now',NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,'',NULL,NULL);
CREATE TABLE backend_sessions (
        project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        session TEXT NOT NULL,
        agent TEXT NOT NULL,
        target_key TEXT NOT NULL,
        backend_session_id TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        PRIMARY KEY (project_id, session, agent, target_key)
    );
CREATE TABLE board_debt (
    id INTEGER PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER NOT NULL,
    item TEXT NOT NULL,
    owner TEXT NOT NULL,
    created_at TEXT NOT NULL,
    FOREIGN KEY (board_id, phase) REFERENCES phases(board_id, number) ON DELETE CASCADE
);
INSERT INTO "board_debt" VALUES(1,'b1',1,'Add an index','user','2026-12-24T09:08:59.026093+00:00');
INSERT INTO "board_debt" VALUES(2,'b1',3,'Document it','coordinator','2026-12-24T09:08:59.026093+00:00');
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
INSERT INTO "boards" VALUES('b1','p1','plan','ACTIVE',4,'{"current_phase": 2, "next_action": "review phase 2"}','t0','t1');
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
    , board_id TEXT, phase INTEGER, owner TEXT NOT NULL DEFAULT 'daemon' CHECK (owner IN ('daemon', 'host')));
INSERT INTO "jobs" VALUES('j1','p1','worker','default','','s1',0,'','do work','failed',NULL,'','',NULL,0,0,NULL,'{"profile": "default", "agent": "worker", "selection": {"targets": ["t1"]}, "targets": []}','now',NULL,NULL,'now',1,NULL,NULL,'daemon');
INSERT INTO "jobs" VALUES('j2','p1','worker','default','','s1',0,'','work','succeeded',NULL,'','',NULL,0,0,NULL,'{}','now',NULL,NULL,'now',0,'b1',1,'daemon');
CREATE TABLE mentions (
    post_id INTEGER NOT NULL REFERENCES posts(id) ON DELETE CASCADE,
    target TEXT NOT NULL,
    PRIMARY KEY (post_id, target)
);
INSERT INTO "mentions" VALUES(7,'phase:2');
INSERT INTO "mentions" VALUES(7,'role:review');
INSERT INTO "mentions" VALUES(12,'all');
INSERT INTO "mentions" VALUES(20,'job:j2');
INSERT INTO "mentions" VALUES(25,'role:coordinator');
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
    updated_at TEXT NOT NULL, summary TEXT, spec_status TEXT CHECK (spec_status IS NULL OR spec_status IN ('PASS', 'PASS_WITH_DEBT', 'FAIL')), quality_status TEXT CHECK (quality_status IS NULL OR quality_status IN ('PASS', 'PASS_WITH_DEBT', 'FAIL')),
    PRIMARY KEY (board_id, number)
);
INSERT INTO "phases" VALUES('b1',1,'Phase 1','todo','[]','[]',NULL,NULL,NULL,NULL,'t1','Store landed',NULL,NULL);
INSERT INTO "phases" VALUES('b1',2,'Phase 2','todo','[]','[]',NULL,NULL,NULL,NULL,'t1','Tools landed',NULL,NULL);
INSERT INTO "phases" VALUES('b1',3,'Phase 3','todo','[]','[]',NULL,NULL,NULL,NULL,'t1',NULL,NULL,NULL);
INSERT INTO "phases" VALUES('b2',1,'Phase 1','todo','[]','[]',NULL,NULL,NULL,NULL,'t1',NULL,NULL,NULL);
CREATE TABLE posts (
    id INTEGER PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER,
    author_kind TEXT NOT NULL CHECK (author_kind IN ('coordinator', 'job', 'user')),
    author_job_id TEXT,
    kind TEXT NOT NULL CHECK (kind IN ('prompt', 'note', 'journal', 'review', 'message', 'decision', 'result', 'question', 'answer')),
    body TEXT NOT NULL,
    created_at TEXT NOT NULL
);
INSERT INTO "posts" VALUES(3,'b1',1,'job','j2','prompt','body 3','t3');
INSERT INTO "posts" VALUES(7,'b1',1,'job','j2','note','body 7','t7');
INSERT INTO "posts" VALUES(12,'b1',NULL,'job','j2','journal','body 12','t12');
INSERT INTO "posts" VALUES(20,'b2',1,'job','j2','decision','body 20','t20');
INSERT INTO "posts" VALUES(25,'b1',1,'job','j2','result','done','t25');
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
CREATE INDEX mentions_target_idx ON mentions(target);
CREATE INDEX claims_path_idx ON claims(path_key);
CREATE INDEX checkpoints_board_idx ON checkpoints(board_id, created_at);
CREATE INDEX posts_board_idx ON posts(board_id, id);
CREATE UNIQUE INDEX posts_result_job_idx ON posts(author_job_id) WHERE kind = 'result';
CREATE INDEX board_debt_board_idx ON board_debt(board_id, id);
PRAGMA user_version = 10;
"####;

#[cfg(test)]
pub(crate) const V10_EXPECTED: &str = r####"user_version=12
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
25|'role:coordinator'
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
25|'b1'|1|'job'|'j2'|'result'|'done'|'t25'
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
    use rusqlite::Connection;

    use super::super::StoreError;
    use super::super::schema::testing::*;
    use super::super::schema::{SCHEMA_VERSION, initialize};
    use super::*;

    fn v10(path: &Path) {
        load_fixture(path, V10_FIXTURE);
        assert_eq!(user_version(path), 10);
    }

    #[test]
    fn v10_database_migrates_through_v11_to_v12_like_python_with_a_backup_and_every_row() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        v10(&path);
        let before = digest(&path);
        let (jobs, posts, mentions, debt, phases) = {
            let connection = Connection::open(&path).unwrap();
            (
                rows(
                    &connection,
                    &["id", "state", "plan_json"],
                    "jobs ORDER BY id",
                ),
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
                    &["id", "board_id", "phase", "item", "owner", "created_at"],
                    "board_debt ORDER BY id",
                ),
                rows(
                    &connection,
                    &[
                        "board_id",
                        "number",
                        "title",
                        "status",
                        "summary",
                        "spec_status",
                        "quality_status",
                    ],
                    "phases ORDER BY board_id, number",
                ),
            )
        };
        initialize(&path).unwrap();
        assert_eq!(digest(&dir.path().join("refract.db.10.bak")), before);
        assert!(dir.path().join("refract.db.11.bak").exists());
        assert_eq!(user_version(&path), SCHEMA_VERSION);
        let connection = Connection::open(&path).unwrap();
        assert_eq!(
            rows(
                &connection,
                &["id", "state", "plan_json"],
                "jobs ORDER BY id"
            ),
            jobs
        );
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
                &["id", "board_id", "phase", "item", "owner", "created_at"],
                "board_debt ORDER BY id"
            ),
            debt
        );
        assert_eq!(
            rows(
                &connection,
                &[
                    "board_id",
                    "number",
                    "title",
                    "status",
                    "summary",
                    "spec_status",
                    "quality_status"
                ],
                "phases ORDER BY board_id, number"
            ),
            phases
        );
        assert_eq!(
            rows(
                &connection,
                &["workspace_root", "session_key"],
                "jobs ORDER BY id"
            ),
            ["NULL|NULL", "NULL|NULL"]
        );
        assert_eq!(foreign_key_violations(&connection).unwrap(), 0);
        drop(connection);
        assert_eq!(dump_state(&path), V10_EXPECTED);
        assert_matches_fresh_schema(&path);
    }

    #[test]
    fn migrate_v10_to_v11_alone_adds_the_v11_tables_columns_and_checks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        v10(&path);
        migrate_v10_to_v11(&path).unwrap();
        assert_eq!(user_version(&path), 11);
        let connection = Connection::open(&path).unwrap();
        connection.execute_batch("PRAGMA foreign_keys=ON").unwrap();
        assert!(tables(&connection).contains("workspaces"));
        assert!(tables(&connection).contains("pulls"));
        assert_eq!(
            rows(&connection, &["source", "paths"], "checkpoints"),
            ["'checkout'|NULL"]
        );
        connection
            .execute_batch("INSERT INTO posts(board_id, phase, author_kind, author_job_id, kind, body, created_at) VALUES ('b1', 1, 'job', 'j2', 'handoff', 'h', 't')")
            .unwrap();
        connection
            .execute_batch(
                "UPDATE phases SET status = 'waiting' WHERE board_id = 'b1' AND number = 1",
            )
            .unwrap();
        // The rebuilt tables keep their foreign keys: deleting a board still cascades to debt, posts, and mentions.
        connection
            .execute_batch("DELETE FROM boards WHERE id = 'b1'")
            .unwrap();
        assert_eq!(count(&connection, "SELECT COUNT(*) FROM board_debt"), 0);
        assert_eq!(
            count(
                &connection,
                "SELECT COUNT(*) FROM mentions WHERE post_id IN (3, 7, 12, 25)"
            ),
            0
        );
    }

    #[test]
    fn v10_migration_failure_rolls_back_in_one_transaction_and_names_the_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        v10(&path);
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch(
                "PRAGMA ignore_check_constraints = ON;
                 INSERT INTO posts(id, board_id, phase, author_kind, author_job_id, kind, body, created_at) VALUES (99, 'b1', 1, 'job', 'j2', 'bogus', 'bad', 't99')",
            )
            .unwrap();
        drop(connection);
        let before = digest(&path);
        let error = initialize(&path).unwrap_err();
        assert!(matches!(error, StoreError::Migration { .. }));
        assert!(error.to_string().contains("refract.db.10.bak"), "{error}");
        assert!(
            error
                .to_string()
                .starts_with("Database migration from v10 to v11 failed; backup at "),
            "{error}"
        );
        assert_eq!(digest(&path), before);
        assert!(dir.path().join("refract.db.10.bak").exists());
        assert_eq!(user_version(&path), 10);
        let connection = Connection::open(&path).unwrap();
        assert!(!tables(&connection).contains("workspaces"));
        assert!(!tables(&connection).contains("pulls"));
        assert_eq!(
            count(
                &connection,
                "SELECT COUNT(*) FROM pragma_table_info('jobs') WHERE name = 'workspace_root'"
            ),
            0
        );
        assert_eq!(
            count(
                &connection,
                "SELECT COUNT(*) FROM pragma_table_info('checkpoints') WHERE name IN ('source', 'paths')"
            ),
            0
        );
        assert_eq!(count(&connection, "SELECT COUNT(*) FROM posts"), 6);
        assert_eq!(count(&connection, "SELECT COUNT(*) FROM mentions"), 5);
        assert_eq!(count(&connection, "SELECT COUNT(*) FROM board_debt"), 2);
    }
}
