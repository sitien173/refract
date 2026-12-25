//! The live operational overview of the dashboard home view.

use serde_json::{Map, Value, json};

use crate::api::http::repos::{REMOVED_WORKTREES_GROUP, RepoInfo, RepoMap};
use crate::api::mcp::listing::steps_summary;
use crate::config::inspection::iso_utc;
use crate::runner::{now_micros, parse_iso_micros};
use crate::scheduling::asks::AskRegistry;
use crate::scheduling::progress::ProgressBoard;
use crate::store::{Database, StoreError};

const FAILURE_WINDOW_MICROS: i128 = 24 * 3600 * 1_000_000;
const FAILURE_LIMIT: i64 = 10;

/// The ISO text of a time in microseconds since the epoch, like `datetime.isoformat()` of a UTC time.
fn iso(micros: i128) -> String {
    iso_utc(
        micros.div_euclid(1_000_000) as i64,
        micros.rem_euclid(1_000_000) as u32,
    )
}

/// The time at which an attempt that started at `attempt_started_at` runs out, or `None` without a timeout.
fn deadline_at(attempt_started_at: Option<&str>, timeout_s: i64) -> Value {
    if timeout_s <= 0 {
        return Value::Null;
    }
    attempt_started_at
        .and_then(parse_iso_micros)
        .map_or(Value::Null, |started| {
            Value::String(iso(started + i128::from(timeout_s) * 1_000_000))
        })
}

/// The open question of the job with `expires_at`, the UTC time it expires. `expires_at` is null when the registry holds
/// no deadline.
async fn pending_question(
    ask_registry: &AskRegistry,
    job_id: &str,
    now: i128,
) -> Result<Value, StoreError> {
    let Some(pending) = ask_registry.get_pending(job_id).await? else {
        return Ok(Value::Null);
    };
    let expires_at = pending.expires_in_s.map_or(Value::Null, |seconds| {
        Value::String(iso(now + (seconds * 1_000_000.0).round() as i128))
    });
    Ok(json!({"question_id": pending.question_id, "text": pending.text, "expires_at": expires_at}))
}

/// The cached repository info of `root` and whether a non-empty root is unmapped.
fn repo_info(repos: Option<&RepoMap>, root: Option<&str>) -> (Option<RepoInfo>, bool) {
    match (repos, root) {
        (Some(repos), Some(root)) if !root.is_empty() => {
            let info = repos.lookup(root);
            let missing = info.is_none();
            (info, missing)
        }
        _ => (None, false),
    }
}

fn main_repo_root(info: Option<&RepoInfo>) -> Value {
    match info {
        Some(info) if info.repo_root != REMOVED_WORKTREES_GROUP => json!(info.repo_root),
        _ => Value::Null,
    }
}

fn branch_of(info: Option<&RepoInfo>) -> Value {
    match info {
        Some(info) if !info.branch.is_empty() => json!(info.branch),
        _ => Value::Null,
    }
}

fn field(row: &Map<String, Value>, name: &str) -> Value {
    row.get(name).cloned().unwrap_or(Value::Null)
}

/// Build the live overview snapshot: active jobs, counts, and 24-hour failures.
pub async fn get_overview(
    database: &Database,
    ask_registry: &AskRegistry,
    now: Option<i128>,
    progress_board: Option<&ProgressBoard>,
    repos: Option<&RepoMap>,
    on_unmapped: Option<&(dyn Fn() + Send + Sync)>,
) -> Result<Value, StoreError> {
    let current = now.unwrap_or_else(now_micros);
    let since = iso(current - FAILURE_WINDOW_MICROS);
    let active_rows = database.active_overview_jobs().await?;
    let (failure_count, failure_rows) = database.recent_failures(&since, FAILURE_LIMIT).await?;

    let (mut running, mut queued) = (0, 0);
    let mut active = Vec::new();
    let mut unmapped = false;
    for row in &active_rows {
        let state = row.get("state").and_then(Value::as_str).unwrap_or("");
        match state {
            "running" => running += 1,
            "queued" => queued += 1,
            _ => {}
        }
        let timeout_s = row.get("timeout_s").and_then(Value::as_i64).unwrap_or(0);
        let project_root = row.get("project_root").and_then(Value::as_str);
        let (info, missing) = repo_info(repos, project_root);
        unmapped = unmapped || missing;
        let job_id = row.get("id").and_then(Value::as_str).unwrap_or("");
        let attempt_started_at = row.get("attempt_started_at").and_then(Value::as_str);
        active.push(json!({
            "id": field(row, "id"),
            "state": field(row, "state"),
            "agent": field(row, "agent"),
            "title": field(row, "title"),
            "profile": field(row, "profile"),
            "target": field(row, "target"),
            "effective_reasoning": field(row, "effective_reasoning"),
            "project_root": field(row, "project_root"),
            "repo_root": main_repo_root(info.as_ref()),
            "branch": branch_of(info.as_ref()),
            "created_at": field(row, "created_at"),
            "started_at": field(row, "started_at"),
            "attempt_seq": field(row, "attempt_seq"),
            "attempt_started_at": field(row, "attempt_started_at"),
            "timeout_s": timeout_s,
            "deadline_at": deadline_at(attempt_started_at, timeout_s),
            "steps": steps_summary(row.get("steps").and_then(Value::as_str)),
            "pending_question": pending_question(ask_registry, job_id, current).await?,
        }));
    }

    let mut failures = Vec::new();
    for row in &failure_rows {
        let project_root = row
            .get("project_root")
            .and_then(Value::as_str)
            .filter(|root| !root.is_empty());
        let (info, missing) = repo_info(repos, project_root);
        unmapped = unmapped || missing;
        failures.push(json!({
            "id": field(row, "id"),
            "agent": field(row, "agent"),
            "target": field(row, "target"),
            "failure_kind": field(row, "failure_kind"),
            "title": field(row, "title"),
            "error_head": field(row, "error_head"),
            "finished_at": field(row, "finished_at"),
            "project_root": project_root.map_or(Value::Null, |root| json!(root)),
            "repo_root": main_repo_root(info.as_ref()),
        }));
    }

    let snapshots = progress_board.map_or_else(Vec::new, |board| {
        board.snapshots(current as f64 / 1_000_000.0)
    });
    let mut progress_unmapped = false;
    let mut coordinator_progress = Vec::new();
    for snapshot in snapshots {
        let (info, missing) = repo_info(repos, Some(&snapshot.repo_root));
        progress_unmapped = progress_unmapped || missing;
        let mut item = match serde_json::to_value(&snapshot) {
            Ok(Value::Object(item)) => item,
            _ => Map::new(),
        };
        item.insert("branch".to_owned(), branch_of(info.as_ref()));
        item.insert("main_repo_root".to_owned(), main_repo_root(info.as_ref()));
        coordinator_progress.push(Value::Object(item));
    }
    if (unmapped || progress_unmapped)
        && let Some(signal) = on_unmapped
    {
        signal();
    }
    Ok(json!({
        "now": iso(current),
        "counts": {"running": running, "queued": queued},
        "active": active,
        "coordinator_progress": coordinator_progress,
        "recent_failures": {"since": since, "count": failure_count, "jobs": failures},
    }))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::*;
    use crate::api::http::repos::WorktreeEntry;
    use crate::runner::submission::SubmitRequest;
    use crate::runtime::test_support::{ClosureDrivers, Harness};
    use crate::scheduling::progress::ProgressStep;

    const NOW: i128 = 1_800_000_000_000_000;

    #[test]
    fn iso_writes_utc_with_microseconds_and_an_offset() {
        assert_eq!(iso(NOW), "2027-01-15T08:00:00+00:00");
        assert_eq!(iso(NOW + 1_500), "2027-01-15T08:00:00.001500+00:00");
    }

    #[test]
    fn deadline_at_adds_the_timeout_to_the_attempt_start() {
        let start = "2027-01-15T08:00:00+00:00";
        assert_eq!(
            deadline_at(Some(start), 90),
            json!("2027-01-15T08:01:30+00:00")
        );
        assert_eq!(
            deadline_at(Some(start), 3600),
            json!("2027-01-15T09:00:00+00:00")
        );
        assert_eq!(deadline_at(Some(start), 0), Value::Null);
        assert_eq!(deadline_at(Some(start), -5), Value::Null);
        assert_eq!(deadline_at(None, 90), Value::Null);
        assert_eq!(deadline_at(Some("not a time"), 90), Value::Null);
    }

    #[tokio::test]
    async fn an_idle_daemon_has_an_empty_overview() {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let runtime = &harness.runtime;
        let value = get_overview(
            &runtime.database,
            &runtime.ask_registry,
            Some(NOW),
            None,
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            value,
            json!({
                "now": "2027-01-15T08:00:00+00:00",
                "counts": {"running": 0, "queued": 0},
                "active": [],
                "coordinator_progress": [],
                "recent_failures": {"since": "2027-01-14T08:00:00+00:00", "count": 0, "jobs": []},
            })
        );
    }

    #[tokio::test]
    async fn a_queued_job_is_active_with_no_deadline_or_question() {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let job_id = harness.submit("do the work").await;
        let runtime = &harness.runtime;
        let value = get_overview(
            &runtime.database,
            &runtime.ask_registry,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(value["counts"], json!({"running": 0, "queued": 1}));
        let job = &value["active"][0];
        assert_eq!(job["id"], job_id);
        assert_eq!(job["state"], "queued");
        assert_eq!(job["deadline_at"], Value::Null);
        assert_eq!(job["pending_question"], Value::Null);
        assert_eq!(job["repo_root"], Value::Null);
        for key in [
            "agent",
            "title",
            "profile",
            "target",
            "effective_reasoning",
            "project_root",
            "branch",
            "created_at",
            "started_at",
            "attempt_seq",
            "attempt_started_at",
            "timeout_s",
            "steps",
        ] {
            assert!(job.get(key).is_some(), "{key}");
        }
    }

    #[tokio::test]
    async fn a_failed_job_is_a_recent_failure_and_leaves_the_active_list() {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let job_id = harness.submit("do the work").await;
        harness.fail(&job_id).await;
        let runtime = &harness.runtime;
        let value = get_overview(
            &runtime.database,
            &runtime.ask_registry,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(value["active"], json!([]));
        assert_eq!(value["recent_failures"]["count"], 1);
        let failure = &value["recent_failures"]["jobs"][0];
        assert_eq!(failure["id"], job_id);
        assert_eq!(failure["target"], "primary");
        assert!(failure["finished_at"].is_string());
    }

    #[tokio::test]
    async fn an_open_question_reports_when_it_expires() {
        let drivers = ClosureDrivers::blocking();
        let harness = Harness::start(drivers.clone()).await;
        let job_id = harness.submit("do the work").await;
        // The attempt issues its own token before it calls the driver, and a job holds one token only. A token that the
        // test issues earlier is replaced, which ends its ask.
        drivers.wait_calls(1).await;
        let registry = harness.runtime.ask_registry.clone();
        let token = registry.issue_token_with(&job_id, 0.0, None, None, 0.0);
        let ask = {
            let registry = registry.clone();
            tokio::spawn(async move { registry.ask(&token, "Which path?", 120.0, None).await })
        };
        let mut pending = false;
        for _ in 0..3000 {
            if registry.get_pending(&job_id).await.unwrap().is_some() {
                pending = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            pending,
            "the question did not become pending within 30 seconds"
        );
        let runtime = &harness.runtime;
        let value = get_overview(
            &runtime.database,
            &runtime.ask_registry,
            Some(NOW),
            None,
            None,
            None,
        )
        .await
        .unwrap();
        let question = &value["active"][0]["pending_question"];
        assert_eq!(question["text"], "Which path?");
        let expires = question["expires_at"].as_str().expect("an expiry");
        let expected = iso(NOW + 120_000_000);
        // The registry clock is monotonic and counts from the ask, so the expiry is NOW plus the time that is left of 120
        // seconds. A loaded machine can delay the overview, so the test allows 60 seconds of delay.
        assert!(
            expires <= expected.as_str() && expires > iso(NOW + 60_000_000).as_str(),
            "{expires}"
        );
        ask.abort();
    }

    #[tokio::test]
    async fn a_failure_exactly_24_hours_old_is_recent_and_an_older_one_is_not() {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let boundary = NOW - FAILURE_WINDOW_MICROS;
        let runtime = &harness.runtime;
        let database_path = runtime
            .database
            .results_dir()
            .parent()
            .unwrap()
            .join("refract.db");
        let mut ids = Vec::new();
        for finished in [boundary, boundary - 1] {
            let job_id = harness.submit("work").await;
            harness.fail(&job_id).await;
            let connection = rusqlite::Connection::open(&database_path).unwrap();
            let changed = connection
                .execute(
                    "UPDATE jobs SET finished_at = ?1, updated_at = ?1 WHERE id = ?2",
                    rusqlite::params![iso(finished), job_id],
                )
                .unwrap();
            assert_eq!(changed, 1);
            ids.push(job_id);
        }
        let value = get_overview(
            &runtime.database,
            &runtime.ask_registry,
            Some(NOW),
            None,
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(value["now"], iso(NOW));
        assert_eq!(value["recent_failures"]["since"], iso(boundary));
        assert_eq!(value["recent_failures"]["count"], 1);
        let jobs = value["recent_failures"]["jobs"].as_array().unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0]["id"], ids[0]);
    }

    fn worktree(path: &str, branch: &str) -> WorktreeEntry {
        WorktreeEntry {
            path: path.to_owned(),
            branch: branch.to_owned(),
            prunable: false,
        }
    }

    fn step(title: &str) -> ProgressStep {
        ProgressStep {
            title: title.to_owned(),
            status: "in_progress".to_owned(),
        }
    }

    #[tokio::test]
    async fn an_overview_maps_repositories_and_signals_once_for_all_unmapped_roots() {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let runtime = &harness.runtime;
        let main = harness.project.root.clone();
        let linked = harness.dir.path().join("repo/.worktrees/plan-phase-05");
        let other = harness.dir.path().join("unmapped");
        let mut jobs = Vec::new();
        for path in [&linked, &other] {
            std::fs::create_dir_all(path).unwrap();
            let project = runtime
                .resolve_project(&path.to_string_lossy())
                .await
                .unwrap();
            let request = SubmitRequest::new(project.id.clone(), "worker", "work");
            let job_id = runtime.submit(request).await.unwrap().job_id;
            jobs.push((job_id, project.root));
        }
        let main_job = harness.submit("work").await;
        let (linked_job, linked_root) = jobs[0].clone();
        let (unmapped_job, _) = jobs[1].clone();
        let repos = RepoMap::default();
        repos.refresh_with(&[&main, &linked_root], &|_| {
            Some(vec![
                worktree(&main, "main"),
                worktree(&linked_root, "refract/plan/phase-05"),
            ])
        });
        let board = ProgressBoard::new();
        let seconds = now_micros() as f64 / 1_000_000.0;
        board.publish(&main, "Plan", &[step("Phase 5")], seconds - 20.0);
        board.publish("/elsewhere", "Other", &[step("Step")], seconds - 10.0);
        let signals = AtomicUsize::new(0);
        let signal = || {
            signals.fetch_add(1, Ordering::SeqCst);
        };
        let overview = |board, repos| {
            get_overview(
                &runtime.database,
                &runtime.ask_registry,
                None,
                board,
                repos,
                Some(&signal),
            )
        };

        let value = overview(Some(&board), Some(&repos)).await.unwrap();
        // An unmapped job and an unmapped snapshot in one call signal once.
        assert_eq!(signals.swap(0, Ordering::SeqCst), 1);
        let active = value["active"].as_array().unwrap();
        let job = |id: &str| active.iter().find(|job| job["id"] == id).unwrap();
        let repo_root = job(&main_job)["repo_root"].clone();
        assert!(repo_root.is_string());
        assert_eq!(job(&main_job)["branch"], "main");
        assert_eq!(job(&linked_job)["repo_root"], repo_root);
        assert_eq!(job(&linked_job)["branch"], "refract/plan/phase-05");
        assert_eq!(job(&linked_job)["project_root"], json!(linked_root));
        assert_eq!(job(&unmapped_job)["repo_root"], Value::Null);
        assert_eq!(job(&unmapped_job)["branch"], Value::Null);
        let cards = value["coordinator_progress"].as_array().unwrap();
        let card = |title: &str| cards.iter().find(|card| card["title"] == title).unwrap();
        assert_eq!(card("Plan")["main_repo_root"], repo_root);
        assert_eq!(card("Plan")["branch"], "main");
        assert_eq!(card("Other")["main_repo_root"], Value::Null);

        // Only unmapped jobs also signal once.
        overview(None, Some(&repos)).await.unwrap();
        assert_eq!(signals.swap(0, Ordering::SeqCst), 1);

        // Without a repository map every repository field is null and nothing signals.
        let value = overview(Some(&board), None).await.unwrap();
        for job in value["active"].as_array().unwrap() {
            assert_eq!(
                (&job["repo_root"], &job["branch"]),
                (&Value::Null, &Value::Null)
            );
        }
        for card in value["coordinator_progress"].as_array().unwrap() {
            assert_eq!(card["main_repo_root"], Value::Null);
        }
        assert_eq!(signals.load(Ordering::SeqCst), 0);
    }
}
