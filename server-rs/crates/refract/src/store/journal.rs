//! Port of `server/src/refract/store/journal.py`: post headers and the phase journal, read from stored board data only.

use rusqlite::Connection;
use serde_json::{Map, Value};

use super::attempts::TOKEN_COLUMNS;
use super::board_views::{PhaseView, PostView};
use super::boards::{self, PostQuery};
use super::job_titles::{TITLE_COLUMNS, TITLE_JOINS, with_title};
use super::{Database, Row, StoreError, py_splitlines, py_strip, query_rows, utf8_prefix};

pub const FIRST_LINE_BYTES: usize = 160;
const PAGE: i64 = 500;
const LAST_ATTEMPT: &str =
    "SELECT a2.id FROM attempts a2 WHERE a2.job_id = j.id ORDER BY a2.seq DESC LIMIT 1";
const LAST_SESSION: &str = "SELECT a3.backend_session_id FROM attempts a3 WHERE a3.job_id = j.id AND a3.backend_session_id IS NOT NULL \
ORDER BY a3.seq DESC LIMIT 1";

/// The first non-empty line of `body`, cut to at most `FIRST_LINE_BYTES` UTF-8 bytes on a character boundary.
pub fn first_line(body: &str) -> String {
    for line in py_splitlines(body) {
        let text = py_strip(line);
        if !text.is_empty() {
            let bytes = text.as_bytes();
            return utf8_prefix(&bytes[..bytes.len().min(FIRST_LINE_BYTES)]).to_owned();
        }
    }
    String::new()
}

/// A post without its body: identity, author, mentions, size in UTF-8 bytes, and the first line.
pub fn post_header(post: &PostView) -> Row {
    let mut header = Row::new();
    header.insert("id".into(), Value::from(post.id));
    header.insert("phase".into(), post.phase.map_or(Value::Null, Value::from));
    header.insert("kind".into(), Value::from(post.kind.clone()));
    header.insert("author_kind".into(), Value::from(post.author_kind.clone()));
    header.insert(
        "author_job_id".into(),
        post.author_job_id.clone().map_or(Value::Null, Value::from),
    );
    header.insert(
        "mentions".into(),
        Value::Array(post.mentions.iter().cloned().map(Value::from).collect()),
    );
    header.insert("created_at".into(), Value::from(post.created_at.clone()));
    header.insert("size_bytes".into(), Value::from(post.body.len()));
    header.insert("first_line".into(), Value::from(first_line(&post.body)));
    header
}

fn invalid(message: String, next_action: &str) -> StoreError {
    StoreError::invalid(message, next_action)
}

fn strings(items: &[String]) -> Value {
    Value::Array(items.iter().cloned().map(Value::from).collect())
}

fn optional(value: &Option<String>) -> Value {
    value.clone().map_or(Value::Null, Value::from)
}

fn phase_row(row: &PhaseView, claims: &[String]) -> Row {
    let mut out = Row::new();
    out.insert("number".into(), Value::from(row.number));
    out.insert("title".into(), Value::from(row.title.clone()));
    out.insert("status".into(), Value::from(row.status.clone()));
    out.insert("summary".into(), optional(&row.summary));
    out.insert("spec_status".into(), optional(&row.spec_status));
    out.insert("quality_status".into(), optional(&row.quality_status));
    out.insert("base_checkpoint".into(), optional(&row.base_checkpoint));
    out.insert("impl_checkpoint".into(), optional(&row.impl_checkpoint));
    out.insert("impl_job".into(), optional(&row.impl_job));
    out.insert("review_job".into(), optional(&row.review_job));
    out.insert("files".into(), strings(&row.files));
    out.insert(
        "depends_on".into(),
        Value::Array(row.depends_on.iter().copied().map(Value::from).collect()),
    );
    out.insert("claims".into(), strings(claims));
    out.insert("updated_at".into(), Value::from(row.updated_at.clone()));
    out
}

fn phase_jobs(conn: &Connection, board_id: &str, phase: i64) -> Result<Vec<Value>, StoreError> {
    let token_columns = TOKEN_COLUMNS
        .iter()
        .map(|(key, column)| format!("a.{column} AS {key}"))
        .collect::<Vec<_>>()
        .join(", ");
    // rowid keeps insert order when a coarse clock gives two jobs the same created_at.
    let sql = format!(
        "SELECT j.id, j.agent, j.state, j.started_at, j.finished_at, a.target, a.model, {token_columns} \
         FROM jobs j LEFT JOIN attempts a ON a.id = ({LAST_ATTEMPT}) \
         WHERE j.board_id=?1 AND j.phase=?2 ORDER BY j.created_at, j.rowid"
    );
    let rows = query_rows(conn, &sql, rusqlite::params![board_id, phase])?;
    Ok(rows
        .iter()
        .map(|row| {
            let mut job = Map::new();
            for key in [
                "id",
                "agent",
                "state",
                "target",
                "model",
                "started_at",
                "finished_at",
            ] {
                job.insert(key.to_owned(), row.get(key).cloned().unwrap_or(Value::Null));
            }
            let mut tokens = Map::new();
            for (key, _) in TOKEN_COLUMNS {
                tokens.insert(key.to_owned(), row.get(key).cloned().unwrap_or(Value::Null));
            }
            job.insert("tokens".to_owned(), Value::Object(tokens));
            Value::Object(job)
        })
        .collect())
}

fn post_headers(conn: &Connection, board_id: &str, phase: i64) -> Result<Vec<Value>, StoreError> {
    let mut headers = Vec::new();
    let mut after = 0;
    loop {
        let page = boards::sync::list_posts(
            conn,
            board_id,
            &PostQuery {
                phase: Some(phase),
                after,
                limit: PAGE,
                ..PostQuery::default()
            },
        )?;
        let Some(last) = page.last() else {
            return Ok(headers);
        };
        after = last.id;
        headers.extend(page.iter().map(|post| Value::Object(post_header(post))));
    }
}

/// The connection-level functions. They join the transaction of the caller.
pub mod sync {
    use super::*;

    /// The posts of the board with these IDs, in ID order. An ID that is not on the board is left out.
    pub fn posts_by_id(
        conn: &Connection,
        board_id: &str,
        ids: &[i64],
    ) -> Result<Vec<PostView>, StoreError> {
        let mut sorted = ids.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        let mut found = Vec::new();
        for post_id in sorted {
            let page = boards::sync::list_posts(
                conn,
                board_id,
                &PostQuery {
                    after: post_id - 1,
                    limit: 1,
                    ..PostQuery::default()
                },
            )?;
            if let Some(post) = page.into_iter().next().filter(|post| post.id == post_id) {
                found.push(post);
            }
        }
        Ok(found)
    }

    /// Each job bound to the board in creation order, with its phase and title. Target and model come from its last
    /// attempt, and `backend_session_id` from its newest attempt that recorded a worker CLI session.
    pub fn board_jobs(conn: &Connection, board_id: &str) -> Result<Vec<Row>, StoreError> {
        let sql = format!(
            "SELECT j.id, j.phase, j.agent, j.state, j.failure_kind, j.created_at, j.started_at, j.finished_at, j.updated_at, \
             a.target, a.model, ({LAST_SESSION}) AS backend_session_id, {TITLE_COLUMNS} \
             FROM jobs j LEFT JOIN attempts a ON a.id = ({LAST_ATTEMPT}){TITLE_JOINS} \
             WHERE j.board_id=?1 ORDER BY j.created_at, j.rowid"
        );
        Ok(query_rows(conn, &sql, [board_id])?
            .into_iter()
            .map(with_title)
            .collect())
    }

    /// The phase row, each job of the phase, and the phase post headers in ID order. No value is derived or invented.
    pub fn phase_journal(conn: &Connection, board_id: &str, phase: i64) -> Result<Row, StoreError> {
        let Some(board) = boards::sync::get_by_id(conn, board_id)? else {
            return Err(invalid(
                "Board does not exist.".to_owned(),
                "List boards with board_read.",
            ));
        };
        let Some(row) = board.phases.iter().find(|item| item.number == phase) else {
            return Err(invalid(
                format!("Phase {phase} does not exist on this board."),
                "Pass a phase number from board_read.",
            ));
        };
        let claims = board.claims.get(&phase).cloned().unwrap_or_default();
        let mut journal = Row::new();
        journal.insert("phase".into(), Value::Object(phase_row(row, &claims)));
        journal.insert(
            "jobs".into(),
            Value::Array(phase_jobs(conn, board_id, phase)?),
        );
        journal.insert(
            "posts".into(),
            Value::Array(post_headers(conn, board_id, phase)?),
        );
        Ok(journal)
    }
}

pub async fn posts_by_id(
    db: &Database,
    board_id: &str,
    ids: Vec<i64>,
) -> Result<Vec<PostView>, StoreError> {
    let board_id = board_id.to_owned();
    super::read(db, move |conn| sync::posts_by_id(conn, &board_id, &ids)).await
}

pub async fn board_jobs(db: &Database, board_id: &str) -> Result<Vec<Row>, StoreError> {
    let board_id = board_id.to_owned();
    super::read(db, move |conn| sync::board_jobs(conn, &board_id)).await
}

pub async fn phase_journal(db: &Database, board_id: &str, phase: i64) -> Result<Row, StoreError> {
    let board_id = board_id.to_owned();
    super::read(db, move |conn| sync::phase_journal(conn, &board_id, phase)).await
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use serde_json::json;

    use super::super::attempts::{self, Tokens};
    use super::super::boards::{NewCheckpoint, NewPost};
    use super::super::jobs::{self, FinishJob, NewHostJob, NewJob};
    use super::super::testing::{db_with_project, error_code};
    use super::super::{int_of, text_of};
    use crate::models::ErrorCode;

    use super::*;

    const PHASE_KEYS: [&str; 14] = [
        "number",
        "title",
        "status",
        "summary",
        "spec_status",
        "quality_status",
        "base_checkpoint",
        "impl_checkpoint",
        "impl_job",
        "review_job",
        "files",
        "depends_on",
        "claims",
        "updated_at",
    ];
    const JOB_KEYS: [&str; 8] = [
        "id",
        "agent",
        "state",
        "target",
        "model",
        "started_at",
        "finished_at",
        "tokens",
    ];
    const TOKEN_KEYS: [&str; 6] = [
        "context_used",
        "context_window",
        "input",
        "output",
        "cache_read",
        "cache_write",
    ];
    const HEADER_KEYS: [&str; 9] = [
        "id",
        "phase",
        "kind",
        "author_kind",
        "author_job_id",
        "mentions",
        "created_at",
        "size_bytes",
        "first_line",
    ];

    fn phases() -> Vec<Value> {
        vec![
            json!({"number": 1, "title": "Store", "files": ["src/store.py"], "depends_on": []}),
            json!({"number": 2, "title": "Tools", "files": ["src/tools/"], "depends_on": [1]}),
        ]
    }

    fn keys(map: &Map<String, Value>) -> BTreeSet<String> {
        map.keys().cloned().collect()
    }

    fn key_set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    fn object(value: &Value) -> &Map<String, Value> {
        value.as_object().unwrap()
    }

    fn board_job(job_id: &str, agent: &str, board_id: &str, phase: i64) -> NewJob {
        NewJob {
            job_id: job_id.to_owned(),
            project_id: "p".to_owned(),
            agent: agent.to_owned(),
            profile: "p".to_owned(),
            prompt: "x".to_owned(),
            plan_json: "{}".to_owned(),
            session: "s".to_owned(),
            board_id: Some(board_id.to_owned()),
            phase: Some(phase),
            ..NewJob::default()
        }
    }

    /// A started worker job of the board phase. With `finish` it has one succeeded attempt with all token counters.
    async fn external(db: &Database, board_id: &str, job_id: &str, phase: i64, finish: bool) {
        jobs::create(db, board_job(job_id, "worker", board_id, phase))
            .await
            .unwrap();
        assert!(jobs::start(db, job_id).await.unwrap());
        if finish {
            attempts::begin(db, job_id, "cc/sonnet", "initial")
                .await
                .unwrap();
            let tokens = Tokens {
                input: Some(10),
                output: Some(20),
                cache_read: Some(3),
                cache_write: Some(4),
                context_used: Some(30),
                context_window: Some(200),
            };
            let args = FinishJob {
                result: "reply".to_owned(),
                target: "cc/sonnet".to_owned(),
                model: "sonnet-4".to_owned(),
                tokens,
                ..FinishJob::default()
            };
            assert!(jobs::finish(db, job_id, "succeeded", args).await.unwrap());
        }
    }

    fn post(
        phase: Option<i64>,
        author_kind: &str,
        author_job_id: Option<&str>,
        kind: &str,
        body: &str,
        mentions: &[&str],
    ) -> NewPost {
        NewPost {
            phase,
            author_kind: author_kind.to_owned(),
            author_job_id: author_job_id.map(str::to_owned),
            kind: kind.to_owned(),
            body: body.to_owned(),
            mentions: mentions.iter().map(|item| (*item).to_owned()).collect(),
        }
    }

    #[tokio::test]
    async fn a_phase_journal_holds_the_stored_phase_row_with_claims_and_checkpoint_ids() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let board = db.create_board("p", "wave", phases()).await.unwrap();
        let checkpoint = |label: &str, sha: &str| NewCheckpoint {
            phase: Some(1),
            label: label.to_owned(),
            manifest_sha: sha.repeat(64),
            files: 1,
            bytes: 1,
            ..NewCheckpoint::default()
        };
        let base = db
            .add_checkpoint(&board.id, checkpoint("base", "a"))
            .await
            .unwrap();
        let worker = db
            .add_checkpoint(&board.id, checkpoint("candidate", "b"))
            .await
            .unwrap();
        let fields = json!({
            "status": "done", "summary": "Store landed", "spec_status": "PASS", "quality_status": "PASS_WITH_DEBT",
            "base_checkpoint": base.id, "impl_checkpoint": worker.id, "impl_job": "job-i", "review_job": "job-r",
        });
        db.update_phase(&board.id, 1, 1, fields.as_object().unwrap().clone())
            .await
            .unwrap();
        let claims = vec![
            (1, vec!["src/store.py".to_owned(), "src/db/".to_owned()]),
            (2, vec!["docs".to_owned()]),
        ];
        db.set_claims(&board.id, 2, claims, false).await.unwrap();

        let journal = db.phase_journal(&board.id, 1).await.unwrap();
        assert_eq!(keys(&journal), key_set(&["phase", "jobs", "posts"]));
        let phase = object(&journal["phase"]);
        assert_eq!(keys(phase), key_set(&PHASE_KEYS));
        assert_eq!(
            (
                &phase["number"],
                &phase["title"],
                &phase["status"],
                &phase["summary"]
            ),
            (
                &json!(1),
                &json!("Store"),
                &json!("done"),
                &json!("Store landed")
            )
        );
        assert_eq!(
            (&phase["spec_status"], &phase["quality_status"]),
            (&json!("PASS"), &json!("PASS_WITH_DEBT"))
        );
        assert_eq!(
            (&phase["base_checkpoint"], &phase["impl_checkpoint"]),
            (&json!(base.id), &json!(worker.id))
        );
        assert_eq!(
            (&phase["impl_job"], &phase["review_job"]),
            (&json!("job-i"), &json!("job-r"))
        );
        assert_eq!(
            (&phase["files"], &phase["depends_on"], &phase["claims"]),
            (
                &json!(["src/store.py"]),
                &json!([]),
                &json!(["src/db", "src/store.py"])
            )
        );
        let second = db.phase_journal(&board.id, 2).await.unwrap();
        assert_eq!(second["phase"]["claims"], json!(["docs"]));
        assert_eq!(second["phase"]["depends_on"], json!([1]));
        // The order of the keys is the order of the Python dict.
        let order: Vec<&str> = phase.keys().map(String::as_str).collect();
        assert_eq!(order, PHASE_KEYS);
    }

    #[tokio::test]
    async fn a_phase_journal_invents_no_status_for_a_phase_that_has_not_started() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let board = db.create_board("p", "wave", phases()).await.unwrap();
        let journal = db.phase_journal(&board.id, 2).await.unwrap();
        let phase = object(&journal["phase"]);
        assert_eq!(
            (
                &phase["status"],
                &phase["summary"],
                &phase["spec_status"],
                &phase["quality_status"]
            ),
            (&json!("todo"), &Value::Null, &Value::Null, &Value::Null)
        );
        for key in [
            "base_checkpoint",
            "impl_checkpoint",
            "impl_job",
            "review_job",
        ] {
            assert_eq!(phase[key], Value::Null, "{key}");
        }
        assert_eq!(
            (&journal["jobs"], &journal["posts"]),
            (&json!([]), &json!([]))
        );
    }

    #[tokio::test]
    async fn a_phase_journal_lists_jobs_with_the_same_created_at_in_insert_order() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let board = db.create_board("p", "wave", phases()).await.unwrap();
        for job_id in ["job-b", "job-a", "job-c"] {
            jobs::create(&db, board_job(job_id, "worker", &board.id, 1))
                .await
                .unwrap();
        }
        // A coarse clock gives every job the same created_at, and the IDs do not sort in insert order.
        super::super::testing::sql(
            &db,
            "UPDATE jobs SET created_at='2026-12-21T00:00:00.000000Z'",
        )
        .await;
        let journal = db.phase_journal(&board.id, 1).await.unwrap();
        let ids: Vec<&str> = journal["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|job| job["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["job-b", "job-a", "job-c"]);
        let listed = db.board_jobs(&board.id).await.unwrap();
        let ids: Vec<&str> = listed.iter().map(|job| text_of(job, "id")).collect();
        assert_eq!(ids, ["job-b", "job-a", "job-c"]);
    }

    #[tokio::test]
    async fn a_phase_journal_lists_each_job_of_the_phase_with_its_last_attempt() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let board = db.create_board("p", "wave", phases()).await.unwrap();
        let other = db.create_board("p", "other", phases()).await.unwrap();
        external(&db, &board.id, "job-ext", 1, true).await;
        jobs::create(&db, board_job("job-queued", "review", &board.id, 1))
            .await
            .unwrap();
        let host = NewHostJob {
            job_id: "job-host".to_owned(),
            project_id: "p".to_owned(),
            agent: "worker".to_owned(),
            profile: "host".to_owned(),
            prompt: "x".to_owned(),
            plan_json: "{}".to_owned(),
            session: "s".to_owned(),
            board_id: board.id.clone(),
            phase: 1,
        };
        jobs::create_host(&db, host).await.unwrap();
        attempts::begin_host(&db, "job-host", "sonnet")
            .await
            .unwrap();
        assert!(
            jobs::finish_host(&db, "job-host", "failed", "", "stopped")
                .await
                .unwrap()
        );
        external(&db, &board.id, "job-phase-two", 2, true).await;
        external(&db, &other.id, "job-other-board", 1, true).await;
        super::super::testing::add_job(&db, "job-no-board").await;

        let journal = db.phase_journal(&board.id, 1).await.unwrap();
        let listed = journal["jobs"].as_array().unwrap();
        let ids: Vec<&str> = listed
            .iter()
            .map(|job| job["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["job-ext", "job-queued", "job-host"]);
        for job in listed {
            assert_eq!(keys(object(job)), key_set(&JOB_KEYS));
            assert_eq!(keys(object(&job["tokens"])), key_set(&TOKEN_KEYS));
        }
        let (external, queued, host) = (&listed[0], &listed[1], &listed[2]);
        assert_eq!(
            (
                &external["agent"],
                &external["state"],
                &external["target"],
                &external["model"]
            ),
            (
                &json!("worker"),
                &json!("succeeded"),
                &json!("cc/sonnet"),
                &json!("sonnet-4")
            )
        );
        assert!(external["started_at"].is_string() && external["finished_at"].is_string());
        assert_eq!(
            external["tokens"],
            json!({"context_used": 30, "context_window": 200, "input": 10, "output": 20, "cache_read": 3, "cache_write": 4})
        );
        assert_eq!(
            [
                &queued["state"],
                &queued["target"],
                &queued["model"],
                &queued["started_at"],
                &queued["finished_at"]
            ],
            [
                &json!("queued"),
                &Value::Null,
                &Value::Null,
                &Value::Null,
                &Value::Null
            ]
        );
        assert!(object(&queued["tokens"]).values().all(Value::is_null));
        assert_eq!(
            (&host["state"], &host["target"], &host["model"]),
            (&json!("failed"), &json!("host"), &json!("sonnet"))
        );
        assert!(host["started_at"].is_string() && host["finished_at"].is_string());
        assert!(object(&host["tokens"]).values().all(Value::is_null));
    }

    #[tokio::test]
    async fn a_phase_journal_lists_the_phase_post_headers_in_id_order() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let board = db.create_board("p", "wave", phases()).await.unwrap();
        let first = db
            .add_post(
                &board.id,
                post(
                    Some(1),
                    "coordinator",
                    None,
                    "prompt",
                    "# Phase 1\nDo it.",
                    &["role:worker"],
                ),
            )
            .await
            .unwrap();
        db.add_post(
            &board.id,
            post(Some(2), "coordinator", None, "prompt", "other phase", &[]),
        )
        .await
        .unwrap();
        db.add_post(
            &board.id,
            post(None, "coordinator", None, "decision", "whole board", &[]),
        )
        .await
        .unwrap();
        let note = db
            .add_post(
                &board.id,
                post(
                    Some(1),
                    "job",
                    Some("job-ext"),
                    "note",
                    &"é".repeat(100),
                    &["phase:2"],
                ),
            )
            .await
            .unwrap();
        external(&db, &board.id, "job-ext", 1, true).await;

        let journal = db.phase_journal(&board.id, 1).await.unwrap();
        let headers = journal["posts"].as_array().unwrap();
        let query = boards::PostQuery {
            kind: Some("result".to_owned()),
            ..boards::PostQuery::default()
        };
        let result = db.posts(&board.id, query).await.unwrap().remove(0);
        let ids: Vec<i64> = headers
            .iter()
            .map(|header| header["id"].as_i64().unwrap())
            .collect();
        assert_eq!(ids, [first.id, note.id, result.id]);
        for header in headers {
            assert_eq!(keys(object(header)), key_set(&HEADER_KEYS));
        }
        assert_eq!(headers[0], Value::Object(post_header(&first)));
        assert_eq!(
            (
                &headers[0]["first_line"],
                &headers[0]["size_bytes"],
                &headers[0]["mentions"]
            ),
            (&json!("# Phase 1"), &json!(16), &json!(["role:worker"]))
        );
        assert_eq!(
            (
                &headers[1]["author_kind"],
                &headers[1]["author_job_id"],
                &headers[1]["size_bytes"]
            ),
            (&json!("job"), &json!("job-ext"), &json!(200))
        );
        assert_eq!(
            (
                &headers[2]["kind"],
                &headers[2]["author_job_id"],
                &headers[2]["first_line"]
            ),
            (&json!("result"), &json!("job-ext"), &json!("reply"))
        );
        let order: Vec<&str> = object(&headers[0]).keys().map(String::as_str).collect();
        assert_eq!(
            order,
            [
                "id",
                "phase",
                "kind",
                "author_kind",
                "author_job_id",
                "mentions",
                "created_at",
                "size_bytes",
                "first_line"
            ]
        );
    }

    #[tokio::test]
    async fn a_phase_journal_pages_through_more_than_one_page_of_post_headers() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let board = db.create_board("p", "wave", phases()).await.unwrap();
        let board_id = board.id.clone();
        super::super::write(&db, move |tx| {
            for index in 0..(PAGE + 3) {
                boards::sync::add_post(
                    tx,
                    &board_id,
                    &post(
                        Some(1),
                        "coordinator",
                        None,
                        "note",
                        &format!("n{index}"),
                        &[],
                    ),
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
        let journal = db.phase_journal(&board.id, 1).await.unwrap();
        let ids: Vec<i64> = journal["posts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|post| post["id"].as_i64().unwrap())
            .collect();
        assert_eq!(ids.len() as i64, PAGE + 3);
        assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[tokio::test]
    async fn a_phase_journal_rejects_an_unknown_phase_or_board() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let board = db.create_board("p", "wave", phases()).await.unwrap();
        for (board_id, phase, message) in [
            (
                board.id.as_str(),
                9,
                "Phase 9 does not exist on this board.",
            ),
            ("missing", 1, "Board does not exist."),
        ] {
            let error = db.phase_journal(board_id, phase).await.unwrap_err();
            assert_eq!(error_code(&error), Some(ErrorCode::InvalidRequest));
            let api = error.api_error().unwrap();
            assert_eq!(api.message, message);
            assert!(!api.next_action.is_empty());
        }
    }

    #[tokio::test]
    async fn posts_by_id_returns_the_posts_of_the_board_in_id_order_and_skips_other_ids() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let board = db.create_board("p", "wave", phases()).await.unwrap();
        let other = db.create_board("p", "other", phases()).await.unwrap();
        let one = db
            .add_post(
                &board.id,
                post(Some(1), "coordinator", None, "note", "one", &[]),
            )
            .await
            .unwrap();
        let foreign = db
            .add_post(
                &other.id,
                post(Some(1), "coordinator", None, "note", "foreign", &[]),
            )
            .await
            .unwrap();
        let two = db
            .add_post(
                &board.id,
                post(None, "coordinator", None, "note", "two", &[]),
            )
            .await
            .unwrap();
        let found = db
            .posts_by_id(&board.id, vec![two.id, 9999, one.id, foreign.id, one.id])
            .await
            .unwrap();
        assert_eq!(found, [one, two]);
        assert!(
            db.posts_by_id(&board.id, Vec::new())
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn board_jobs_list_each_job_with_its_title_last_attempt_and_newest_backend_session() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let board = db.create_board("p", "wave", phases()).await.unwrap();
        external(&db, &board.id, "job-1", 1, false).await;
        attempts::begin(&db, "job-1", "cc/one", "initial")
            .await
            .unwrap();
        let first = attempts::for_job(&db, "job-1").await.unwrap();
        attempts::record_session(&db, int_of(&first[0], "id").unwrap(), "backend-old")
            .await
            .unwrap();
        attempts::begin(&db, "job-1", "cc/two", "retry")
            .await
            .unwrap();
        let second = attempts::for_job(&db, "job-1").await.unwrap();
        attempts::record_session(&db, int_of(&second[1], "id").unwrap(), "backend-new")
            .await
            .unwrap();
        attempts::begin(&db, "job-1", "cc/three", "retry")
            .await
            .unwrap();
        jobs::create(&db, board_job("job-2", "review", &board.id, 2))
            .await
            .unwrap();

        let listed = db.board_jobs(&board.id).await.unwrap();
        assert_eq!(listed.len(), 2);
        let names: Vec<&str> = listed[0].keys().map(String::as_str).collect();
        assert_eq!(
            names,
            [
                "id",
                "phase",
                "agent",
                "state",
                "failure_kind",
                "created_at",
                "started_at",
                "finished_at",
                "updated_at",
                "target",
                "model",
                "backend_session_id",
                "title"
            ]
        );
        assert_eq!(
            (
                text_of(&listed[0], "id"),
                text_of(&listed[0], "target"),
                text_of(&listed[0], "backend_session_id"),
                text_of(&listed[0], "title")
            ),
            (
                "job-1",
                "cc/three",
                "backend-new",
                "wave \u{b7} Phase 1: Store"
            )
        );
        assert_eq!(
            (
                text_of(&listed[1], "id"),
                listed[1]["target"].clone(),
                listed[1]["backend_session_id"].clone(),
                text_of(&listed[1], "title")
            ),
            (
                "job-2",
                Value::Null,
                Value::Null,
                "wave \u{b7} Phase 2: Tools"
            )
        );
    }

    #[test]
    fn first_line_skips_blank_lines_and_cuts_on_a_character_boundary() {
        assert_eq!(first_line(""), "");
        assert_eq!(first_line("  \n\t\n"), "");
        assert_eq!(first_line("\n\n  head  \nbody"), "head");
        assert_eq!(
            first_line(&"é".repeat(200)),
            "é".repeat(FIRST_LINE_BYTES / 2)
        );
        assert_eq!(first_line(&"😀".repeat(100)).len(), FIRST_LINE_BYTES);
        assert_eq!(first_line(&"a".repeat(200)).len(), FIRST_LINE_BYTES);
        // Python splitlines also splits on these separators.
        assert_eq!(first_line("\u{2028}\u{85}x\u{b}y"), "x");
    }
}
