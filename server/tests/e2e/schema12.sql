-- Frozen DDL of Refract database schema version 12, from sqlite_master of a database that the Python server creates.
-- The e2e seed and the black-box harness use it so they need no refract import.

CREATE TABLE projects (
    id TEXT PRIMARY KEY,
    root TEXT NOT NULL UNIQUE,
    created_at TEXT NOT NULL
);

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
    dismissed INTEGER NOT NULL DEFAULT 0 CHECK (dismissed IN (0, 1)),
    board_id TEXT,
    phase INTEGER,
    owner TEXT NOT NULL DEFAULT 'daemon' CHECK (owner IN ('daemon', 'host')),
    workspace_root TEXT,
    session_key TEXT
);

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
    reasoning TEXT NOT NULL DEFAULT '',
    new_session INTEGER CHECK (new_session IS NULL OR new_session IN (0, 1)),
    backend_session_id TEXT,
    UNIQUE (job_id, seq)
);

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

CREATE TABLE session_routes (
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    session TEXT NOT NULL,
    agent TEXT NOT NULL,
    sticky_target TEXT NOT NULL DEFAULT '',
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_id, session, agent)
);

CREATE TABLE backend_sessions (
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    session TEXT NOT NULL,
    agent TEXT NOT NULL,
    target_key TEXT NOT NULL,
    backend_session_id TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_id, session, agent, target_key)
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
);

CREATE TABLE posts (
    id INTEGER PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER,
    author_kind TEXT NOT NULL CHECK (author_kind IN ('coordinator', 'job', 'user')),
    author_job_id TEXT,
    kind TEXT NOT NULL CHECK (kind IN ('prompt', 'note', 'journal', 'review', 'message', 'decision', 'result', 'question', 'answer', 'handoff')),
    body TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE mentions (
    post_id INTEGER NOT NULL REFERENCES posts(id) ON DELETE CASCADE,
    target TEXT NOT NULL,
    PRIMARY KEY (post_id, target)
);

CREATE TABLE board_reads (
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    reader TEXT NOT NULL,
    last_post_id INTEGER NOT NULL DEFAULT 0 CHECK (last_post_id >= 0),
    PRIMARY KEY (board_id, reader)
);

CREATE TABLE claims (
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER NOT NULL,
    path TEXT NOT NULL,
    path_key TEXT NOT NULL,
    PRIMARY KEY (board_id, phase, path_key)
);

CREATE TABLE checkpoints (
    id TEXT PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER,
    label TEXT NOT NULL,
    manifest_sha TEXT NOT NULL,
    files INTEGER NOT NULL CHECK (files >= 0),
    bytes INTEGER NOT NULL CHECK (bytes >= 0),
    created_at TEXT NOT NULL,
    source TEXT NOT NULL DEFAULT 'checkout' CHECK (source IN ('checkout', 'workspace')),
    paths TEXT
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
);

CREATE TABLE pulls (
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    consumer_phase INTEGER NOT NULL,
    producer_phase INTEGER NOT NULL,
    checkpoint_id TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (board_id, consumer_phase, producer_phase),
    FOREIGN KEY (board_id, consumer_phase) REFERENCES phases(board_id, number) ON DELETE CASCADE,
    FOREIGN KEY (board_id, producer_phase) REFERENCES phases(board_id, number) ON DELETE CASCADE
);

CREATE INDEX posts_board_idx ON posts(board_id, id);

CREATE UNIQUE INDEX posts_result_job_idx ON posts(author_job_id) WHERE kind = 'result';

CREATE INDEX mentions_target_idx ON mentions(target);

CREATE INDEX claims_path_idx ON claims(path_key);

CREATE INDEX checkpoints_board_idx ON checkpoints(board_id, created_at);

CREATE INDEX board_debt_board_idx ON board_debt(board_id, id);

PRAGMA user_version = 12;
