//! Port of `server/src/refract/scheduling/progress.py`: in-memory Coordinator progress snapshots per repository.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::config::inspection::iso_utc;

pub const EXPIRY_SECONDS: f64 = 600.0;
pub const IDLE_EXPIRY_SECONDS: f64 = 3600.0;
const REMOVED_WORKTREES_GROUP: &str = "Removed worktrees";

/// The current time in seconds since the Unix epoch.
pub fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

/// The comparison key of a repository path. It is pure string work, case normalized on Windows, and it never
/// touches the file system. It ports `repo_compare_key` of `api/http/repos.py`.
pub fn repo_compare_key(path: &str) -> String {
    if path.is_empty() || path == REMOVED_WORKTREES_GROUP {
        return path.to_owned();
    }
    let posix = path.replace('\\', "/");
    let normalized = if posix.len() == 3 && &posix[1..3] == ":/" {
        posix
    } else {
        pure_posix(&posix)
    };
    if cfg!(windows) {
        normalized.to_lowercase().replace('/', "\\")
    } else {
        normalized
    }
}

/// `PurePosixPath(path).as_posix()`: collapse repeated slashes and `.` segments, and drop a trailing slash.
fn pure_posix(path: &str) -> String {
    if path.is_empty() {
        return ".".to_owned();
    }
    let rooted = path.starts_with('/');
    // POSIX keeps exactly two leading slashes, and one for three or more.
    let leading = if path.starts_with("//") && !path.starts_with("///") {
        "//"
    } else if rooted {
        "/"
    } else {
        ""
    };
    let parts: Vec<&str> = path
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    if parts.is_empty() {
        return if leading.is_empty() {
            ".".to_owned()
        } else {
            leading.to_owned()
        };
    }
    format!("{leading}{}", parts.join("/"))
}

/// One step of a progress list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgressStep {
    pub title: String,
    pub status: String,
}

/// A snapshot as the dashboard reads it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgressSnapshot {
    pub repo_root: String,
    pub title: String,
    pub steps: Vec<ProgressStep>,
    pub first_seen_at: String,
    pub updated_at: String,
    pub finished_at: Option<String>,
}

/// The ISO 8601 UTC text of a time in seconds since the epoch, like `datetime.isoformat()`.
pub fn format_utc(ts: f64) -> String {
    let micros = (ts * 1_000_000.0).round() as i64;
    iso_utc(
        micros.div_euclid(1_000_000),
        micros.rem_euclid(1_000_000) as u32,
    )
}

struct Entry {
    repo_root: String,
    title: String,
    steps: Vec<ProgressStep>,
    first_seen_at: f64,
    updated_at: f64,
    finished_at: Option<f64>,
    version: u64,
}

#[derive(Default)]
struct State {
    entries: HashMap<String, Entry>,
    version: u64,
}

/// The latest Coordinator progress of each repository, with completion and idle expiry.
pub struct ProgressBoard {
    state: Mutex<State>,
    expiry_s: f64,
    idle_expiry_s: f64,
}

impl Default for ProgressBoard {
    fn default() -> Self {
        Self::with_expiry(EXPIRY_SECONDS, IDLE_EXPIRY_SECONDS)
    }
}

impl ProgressBoard {
    pub fn new() -> Self {
        Self::default()
    }

    /// A board with its own expiry times, in seconds after completion and after the last update.
    pub fn with_expiry(expiry_s: f64, idle_expiry_s: f64) -> Self {
        Self {
            state: Mutex::new(State::default()),
            expiry_s,
            idle_expiry_s,
        }
    }

    /// The expiry time of a finished entry. A test can lower it.
    pub fn expiry_s(&self) -> f64 {
        self.expiry_s
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// When the entry expires: after completion, or after a long time with no update.
    fn deadline(&self, entry: &Entry) -> f64 {
        match entry.finished_at {
            Some(finished) => finished + self.expiry_s,
            None => entry.updated_at + self.idle_expiry_s,
        }
    }

    fn prune(&self, state: &mut State, now: f64) {
        let expired: Vec<String> = state
            .entries
            .iter()
            .filter(|(_, entry)| now >= self.deadline(entry))
            .map(|(key, _)| key.clone())
            .collect();
        for key in expired {
            state.entries.remove(&key);
        }
    }

    /// Record the latest snapshot of `root`. A new run restarts `first_seen_at`.
    pub fn publish(&self, root: &str, title: &str, steps: &[ProgressStep], now: f64) {
        let key = repo_compare_key(root);
        let copied: Vec<ProgressStep> = steps.to_vec();
        let finished = !copied.is_empty()
            && copied
                .iter()
                .all(|step| matches!(step.status.as_str(), "done" | "skipped"));
        let mut state = self.state();
        self.prune(&mut state, now);
        let identical_resend = state.entries.get(&key).is_some_and(|existing| {
            finished
                && existing.finished_at.is_some()
                && existing.title == title
                && existing.steps == copied
        });
        let (first_seen, finished_at) = match state.entries.get(&key) {
            Some(existing) if identical_resend => (existing.first_seen_at, existing.finished_at),
            Some(existing) if existing.finished_at.is_none() => {
                (existing.first_seen_at, finished.then_some(now))
            }
            _ => (now, finished.then_some(now)),
        };
        state.version += 1;
        let version = state.version;
        state.entries.insert(
            key,
            Entry {
                repo_root: root.to_owned(),
                title: title.to_owned(),
                steps: copied,
                first_seen_at: first_seen,
                updated_at: now,
                finished_at,
                version,
            },
        );
    }

    /// The active and the unexpired finished snapshots, newest `updated_at` first.
    pub fn snapshots(&self, now: f64) -> Vec<ProgressSnapshot> {
        let mut state = self.state();
        self.prune(&mut state, now);
        let mut ordered: Vec<&Entry> = state.entries.values().collect();
        ordered.sort_by(|left, right| {
            right
                .updated_at
                .total_cmp(&left.updated_at)
                .then(right.version.cmp(&left.version))
                .then_with(|| left.repo_root.cmp(&right.repo_root))
        });
        ordered
            .into_iter()
            .map(|entry| ProgressSnapshot {
                repo_root: entry.repo_root.clone(),
                title: entry.title.clone(),
                steps: entry.steps.clone(),
                first_seen_at: format_utc(entry.first_seen_at),
                updated_at: format_utc(entry.updated_at),
                finished_at: entry.finished_at.map(format_utc),
            })
            .collect()
    }

    /// The `repo_root` of each stored entry. It neither prunes nor changes any entry.
    pub fn roots(&self) -> Vec<String> {
        self.state()
            .entries
            .values()
            .map(|entry| entry.repo_root.clone())
            .collect()
    }

    /// The version and the deadline of `root` when it has a snapshot.
    pub fn expiry_target(&self, root: &str) -> Option<(u64, f64)> {
        let state = self.state();
        state
            .entries
            .get(&repo_compare_key(root))
            .map(|entry| (entry.version, self.deadline(entry)))
    }

    /// Remove `root` only if its version matches and the expiry has elapsed. Return whether it was removed, and
    /// the seconds that remain otherwise.
    pub fn expire_if_matching(&self, root: &str, expected_version: u64, now: f64) -> (bool, f64) {
        let key = repo_compare_key(root);
        let mut state = self.state();
        let Some(entry) = state.entries.get(&key) else {
            return (false, 0.0);
        };
        if entry.version != expected_version {
            return (false, 0.0);
        }
        let remaining = self.deadline(entry) - now;
        if remaining > 0.001 {
            return (false, remaining);
        }
        state.entries.remove(&key);
        (true, 0.0)
    }

    /// Remove `root` only if its snapshot still has the `updated_at` that the caller saw.
    pub fn remove_if_matching(&self, root: &str, updated_at: &str) -> bool {
        let key = repo_compare_key(root);
        let mut state = self.state();
        match state.entries.get(&key) {
            Some(entry) if format_utc(entry.updated_at) == updated_at => {
                state.entries.remove(&key);
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steps(statuses: &[&str]) -> Vec<ProgressStep> {
        statuses
            .iter()
            .enumerate()
            .map(|(index, status)| ProgressStep {
                title: format!("Step {}", index + 1),
                status: (*status).to_owned(),
            })
            .collect()
    }

    fn approx(left: f64, right: f64) -> bool {
        (left - right).abs() < 1e-6
    }

    #[test]
    fn last_update_wins_and_orders_newest_first() {
        let board = ProgressBoard::new();
        board.publish(
            "/repo/a",
            "Phase 1",
            &steps(&["in_progress", "pending"]),
            100.0,
        );
        board.publish(
            "/repo/b",
            "Phase 2",
            &steps(&["done", "in_progress"]),
            110.0,
        );
        board.publish(
            "/repo/a",
            "Phase 1 updated",
            &steps(&["done", "in_progress"]),
            120.0,
        );
        let items = board.snapshots(125.0);
        let roots: Vec<&str> = items.iter().map(|item| item.repo_root.as_str()).collect();
        assert_eq!(roots, ["/repo/a", "/repo/b"]);
        assert_eq!(items[0].title, "Phase 1 updated");
        assert_eq!(items[0].steps, steps(&["done", "in_progress"]));
        assert_eq!(items[0].finished_at, None);
        assert_eq!(items[0].first_seen_at, "1970-01-01T00:01:40+00:00");
        assert_eq!(items[0].updated_at, "1970-01-01T00:02:00+00:00");
        let keys: Vec<String> = serde_json::to_value(&items[0])
            .unwrap()
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        let mut sorted = keys.clone();
        sorted.sort();
        assert_eq!(
            sorted,
            [
                "finished_at",
                "first_seen_at",
                "repo_root",
                "steps",
                "title",
                "updated_at"
            ]
        );
    }

    #[test]
    fn finished_rules_and_expiry() {
        let board = ProgressBoard::new();
        // A failed step is not finished.
        board.publish(
            "/repo/a",
            "With failure",
            &steps(&["done", "failed"]),
            100.0,
        );
        assert_eq!(board.snapshots(1000.0)[0].finished_at, None);
        // All done or skipped marks finished_at.
        board.publish("/repo/a", "All done", &steps(&["done", "skipped"]), 1100.0);
        let finished = board.snapshots(1100.0)[0].finished_at.clone();
        assert!(finished.is_some());
        // An identical finished resend keeps finished_at.
        board.publish("/repo/a", "All done", &steps(&["done", "skipped"]), 1200.0);
        assert_eq!(board.snapshots(1200.0)[0].finished_at, finished);
        // The entry stays before 600 s from the original finished_at and is gone at 600 s.
        assert_eq!(board.snapshots(1699.9).len(), 1);
        assert!(board.snapshots(1700.0).is_empty());
    }

    #[test]
    fn a_new_unfinished_list_clears_finished_at() {
        let board = ProgressBoard::new();
        board.publish("/repo/a", "Wave 1", &steps(&["done"]), 100.0);
        assert!(board.snapshots(100.0)[0].finished_at.is_some());
        board.publish(
            "/repo/a",
            "Wave 2",
            &steps(&["in_progress", "pending"]),
            200.0,
        );
        let snapshot = &board.snapshots(900.0)[0];
        assert_eq!(snapshot.title, "Wave 2");
        assert_eq!(snapshot.finished_at, None);
    }

    #[test]
    fn repo_keys_ignore_backslashes_and_repeated_slashes() {
        let board = ProgressBoard::new();
        board.publish("C:\\Work\\Repo", "First", &steps(&["pending"]), 10.0);
        board.publish("C:/Work/Repo", "Second", &steps(&["done"]), 20.0);
        let items = board.snapshots(25.0);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "Second");
        assert_eq!(
            repo_compare_key("/a//b/./c/"),
            if cfg!(windows) { "\\a\\b\\c" } else { "/a/b/c" }
        );
        assert_eq!(repo_compare_key(""), "");
        assert_eq!(repo_compare_key("Removed worktrees"), "Removed worktrees");
    }

    #[test]
    fn first_seen_at_restarts_for_a_new_run_and_stays_on_resend() {
        let board = ProgressBoard::new();
        board.publish(
            "/repo/a",
            "Run 1",
            &steps(&["in_progress", "pending"]),
            100.0,
        );
        board.publish("/repo/a", "Run 1", &steps(&["done", "in_progress"]), 120.0);
        let snapshot = board.snapshots(120.0).remove(0);
        let run_start = snapshot.first_seen_at.clone();
        assert_ne!(snapshot.updated_at, run_start);
        // Completing the run keeps first_seen_at from the start of run 1.
        board.publish("/repo/a", "Run 1", &steps(&["done", "done"]), 150.0);
        let snapshot = board.snapshots(150.0).remove(0);
        assert_eq!(snapshot.first_seen_at, run_start);
        let finished = snapshot.finished_at.clone();
        assert!(finished.is_some());
        // An identical finished resend keeps both times.
        board.publish("/repo/a", "Run 1", &steps(&["done", "done"]), 180.0);
        let snapshot = board.snapshots(180.0).remove(0);
        assert_eq!(
            (snapshot.first_seen_at.as_str(), snapshot.finished_at),
            (run_start.as_str(), finished)
        );
        // A new unfinished publish after a finished run restarts first_seen_at.
        board.publish(
            "/repo/a",
            "Run 2",
            &steps(&["in_progress", "pending"]),
            220.0,
        );
        let snapshot = board.snapshots(220.0).remove(0);
        assert_eq!(snapshot.first_seen_at, snapshot.updated_at);
        assert_ne!(snapshot.first_seen_at, run_start);
        assert_eq!(snapshot.finished_at, None);
        // A different finished run after a finished run restarts it too.
        board.publish("/repo/a", "Run 2", &steps(&["done", "done"]), 250.0);
        let run2_start = board.snapshots(250.0).remove(0).first_seen_at;
        board.publish("/repo/a", "Run 3", &steps(&["done"]), 300.0);
        let snapshot = board.snapshots(300.0).remove(0);
        assert_eq!(snapshot.first_seen_at, snapshot.updated_at);
        assert_ne!(snapshot.first_seen_at, run2_start);
    }

    #[test]
    fn roots_does_not_prune_an_expired_entry() {
        let board = ProgressBoard::new();
        board.publish("/repo/a", "Run", &steps(&["done"]), 100.0);
        let (version, deadline) = board.expiry_target("/repo/a").unwrap();
        assert!(approx(deadline, 100.0 + EXPIRY_SECONDS));
        assert_eq!(board.roots(), ["/repo/a"]);
        assert_eq!(
            board.expire_if_matching("/repo/a", version, deadline + 1.0),
            (true, 0.0)
        );
        assert!(board.roots().is_empty());
    }

    #[test]
    fn an_unfinished_snapshot_drops_after_the_idle_period() {
        let board = ProgressBoard::new();
        board.publish("/repo/a", "Run", &steps(&["in_progress", "pending"]), 100.0);
        let idle = IDLE_EXPIRY_SECONDS;
        assert!(approx(
            board.expiry_target("/repo/a").unwrap().1,
            100.0 + idle
        ));
        // A new update moves the idle deadline.
        board.publish("/repo/a", "Run", &steps(&["done", "in_progress"]), 200.0);
        assert_eq!(board.snapshots(100.0 + idle).len(), 1);
        assert_eq!(board.snapshots(200.0 + idle - 0.1).len(), 1);
        assert!(board.snapshots(200.0 + idle).is_empty());
    }

    #[test]
    fn a_finished_snapshot_keeps_its_completion_deadline() {
        let board = ProgressBoard::new();
        board.publish("/repo/a", "Run", &steps(&["done"]), 100.0);
        assert!(approx(
            board.expiry_target("/repo/a").unwrap().1,
            100.0 + EXPIRY_SECONDS
        ));
    }

    #[test]
    fn a_stale_version_or_early_expiry_keeps_the_entry() {
        let board = ProgressBoard::new();
        board.publish("/repo/a", "Run", &steps(&["done"]), 100.0);
        let (version, deadline) = board.expiry_target("/repo/a").unwrap();
        assert_eq!(
            board.expire_if_matching("/repo/a", version + 1, deadline + 5.0),
            (false, 0.0)
        );
        let (expired, remaining) = board.expire_if_matching("/repo/a", version, deadline - 5.0);
        assert!(!expired);
        assert!(approx(remaining, 5.0));
        assert_eq!(
            board.expire_if_matching("/missing", 1, deadline),
            (false, 0.0)
        );
    }

    #[test]
    fn remove_if_matching_needs_the_same_updated_at() {
        let board = ProgressBoard::new();
        board.publish("C:\\Work\\Repo", "Run", &steps(&["in_progress"]), 100.0);
        let seen = board.snapshots(100.0)[0].updated_at.clone();
        board.publish(
            "C:\\Work\\Repo",
            "Run",
            &steps(&["done", "in_progress"]),
            110.0,
        );
        assert!(!board.remove_if_matching("C:/Work/Repo", &seen));
        assert_eq!(board.snapshots(110.0).len(), 1);
        let latest = board.snapshots(110.0)[0].updated_at.clone();
        assert!(board.remove_if_matching("C:/Work/Repo", &latest));
        assert!(board.snapshots(110.0).is_empty());
        assert!(!board.remove_if_matching("C:/Work/Repo", &latest));
    }
}
