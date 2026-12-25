//! Port of `server/src/refract/store/sessions.py`: sticky target routes, per-target backend session IDs, and the session keys of board phase jobs.

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Map, Value};

use super::{Database, Row, StoreError, repr_value};
use crate::config::utc_now;

/// Return `<session>:phase:<phase>` for board phase jobs, or `session` unchanged.
pub fn phase_session(session: &str, phase: Option<i64>) -> String {
    match phase {
        None => session.to_owned(),
        Some(phase) => format!("{session}:phase:{phase}"),
    }
}

/// Return `<slug>:phase:*`, the one session key that sequential phase jobs of a long-lived plan share.
pub fn plan_session(slug: &str) -> String {
    format!("{slug}:phase:*")
}

/// Python `str(value)` of a JSON value.
fn py_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => repr_value(other),
    }
}

/// Return the session key that a new job of board phase `phase` stores, from the board `state`.
///
/// A job without a phase stores no key. A phase gets its own key `<slug>:phase:<N>` when the state key `session`
/// is `fresh`, when `parallel` is `workspaces` (a CLI session must not move between workspace directories), or
/// when the phase is in a `wave` of more than one phase (those phases run at the same time). Otherwise the
/// phase shares the plan key `<slug>:phase:*`, so sequential phases continue one worker session.
pub fn resolve_session_key(
    slug: &str,
    phase: Option<i64>,
    state: &Map<String, Value>,
) -> Option<String> {
    let phase = phase?;
    if state.get("session").and_then(Value::as_str) == Some("fresh")
        || state.get("parallel").and_then(Value::as_str) == Some("workspaces")
    {
        return Some(phase_session(slug, Some(phase)));
    }
    if let Some(Value::Array(wave)) = state.get("wave")
        && wave.len() > 1
    {
        let number = phase.to_string();
        if wave.iter().any(|item| py_str(item) == number) {
            return Some(phase_session(slug, Some(phase)));
        }
    }
    Some(plan_session(slug))
}

/// Return the session key that a job runs under; a job without a stored key uses `phase_session`.
pub fn job_session_key(record: &Row) -> String {
    match record.get("session_key").and_then(Value::as_str) {
        Some(key) if !key.is_empty() => key.to_owned(),
        _ => phase_session(
            &record.get("session").map(py_str).unwrap_or_default(),
            record.get("phase").and_then(Value::as_i64),
        ),
    }
}

/// The connection-level functions. They join the transaction of the caller.
pub mod sync {
    use super::*;

    pub fn sticky_target(
        conn: &Connection,
        project_id: &str,
        session: &str,
        agent: &str,
    ) -> Result<String, StoreError> {
        let target = conn
            .query_row(
                "SELECT sticky_target FROM session_routes WHERE project_id=?1 AND session=?2 AND agent=?3",
                params![project_id, session, agent],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        Ok(target.unwrap_or_default())
    }

    pub fn set_sticky_target(
        conn: &Transaction,
        project_id: &str,
        session: &str,
        agent: &str,
        target: &str,
    ) -> Result<(), StoreError> {
        conn.execute(
            "INSERT INTO session_routes(project_id, session, agent, sticky_target, updated_at) VALUES (?1, ?2, ?3, ?4, ?5) \
             ON CONFLICT(project_id, session, agent) DO UPDATE SET \
             sticky_target=excluded.sticky_target, updated_at=excluded.updated_at",
            params![project_id, session, agent, target, utc_now()],
        )?;
        Ok(())
    }

    pub fn backend_session(
        conn: &Connection,
        project_id: &str,
        session: &str,
        agent: &str,
        target_key: &str,
    ) -> Result<String, StoreError> {
        let id = conn
            .query_row(
                "SELECT backend_session_id FROM backend_sessions WHERE project_id=?1 AND session=?2 AND agent=?3 AND target_key=?4",
                params![project_id, session, agent, target_key],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        Ok(id.unwrap_or_default())
    }

    /// Upsert one target's backend session; `clear` first drops every target's session for this route.
    pub fn store_backend_session(
        conn: &Transaction,
        project_id: &str,
        session: &str,
        agent: &str,
        target_key: &str,
        backend_session_id: &str,
        clear: bool,
    ) -> Result<(), StoreError> {
        if clear {
            conn.execute(
                "DELETE FROM backend_sessions WHERE project_id=?1 AND session=?2 AND agent=?3",
                params![project_id, session, agent],
            )?;
        }
        if !backend_session_id.is_empty() {
            conn.execute(
                "INSERT INTO backend_sessions(project_id, session, agent, target_key, backend_session_id, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
                 ON CONFLICT(project_id, session, agent, target_key) DO UPDATE SET \
                 backend_session_id=excluded.backend_session_id, updated_at=excluded.updated_at",
                params![project_id, session, agent, target_key, backend_session_id, utc_now()],
            )?;
        }
        Ok(())
    }
}

pub async fn sticky_target(
    db: &Database,
    project_id: &str,
    session: &str,
    agent: &str,
) -> Result<String, StoreError> {
    let (project_id, session, agent) =
        (project_id.to_owned(), session.to_owned(), agent.to_owned());
    super::read(db, move |conn| {
        sync::sticky_target(conn, &project_id, &session, &agent)
    })
    .await
}

pub async fn set_sticky_target(
    db: &Database,
    project_id: &str,
    session: &str,
    agent: &str,
    target: &str,
) -> Result<(), StoreError> {
    let (project_id, session, agent, target) = (
        project_id.to_owned(),
        session.to_owned(),
        agent.to_owned(),
        target.to_owned(),
    );
    super::write(db, move |conn| {
        sync::set_sticky_target(conn, &project_id, &session, &agent, &target)
    })
    .await
}

pub async fn backend_session(
    db: &Database,
    project_id: &str,
    session: &str,
    agent: &str,
    target_key: &str,
) -> Result<String, StoreError> {
    let (project_id, session, agent, target_key) = (
        project_id.to_owned(),
        session.to_owned(),
        agent.to_owned(),
        target_key.to_owned(),
    );
    super::read(db, move |conn| {
        sync::backend_session(conn, &project_id, &session, &agent, &target_key)
    })
    .await
}

/// Upsert one target's backend session; `clear` first drops every target's session for this route.
pub async fn store_backend_session(
    db: &Database,
    project_id: &str,
    session: &str,
    agent: &str,
    target_key: &str,
    backend_session_id: &str,
    clear: bool,
) -> Result<(), StoreError> {
    let (project_id, session, agent, target_key, backend_session_id) = (
        project_id.to_owned(),
        session.to_owned(),
        agent.to_owned(),
        target_key.to_owned(),
        backend_session_id.to_owned(),
    );
    super::write(db, move |conn| {
        sync::store_backend_session(
            conn,
            &project_id,
            &session,
            &agent,
            &target_key,
            &backend_session_id,
            clear,
        )
    })
    .await
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn open(dir: &tempfile::TempDir) -> Database {
        Database::open(&dir.path().join("refract.db")).unwrap()
    }

    #[tokio::test]
    async fn session_routes_and_backend_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir);
        super::super::jobs::upsert_project(&db, "p", "/p")
            .await
            .unwrap();
        assert_eq!(sticky_target(&db, "p", "s", "advise").await.unwrap(), "");
        set_sticky_target(&db, "p", "s", "advise", "t1")
            .await
            .unwrap();
        assert_eq!(sticky_target(&db, "p", "s", "advise").await.unwrap(), "t1");
        set_sticky_target(&db, "p", "s", "advise", "t2")
            .await
            .unwrap();
        assert_eq!(sticky_target(&db, "p", "s", "advise").await.unwrap(), "t2");
        store_backend_session(&db, "p", "s", "advise", "k1", "b1", false)
            .await
            .unwrap();
        store_backend_session(&db, "p", "s", "advise", "k2", "b2", false)
            .await
            .unwrap();
        assert_eq!(
            backend_session(&db, "p", "s", "advise", "k1")
                .await
                .unwrap(),
            "b1"
        );
        store_backend_session(&db, "p", "s", "advise", "k3", "b3", true)
            .await
            .unwrap();
        assert_eq!(
            backend_session(&db, "p", "s", "advise", "k1")
                .await
                .unwrap(),
            ""
        );
        assert_eq!(
            backend_session(&db, "p", "s", "advise", "k3")
                .await
                .unwrap(),
            "b3"
        );
        store_backend_session(&db, "p", "s", "advise", "k3", "", true)
            .await
            .unwrap();
        assert_eq!(
            backend_session(&db, "p", "s", "advise", "k3")
                .await
                .unwrap(),
            ""
        );
    }

    #[tokio::test]
    async fn routes_and_backend_sessions_are_separate_per_project_session_and_agent() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir);
        super::super::jobs::upsert_project(&db, "p", "/p")
            .await
            .unwrap();
        super::super::jobs::upsert_project(&db, "q", "/q")
            .await
            .unwrap();
        set_sticky_target(&db, "p", "s", "advise", "t1")
            .await
            .unwrap();
        assert_eq!(sticky_target(&db, "p", "s", "other").await.unwrap(), "");
        assert_eq!(sticky_target(&db, "p", "s2", "advise").await.unwrap(), "");
        assert_eq!(sticky_target(&db, "q", "s", "advise").await.unwrap(), "");
        store_backend_session(&db, "p", "s", "advise", "k1", "b1", false)
            .await
            .unwrap();
        store_backend_session(&db, "p", "s", "other", "k1", "b2", false)
            .await
            .unwrap();
        // A clear drops the sessions of one route only.
        store_backend_session(&db, "p", "s", "advise", "k2", "b3", true)
            .await
            .unwrap();
        assert_eq!(
            backend_session(&db, "p", "s", "advise", "k1")
                .await
                .unwrap(),
            ""
        );
        assert_eq!(
            backend_session(&db, "p", "s", "advise", "k2")
                .await
                .unwrap(),
            "b3"
        );
        assert_eq!(
            backend_session(&db, "p", "s", "other", "k1").await.unwrap(),
            "b2"
        );
        // The route row keeps the Python timestamp form.
        let stamp: String = db
            .read(|c| {
                c.query_row("SELECT updated_at FROM session_routes", [], |row| {
                    row.get(0)
                })
            })
            .await
            .unwrap();
        assert_eq!(stamp.len(), 32, "{stamp}");
    }

    #[test]
    fn session_keys_follow_the_board_state() {
        let state = |value: Value| value.as_object().unwrap().clone();
        assert_eq!(phase_session("s", None), "s");
        assert_eq!(phase_session("s", Some(3)), "s:phase:3");
        assert_eq!(plan_session("plan"), "plan:phase:*");
        assert_eq!(resolve_session_key("plan", None, &state(json!({}))), None);
        assert_eq!(
            resolve_session_key("plan", Some(2), &state(json!({}))).as_deref(),
            Some("plan:phase:*")
        );
        assert_eq!(
            resolve_session_key("plan", Some(2), &state(json!({"session": "fresh"}))).as_deref(),
            Some("plan:phase:2")
        );
        assert_eq!(
            resolve_session_key("plan", Some(2), &state(json!({"parallel": "workspaces"})))
                .as_deref(),
            Some("plan:phase:2")
        );
        assert_eq!(
            resolve_session_key("plan", Some(2), &state(json!({"wave": [2, 3]}))).as_deref(),
            Some("plan:phase:2")
        );
        assert_eq!(
            resolve_session_key("plan", Some(2), &state(json!({"wave": ["2", "3"]}))).as_deref(),
            Some("plan:phase:2")
        );
        assert_eq!(
            resolve_session_key("plan", Some(2), &state(json!({"wave": [2]}))).as_deref(),
            Some("plan:phase:*")
        );
        assert_eq!(
            resolve_session_key("plan", Some(4), &state(json!({"wave": [2, 3]}))).as_deref(),
            Some("plan:phase:*")
        );
        assert_eq!(
            resolve_session_key("plan", Some(2), &state(json!({"wave": "2,3"}))).as_deref(),
            Some("plan:phase:*")
        );
    }

    #[test]
    fn a_job_runs_under_its_stored_key_or_its_phase_session() {
        let record = |value: Value| value.as_object().unwrap().clone();
        assert_eq!(
            job_session_key(&record(
                json!({"session": "s", "phase": null, "session_key": null})
            )),
            "s"
        );
        assert_eq!(
            job_session_key(&record(json!({"session": "s", "phase": 2}))),
            "s:phase:2"
        );
        assert_eq!(
            job_session_key(&record(
                json!({"session": "s", "phase": 2, "session_key": "k:phase:*"})
            )),
            "k:phase:*"
        );
        assert_eq!(
            job_session_key(&record(
                json!({"session": "s", "phase": 2, "session_key": ""})
            )),
            "s:phase:2"
        );
    }
}
