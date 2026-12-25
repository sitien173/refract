//! The map from a project root to its repository, its branch, and
//! whether its worktree is gone. A background refresher fills the map from `git worktree list` once a minute, and
//! when a route finds a root that the map does not know. A lookup reads the map only. It never touches the file system.

use std::collections::HashMap;
use std::future::Future;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use indexmap::IndexMap;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use crate::runtime::Runtime;
use crate::store::py_splitlines;

pub const REMOVED_WORKTREES_GROUP: &str = "Removed worktrees";
pub const GIT_TIMEOUT_S: u64 = 10;
pub const REFRESH_INTERVAL_S: f64 = 60.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeEntry {
    pub path: String,
    pub branch: String,
    pub prunable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoInfo {
    pub repo_root: String,
    pub branch: String,
    pub removed: bool,
}

/// `os.path.normcase`: lower case with backslashes on Windows, no change elsewhere.
pub fn normcase(path: &str) -> String {
    if cfg!(windows) {
        path.to_lowercase().replace('/', "\\")
    } else {
        path.to_owned()
    }
}

/// The path without the verbatim prefix that Windows `canonicalize` adds.
fn strip_verbatim(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return PathBuf::from(rest);
        }
    }
    path
}

/// `Path.resolve()` with no strict mode: the part of the path that exists is resolved, and the rest is appended.
fn resolve(path: &Path) -> Option<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(path)
    };
    let mut existing = absolute.clone();
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(resolved) = std::fs::canonicalize(&existing) {
            let mut result = strip_verbatim(resolved);
            for part in rest.iter().rev() {
                if part == ".." {
                    result.pop();
                } else if part != "." {
                    result.push(part);
                }
            }
            return Some(result);
        }
        let name = existing.file_name()?.to_owned();
        rest.push(name);
        if !existing.pop() {
            return None;
        }
    }
}

/// Normalize a filesystem path to resolved POSIX form. Empty and sentinel values stay as they are.
pub fn normalize_path(path: &str) -> String {
    if path.is_empty() || path == REMOVED_WORKTREES_GROUP {
        return path.to_owned();
    }
    resolve(Path::new(path))
        .unwrap_or_else(|| PathBuf::from(path))
        .to_string_lossy()
        .replace('\\', "/")
}

/// A pure-string, case-normalized comparison key that never touches the file system.
pub fn repo_compare_key(path: &str) -> String {
    crate::scheduling::progress::repo_compare_key(path)
}

/// The parts of a normalized path, the anchor first, so that two paths compare by prefix.
fn path_parts(norm_path: &str) -> Vec<String> {
    let folded = normcase(norm_path);
    let separator = if cfg!(windows) { '\\' } else { '/' };
    let mut parts = Vec::new();
    let mut rest = folded.as_str();
    let bytes = rest.as_bytes();
    if cfg!(windows) && bytes.len() >= 2 && bytes[1] == b':' {
        let end = if bytes.get(2) == Some(&b'\\') { 3 } else { 2 };
        parts.push(rest[..end].to_owned());
        rest = &rest[end..];
    } else if rest.starts_with(separator) {
        parts.push(separator.to_string());
    }
    parts.extend(
        rest.split(separator)
            .filter(|part| !part.is_empty() && *part != ".")
            .map(str::to_owned),
    );
    parts
}

fn path_exists(norm_path: &str) -> bool {
    Path::new(norm_path).exists()
}

/// Parse `git worktree list --porcelain` output into entries.
pub fn parse_worktree_porcelain(output: &str) -> Vec<WorktreeEntry> {
    let mut entries = Vec::new();
    let mut current: Option<String> = None;
    let mut branch = String::new();
    let mut prunable = false;
    let mut flush = |current: &mut Option<String>, branch: &mut String, prunable: &mut bool| {
        if let Some(path) = current.take() {
            entries.push(WorktreeEntry {
                path,
                branch: std::mem::take(branch),
                prunable: std::mem::take(prunable),
            });
        }
        branch.clear();
        *prunable = false;
    };
    for line in py_splitlines(output) {
        if line.is_empty() {
            flush(&mut current, &mut branch, &mut prunable);
            continue;
        }
        if let Some(path) = line.strip_prefix("worktree ") {
            flush(&mut current, &mut branch, &mut prunable);
            current = Some(path.to_owned());
        } else if current.is_none() {
            continue;
        } else if let Some(name) = line.strip_prefix("branch ") {
            branch = name.strip_prefix("refs/heads/").unwrap_or(name).to_owned();
        } else if line == "prunable" || line.starts_with("prunable ") {
            prunable = true;
        }
    }
    flush(&mut current, &mut branch, &mut prunable);
    entries
}

/// The worktrees of the repository at `root`, or `None` when git fails, times out, or lists none.
fn run_git_worktree_list(root: &str) -> Option<Vec<WorktreeEntry>> {
    let mut command = Command::new("git");
    command
        .args(["-C", root, "worktree", "list", "--porcelain"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stdout.read_to_end(&mut buffer);
        buffer
    });
    let deadline = Instant::now() + Duration::from_secs(GIT_TIMEOUT_S);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let output = reader.join().ok()?;
    if !status.success() {
        return None;
    }
    let entries = parse_worktree_porcelain(&String::from_utf8_lossy(&output));
    (!entries.is_empty()).then_some(entries)
}

/// The value of the candidate that sits deepest above `target_path`.
fn deepest_containing<T: Clone>(
    target_path: &str,
    candidates: impl IntoIterator<Item = (Vec<String>, T)>,
) -> Option<T> {
    let target_parts = path_parts(target_path);
    let mut best_depth: Option<usize> = None;
    let mut best_value = None;
    for (parts, value) in candidates {
        let depth = parts.len();
        if depth < target_parts.len()
            && best_depth.is_none_or(|best| depth > best)
            && target_parts[..depth] == parts[..]
        {
            best_depth = Some(depth);
            best_value = Some(value);
        }
    }
    best_value
}

/// The git query of one repository root. A test replaces it.
pub type GitLister<'a> = &'a dyn Fn(&str) -> Option<Vec<WorktreeEntry>>;

/// A thread-safe map from project root to repository metadata.
#[derive(Default)]
pub struct RepoMap {
    entries: Mutex<Arc<HashMap<String, RepoInfo>>>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl RepoMap {
    /// Refresh the entries for `roots` by invoking git once per existing repository.
    pub fn refresh<S: AsRef<str>>(&self, roots: &[S]) {
        self.refresh_with(roots, &run_git_worktree_list);
    }

    pub fn refresh_with<S: AsRef<str>>(&self, roots: &[S], git: GitLister<'_>) {
        let mut unique_roots: IndexMap<String, String> = IndexMap::new();
        let mut raw_by_key: HashMap<String, Vec<String>> = HashMap::new();
        for raw in roots {
            let raw = raw.as_ref();
            if raw.is_empty() {
                continue;
            }
            let norm = normalize_path(raw);
            let key = normcase(&norm);
            unique_roots.entry(key.clone()).or_insert(norm);
            raw_by_key.entry(key).or_default().push(raw.to_owned());
        }

        let (mut existing, mut missing) = (Vec::new(), Vec::new());
        for (key, norm) in &unique_roots {
            if path_exists(norm) {
                existing.push((key.clone(), norm.clone()));
            } else {
                missing.push((key.clone(), norm.clone()));
            }
        }

        let mut norm_entries: HashMap<String, RepoInfo> = HashMap::new();
        let mut extra_aliases: Vec<(String, RepoInfo)> = Vec::new();
        let mut known_existing: IndexMap<String, (Vec<String>, String)> = IndexMap::new();

        for (key, norm) in &existing {
            if norm_entries.contains_key(key) {
                continue;
            }
            let Some(worktrees) = git(norm) else {
                norm_entries.insert(
                    key.clone(),
                    RepoInfo {
                        repo_root: norm.clone(),
                        branch: String::new(),
                        removed: false,
                    },
                );
                known_existing.insert(key.clone(), (path_parts(norm), norm.clone()));
                continue;
            };
            let repo_root = normalize_path(&worktrees[0].path);
            let mut listed: Vec<(Vec<String>, RepoInfo)> = Vec::new();
            for worktree in &worktrees {
                let wt_norm = normalize_path(&worktree.path);
                let wt_key = normcase(&wt_norm);
                let wt_removed = worktree.prunable || !path_exists(&wt_norm);
                let info = RepoInfo {
                    repo_root: repo_root.clone(),
                    branch: worktree.branch.clone(),
                    removed: wt_removed,
                };
                let wt_parts = path_parts(&wt_norm);
                norm_entries.insert(wt_key.clone(), info.clone());
                extra_aliases.push((wt_norm, info.clone()));
                extra_aliases.push((worktree.path.clone(), info.clone()));
                listed.push((wt_parts.clone(), info));
                if !wt_removed {
                    known_existing.insert(wt_key, (wt_parts, repo_root.clone()));
                }
            }
            if !norm_entries.contains_key(key) {
                let contained = deepest_containing(norm, listed);
                norm_entries.insert(
                    key.clone(),
                    contained.unwrap_or(RepoInfo {
                        repo_root: repo_root.clone(),
                        branch: String::new(),
                        removed: false,
                    }),
                );
            }
            let own = &norm_entries[key];
            if !known_existing.contains_key(key) && !own.removed {
                known_existing.insert(key.clone(), (path_parts(norm), own.repo_root.clone()));
            }
        }

        for (key, norm) in &missing {
            if norm_entries.contains_key(key) {
                continue;
            }
            let repo_root = deepest_containing(norm, known_existing.values().cloned())
                .unwrap_or_else(|| REMOVED_WORKTREES_GROUP.to_owned());
            norm_entries.insert(
                key.clone(),
                RepoInfo {
                    repo_root,
                    branch: String::new(),
                    removed: true,
                },
            );
        }

        let mut final_entries = norm_entries.clone();
        for (alias, info) in extra_aliases {
            final_entries.insert(normcase(&alias), info.clone());
            final_entries.insert(alias, info);
        }
        for (key, norm) in &unique_roots {
            let info = norm_entries[key].clone();
            final_entries.insert(norm.clone(), info.clone());
            for raw in raw_by_key.get(key).into_iter().flatten() {
                final_entries.insert(raw.clone(), info.clone());
                final_entries.insert(normcase(raw), info.clone());
            }
        }
        *locked(&self.entries) = Arc::new(final_entries);
    }

    /// Replace the map with `entries`, for a route test that needs no repository on disk.
    #[cfg(test)]
    pub fn set_entries(&self, entries: impl IntoIterator<Item = (String, RepoInfo)>) {
        *locked(&self.entries) = Arc::new(entries.into_iter().collect());
    }

    /// The repository info of `root` from the cached map, without touching the file system.
    pub fn lookup(&self, root: &str) -> Option<RepoInfo> {
        if root.is_empty() {
            return None;
        }
        let entries = locked(&self.entries).clone();
        entries
            .get(root)
            .or_else(|| entries.get(&normcase(root)))
            .cloned()
    }
}

/// How the refresher reads the roots that it maps.
pub type RootsLoader =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Vec<String>> + Send>> + Send + Sync>;

/// Refreshes a `RepoMap` in a background task, and wakes on demand.
pub struct RepoRefresher {
    wake: Arc<Notify>,
    task: JoinHandle<()>,
}

impl RepoRefresher {
    /// Map the tracked project roots and the roots of the Coordinator progress snapshots.
    pub fn start(repos: Arc<RepoMap>, runtime: Arc<Runtime>) -> Self {
        let loader: RootsLoader = Arc::new(move || {
            let runtime = runtime.clone();
            Box::pin(async move {
                let mut roots: Vec<String> = match runtime.database.projects().await {
                    Ok(projects) => projects.into_iter().map(|project| project.root).collect(),
                    Err(error) => {
                        tracing::warn!(event = "dashboard.repo_refresh_failed", error = %error, "Repository map refresh failed");
                        Vec::new()
                    }
                };
                roots.extend(
                    runtime
                        .progress_board
                        .roots()
                        .into_iter()
                        .filter(|root| !root.is_empty()),
                );
                roots
            })
        });
        Self::with_loader(repos, loader, Duration::from_secs_f64(REFRESH_INTERVAL_S))
    }

    pub fn with_loader(repos: Arc<RepoMap>, loader: RootsLoader, interval: Duration) -> Self {
        let wake = Arc::new(Notify::new());
        let waiting = wake.clone();
        let task = tokio::spawn(async move {
            loop {
                let roots = loader().await;
                let map = repos.clone();
                if let Err(error) = tokio::task::spawn_blocking(move || map.refresh(&roots)).await {
                    tracing::warn!(event = "dashboard.repo_refresh_failed", error = %error, "Repository map refresh failed");
                }
                let _ = tokio::time::timeout(interval, waiting.notified()).await;
            }
        });
        Self { wake, task }
    }

    /// Wake the refresher to run at once. It is safe from any thread.
    pub fn signal(&self) {
        self.wake.notify_one();
    }

    pub fn stop(self) {
        self.task.abort();
    }
}

impl Drop for RepoRefresher {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::api::http::common::{DashboardOptions, DashboardState};
    use crate::runtime::test_support::{ClosureDrivers, Harness};
    use crate::scheduling::progress::ProgressStep;

    fn norm(path: &Path) -> String {
        resolve(path).unwrap().to_string_lossy().replace('\\', "/")
    }

    fn info(root: &str, branch: &str, removed: bool) -> RepoInfo {
        RepoInfo {
            repo_root: root.to_owned(),
            branch: branch.to_owned(),
            removed,
        }
    }

    type Answer = Box<dyn Fn(&str) -> Option<String>>;

    /// A fake `git worktree list`: `answer` maps a root to the porcelain text. `None` is a git failure.
    struct FakeGit {
        calls: RefCell<Vec<String>>,
        answer: Answer,
    }

    impl FakeGit {
        fn new(answer: impl Fn(&str) -> Option<String> + 'static) -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
                answer: Box::new(answer),
            }
        }

        fn same(porcelain: String) -> Self {
            Self::new(move |_| Some(porcelain.clone()))
        }

        fn list(&self, root: &str) -> Option<Vec<WorktreeEntry>> {
            self.calls.borrow_mut().push(root.to_owned());
            let entries = parse_worktree_porcelain(&(self.answer)(root)?);
            (!entries.is_empty()).then_some(entries)
        }

        fn refresh(&self, map: &RepoMap, roots: &[String]) {
            map.refresh_with(roots, &|root| self.list(root));
        }
    }

    fn text(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn parse_worktree_porcelain_handles_branches_detached_bare_prunable_and_crlf() {
        let porcelain = "worktree /repos/my app\r\nHEAD 1111\r\nbranch refs/heads/main\r\n\r\n\
            worktree /repos/my app/.claude/worktrees/feat\r\nHEAD 2222\r\nbranch refs/heads/feat/sub-branch\r\nlocked reason with spaces\r\n\r\n\
            worktree /repos/detached\r\nHEAD 3333\r\ndetached\r\n\r\n\
            worktree /repos/gone\r\nHEAD 4444\r\nbranch refs/heads/old\r\nprunable gitdir file points to non-existent location\r\n";
        let entry = |path: &str, branch: &str, prunable: bool| WorktreeEntry {
            path: path.to_owned(),
            branch: branch.to_owned(),
            prunable,
        };
        assert_eq!(
            parse_worktree_porcelain(porcelain),
            vec![
                entry("/repos/my app", "main", false),
                entry(
                    "/repos/my app/.claude/worktrees/feat",
                    "feat/sub-branch",
                    false
                ),
                entry("/repos/detached", "", false),
                entry("/repos/gone", "old", true),
            ]
        );
        let bare = "worktree /repos/bare.git\nbare\n\nworktree /repos/wt-main\nHEAD 5555\nbranch refs/heads/main\n";
        assert_eq!(
            parse_worktree_porcelain(bare),
            vec![
                entry("/repos/bare.git", "", false),
                entry("/repos/wt-main", "main", false)
            ]
        );
        assert_eq!(parse_worktree_porcelain(""), vec![]);
        assert_eq!(parse_worktree_porcelain("branch refs/heads/x\n"), vec![]);
    }

    #[test]
    fn a_normal_repo_is_listed_once_and_a_lookup_before_refresh_finds_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let git = FakeGit::same(format!(
            "worktree {}\nHEAD aaa\nbranch refs/heads/main\n",
            norm(&repo)
        ));
        let map = RepoMap::default();
        assert_eq!(map.lookup(&text(&repo)), None);
        git.refresh(&map, &[text(&repo)]);
        assert_eq!(
            map.lookup(&text(&repo)),
            Some(info(&norm(&repo), "main", false))
        );
        assert_eq!(*git.calls.borrow(), vec![norm(&repo)]);
    }

    #[test]
    fn linked_worktrees_query_git_once_per_repo() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("repo");
        let wt1 = main.join(".claude").join("worktrees").join("wt1");
        let wt2 = dir.path().join("external-wt2");
        for path in [&wt1, &wt2] {
            std::fs::create_dir_all(path).unwrap();
        }
        let git = FakeGit::same(format!(
            "worktree {m}\nHEAD 111\nbranch refs/heads/main\n\nworktree {a}\nHEAD 222\nbranch refs/heads/feat/a\n\nworktree {b}\nHEAD 333\ndetached\n",
            m = norm(&main),
            a = norm(&wt1),
            b = norm(&wt2),
        ));
        let map = RepoMap::default();
        git.refresh(&map, &[text(&wt1), text(&main), text(&wt2)]);
        assert_eq!(git.calls.borrow().len(), 1);
        assert_eq!(
            map.lookup(&text(&main)),
            Some(info(&norm(&main), "main", false))
        );
        assert_eq!(
            map.lookup(&text(&wt1)),
            Some(info(&norm(&main), "feat/a", false))
        );
        assert_eq!(map.lookup(&text(&wt2)), Some(info(&norm(&main), "", false)));
    }

    #[test]
    fn a_bare_repository_is_the_repo_root_of_its_worktrees() {
        let dir = tempfile::tempdir().unwrap();
        let (bare, wt_a, wt_b) = (
            dir.path().join("project.git"),
            dir.path().join("wt-a"),
            dir.path().join("wt-b"),
        );
        for path in [&bare, &wt_a, &wt_b] {
            std::fs::create_dir(path).unwrap();
        }
        let git = FakeGit::same(format!(
            "worktree {}\nbare\n\nworktree {}\nHEAD 111\nbranch refs/heads/main\n\nworktree {}\nHEAD 222\nbranch refs/heads/dev\n",
            norm(&bare),
            norm(&wt_a),
            norm(&wt_b),
        ));
        let map = RepoMap::default();
        git.refresh(&map, &[text(&wt_a), text(&wt_b), text(&bare)]);
        assert_eq!(git.calls.borrow().len(), 1);
        assert_eq!(
            map.lookup(&text(&bare)),
            Some(info(&norm(&bare), "", false))
        );
        assert_eq!(
            map.lookup(&text(&wt_a)),
            Some(info(&norm(&bare), "main", false))
        );
        assert_eq!(
            map.lookup(&text(&wt_b)),
            Some(info(&norm(&bare), "dev", false))
        );
    }

    #[test]
    fn a_submodule_keeps_its_own_repo_root() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("parent");
        let sub = parent.join("libs").join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let (parent_norm, sub_norm) = (norm(&parent), norm(&sub));
        let git = {
            let (parent_norm, sub_norm) = (parent_norm.clone(), sub_norm.clone());
            FakeGit::new(move |root| {
                if root == parent_norm {
                    Some(format!(
                        "worktree {parent_norm}\nHEAD 111\nbranch refs/heads/main\n"
                    ))
                } else if root == sub_norm {
                    Some(format!(
                        "worktree {sub_norm}\nHEAD 222\nbranch refs/heads/sub-main\n"
                    ))
                } else {
                    None
                }
            })
        };
        let map = RepoMap::default();
        git.refresh(&map, &[text(&parent), text(&sub)]);
        assert_eq!(git.calls.borrow().len(), 2);
        assert_eq!(
            map.lookup(&text(&parent)),
            Some(info(&parent_norm, "main", false))
        );
        assert_eq!(
            map.lookup(&text(&sub)),
            Some(info(&sub_norm, "sub-main", false))
        );
    }

    #[test]
    fn missing_paths_map_by_component_containment_with_the_deepest_match_and_the_sentinel() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let sub = repo.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let missing_in_repo = repo.join(".claude").join("worktrees").join("gone");
        let missing_in_sub = sub.join(".claude").join("worktrees").join("sub-gone");
        let sibling = dir.path().join("repo2");
        let sibling_child = sibling.join("wt");
        let prunable_outside = dir.path().join("outside-prunable");
        let orphan = dir.path().join("orphan");
        let (repo_norm, sub_norm, prunable_norm) =
            (norm(&repo), norm(&sub), norm(&prunable_outside));
        let git = {
            let (repo_norm, sub_norm, prunable_norm) =
                (repo_norm.clone(), sub_norm.clone(), prunable_norm.clone());
            FakeGit::new(move |root| {
                if root == repo_norm {
                    Some(format!(
                        "worktree {repo_norm}\nHEAD 111\nbranch refs/heads/main\n\nworktree {prunable_norm}\nHEAD 222\nbranch refs/heads/old-feat\nprunable gitdir file points to non-existent location\n"
                    ))
                } else if root == sub_norm {
                    Some(format!(
                        "worktree {sub_norm}\nHEAD 333\nbranch refs/heads/sub-dev\n"
                    ))
                } else {
                    None
                }
            })
        };
        let map = RepoMap::default();
        let roots: Vec<String> = [
            &repo,
            &sub,
            &missing_in_repo,
            &missing_in_sub,
            &sibling,
            &sibling_child,
            &prunable_outside,
            &orphan,
        ]
        .into_iter()
        .map(|path| text(path))
        .collect();
        git.refresh(&map, &roots);
        let mut called = git.calls.borrow().clone();
        called.sort();
        let mut expected = vec![repo_norm.clone(), sub_norm.clone()];
        expected.sort();
        assert_eq!(
            called, expected,
            "git is never called for a missing directory"
        );
        assert_eq!(
            map.lookup(&text(&missing_in_repo)),
            Some(info(&repo_norm, "", true))
        );
        assert_eq!(
            map.lookup(&text(&missing_in_sub)),
            Some(info(&sub_norm, "", true))
        );
        // /a/repo2 and /a/repo2/wt never match /a/repo by string prefix.
        assert_eq!(
            map.lookup(&text(&sibling)),
            Some(info(REMOVED_WORKTREES_GROUP, "", true))
        );
        assert_eq!(
            map.lookup(&text(&sibling_child)),
            Some(info(REMOVED_WORKTREES_GROUP, "", true))
        );
        assert_eq!(
            map.lookup(&text(&prunable_outside)),
            Some(info(&repo_norm, "old-feat", true))
        );
        assert_eq!(
            map.lookup(&text(&orphan)),
            Some(info(REMOVED_WORKTREES_GROUP, "", true))
        );
    }

    #[cfg(windows)]
    #[test]
    fn lookup_and_containment_ignore_case_on_windows() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("MyRepo");
        std::fs::create_dir(&repo).unwrap();
        let missing = dir
            .path()
            .join("myrepo")
            .join(".claude")
            .join("worktrees")
            .join("w1");
        let git = FakeGit::same(format!(
            "worktree {}\nHEAD 111\nbranch refs/heads/main\n",
            norm(&repo)
        ));
        let map = RepoMap::default();
        git.refresh(&map, &[text(&repo), text(&missing)]);
        assert_eq!(
            map.lookup(&text(&repo).to_lowercase()),
            Some(info(&norm(&repo), "main", false))
        );
        assert_eq!(
            map.lookup(&text(&missing)),
            Some(info(&norm(&repo), "", true))
        );
    }

    #[test]
    fn a_git_failure_falls_back_to_the_own_root() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        // None is a missing git, a timeout, or a non-zero exit. A listing of no worktree counts the same.
        for answer in [None, Some(String::new())] {
            let git = FakeGit::new(move |_| answer.clone());
            let map = RepoMap::default();
            git.refresh(&map, &[text(&repo)]);
            assert_eq!(
                map.lookup(&text(&repo)),
                Some(info(&norm(&repo), "", false))
            );
        }
    }

    #[test]
    fn lookup_is_a_pure_map_read_for_a_raw_root() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join("nested")).unwrap();
        let repo_norm = norm(&repo);
        let raw_root = format!("{repo_norm}/nested/..");
        let git = FakeGit::same(format!(
            "worktree {repo_norm}\nHEAD 111\nbranch refs/heads/main\n"
        ));
        let map = RepoMap::default();
        git.refresh(&map, std::slice::from_ref(&raw_root));
        // The directory is gone: a lookup that touched the file system would not find it.
        drop(dir);
        assert_eq!(map.lookup(&raw_root), Some(info(&repo_norm, "main", false)));
        assert_eq!(
            map.lookup(&repo_norm),
            Some(info(&repo_norm, "main", false))
        );
        assert_eq!(map.lookup("/unmapped/root"), None);
        assert_eq!(map.lookup(""), None);
    }

    #[test]
    fn a_subdirectory_root_inherits_the_deepest_worktree_branch_and_removed_flag() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("repo");
        let main_sub = main.join("packages").join("core");
        let wt = main.join(".claude").join("worktrees").join("feat");
        let wt_sub = wt.join("packages").join("ui");
        let prunable = dir.path().join("prunable-wt");
        let prunable_sub = prunable.join("nested");
        for path in [&main_sub, &wt_sub, &prunable_sub] {
            std::fs::create_dir_all(path).unwrap();
        }
        let git = FakeGit::same(format!(
            "worktree {m}\nHEAD 111\nbranch refs/heads/main\n\nworktree {w}\nHEAD 222\nbranch refs/heads/feat/ui\n\nworktree {p}\nHEAD 333\nbranch refs/heads/old-branch\nprunable gitdir file points to non-existent location\n",
            m = norm(&main),
            w = norm(&wt),
            p = norm(&prunable),
        ));
        let map = RepoMap::default();
        git.refresh(&map, &[text(&main_sub), text(&wt_sub), text(&prunable_sub)]);
        assert_eq!(
            map.lookup(&text(&main_sub)),
            Some(info(&norm(&main), "main", false))
        );
        assert_eq!(
            map.lookup(&text(&wt_sub)),
            Some(info(&norm(&main), "feat/ui", false))
        );
        assert_eq!(
            map.lookup(&text(&prunable_sub)),
            Some(info(&norm(&main), "old-branch", true))
        );
    }

    #[test]
    fn real_git_lists_a_repository_and_fails_for_a_plain_directory() {
        let git_available = Command::new("git")
            .arg("--version")
            .stdout(Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        if !git_available {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("plain");
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::create_dir_all(&repo).unwrap();
        assert_eq!(run_git_worktree_list(&norm(&plain)), None);
        let init = Command::new("git")
            .args(["init", "-q"])
            .arg(&repo)
            .status()
            .unwrap();
        assert!(init.success());
        let entries = run_git_worktree_list(&norm(&repo)).expect("a listing");
        assert_eq!(normalize_path(&entries[0].path), norm(&repo));
        assert!(!entries[0].prunable);
        assert_eq!(
            run_git_worktree_list(&norm(&dir.path().join("missing"))),
            None
        );
    }

    fn loader_of(roots: Arc<Mutex<Vec<String>>>) -> RootsLoader {
        Arc::new(move || {
            let roots = roots.clone();
            Box::pin(async move { locked(&roots).clone() })
        })
    }

    async fn until(mut condition: impl FnMut() -> bool) {
        for _ in 0..400 {
            if condition() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the condition never held");
    }

    #[tokio::test]
    async fn the_refresher_waits_for_a_signal_and_maps_the_new_root() {
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        let roots = Arc::new(Mutex::new(Vec::new()));
        let map = Arc::new(RepoMap::default());
        let refresher = RepoRefresher::with_loader(
            map.clone(),
            loader_of(roots.clone()),
            Duration::from_secs(60),
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(map.lookup(&text(&plain)), None);
        locked(&roots).push(text(&plain));
        // The interval is 60 seconds, so only the signal can start the next run. It comes from another thread.
        let signaller = std::thread::scope(|scope| scope.spawn(|| refresher.signal()).join());
        assert!(signaller.is_ok());
        until(|| map.lookup(&text(&plain)).is_some()).await;
        assert_eq!(
            map.lookup(&text(&plain)),
            Some(info(&norm(&plain), "", false))
        );
        refresher.stop();
    }

    #[tokio::test]
    async fn the_refresher_runs_again_after_each_interval() {
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        let roots = Arc::new(Mutex::new(Vec::new()));
        let map = Arc::new(RepoMap::default());
        let refresher = RepoRefresher::with_loader(
            map.clone(),
            loader_of(roots.clone()),
            Duration::from_millis(50),
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
        locked(&roots).push(text(&plain));
        until(|| map.lookup(&text(&plain)).is_some()).await;
        refresher.stop();
    }

    #[tokio::test]
    async fn stopping_the_refresher_ends_its_task() {
        let map = Arc::new(RepoMap::default());
        let roots = Arc::new(Mutex::new(Vec::new()));
        let refresher =
            RepoRefresher::with_loader(map, loader_of(roots), Duration::from_millis(10));
        let task = refresher.task.abort_handle();
        refresher.stop();
        until(|| task.is_finished()).await;
    }

    #[tokio::test]
    async fn the_refresher_of_a_runtime_maps_project_roots_and_progress_only_roots() {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let progress_only = norm(harness.dir.path()) + "/progress-only";
        let steps = [ProgressStep {
            title: "Step 1".to_owned(),
            status: "done".to_owned(),
        }];
        // Published long ago, so the snapshot is past its expiry. Listing the roots does not prune it.
        harness
            .runtime
            .progress_board
            .publish(&progress_only, "Phase 1", &steps, 1.0);
        let expiry = harness.runtime.progress_board.expiry_target(&progress_only);
        assert!(expiry.is_some());

        let map = Arc::new(RepoMap::default());
        let refresher = RepoRefresher::start(map.clone(), harness.runtime.clone());
        let project_root = harness.project.root.clone();
        until(|| map.lookup(&project_root).is_some() && map.lookup(&progress_only).is_some()).await;
        assert_eq!(
            harness.runtime.progress_board.expiry_target(&progress_only),
            expiry
        );
        refresher.stop();
    }

    #[tokio::test]
    async fn the_state_starts_one_refresher_and_stops_it() {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let state = DashboardState::new(DashboardOptions {
            runtime: Some(harness.runtime.clone()),
            ..DashboardOptions::default()
        });
        let root = harness.project.root.clone();
        state.signal_repo_refresh();
        assert!(state.repos.lookup(&root).is_none(), "no refresher yet");

        state.start_repo_refresher();
        state.start_repo_refresher();
        until(|| state.repos.lookup(&root).is_some()).await;

        state.stop_repo_refresher();
        state.repos.set_entries([]);
        state.signal_repo_refresh();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            state.repos.lookup(&root).is_none(),
            "the refresher still runs"
        );
    }
}
