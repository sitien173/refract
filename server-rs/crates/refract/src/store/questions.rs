//! Port of `server/src/refract/store/questions.py`: questions a running job asks its caller; answers use compare-and-set on `open`.

use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::boards::{self, MAX_POST_BYTES, NewPost};
use super::{Database, Row, StoreError, query_row, query_rows, text_of, utf8_prefix};
use crate::config::utc_now;
use crate::logging_setup::redact_text;

/// Redact `text`. Above the post limit keep its first part and end with `tail`, so that the whole fits.
pub fn post_body(text: &str, tail: &str) -> String {
    let redacted = redact_text(text);
    if redacted.len() <= MAX_POST_BYTES {
        return redacted;
    }
    let keep = MAX_POST_BYTES.saturating_sub(tail.len());
    format!("{}{tail}", utf8_prefix(&redacted.as_bytes()[..keep]))
}

/// The connection-level functions. They join the transaction of the caller.
pub mod sync {
    use super::*;

    /// The board and phase a job posts to; None for a job without a board.
    pub fn board_binding(
        conn: &Connection,
        job_id: &str,
    ) -> Result<Option<(String, i64)>, StoreError> {
        let binding = conn
            .query_row(
                "SELECT j.board_id, j.phase FROM jobs j JOIN boards b ON b.id=j.board_id WHERE j.id=?1 AND j.phase IS NOT NULL",
                [job_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
            )
            .optional()?;
        Ok(binding)
    }

    /// Insert an open question. A board job also gets its `question` post in the same transaction.
    pub fn ask(
        conn: &Transaction,
        job_id: &str,
        text: &str,
        attempt_id: Option<i64>,
    ) -> Result<i64, StoreError> {
        conn.execute(
            "INSERT INTO questions(job_id, attempt_id, text, state, asked_at) VALUES (?1, ?2, ?3, 'open', ?4)",
            params![job_id, attempt_id, text, utc_now()],
        )?;
        let rowid = conn.last_insert_rowid();
        if let Some((board_id, phase)) = board_binding(conn, job_id)? {
            boards::sync::add_post(
                conn,
                &board_id,
                &NewPost {
                    phase: Some(phase),
                    author_kind: "job".to_owned(),
                    author_job_id: Some(job_id.to_owned()),
                    kind: "question".to_owned(),
                    body: post_body(text, ""),
                    mentions: Vec::new(),
                },
            )?;
        }
        Ok(rowid)
    }

    /// Insert an open question unless the job already has one. The checks and the insert share one transaction.
    ///
    /// Fails with `JobNotRunning` when the job is not `running`, so a finished job never gains an open question.
    /// Without an explicit `attempt_id` the question belongs to the job's open attempt, which is how the runner
    /// learns that an attempt asked a question.
    pub fn ask_if_none_open(
        conn: &Transaction,
        job_id: &str,
        text: &str,
        attempt_id: Option<i64>,
    ) -> Result<Option<i64>, StoreError> {
        let state = query_row(conn, "SELECT state FROM jobs WHERE id=?1", [job_id])?;
        if state.is_none_or(|row| text_of(&row, "state") != "running") {
            return Err(StoreError::JobNotRunning(job_id.to_owned()));
        }
        let open = conn
            .query_row(
                "SELECT 1 FROM questions WHERE job_id=?1 AND state='open'",
                [job_id],
                |_| Ok(()),
            )
            .optional()?;
        if open.is_some() {
            return Ok(None);
        }
        let attempt_id = match attempt_id {
            Some(id) => Some(id),
            None => conn
                .query_row(
                    "SELECT id FROM attempts WHERE job_id=?1 AND state='running' ORDER BY seq DESC LIMIT 1",
                    [job_id],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?,
        };
        Ok(Some(ask(conn, job_id, text, attempt_id)?))
    }

    /// Whether the worker asked any question, open, answered, or expired, during the attempt.
    pub fn asked_during(conn: &Connection, attempt_id: i64) -> Result<bool, StoreError> {
        Ok(conn
            .query_row(
                "SELECT 1 FROM questions WHERE attempt_id=?1",
                [attempt_id],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    pub fn get(conn: &Connection, question_id: i64) -> Result<Option<Row>, StoreError> {
        Ok(query_row(
            conn,
            "SELECT * FROM questions WHERE id=?1",
            [question_id],
        )?)
    }

    /// Record the answer; false when the question is not open any more.
    ///
    /// The compare-and-set and the `answer` post of a board job commit together, so a lost race adds no post.
    pub fn answer(
        conn: &Transaction,
        question_id: i64,
        text: &str,
        author_kind: &str,
    ) -> Result<bool, StoreError> {
        let changed = conn.execute(
            "UPDATE questions SET state='answered', answer=?1, answered_at=?2 WHERE id=?3 AND state='open'",
            params![text, utc_now(), question_id],
        )?;
        if changed != 1 {
            return Ok(false);
        }
        let job_id: String = conn.query_row(
            "SELECT job_id FROM questions WHERE id=?1",
            [question_id],
            |row| row.get(0),
        )?;
        if let Some((board_id, phase)) = board_binding(conn, &job_id)? {
            boards::sync::add_post(
                conn,
                &board_id,
                &NewPost {
                    phase: Some(phase),
                    author_kind: author_kind.to_owned(),
                    author_job_id: None,
                    kind: "answer".to_owned(),
                    body: post_body(text, ""),
                    mentions: vec![format!("job:{job_id}")],
                },
            )?;
        }
        Ok(true)
    }

    /// Expire the question; false when it is not open any more.
    pub fn expire(conn: &Transaction, question_id: i64) -> Result<bool, StoreError> {
        let changed = conn.execute(
            "UPDATE questions SET state='expired' WHERE id=?1 AND state='open'",
            [question_id],
        )?;
        Ok(changed == 1)
    }

    /// Expire every open question. Worker tokens do not survive a restart, so none can be answered.
    pub fn expire_all_open(conn: &Transaction) -> Result<usize, StoreError> {
        Ok(conn.execute(
            "UPDATE questions SET state='expired' WHERE state='open'",
            [],
        )?)
    }

    pub fn expire_open(conn: &Transaction, job_id: &str) -> Result<usize, StoreError> {
        Ok(conn.execute(
            "UPDATE questions SET state='expired' WHERE job_id=?1 AND state='open'",
            [job_id],
        )?)
    }

    /// Expire the open questions the attempt asked. Its worker is gone, so none can be answered.
    pub fn expire_open_for_attempt(
        conn: &Transaction,
        attempt_id: i64,
    ) -> Result<usize, StoreError> {
        Ok(conn.execute(
            "UPDATE questions SET state='expired' WHERE attempt_id=?1 AND state='open'",
            [attempt_id],
        )?)
    }

    pub fn open_for_job(conn: &Connection, job_id: &str) -> Result<Vec<Row>, StoreError> {
        Ok(query_rows(
            conn,
            "SELECT * FROM questions WHERE job_id=?1 AND state='open' ORDER BY id",
            [job_id],
        )?)
    }
}

pub async fn board_binding(
    db: &Database,
    job_id: &str,
) -> Result<Option<(String, i64)>, StoreError> {
    let job_id = job_id.to_owned();
    super::read(db, move |conn| sync::board_binding(conn, &job_id)).await
}

pub async fn ask(
    db: &Database,
    job_id: &str,
    text: &str,
    attempt_id: Option<i64>,
) -> Result<i64, StoreError> {
    let (job_id, text) = (job_id.to_owned(), text.to_owned());
    super::write(db, move |conn| sync::ask(conn, &job_id, &text, attempt_id)).await
}

pub async fn ask_if_none_open(
    db: &Database,
    job_id: &str,
    text: &str,
    attempt_id: Option<i64>,
) -> Result<Option<i64>, StoreError> {
    let (job_id, text) = (job_id.to_owned(), text.to_owned());
    super::write(db, move |conn| {
        sync::ask_if_none_open(conn, &job_id, &text, attempt_id)
    })
    .await
}

pub async fn asked_during(db: &Database, attempt_id: i64) -> Result<bool, StoreError> {
    super::read(db, move |conn| sync::asked_during(conn, attempt_id)).await
}

pub async fn get(db: &Database, question_id: i64) -> Result<Option<Row>, StoreError> {
    super::read(db, move |conn| sync::get(conn, question_id)).await
}

pub async fn answer(
    db: &Database,
    question_id: i64,
    text: &str,
    author_kind: &str,
) -> Result<bool, StoreError> {
    let (text, author_kind) = (text.to_owned(), author_kind.to_owned());
    super::write(db, move |conn| {
        sync::answer(conn, question_id, &text, &author_kind)
    })
    .await
}

pub async fn expire(db: &Database, question_id: i64) -> Result<bool, StoreError> {
    super::write(db, move |conn| sync::expire(conn, question_id)).await
}

pub async fn expire_all_open(db: &Database) -> Result<usize, StoreError> {
    super::write(db, sync::expire_all_open).await
}

pub async fn expire_open(db: &Database, job_id: &str) -> Result<usize, StoreError> {
    let job_id = job_id.to_owned();
    super::write(db, move |conn| sync::expire_open(conn, &job_id)).await
}

pub async fn expire_open_for_attempt(db: &Database, attempt_id: i64) -> Result<usize, StoreError> {
    super::write(db, move |conn| {
        sync::expire_open_for_attempt(conn, attempt_id)
    })
    .await
}

pub async fn open_for_job(db: &Database, job_id: &str) -> Result<Vec<Row>, StoreError> {
    let job_id = job_id.to_owned();
    super::read(db, move |conn| sync::open_for_job(conn, &job_id)).await
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::boards::PostQuery;
    use super::super::jobs;
    use super::super::testing::{add_job, count, db_with_project, reject_inserts};
    use super::*;

    fn text(row: &Row, key: &str) -> String {
        row.get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or("<null>")
            .to_owned()
    }

    async fn question_db(dir: &tempfile::TempDir) -> Database {
        let db = db_with_project(dir).await;
        add_job(&db, "j").await;
        db
    }

    /// A board `wave` with phase 1 and a running board job `b`.
    async fn board_db(dir: &tempfile::TempDir) -> (Database, String) {
        let db = question_db(dir).await;
        let board = db
            .create_board(
                "p",
                "wave",
                vec![json!({"number": 1, "title": "One", "files": ["one"], "depends_on": []})],
            )
            .await
            .unwrap();
        let mut job = super::super::testing::job("b");
        job.agent = "worker".to_owned();
        job.session = "wave".to_owned();
        job.board_id = Some(board.id.clone());
        job.phase = Some(1);
        jobs::create(&db, job).await.unwrap();
        jobs::start(&db, "b").await.unwrap();
        (db, board.id)
    }

    async fn posts_of(
        db: &Database,
        board_id: &str,
        kind: &str,
    ) -> Vec<super::super::board_views::PostView> {
        db.posts(
            board_id,
            PostQuery {
                kind: Some(kind.to_owned()),
                ..PostQuery::default()
            },
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn a_question_answer_is_compare_and_set() {
        let dir = tempfile::tempdir().unwrap();
        let db = question_db(&dir).await;
        let id = ask(&db, "j", "which file?", None).await.unwrap();
        assert_eq!(text(&get(&db, id).await.unwrap().unwrap(), "state"), "open");
        assert!(answer(&db, id, "a.py", "coordinator").await.unwrap());
        assert!(!answer(&db, id, "b.py", "coordinator").await.unwrap());
        let row = get(&db, id).await.unwrap().unwrap();
        assert_eq!(
            (
                text(&row, "state"),
                text(&row, "answer"),
                row["answered_at"].is_null()
            ),
            ("answered".to_owned(), "a.py".to_owned(), false)
        );
        assert!(get(&db, 999).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn expire_only_moves_open_questions() {
        let dir = tempfile::tempdir().unwrap();
        let db = question_db(&dir).await;
        let open_id = ask(&db, "j", "one", None).await.unwrap();
        let answered_id = ask(&db, "j", "two", None).await.unwrap();
        answer(&db, answered_id, "yes", "coordinator")
            .await
            .unwrap();
        assert_eq!(expire_open(&db, "j").await.unwrap(), 1);
        assert_eq!(
            text(&get(&db, open_id).await.unwrap().unwrap(), "state"),
            "expired"
        );
        assert_eq!(
            text(&get(&db, answered_id).await.unwrap().unwrap(), "state"),
            "answered"
        );
        assert!(!answer(&db, open_id, "late", "coordinator").await.unwrap());
        assert!(!expire(&db, open_id).await.unwrap());
    }

    #[tokio::test]
    async fn open_for_job_lists_only_open_questions_and_expiry_counts_follow() {
        let dir = tempfile::tempdir().unwrap();
        let db = question_db(&dir).await;
        let first = ask(&db, "j", "one", None).await.unwrap();
        answer(&db, first, "x", "coordinator").await.unwrap();
        let second = ask(&db, "j", "two", None).await.unwrap();
        let ids: Vec<i64> = open_for_job(&db, "j")
            .await
            .unwrap()
            .iter()
            .map(|row| row["id"].as_i64().unwrap())
            .collect();
        assert_eq!(ids, [second]);
        assert_eq!(expire_all_open(&db).await.unwrap(), 1);
        assert!(open_for_job(&db, "j").await.unwrap().is_empty());
        let attempt = super::super::attempts::begin(&db, "j", "t1", "")
            .await
            .unwrap();
        let third = ask(&db, "j", "three", Some(attempt)).await.unwrap();
        assert_eq!(expire_open_for_attempt(&db, attempt).await.unwrap(), 1);
        assert_eq!(
            text(&get(&db, third).await.unwrap().unwrap(), "state"),
            "expired"
        );
    }

    #[tokio::test]
    async fn questions_cascade_with_their_job() {
        let dir = tempfile::tempdir().unwrap();
        let db = question_db(&dir).await;
        ask(&db, "j", "q", None).await.unwrap();
        db.write(|tx| tx.execute("DELETE FROM jobs WHERE id='j'", []))
            .await
            .unwrap();
        assert_eq!(count(&db, "SELECT COUNT(*) FROM questions").await, 0);
    }

    #[tokio::test]
    async fn a_question_needs_a_running_job_and_takes_the_open_attempt() {
        let dir = tempfile::tempdir().unwrap();
        let db = question_db(&dir).await;
        let error = ask_if_none_open(&db, "j", "q", None).await.unwrap_err();
        assert!(
            matches!(error, StoreError::JobNotRunning(ref id) if id == "j"),
            "{error}"
        );
        assert!(matches!(
            ask_if_none_open(&db, "missing", "q", None)
                .await
                .unwrap_err(),
            StoreError::JobNotRunning(_)
        ));
        jobs::start(&db, "j").await.unwrap();
        let attempt = super::super::attempts::begin(&db, "j", "t1", "")
            .await
            .unwrap();
        let id = ask_if_none_open(&db, "j", "q", None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            get(&db, id).await.unwrap().unwrap()["attempt_id"],
            json!(attempt)
        );
        assert!(asked_during(&db, attempt).await.unwrap());
        assert_eq!(
            ask_if_none_open(&db, "j", "again", None).await.unwrap(),
            None
        );
        assert!(!asked_during(&db, attempt + 1).await.unwrap());
    }

    #[tokio::test]
    async fn the_question_of_a_board_job_adds_a_question_post_without_mentions() {
        let dir = tempfile::tempdir().unwrap();
        let (db, board_id) = board_db(&dir).await;
        ask_if_none_open(&db, "b", "which file?", None)
            .await
            .unwrap();
        let posts = posts_of(&db, &board_id, "question").await;
        assert_eq!(posts.len(), 1);
        assert_eq!(
            (
                posts[0].author_kind.as_str(),
                posts[0].author_job_id.as_deref(),
                posts[0].phase,
                posts[0].body.as_str(),
                posts[0].mentions.len()
            ),
            ("job", Some("b"), Some(1), "which file?", 0)
        );
        assert_eq!(board_binding(&db, "b").await.unwrap(), Some((board_id, 1)));
        assert_eq!(board_binding(&db, "j").await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_question_and_its_post_commit_together() {
        let dir = tempfile::tempdir().unwrap();
        let (db, _) = board_db(&dir).await;
        reject_inserts(&db, "posts").await;
        let error = ask_if_none_open(&db, "b", "which file?", None)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("posts rejected"), "{error}");
        assert_eq!(count(&db, "SELECT COUNT(*) FROM questions").await, 0);
    }

    #[tokio::test]
    async fn a_second_open_question_adds_no_second_post_and_secrets_are_hidden() {
        let dir = tempfile::tempdir().unwrap();
        let (db, board_id) = board_db(&dir).await;
        assert!(
            ask_if_none_open(&db, "b", "one", None)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            ask_if_none_open(&db, "b", "two", None)
                .await
                .unwrap()
                .is_none()
        );
        let bodies: Vec<String> = posts_of(&db, &board_id, "question")
            .await
            .into_iter()
            .map(|post| post.body)
            .collect();
        assert_eq!(bodies, ["one"]);

        let dir = tempfile::tempdir().unwrap();
        let (db, board_id) = board_db(&dir).await;
        ask_if_none_open(&db, "b", "use api_key=abc123 now", None)
            .await
            .unwrap();
        let bodies: Vec<String> = posts_of(&db, &board_id, "question")
            .await
            .into_iter()
            .map(|post| post.body)
            .collect();
        assert_eq!(bodies, ["use api_key=[REDACTED] now"]);
    }

    #[tokio::test]
    async fn the_answer_of_a_board_job_adds_an_answer_post_that_mentions_the_job() {
        for author in ["coordinator", "user"] {
            let dir = tempfile::tempdir().unwrap();
            let (db, board_id) = board_db(&dir).await;
            let id = ask_if_none_open(&db, "b", "which file?", None)
                .await
                .unwrap()
                .unwrap();
            assert!(answer(&db, id, "a.py", author).await.unwrap());
            let posts = posts_of(&db, &board_id, "answer").await;
            assert_eq!(posts.len(), 1);
            assert_eq!(
                (
                    posts[0].author_kind.as_str(),
                    posts[0].author_job_id.clone(),
                    posts[0].phase,
                    posts[0].body.as_str(),
                    posts[0].mentions.clone()
                ),
                (author, None, Some(1), "a.py", vec!["job:b".to_owned()])
            );
        }
    }

    #[tokio::test]
    async fn a_lost_answer_race_or_an_expired_question_adds_no_answer_post() {
        let dir = tempfile::tempdir().unwrap();
        let (db, board_id) = board_db(&dir).await;
        let id = ask_if_none_open(&db, "b", "which file?", None)
            .await
            .unwrap()
            .unwrap();
        assert!(answer(&db, id, "a.py", "coordinator").await.unwrap());
        assert!(!answer(&db, id, "b.py", "user").await.unwrap());
        let bodies: Vec<String> = posts_of(&db, &board_id, "answer")
            .await
            .into_iter()
            .map(|post| post.body)
            .collect();
        assert_eq!(bodies, ["a.py"]);

        let dir = tempfile::tempdir().unwrap();
        let (db, board_id) = board_db(&dir).await;
        let id = ask_if_none_open(&db, "b", "which file?", None)
            .await
            .unwrap()
            .unwrap();
        assert!(expire(&db, id).await.unwrap());
        assert!(!answer(&db, id, "late", "coordinator").await.unwrap());
        assert!(posts_of(&db, &board_id, "answer").await.is_empty());
        assert_eq!(posts_of(&db, &board_id, "question").await.len(), 1);
    }

    #[tokio::test]
    async fn an_answer_and_its_post_commit_together() {
        let dir = tempfile::tempdir().unwrap();
        let (db, _) = board_db(&dir).await;
        let id = ask_if_none_open(&db, "b", "which file?", None)
            .await
            .unwrap()
            .unwrap();
        reject_inserts(&db, "posts").await;
        let error = answer(&db, id, "a.py", "coordinator").await.unwrap_err();
        assert!(error.to_string().contains("posts rejected"), "{error}");
        assert_eq!(text(&get(&db, id).await.unwrap().unwrap(), "state"), "open");
    }

    #[tokio::test]
    async fn a_job_without_a_board_adds_no_question_or_answer_post() {
        let dir = tempfile::tempdir().unwrap();
        let db = question_db(&dir).await;
        jobs::start(&db, "j").await.unwrap();
        let id = ask_if_none_open(&db, "j", "which file?", None)
            .await
            .unwrap()
            .unwrap();
        assert!(answer(&db, id, "a.py", "coordinator").await.unwrap());
        assert_eq!(count(&db, "SELECT COUNT(*) FROM posts").await, 0);
    }

    #[test]
    fn a_post_body_is_redacted_and_cut_with_its_tail_at_the_limit() {
        assert_eq!(post_body("api_key=abc123", ""), "api_key=[REDACTED]");
        let exact = "x".repeat(MAX_POST_BYTES);
        assert_eq!(post_body(&exact, "\nTail"), exact);
        let long = "\u{e9}".repeat(MAX_POST_BYTES);
        let body = post_body(&long, "\nTail");
        assert!(body.len() <= MAX_POST_BYTES && body.ends_with("\nTail"));
        assert!(body.len() >= MAX_POST_BYTES - 1);
    }
}
