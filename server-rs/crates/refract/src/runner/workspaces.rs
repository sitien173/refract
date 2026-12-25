//! Port of `server/src/refract/runner/workspaces.py`: phase workspaces. A workspace is built from a checkpoint, removed, and
//! recovered at startup.
//!
//! A workspace lives in `<home>/ws/<12-hex>/` and holds only the files of the phase base checkpoint. The manager writes
//! only below that directory. The worker installs dependencies itself, so the daemon needs no setup configuration.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use refract_agent_cli::transport::BoxFuture;
use serde::Serialize;
use tokio::runtime::Handle;
use tokio::sync::OwnedMutexGuard;
use tokio::task::JoinHandle;

use crate::checkpoints::{self, CheckpointError};
use crate::models::{ApiError, ErrorCode};
use crate::runner::api_error;
use crate::runner::jobs::WorkspaceProvider;
use crate::runner::parse_iso_micros;
use crate::runner::projects::resolve_path;
use crate::runner::recovery::WorkspaceRecovery;
use crate::store::workspaces::WorkspaceView;
use crate::store::{Database, StoreError};

const REMOVE_RETRIES: u32 = 4;
const REMOVE_DELAY: Duration = Duration::from_millis(250);
const UNSTORED_REASON: &str = "Files above max_file_bytes have no stored content";
const MICROS_PER_DAY: i128 = 86_400_000_000;

/// Builds the files of a manifest into a directory. The default is `checkpoints::materialize`.
type Materializer = Arc<dyn Fn(&Path, &str, &Path) -> Result<usize, CheckpointError> + Send + Sync>;
/// One attempt to delete a directory tree. The default is `remove_tree`.
type Remover = Arc<dyn Fn(&Path) -> io::Result<()> + Send + Sync>;

/// The path with symbolic links resolved as far as the path exists, like Python `Path.resolve()`.
fn resolve_lenient(path: &Path) -> PathBuf {
    let mut missing = Vec::new();
    let mut current = path;
    loop {
        if fs::symlink_metadata(current).is_ok() {
            let mut resolved = resolve_path(current);
            resolved.extend(missing.iter().rev());
            return resolved;
        }
        match (current.parent(), current.file_name()) {
            (Some(parent), Some(name)) => {
                missing.push(name);
                current = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

fn inside(path: &Path, parent: &Path) -> bool {
    resolve_lenient(path).starts_with(resolve_lenient(parent))
}

/// Clear the read-only flag of a path, so that a second attempt to delete it can work.
fn make_writable(path: &Path) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    let mut permissions = meta.permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(permissions.mode() | 0o700);
    }
    #[cfg(not(unix))]
    {
        // The flag has one meaning on a non-Unix platform: the read-only attribute.
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
    }
    let _ = fs::set_permissions(path, permissions);
}

/// Run a delete step. A failure clears the read-only flag, then retries once. A file that is still locked fails.
fn writable_then_retry(path: &Path, step: impl Fn() -> io::Result<()>) -> io::Result<()> {
    match step() {
        Ok(()) => Ok(()),
        Err(_) => {
            make_writable(path);
            step()
        }
    }
}

fn remove_entry(path: &Path) -> io::Result<()> {
    let kind = fs::symlink_metadata(path)?.file_type();
    if kind.is_dir() {
        for entry in fs::read_dir(path)? {
            remove_entry(&entry?.path())?;
        }
        writable_then_retry(path, || fs::remove_dir(path))
    } else {
        // A link, a file, or on Windows a directory link: the step removes the link and never follows it.
        writable_then_retry(path, || {
            fs::remove_file(path).or_else(|error| fs::remove_dir(path).map_err(|_| error))
        })
    }
}

/// One attempt to delete a directory tree, like `shutil.rmtree` with the read-only retry of the Python manager. A root that
/// is a link stays as it is.
fn remove_tree(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path)?.file_type().is_symlink() {
        return Ok(());
    }
    remove_entry(path)
}

/// The deletion of a tree with its retries.
#[derive(Clone)]
struct Removal {
    remover: Remover,
    retries: u32,
    delay: Duration,
}

impl Removal {
    /// Delete a directory tree, retrying while a file is locked. The last error stays when it stays locked.
    fn rmtree(&self, path: &Path) -> io::Result<()> {
        for attempt in 0..=self.retries {
            let outcome = if fs::symlink_metadata(path).is_ok() {
                (self.remover)(path)
            } else {
                Ok(())
            };
            match outcome {
                Ok(()) => return Ok(()),
                Err(error) if attempt == self.retries => return Err(error),
                Err(_) => std::thread::sleep(self.delay * (attempt + 1)),
            }
        }
        Ok(())
    }
}

/// One workspace that `prune` found, and what it did: `would_remove`, `removed`, `skipped`, or `blocked`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PruneEntry {
    pub project_root: String,
    pub board: String,
    pub phase: i64,
    pub state: String,
    pub root: String,
    pub board_updated_at: String,
    pub outcome: String,
    pub detail: String,
}

/// A running build. A build that its caller drops still runs to its end, then the workspace is set `failed`, and
/// the phase lock is released only after that.
struct BuildGuard {
    database: Arc<Database>,
    workspace_id: String,
    handle: Option<JoinHandle<Result<(), CheckpointError>>>,
    lock: Option<OwnedMutexGuard<()>>,
}

impl BuildGuard {
    async fn finished(&mut self) -> Result<Result<(), CheckpointError>, tokio::task::JoinError> {
        let outcome = match self.handle.as_mut() {
            Some(handle) => handle.await,
            None => Ok(Ok(())),
        };
        self.handle = None;
        outcome
    }
}

impl Drop for BuildGuard {
    fn drop(&mut self) {
        let Some(handle) = self.handle.take() else {
            return;
        };
        let Ok(runtime) = Handle::try_current() else {
            return;
        };
        let (database, id, lock) = (
            self.database.clone(),
            self.workspace_id.clone(),
            self.lock.take(),
        );
        runtime.spawn(async move {
            let _ = handle.await;
            let _ = database.set_workspace_state(&id, "failed").await;
            drop(lock);
        });
    }
}

type PhaseLock = Arc<tokio::sync::Mutex<()>>;

pub struct WorkspaceManager {
    database: Arc<Database>,
    home: PathBuf,
    base: PathBuf,
    removal: Removal,
    materializer: Materializer,
    locks: Mutex<HashMap<(String, i64), PhaseLock>>,
}

impl WorkspaceManager {
    pub fn new(database: Arc<Database>, home: PathBuf) -> Self {
        Self {
            database,
            base: home.join("ws"),
            home,
            removal: Removal {
                remover: Arc::new(remove_tree),
                retries: REMOVE_RETRIES,
                delay: REMOVE_DELAY,
            },
            materializer: Arc::new(checkpoints::materialize),
            locks: Mutex::new(HashMap::new()),
        }
    }

    /// The number of retries of a removal and the delay before the first retry. Each retry waits one more delay.
    #[must_use]
    pub fn with_removal(mut self, retries: u32, delay: Duration) -> Self {
        self.removal.retries = retries;
        self.removal.delay = delay;
        self
    }

    #[cfg(test)]
    fn with_materializer(mut self, materializer: Materializer) -> Self {
        self.materializer = materializer;
        self
    }

    #[cfg(test)]
    fn with_remover(mut self, remover: Remover) -> Self {
        self.removal.remover = remover;
        self
    }

    /// The directory that holds every workspace.
    pub fn base(&self) -> &Path {
        &self.base
    }

    fn lock_for(&self, board_id: &str, phase: i64) -> PhaseLock {
        let mut locks = self
            .locks
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        locks
            .entry((board_id.to_owned(), phase))
            .or_default()
            .clone()
    }

    // Build

    /// Return the ready workspace of a board phase, building it first when it is missing or not ready.
    ///
    /// A `ready` workspace keeps its path. A `creating`, `failed`, `removing`, or `removed` one is rebuilt at its
    /// recorded path. A build failure sets `failed` and returns an error.
    pub async fn prepare(&self, board_id: &str, phase: i64) -> Result<PathBuf, ApiError> {
        let lock = self.lock_for(board_id, phase).lock_owned().await;
        let existing = self
            .database
            .workspace(board_id, phase)
            .await
            .map_err(api_error)?;
        if let Some(workspace) = &existing
            && workspace.state == "ready"
            && Path::new(&workspace.root).is_dir()
        {
            return Ok(PathBuf::from(&workspace.root));
        }
        self.build(board_id, phase, existing, lock).await
    }

    async fn build(
        &self,
        board_id: &str,
        phase: i64,
        existing: Option<WorkspaceView>,
        lock: OwnedMutexGuard<()>,
    ) -> Result<PathBuf, ApiError> {
        let board = self
            .database
            .board_by_id(board_id)
            .await
            .map_err(api_error)?;
        let base_id = board
            .as_ref()
            .and_then(|board| board.phases.iter().find(|item| item.number == phase))
            .and_then(|view| view.base_checkpoint.clone())
            .filter(|id| !id.is_empty());
        let (Some(board), Some(base_id)) = (board, base_id) else {
            return Err(ApiError::new(
                ErrorCode::InvalidRequest,
                format!("Phase {phase} has no base_checkpoint, so it has no workspace."),
            )
            .with_next_action(
                "Capture a checkpoint and set base_checkpoint of the phase with board_write op=phase.",
            ));
        };
        let base = self
            .database
            .checkpoint(&base_id)
            .await
            .map_err(api_error)?
            .filter(|base| base.board_id == board_id);
        let Some(base) = base else {
            return Err(ApiError::new(
                ErrorCode::InvalidRequest,
                format!("The base_checkpoint of phase {phase} is not a checkpoint of this board."),
            )
            .with_next_action(
                "Set base_checkpoint of the phase to a checkpoint ID from board_read.",
            ));
        };
        let (root, workspace) = match existing {
            None => {
                let root = self
                    .base
                    .join(&uuid::Uuid::new_v4().simple().to_string()[..12]);
                let workspace = self
                    .database
                    .create_workspace(board_id, phase, &root.to_string_lossy(), &base.id)
                    .await
                    .map_err(api_error)?;
                (root, workspace)
            }
            Some(workspace) => {
                // The Coordinator may have captured a new base after a failed build. Diffs compare with the row.
                self.database
                    .set_workspace_base(&workspace.id, &base.id)
                    .await
                    .map_err(api_error)?;
                self.database
                    .set_workspace_state(&workspace.id, "creating")
                    .await
                    .map_err(api_error)?;
                (PathBuf::from(&workspace.root), workspace)
            }
        };
        let store = self.home.join("checkpoints").join(&board.project_id);
        let (removal, materializer, manifest_sha) = (
            self.removal.clone(),
            self.materializer.clone(),
            base.manifest_sha.clone(),
        );
        let target = root.clone();
        let handle = tokio::task::spawn_blocking(move || {
            removal.rmtree(&target)?;
            materializer(&store, &manifest_sha, &target).map(|_| ())
        });
        let mut guard = BuildGuard {
            database: self.database.clone(),
            workspace_id: workspace.id.clone(),
            handle: Some(handle),
            lock: Some(lock),
        };
        let outcome = guard.finished().await;
        let failure = match outcome {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(build_error(phase, error)),
            Err(join) => Some(ApiError::internal(format!(
                "The workspace build of phase {phase} stopped: {join}"
            ))),
        };
        if let Some(error) = failure {
            self.database
                .set_workspace_state(&workspace.id, "failed")
                .await
                .map_err(api_error)?;
            return Err(error);
        }
        self.database
            .set_workspace_state(&workspace.id, "ready")
            .await
            .map_err(api_error)?;
        Ok(root)
    }

    // Remove and recover

    async fn rmtree(&self, path: &Path) -> io::Result<()> {
        let (removal, path) = (self.removal.clone(), path.to_path_buf());
        tokio::task::spawn_blocking(move || removal.rmtree(&path))
            .await
            .unwrap_or_else(|join| Err(io::Error::other(join.to_string())))
    }

    /// Delete the workspace directory and set `removed`. A locked file leaves it `removing` and returns false.
    pub async fn remove(&self, board_id: &str, phase: i64) -> Result<bool, StoreError> {
        let Some(workspace) = self.database.workspace(board_id, phase).await? else {
            return Ok(true);
        };
        if workspace.state == "removed" {
            return Ok(true);
        }
        let root = PathBuf::from(&workspace.root);
        if !inside(&root, &self.base) || resolve_lenient(&root) == resolve_lenient(&self.base) {
            tracing::warn!(
                event = "workspace.root_refused",
                "Workspace root is outside the workspace directory"
            );
            return Ok(false);
        }
        self.database
            .set_workspace_state(&workspace.id, "removing")
            .await?;
        if let Err(error) = self.rmtree(&root).await {
            tracing::warn!(
                event = "workspace.removal_blocked",
                root = %root.display(),
                error = %error,
                "Workspace removal is blocked"
            );
            return Ok(false);
        }
        self.database
            .set_workspace_state(&workspace.id, "removed")
            .await?;
        Ok(true)
    }

    /// List each workspace, not removed, whose board has not changed for `older_than_days` days. Remove them on request.
    ///
    /// `now` is the time in microseconds since the Unix epoch, and defaults to the system time. A phase with a queued
    /// or running job keeps its workspace. A removal goes through `remove`, so a locked file or a root outside the workspace
    /// directory leaves the workspace in place and reports `blocked`. The phase lock of `prepare` is held while the
    /// job check and the removal run, so no build starts in between.
    pub async fn prune(
        &self,
        older_than_days: i64,
        remove: bool,
        now: Option<i128>,
    ) -> Result<Vec<PruneEntry>, StoreError> {
        let now = now.unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_micros() as i128)
        });
        let cutoff = now - i128::from(older_than_days) * MICROS_PER_DAY;
        let mut entries = Vec::new();
        for workspace in self.database.workspaces(None).await? {
            if workspace.state == "removed" {
                continue;
            }
            let Some(board) = self.database.board_by_id(&workspace.board_id).await? else {
                continue;
            };
            match parse_iso_micros(&board.updated_at) {
                Some(updated) if updated <= cutoff => {}
                _ => continue,
            }
            let project = self.database.project(&board.project_id).await?;
            let found = PruneEntry {
                project_root: project.map(|project| project.root).unwrap_or_default(),
                board: board.slug.clone(),
                phase: workspace.phase,
                state: workspace.state.clone(),
                root: workspace.root.clone(),
                board_updated_at: board.updated_at.clone(),
                outcome: "would_remove".to_owned(),
                detail: String::new(),
            };
            let lock = self.lock_for(&workspace.board_id, workspace.phase);
            let _held = lock.lock().await;
            entries.push(self.prune_one(&workspace, found, remove).await?);
        }
        Ok(entries)
    }

    async fn prune_one(
        &self,
        workspace: &WorkspaceView,
        found: PruneEntry,
        remove: bool,
    ) -> Result<PruneEntry, StoreError> {
        if self
            .database
            .phase_has_active_job(&workspace.board_id, workspace.phase)
            .await?
        {
            return Ok(PruneEntry {
                outcome: "skipped".to_owned(),
                detail: "A queued or running job of this phase needs the workspace.".to_owned(),
                ..found
            });
        }
        if !remove {
            return Ok(found);
        }
        if self.remove(&workspace.board_id, workspace.phase).await? {
            return Ok(PruneEntry {
                outcome: "removed".to_owned(),
                ..found
            });
        }
        let current = self
            .database
            .workspace(&workspace.board_id, workspace.phase)
            .await?;
        let detail = if current.is_some_and(|current| current.state == "removing") {
            "A file is locked, so the workspace stays in the removing state. Close the program that holds it and run the command again."
        } else {
            "The root is outside the workspace directory, so Refract did not remove it."
        };
        Ok(PruneEntry {
            outcome: "blocked".to_owned(),
            detail: detail.to_owned(),
            ..found
        })
    }

    /// At daemon start, fail each `creating` workspace, retry each `removing` removal, and remove the rest of a DONE board.
    pub async fn recover_workspaces(&self) -> Result<(), StoreError> {
        for workspace in self.database.workspaces(Some("creating")).await? {
            let root = PathBuf::from(&workspace.root);
            if inside(&root, &self.base)
                && resolve_lenient(&root) != resolve_lenient(&self.base)
                && let Err(error) = self.rmtree(&root).await
            {
                tracing::warn!(
                    event = "workspace.recover_locked",
                    root = %root.display(),
                    error = %error,
                    "Unfinished workspace is locked"
                );
            }
            self.database
                .set_workspace_state(&workspace.id, "failed")
                .await?;
        }
        for workspace in self.database.workspaces(Some("removing")).await? {
            self.remove(&workspace.board_id, workspace.phase).await?;
        }
        for workspace in self.database.workspaces(None).await? {
            if workspace.state == "removed" {
                continue;
            }
            let board = self.database.board_by_id(&workspace.board_id).await?;
            if board.is_some_and(|board| board.status == "DONE") {
                self.remove(&workspace.board_id, workspace.phase).await?;
            }
        }
        Ok(())
    }
}

fn build_error(phase: i64, error: CheckpointError) -> ApiError {
    match error {
        CheckpointError::Api(error) => error,
        CheckpointError::Conflict { paths, reason } if reason == UNSTORED_REASON => ApiError::new(
            ErrorCode::InvalidState,
            format!(
                "The workspace of phase {phase} could not be built: files above max_file_bytes have no stored content: {}.",
                paths.join(", ")
            ),
        )
        .with_next_action(
            "Add the paths to [checkpoint] exclude in .refract/config.toml or raise [checkpoint] max_file_bytes, capture a new phase base checkpoint, then submit again.",
        ),
        other => ApiError::new(
            ErrorCode::InvalidState,
            format!("The workspace of phase {phase} could not be built: {other}"),
        )
        .with_next_action("Fix the cause, then submit the job again."),
    }
}

impl WorkspaceProvider for WorkspaceManager {
    fn prepare<'a>(
        &'a self,
        board_id: &'a str,
        phase: i64,
    ) -> BoxFuture<'a, Result<PathBuf, ApiError>> {
        Box::pin(WorkspaceManager::prepare(self, board_id, phase))
    }
}

impl WorkspaceRecovery for WorkspaceManager {
    /// Block on the recovery. Call it from a thread that is not a runtime worker, as `recover_workspaces` of `recovery` does.
    fn recover(&self) {
        if let Err(error) = Handle::current().block_on(self.recover_workspaces()) {
            tracing::warn!(
                event = "workspace.recover_failed",
                error = %error,
                "Workspace recovery stopped"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use serde_json::{Map, Value, json};

    use super::*;
    use crate::checkpoints::fixtures::{git, policy, repository, require_git, tree};
    use crate::checkpoints::{CaptureOptions, CheckpointPolicy, capture};
    use crate::store::boards::NewCheckpoint;
    use crate::store::jobs::NewJob;

    /// A database, a project checkout with uncommitted files, and a board with phase 1 based on a checkpoint.
    struct Env {
        _dir: tempfile::TempDir,
        home: PathBuf,
        db: Arc<Database>,
        root: PathBuf,
        project_id: String,
        store: PathBuf,
        board_id: String,
        checkpoint: String,
    }

    fn posix(path: &Path) -> String {
        path.to_string_lossy().replace('\\', "/")
    }

    impl Env {
        async fn new() -> Env {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path().join("home");
            fs::create_dir_all(&home).unwrap();
            let db = Arc::new(Database::open(&home.join("refract.db")).unwrap());
            let root = resolve_path(&repository(dir.path()));
            tree(
                &root,
                &[
                    (".gitignore", b"local/\n"),
                    ("README.md", b"edited, not committed\n"),
                    ("new.txt", b"untracked\n"),
                    (".env", b"TOKEN=secret\n"),
                    ("local/data.txt", b"ignored data\n"),
                ],
            );
            let project = db.upsert_project("p1", &posix(&root)).await.unwrap();
            let phases = [1, 2]
                .iter()
                .map(|number| {
                    json!({"number": number, "title": format!("P{number}"), "files": [], "depends_on": []})
                })
                .collect();
            let board = db.create_board(&project.id, "plan", phases).await.unwrap();
            let board = db
                .write_board_state(
                    &board.id,
                    board.revision,
                    None,
                    Some(json!({"parallel": "workspaces"})),
                )
                .await
                .unwrap();
            let store = home.join("checkpoints").join(&project.id);
            let mut env = Env {
                _dir: dir,
                home,
                db,
                root,
                project_id: project.id,
                store,
                board_id: board.id,
                checkpoint: String::new(),
            };
            env.checkpoint = env.capture_base(&policy()).await;
            env.set_base(1, &env.checkpoint.clone()).await;
            env
        }

        async fn capture_base(&self, policy: &CheckpointPolicy) -> String {
            let (root, store, policy) = (self.root.clone(), self.store.clone(), policy.clone());
            let captured = tokio::task::spawn_blocking(move || {
                capture(&root, &store, &policy, &CaptureOptions::default())
            })
            .await
            .unwrap()
            .unwrap();
            self.db
                .add_checkpoint(
                    &self.board_id,
                    NewCheckpoint {
                        phase: Some(1),
                        label: "base".to_owned(),
                        manifest_sha: captured.manifest_sha,
                        files: captured.files as i64,
                        bytes: captured.bytes as i64,
                        ..NewCheckpoint::default()
                    },
                )
                .await
                .unwrap()
                .id
        }

        async fn set_base(&self, phase: i64, checkpoint: &str) {
            let board = self.db.board_by_id(&self.board_id).await.unwrap().unwrap();
            let fields: Map<String, Value> =
                Map::from_iter([("base_checkpoint".to_owned(), json!(checkpoint))]);
            self.db
                .update_phase(&board.id, board.revision, phase, fields)
                .await
                .unwrap();
        }

        /// Capture a new phase 1 base in which big.bin is above max_file_bytes, so it has no stored content.
        async fn use_base_with_a_large_file(&self) {
            fs::write(self.root.join("big.bin"), vec![b'x'; 5000]).unwrap();
            let checkpoint = self
                .capture_base(&CheckpointPolicy::new(10_000_000, 1000, Vec::new()))
                .await;
            self.set_base(1, &checkpoint).await;
        }

        fn manager(&self) -> WorkspaceManager {
            WorkspaceManager::new(self.db.clone(), self.home.clone())
        }

        fn manager_without_delay(&self, retries: u32) -> WorkspaceManager {
            self.manager().with_removal(retries, Duration::ZERO)
        }

        async fn state_of(&self, phase: i64) -> String {
            self.workspace(phase).await.unwrap().state
        }

        async fn workspace(&self, phase: i64) -> Option<WorkspaceView> {
            self.db.workspace(&self.board_id, phase).await.unwrap()
        }
    }

    fn file_text(path: &Path) -> String {
        fs::read_to_string(path).unwrap()
    }

    // Prepare

    #[tokio::test]
    async fn prepare_builds_the_phase_base_without_secrets_or_ignored_files() {
        require_git!();
        let env = Env::new().await;
        let path = env.manager().prepare(&env.board_id, 1).await.unwrap();
        assert_eq!(path.parent().unwrap(), env.home.join("ws"));
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(name.len() == 12 && u64::from_str_radix(name, 16).is_ok());
        assert_eq!(
            file_text(&path.join("README.md")),
            "edited, not committed\n"
        );
        assert_eq!(file_text(&path.join("new.txt")), "untracked\n");
        assert!(!path.join(".env").exists());
        assert!(!path.join("local").exists());
        let workspace = env.workspace(1).await.unwrap();
        assert_eq!(workspace.state, "ready");
        assert_eq!(workspace.root, path.to_string_lossy());
        assert_eq!(workspace.base_checkpoint, env.checkpoint);
        assert_eq!(file_text(&env.root.join(".env")), "TOKEN=secret\n");
    }

    #[tokio::test]
    async fn a_ready_workspace_is_reused_and_keeps_the_worker_edits() {
        require_git!();
        let env = Env::new().await;
        let manager = env.manager();
        let first = manager.prepare(&env.board_id, 1).await.unwrap();
        fs::write(first.join("worker-edit.txt"), "kept\n").unwrap();
        let second = manager.prepare(&env.board_id, 1).await.unwrap();
        assert_eq!(second, first);
        assert_eq!(file_text(&first.join("worker-edit.txt")), "kept\n");
    }

    #[tokio::test]
    async fn concurrent_prepares_of_one_phase_build_one_workspace() {
        require_git!();
        let env = Env::new().await;
        let manager = env.manager();
        let (a, b, c) = tokio::join!(
            manager.prepare(&env.board_id, 1),
            manager.prepare(&env.board_id, 1),
            manager.prepare(&env.board_id, 1)
        );
        let (a, b, c) = (a.unwrap(), b.unwrap(), c.unwrap());
        assert!(a == b && b == c);
        assert_eq!(env.db.workspaces(None).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_base_with_a_file_above_max_file_bytes_fails_the_build_and_names_the_fix() {
        require_git!();
        let env = Env::new().await;
        env.use_base_with_a_large_file().await;
        let error = env.manager().prepare(&env.board_id, 1).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidState);
        assert!(error.message.contains("big.bin"), "{}", error.message);
        assert!(error.next_action.contains("[checkpoint] exclude"));
        assert!(error.next_action.contains("max_file_bytes"));
        assert!(
            error
                .next_action
                .contains("capture a new phase base checkpoint")
        );
        assert_eq!(env.state_of(1).await, "failed");
    }

    #[tokio::test]
    async fn a_failed_workspace_is_built_again_at_the_same_path() {
        require_git!();
        let env = Env::new().await;
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let flaky: Materializer = Arc::new(move |store, sha, dest| {
            if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err(CheckpointError::Io(io::Error::other("disk full")));
            }
            checkpoints::materialize(store, sha, dest)
        });
        let manager = env.manager().with_materializer(flaky);
        let error = manager.prepare(&env.board_id, 1).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidState);
        assert!(error.message.contains("disk full"), "{}", error.message);
        let failed = env.workspace(1).await.unwrap();
        assert_eq!(failed.state, "failed");
        let path = manager.prepare(&env.board_id, 1).await.unwrap();
        assert_eq!(path.to_string_lossy(), failed.root);
        assert!(path.join("new.txt").is_file());
        assert_eq!(env.state_of(1).await, "ready");
        assert_eq!(env.db.workspaces(None).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn cancelling_a_build_marks_the_workspace_failed() {
        require_git!();
        let env = Env::new().await;
        let started = Arc::new(AtomicBool::new(false));
        let flag = started.clone();
        let slow: Materializer = Arc::new(move |store, sha, dest| {
            flag.store(true, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(500));
            checkpoints::materialize(store, sha, dest)
        });
        let manager = Arc::new(env.manager().with_materializer(slow));
        let board_id = env.board_id.clone();
        let build = tokio::spawn(async move { manager.prepare(&board_id, 1).await });
        // Cancel only after the build reached materialize, so a loaded machine cannot cancel an earlier step.
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !started.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(started.load(Ordering::SeqCst));
        build.abort();
        assert!(build.await.unwrap_err().is_cancelled());
        // The build runs to its end, then the row is set failed.
        let mut state = String::new();
        while std::time::Instant::now() < deadline {
            state = env.state_of(1).await;
            if state == "failed" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(state, "failed");
    }

    #[tokio::test]
    async fn a_phase_without_a_base_checkpoint_is_refused() {
        require_git!();
        let env = Env::new().await;
        let error = env.manager().prepare(&env.board_id, 2).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidRequest);
        assert!(
            error.message.contains("base_checkpoint"),
            "{}",
            error.message
        );
        assert!(env.workspace(2).await.is_none());
    }

    #[tokio::test]
    async fn a_rebuilt_workspace_records_the_new_base_checkpoint() {
        require_git!();
        let env = Env::new().await;
        let manager = env.manager();
        manager.prepare(&env.board_id, 1).await.unwrap();
        let workspace = env.workspace(1).await.unwrap();
        assert_eq!(workspace.base_checkpoint, env.checkpoint);
        env.db
            .set_workspace_state(&workspace.id, "failed")
            .await
            .unwrap();
        fs::write(env.root.join("later.txt"), "in the new base\n").unwrap();
        let newer = env.capture_base(&policy()).await;
        env.set_base(1, &newer).await;
        let path = manager.prepare(&env.board_id, 1).await.unwrap();
        let rebuilt = env.workspace(1).await.unwrap();
        assert_eq!(rebuilt.state, "ready");
        assert_eq!(rebuilt.id, workspace.id);
        assert_eq!(rebuilt.base_checkpoint, newer);
        assert_ne!(newer, env.checkpoint);
        assert!(path.join("later.txt").is_file());
    }

    #[tokio::test]
    async fn a_base_file_under_a_default_excluded_directory_is_built_and_kept() {
        require_git!();
        let env = Env::new().await;
        tree(&env.root, &[("build/config.py", b"MODE = 'base'\n")]);
        git(&env.root, &["add", "build/config.py"]);
        let checkpoint = env.capture_base(&policy()).await;
        env.set_base(1, &checkpoint).await;
        let path = env.manager().prepare(&env.board_id, 1).await.unwrap();
        assert_eq!(file_text(&path.join("build/config.py")), "MODE = 'base'\n");
    }

    // Remove

    async fn ready(env: &Env, manager: &WorkspaceManager) -> PathBuf {
        manager.prepare(&env.board_id, 1).await.unwrap()
    }

    #[tokio::test]
    async fn remove_deletes_the_workspace_and_sets_removed() {
        require_git!();
        let env = Env::new().await;
        let manager = env.manager_without_delay(4);
        let path = ready(&env, &manager).await;
        let read_only = path.join("ro.txt");
        fs::write(&read_only, "read only\n").unwrap();
        let mut permissions = fs::metadata(&read_only).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&read_only, permissions).unwrap();
        assert!(manager.remove(&env.board_id, 1).await.unwrap());
        assert!(!path.exists());
        assert_eq!(env.state_of(1).await, "removed");
        assert!(manager.remove(&env.board_id, 1).await.unwrap());
        assert!(manager.remove(&env.board_id, 2).await.unwrap());
    }

    /// A remover that fails while `locked` is set, and counts its calls.
    fn locked_remover(calls: &Arc<AtomicUsize>, locked: &Arc<AtomicBool>) -> Remover {
        let (calls, locked) = (calls.clone(), locked.clone());
        Arc::new(move |path| {
            calls.fetch_add(1, Ordering::SeqCst);
            if locked.load(Ordering::SeqCst) {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "locked"));
            }
            remove_tree(path)
        })
    }

    #[tokio::test]
    async fn a_locked_file_sets_removing_and_a_later_removal_succeeds() {
        require_git!();
        let env = Env::new().await;
        let (calls, locked) = (
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicBool::new(false)),
        );
        let manager = env
            .manager_without_delay(2)
            .with_remover(locked_remover(&calls, &locked));
        let path = ready(&env, &manager).await;
        calls.store(0, Ordering::SeqCst);
        locked.store(true, Ordering::SeqCst);
        assert!(!manager.remove(&env.board_id, 1).await.unwrap());
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert_eq!(env.state_of(1).await, "removing");
        assert!(path.is_dir());
        locked.store(false, Ordering::SeqCst);
        assert!(manager.remove(&env.board_id, 1).await.unwrap());
        assert!(!path.exists());
        assert_eq!(env.state_of(1).await, "removed");
    }

    #[tokio::test]
    async fn remove_retries_a_locked_file_before_it_gives_up() {
        require_git!();
        let env = Env::new().await;
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let flaky: Remover = Arc::new(move |path| {
            if counter.fetch_add(1, Ordering::SeqCst) < 2 {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "locked"));
            }
            remove_tree(path)
        });
        let manager = env.manager_without_delay(3).with_remover(flaky);
        let path = ready(&env, &manager).await;
        calls.store(0, Ordering::SeqCst);
        assert!(manager.remove(&env.board_id, 1).await.unwrap());
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert!(!path.exists());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn an_open_file_blocks_removal_on_windows_until_it_closes() {
        use std::os::windows::fs::OpenOptionsExt;

        require_git!();
        let env = Env::new().await;
        let manager = env.manager_without_delay(1);
        let path = ready(&env, &manager).await;
        let held = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .share_mode(0)
            .open(path.join("held.txt"))
            .unwrap();
        assert!(!manager.remove(&env.board_id, 1).await.unwrap());
        assert_eq!(env.state_of(1).await, "removing");
        assert!(path.is_dir());
        drop(held);
        assert!(manager.remove(&env.board_id, 1).await.unwrap());
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn remove_never_deletes_a_root_outside_the_workspace_directory() {
        require_git!();
        let env = Env::new().await;
        let outside = env.home.parent().unwrap().join("not-a-workspace");
        tree(&outside, &[("keep.txt", b"keep\n")]);
        env.db
            .create_workspace(
                &env.board_id,
                1,
                &outside.to_string_lossy(),
                &env.checkpoint,
            )
            .await
            .unwrap();
        assert!(!env.manager().remove(&env.board_id, 1).await.unwrap());
        assert!(outside.join("keep.txt").is_file());
        assert_eq!(env.state_of(1).await, "creating");
    }

    #[tokio::test]
    async fn remove_leaves_a_root_that_is_a_link_alone() {
        require_git!();
        let env = Env::new().await;
        let target = env.home.parent().unwrap().join("link-target");
        tree(&target, &[("keep.txt", b"keep\n")]);
        let link = env.home.join("ws").join("linked");
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&target, &link).is_ok();
        #[cfg(windows)]
        let linked = junction::create(&target, &link).is_ok();
        if !linked {
            eprintln!("skipped: no link could be created");
            return;
        }
        remove_tree(&link).unwrap();
        assert!(target.join("keep.txt").is_file());
        assert!(fs::symlink_metadata(&link).is_ok());
    }

    // Recover

    #[tokio::test]
    async fn recover_fails_unfinished_builds_and_finishes_blocked_removals() {
        require_git!();
        let env = Env::new().await;
        let (calls, locked) = (
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicBool::new(false)),
        );
        let manager = env
            .manager_without_delay(0)
            .with_remover(locked_remover(&calls, &locked));
        let ready_path = ready(&env, &manager).await;
        env.set_base(2, &env.checkpoint.clone()).await;
        let half = env.home.join("ws").join("abcdef012345");
        tree(&half, &[("partial.txt", b"half built\n")]);
        let creating = env
            .db
            .create_workspace(&env.board_id, 2, &half.to_string_lossy(), &env.checkpoint)
            .await
            .unwrap();
        assert_eq!(creating.state, "creating");
        manager.recover_workspaces().await.unwrap();
        assert!(!half.exists());
        assert_eq!(env.state_of(2).await, "failed");
        assert!(ready_path.is_dir());
        assert_eq!(env.state_of(1).await, "ready");
        let first = env.workspace(1).await.unwrap();
        env.db
            .set_workspace_state(&first.id, "removing")
            .await
            .unwrap();
        locked.store(true, Ordering::SeqCst);
        manager.recover_workspaces().await.unwrap();
        assert_eq!(env.state_of(1).await, "removing");
        assert!(ready_path.is_dir());
        locked.store(false, Ordering::SeqCst);
        manager.recover_workspaces().await.unwrap();
        assert_eq!(env.state_of(1).await, "removed");
        assert!(!ready_path.exists());
    }

    #[tokio::test]
    async fn the_recovery_trait_blocks_until_the_workspaces_are_recovered() {
        require_git!();
        let env = Env::new().await;
        let half = env.home.join("ws").join("0123456789ab");
        tree(&half, &[("partial.txt", b"half built\n")]);
        env.db
            .create_workspace(&env.board_id, 1, &half.to_string_lossy(), &env.checkpoint)
            .await
            .unwrap();
        let manager = Arc::new(env.manager());
        tokio::task::spawn_blocking(move || WorkspaceRecovery::recover(&*manager))
            .await
            .unwrap();
        assert!(!half.exists());
        assert_eq!(env.state_of(1).await, "failed");
    }

    /// A second active board of the project, with a base checkpoint on phase 1.
    async fn second_board(env: &Env) -> String {
        let phases = vec![json!({"number": 1, "title": "P1", "files": [], "depends_on": []})];
        let board = env
            .db
            .create_board(&env.project_id, "other", phases)
            .await
            .unwrap();
        let (root, store) = (env.root.clone(), env.store.clone());
        let captured = tokio::task::spawn_blocking(move || {
            capture(&root, &store, &policy(), &CaptureOptions::default())
        })
        .await
        .unwrap()
        .unwrap();
        let row = env
            .db
            .add_checkpoint(
                &board.id,
                NewCheckpoint {
                    phase: Some(1),
                    label: "base".to_owned(),
                    manifest_sha: captured.manifest_sha,
                    files: captured.files as i64,
                    bytes: captured.bytes as i64,
                    ..NewCheckpoint::default()
                },
            )
            .await
            .unwrap();
        let fields: Map<String, Value> =
            Map::from_iter([("base_checkpoint".to_owned(), json!(row.id))]);
        env.db
            .update_phase(&board.id, board.revision, 1, fields)
            .await
            .unwrap();
        board.id
    }

    #[tokio::test]
    async fn recover_removes_the_workspaces_of_a_done_board_and_keeps_those_of_an_active_board() {
        require_git!();
        let env = Env::new().await;
        let manager = env.manager_without_delay(4);
        let other_id = second_board(&env).await;
        let done_ready = manager.prepare(&env.board_id, 1).await.unwrap();
        let done_failed = env.home.join("ws").join("abcdef012345");
        tree(&done_failed, &[("partial.txt", b"half built\n")]);
        let row = env
            .db
            .create_workspace(
                &env.board_id,
                2,
                &done_failed.to_string_lossy(),
                &env.checkpoint,
            )
            .await
            .unwrap();
        env.db.set_workspace_state(&row.id, "failed").await.unwrap();
        let active = manager.prepare(&other_id, 1).await.unwrap();
        let board = env.db.board_by_id(&env.board_id).await.unwrap().unwrap();
        env.db
            .write_board_state(&board.id, board.revision, Some("DONE"), None)
            .await
            .unwrap();

        manager.recover_workspaces().await.unwrap();

        assert_eq!(env.state_of(1).await, "removed");
        assert!(!done_ready.exists());
        assert_eq!(env.state_of(2).await, "removed");
        assert!(!done_failed.exists());
        let other = env.db.workspace(&other_id, 1).await.unwrap().unwrap();
        assert_eq!(other.state, "ready");
        assert!(active.is_dir());
    }

    // Prune

    /// A workspace row and directory for a phase. The directory sits below home/ws unless `under` says otherwise.
    async fn workspace_dir(
        env: &Env,
        phase: i64,
        board_id: Option<&str>,
        state: &str,
        under: Option<&Path>,
    ) -> PathBuf {
        let board_id = board_id.unwrap_or(&env.board_id);
        let parent = under.map_or_else(|| env.home.join("ws"), Path::to_path_buf);
        let root = parent.join(format!("{}-{phase:03}", &board_id[..6]));
        tree(&root, &[("file.txt", b"workspace file\n")]);
        let workspace = env
            .db
            .create_workspace(board_id, phase, &root.to_string_lossy(), &env.checkpoint)
            .await
            .unwrap();
        env.db
            .set_workspace_state(&workspace.id, state)
            .await
            .unwrap();
        root
    }

    async fn age(env: &Env, board_id: &str, stamp: &str) {
        let (board_id, stamp) = (board_id.to_owned(), stamp.to_owned());
        env.db
            .write(move |tx| {
                tx.execute(
                    "UPDATE boards SET updated_at=?1 WHERE id=?2",
                    rusqlite::params![stamp, board_id],
                )
            })
            .await
            .unwrap();
    }

    const OLD: &str = "2000-01-01T00:00:00.000001+00:00";

    async fn recent_board(env: &Env) -> String {
        let phases = vec![json!({"number": 1, "title": "P1", "files": [], "depends_on": []})];
        env.db
            .create_board(&env.project_id, "recent", phases)
            .await
            .unwrap()
            .id
    }

    async fn job(env: &Env, phase: i64) {
        env.db
            .create_job(NewJob {
                job_id: "job-1".to_owned(),
                project_id: env.project_id.clone(),
                agent: "worker".to_owned(),
                profile: "p".to_owned(),
                prompt: "work".to_owned(),
                plan_json: "{}".to_owned(),
                session: "plan".to_owned(),
                board_id: Some(env.board_id.clone()),
                phase: Some(phase),
                ..NewJob::default()
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_dry_run_lists_each_old_workspace_and_removes_nothing() {
        require_git!();
        let env = Env::new().await;
        let root = workspace_dir(&env, 1, None, "ready", None).await;
        age(&env, &env.board_id, OLD).await;
        let entries = env.manager().prune(7, false, None).await.unwrap();
        assert_eq!(
            entries,
            vec![PruneEntry {
                project_root: posix(&env.root),
                board: "plan".to_owned(),
                phase: 1,
                state: "ready".to_owned(),
                root: root.to_string_lossy().into_owned(),
                board_updated_at: OLD.to_owned(),
                outcome: "would_remove".to_owned(),
                detail: String::new(),
            }]
        );
        assert!(root.join("file.txt").is_file());
        assert_eq!(env.state_of(1).await, "ready");
    }

    #[tokio::test]
    async fn prune_removes_the_workspaces_of_an_old_board_and_keeps_a_recent_board() {
        require_git!();
        let env = Env::new().await;
        let old = workspace_dir(&env, 1, None, "ready", None).await;
        let other = workspace_dir(&env, 2, None, "failed", None).await;
        age(&env, &env.board_id, OLD).await;
        let recent_id = recent_board(&env).await;
        let recent = workspace_dir(&env, 1, Some(&recent_id), "ready", None).await;
        let entries = env
            .manager_without_delay(4)
            .prune(7, true, None)
            .await
            .unwrap();
        let mut outcomes: Vec<(i64, &str)> = entries
            .iter()
            .map(|item| (item.phase, item.outcome.as_str()))
            .collect();
        outcomes.sort_unstable();
        assert_eq!(outcomes, vec![(1, "removed"), (2, "removed")]);
        assert!(!old.exists() && !other.exists());
        assert!(recent.join("file.txt").is_file());
        let mut states: Vec<(String, i64, String)> = env
            .db
            .workspaces(None)
            .await
            .unwrap()
            .into_iter()
            .map(|item| (item.board_id, item.phase, item.state))
            .collect();
        states.sort();
        let mut expected = vec![
            (env.board_id.clone(), 1, "removed".to_owned()),
            (env.board_id.clone(), 2, "removed".to_owned()),
            (recent_id, 1, "ready".to_owned()),
        ];
        expected.sort();
        assert_eq!(states, expected);
    }

    #[tokio::test]
    async fn older_than_zero_takes_a_board_that_was_just_updated() {
        require_git!();
        let env = Env::new().await;
        let root = workspace_dir(&env, 1, None, "ready", None).await;
        assert!(
            env.manager()
                .prune(7, false, None)
                .await
                .unwrap()
                .is_empty()
        );
        let entries = env
            .manager_without_delay(4)
            .prune(0, true, None)
            .await
            .unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|item| (item.outcome.as_str(), item.phase))
                .collect::<Vec<_>>(),
            vec![("removed", 1)]
        );
        assert!(!root.exists());
    }

    #[tokio::test]
    async fn a_workspace_of_a_phase_with_an_active_job_is_skipped_with_the_reason() {
        require_git!();
        for job_state in ["queued", "running"] {
            let env = Env::new().await;
            let busy = workspace_dir(&env, 1, None, "ready", None).await;
            let idle = workspace_dir(&env, 2, None, "ready", None).await;
            age(&env, &env.board_id, OLD).await;
            job(&env, 1).await;
            if job_state == "running" {
                assert!(env.db.start_job("job-1").await.unwrap());
            }
            let mut entries = env
                .manager_without_delay(4)
                .prune(7, true, None)
                .await
                .unwrap();
            entries.sort_by_key(|item| item.phase);
            assert_eq!(
                entries
                    .iter()
                    .map(|item| (item.phase, item.outcome.as_str()))
                    .collect::<Vec<_>>(),
                vec![(1, "skipped"), (2, "removed")],
                "{job_state}"
            );
            assert!(entries[0].detail.contains("job"));
            assert!(busy.join("file.txt").is_file() && !idle.exists());
        }
    }

    #[tokio::test]
    async fn a_workspace_of_a_finished_job_is_not_skipped() {
        require_git!();
        let env = Env::new().await;
        let root = workspace_dir(&env, 1, None, "ready", None).await;
        age(&env, &env.board_id, OLD).await;
        job(&env, 1).await;
        assert!(env.db.start_job("job-1").await.unwrap());
        env.db
            .write(|tx| tx.execute("UPDATE jobs SET state='succeeded' WHERE id='job-1'", []))
            .await
            .unwrap();
        let entries = env
            .manager_without_delay(4)
            .prune(7, true, None)
            .await
            .unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|item| item.outcome.as_str())
                .collect::<Vec<_>>(),
            vec!["removed"]
        );
        assert!(!root.exists());
    }

    #[tokio::test]
    async fn a_removed_workspace_is_not_listed() {
        require_git!();
        let env = Env::new().await;
        workspace_dir(&env, 1, None, "removed", None).await;
        age(&env, &env.board_id, OLD).await;
        assert!(
            env.manager()
                .prune(0, false, None)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn a_workspace_in_the_removing_state_is_listed_and_retried() {
        require_git!();
        let env = Env::new().await;
        let root = workspace_dir(&env, 1, None, "removing", None).await;
        age(&env, &env.board_id, OLD).await;
        let entries = env
            .manager_without_delay(4)
            .prune(7, true, None)
            .await
            .unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|item| (item.state.as_str(), item.outcome.as_str()))
                .collect::<Vec<_>>(),
            vec![("removing", "removed")]
        );
        assert!(!root.exists());
    }

    #[tokio::test]
    async fn a_root_outside_the_workspace_directory_is_refused_and_left_alone() {
        require_git!();
        let env = Env::new().await;
        let elsewhere = env.home.parent().unwrap().join("elsewhere");
        let outside = workspace_dir(&env, 1, None, "ready", Some(&elsewhere)).await;
        age(&env, &env.board_id, OLD).await;
        let entries = env.manager().prune(7, true, None).await.unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|item| item.outcome.as_str())
                .collect::<Vec<_>>(),
            vec!["blocked"]
        );
        assert!(!entries[0].detail.is_empty());
        assert!(outside.join("file.txt").is_file());
    }

    #[tokio::test]
    async fn a_locked_workspace_is_blocked_and_stays_in_the_removing_state() {
        require_git!();
        let env = Env::new().await;
        let root = workspace_dir(&env, 1, None, "ready", None).await;
        age(&env, &env.board_id, OLD).await;
        let (calls, locked) = (
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicBool::new(true)),
        );
        let manager = env
            .manager_without_delay(0)
            .with_remover(locked_remover(&calls, &locked));
        let entries = manager.prune(7, true, None).await.unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|item| item.outcome.as_str())
                .collect::<Vec<_>>(),
            vec!["blocked"]
        );
        assert!(entries[0].detail.contains("locked"));
        assert_eq!(env.state_of(1).await, "removing");
        assert!(root.join("file.txt").is_file());
    }

    #[tokio::test]
    async fn prune_uses_the_given_time_for_the_cutoff() {
        require_git!();
        let env = Env::new().await;
        workspace_dir(&env, 1, None, "ready", None).await;
        age(&env, &env.board_id, "2026-01-01T00:00:00+00:00").await;
        let day = |text: &str| parse_iso_micros(text);
        let nine_days = day("2026-01-10T00:00:00+00:00");
        let seven_days = day("2026-01-08T00:00:00+00:00");
        let manager = env.manager();
        assert!(
            manager
                .prune(10, false, nine_days)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(manager.prune(9, false, nine_days).await.unwrap().len(), 1);
        assert!(
            manager
                .prune(8, false, seven_days)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(manager.prune(7, false, seven_days).await.unwrap().len(), 1);
    }
}
