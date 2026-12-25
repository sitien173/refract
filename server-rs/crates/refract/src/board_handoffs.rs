//! Port of `server/src/refract/board_handoffs.py`: handoff, pull, and diff of phase workspaces on a `workspaces` board.
//!
//! The worker routes, the final handoff of a succeeded worker job, and the Coordinator `checkpoint` tool share these
//! functions. Each takes the board view, the checkpoint policy of the project, and the database, and reads or writes
//! only below the Refract home: the checkpoint store, the diff files, and the workspace of the consumer phase. The
//! checkpoint functions block on the file system, so each runs on a blocking thread.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use refract_agent_cli::transport::BoxFuture;
use serde_json::{Value, json};

use crate::checkpoints::{
    self, CASEFOLD_PATHS, Capture, CaptureOptions, ChangedPath, CheckpointError, CheckpointPolicy,
    Entry, PullOptions,
};
use crate::config::{self, Config};
use crate::models::{ApiError, ErrorCode};
use crate::runner::api_error;
use crate::runner::jobs::HandoffWriter;
use crate::store::board_claims::claim_key;
use crate::store::board_views::{BoardView, CheckpointView, PhaseView, PostView};
use crate::store::boards::{NewCheckpoint, NewPost};
use crate::store::workspaces::WorkspaceView;
use crate::store::{Database, StoreError};

/// Claims compare case-insensitive paths on the platforms whose default file systems ignore case.
pub const CASEFOLD_CLAIMS: bool = CASEFOLD_PATHS;
pub const HANDOFF_LABEL: &str = "handoff";
pub const MAX_LISTED_PATHS: usize = 20;
const BODY_PATHS: usize = 50;

pub fn checkpoint_policy(config: &Config) -> CheckpointPolicy {
    let settings = &config.checkpoint;
    CheckpointPolicy {
        max_bytes: settings.max_bytes,
        max_file_bytes: settings.max_file_bytes,
        exclude: settings.exclude.clone(),
        patch_exclude: settings.patch_exclude.clone(),
    }
}

pub fn checkpoint_store(database: &Database, project_id: &str) -> PathBuf {
    database
        .results_dir()
        .parent()
        .unwrap_or_else(|| Path::new(""))
        .join("checkpoints")
        .join(project_id)
}

fn invalid(message: impl Into<String>, next_action: impl Into<String>) -> ApiError {
    ApiError::new(ErrorCode::InvalidRequest, message).with_next_action(next_action)
}

fn state(message: impl Into<String>, next_action: impl Into<String>) -> ApiError {
    ApiError::new(ErrorCode::InvalidState, message).with_next_action(next_action)
}

/// The paths of a message: the first `MAX_LISTED_PATHS` and a count of the rest.
pub fn listed(paths: &[String]) -> String {
    let shown = paths[..paths.len().min(MAX_LISTED_PATHS)].join(", ");
    if paths.len() <= MAX_LISTED_PATHS {
        shown
    } else {
        format!("{shown}, and {} more", paths.len() - MAX_LISTED_PATHS)
    }
}

/// Map a checkpoint failure of capture, pull, diff, or restore to the error that the caller returns.
pub fn checkpoint_failure(error: CheckpointError, op: &str) -> ApiError {
    match error {
        CheckpointError::Api(error) => error,
        CheckpointError::TooLarge {
            total,
            limit,
            largest,
        } => {
            let largest: Vec<String> = largest
                .iter()
                .map(|(path, size)| format!("{path} ({size} bytes)"))
                .collect();
            ApiError::new(
                ErrorCode::CheckpointTooLarge,
                format!(
                    "Capture needs {total} bytes, above max_bytes {limit}. Largest: {}.",
                    largest.join(", ")
                ),
            )
            .with_next_action(
                "Add the large paths to [checkpoint] exclude in <repo>/.refract/config.toml, then capture again.",
            )
        }
        CheckpointError::Conflict { paths, reason } => state(
            format!("{reason}: {}.", listed(&paths)),
            if op == "pull" {
                "Move or remove the files that block the pull in the workspace, then pull again."
            } else {
                "Capture a new checkpoint and pass it as expected, or limit paths to the files to restore."
            },
        ),
        CheckpointError::Missing(message) => state(message, "Capture a new checkpoint."),
        CheckpointError::Value(message) => {
            invalid(message, "Pass project-relative paths inside the project.")
        }
        CheckpointError::Io(error) => ApiError::internal(error.to_string()),
    }
}

/// The error of a step whose Python twin catches only `CheckpointError`: any other failure stays an internal error.
fn checkpoint_family_failure(error: CheckpointError, op: &str) -> ApiError {
    match error {
        CheckpointError::Value(message) => ApiError::internal(message),
        other => checkpoint_failure(other, op),
    }
}

fn phase_of(board: &BoardView, number: i64) -> Option<&PhaseView> {
    board.phases.iter().find(|item| item.number == number)
}

fn lost(error: StoreError) -> CheckpointError {
    CheckpointError::Api(api_error(error))
}

pub async fn ready_workspace(
    database: &Database,
    board: &BoardView,
    phase: i64,
) -> Result<WorkspaceView, ApiError> {
    let Some(workspace) = database
        .workspace(&board.id, phase)
        .await
        .map_err(api_error)?
    else {
        return Err(state(
            format!("Phase {phase} has no workspace."),
            "Start a job of the phase so that the server builds its workspace, then try again.",
        ));
    };
    if workspace.state != "ready" || !Path::new(&workspace.root).is_dir() {
        return Err(state(
            format!(
                "The workspace of phase {phase} is {}, not ready.",
                workspace.state
            ),
            "Wait until the workspace is ready, then try again.",
        ));
    }
    Ok(workspace)
}

fn is_claimed(path: &str, keys: &[String], casefold: bool) -> bool {
    let key = claim_key(path, casefold);
    keys.iter()
        .any(|item| key == *item || key.starts_with(&format!("{item}/")))
}

fn claim_keys(claims: &[String], casefold: bool) -> Vec<String> {
    claims
        .iter()
        .map(|item| claim_key(item.trim_end_matches('/'), casefold))
        .collect()
}

/// A blocking checkpoint call on its own thread.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, CheckpointError> + Send + 'static,
) -> Result<T, CheckpointError> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|join| Err(CheckpointError::Io(io::Error::other(join.to_string()))))
}

/// The paths of the base checkpoint that built a workspace. Empty when the base is gone.
pub async fn base_paths_of(
    database: &Database,
    workspace: &WorkspaceView,
    store: &Path,
) -> Result<Vec<String>, CheckpointError> {
    let base = database
        .checkpoint(&workspace.base_checkpoint)
        .await
        .map_err(lost)?;
    let Some(base) = base else {
        return Ok(Vec::new());
    };
    let (store, sha) = (store.to_path_buf(), base.manifest_sha);
    blocking(move || {
        Ok(checkpoints::load_manifest(&store, &sha)?
            .into_keys()
            .collect())
    })
    .await
}

/// Capture a phase workspace with the file selection of its base.
///
/// A Git checkout lists tracked files under default-excluded directories such as build/. The workspace is not a Git
/// root, so the capture walks each such directory of the base too. Without it, an edited base file would look deleted.
pub async fn capture_workspace(
    database: &Database,
    workspace: &WorkspaceView,
    store: &Path,
    policy: &CheckpointPolicy,
) -> Result<Capture, CheckpointError> {
    let base_paths = base_paths_of(database, workspace, store).await?;
    // The stat cache is keyed by path only, so each workspace root keeps its own file.
    let options = CaptureOptions {
        use_cache: true,
        cache_name: format!("stat-cache-{}.json", workspace.id),
        base_paths,
    };
    let (root, store, policy) = (
        PathBuf::from(&workspace.root),
        store.to_path_buf(),
        policy.clone(),
    );
    blocking(move || checkpoints::capture(&root, &store, &policy, &options)).await
}

/// Store a manifest with only the entries under the claims. Return its hash, file count, and byte count.
fn claimed_manifest(
    store: &Path,
    manifest_sha: &str,
    keys: &[String],
    casefold: bool,
) -> Result<(String, i64, i64), CheckpointError> {
    let entries = checkpoints::load_manifest(store, manifest_sha)?;
    let kept: Vec<&Entry> = entries
        .iter()
        .filter(|(path, _)| is_claimed(path, keys, casefold))
        .map(|(_, entry)| entry)
        .collect();
    let manifest = checkpoints::manifest_json(&kept);
    let sha = checkpoints::write_object_bytes(store, manifest.as_bytes())?;
    let size = kept.iter().map(|entry| entry.size as i64).sum();
    Ok((sha, kept.len() as i64, size))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoffResult {
    pub checkpoint: CheckpointView,
    pub post: PostView,
    pub outside_claims: Vec<String>,
}

fn handoff_body(
    phase: i64,
    checkpoint: &CheckpointView,
    claims: &[String],
    outside: &[String],
) -> String {
    let claimed = listed(claims);
    let mut lines = vec![
        format!(
            "Handoff of phase {phase}: checkpoint {}, {} files, {} bytes.",
            checkpoint.id, checkpoint.files, checkpoint.bytes
        ),
        format!(
            "Claimed paths: {}.",
            if claimed.is_empty() { "none" } else { &claimed }
        ),
    ];
    if !outside.is_empty() {
        let shown = &outside[..outside.len().min(BODY_PATHS)];
        let extra = outside.len() - shown.len();
        let more = if extra > 0 {
            format!(", and {extra} more")
        } else {
            String::new()
        };
        lines.push(format!(
            "Changed outside the claims, not in the handoff: {}{more}.",
            shown.join(", ")
        ));
    }
    lines.join("\n")
}

/// Capture the claimed paths of the phase workspace as a `handoff` checkpoint and write the `handoff` post.
///
/// The checkpoint holds only the paths under the claims of the phase, and the row keeps those claims as its scope, so a
/// pull or a diff still works after the phase releases its claims. The post mentions each phase that
/// depends on this one and `role:coordinator`, and lists the changed paths outside the claims.
pub async fn handoff(
    database: &Database,
    board: &BoardView,
    phase: i64,
    policy: &CheckpointPolicy,
    job_id: &str,
) -> Result<HandoffResult, ApiError> {
    handoff_with(database, board, phase, policy, job_id, CASEFOLD_CLAIMS).await
}

pub(crate) async fn handoff_with(
    database: &Database,
    board: &BoardView,
    phase: i64,
    policy: &CheckpointPolicy,
    job_id: &str,
    casefold: bool,
) -> Result<HandoffResult, ApiError> {
    let workspace = ready_workspace(database, board, phase).await?;
    if database
        .project(&board.project_id)
        .await
        .map_err(api_error)?
        .is_none()
    {
        return Err(state(
            "The project of the board was removed.",
            "Register the project again.",
        ));
    }
    let store = checkpoint_store(database, &board.project_id);
    let claims: Vec<String> = board.claims.get(&phase).cloned().unwrap_or_default();
    let keys = claim_keys(&claims, casefold);
    let captured = async {
        let full_sha = capture_workspace(database, &workspace, &store, policy)
            .await?
            .manifest_sha;
        let (sha, files, size) = {
            let (store, full_sha, keys) = (store.clone(), full_sha.clone(), keys.clone());
            blocking(move || claimed_manifest(&store, &full_sha, &keys, casefold)).await?
        };
        let outside = outside_claims(
            database, &store, &workspace, &full_sha, &keys, policy, casefold,
        )
        .await?;
        Ok::<_, CheckpointError>((sha, files, size, outside))
    }
    .await;
    let (sha, files, size, outside) =
        captured.map_err(|error| checkpoint_family_failure(error, "capture"))?;
    let row = database
        .add_checkpoint(
            &board.id,
            NewCheckpoint {
                phase: Some(phase),
                label: HANDOFF_LABEL.to_owned(),
                manifest_sha: sha,
                files,
                bytes: size,
                source: "workspace".to_owned(),
                paths: Some(claims.clone()),
            },
        )
        .await
        .map_err(api_error)?;
    let mut mentions: Vec<String> = board
        .phases
        .iter()
        .filter(|item| item.depends_on.contains(&phase))
        .map(|item| format!("phase:{}", item.number))
        .collect();
    mentions.push("role:coordinator".to_owned());
    let post = database
        .add_post(
            &board.id,
            NewPost {
                phase: Some(phase),
                author_kind: "job".to_owned(),
                author_job_id: Some(job_id.to_owned()),
                kind: "handoff".to_owned(),
                body: handoff_body(phase, &row, &claims, &outside),
                mentions,
            },
        )
        .await
        .map_err(api_error)?;
    Ok(HandoffResult {
        checkpoint: row,
        post,
        outside_claims: outside,
    })
}

async fn outside_claims(
    database: &Database,
    store: &Path,
    workspace: &WorkspaceView,
    full_sha: &str,
    keys: &[String],
    policy: &CheckpointPolicy,
    casefold: bool,
) -> Result<Vec<String>, CheckpointError> {
    let Some(base) = database
        .checkpoint(&workspace.base_checkpoint)
        .await
        .map_err(lost)?
    else {
        return Ok(Vec::new());
    };
    let (store, full_sha, patch_exclude) = (
        store.to_path_buf(),
        full_sha.to_owned(),
        policy.patch_exclude.clone(),
    );
    let result = blocking(move || {
        checkpoints::diff(
            &store,
            &base.manifest_sha,
            &full_sha,
            None,
            &patch_exclude,
            false,
        )
    })
    .await?;
    Ok(result
        .changed
        .into_iter()
        .filter(|item| !is_claimed(&item.path, keys, casefold))
        .map(|item| item.path)
        .collect())
}

/// The newest `handoff` checkpoint of a phase. A worker that has none yet gets the text that ends it with `WAITING`.
pub async fn latest_handoff(
    database: &Database,
    board: &BoardView,
    phase: i64,
    worker: bool,
) -> Result<CheckpointView, ApiError> {
    let rows = database.checkpoints(&board.id).await.map_err(api_error)?;
    let latest = rows
        .into_iter()
        .rfind(|item| item.phase == Some(phase) && item.label == HANDOFF_LABEL);
    if let Some(latest) = latest {
        return Ok(latest);
    }
    if worker {
        return Err(state(
            format!(
                "Phase {phase} has no handoff checkpoint yet; do the tasks that do not need it, then end with NEXT: WAITING phase:{phase}."
            ),
            format!(
                "End with NEXT: WAITING phase:{phase}; the Coordinator resumes the job after phase {phase} publishes a handoff."
            ),
        ));
    }
    Err(state(
        format!("Phase {phase} has no handoff checkpoint."),
        format!("Wait until phase {phase} publishes a handoff, then pull again."),
    ))
}

/// The paths that a handoff covers. A handoff that has no recorded scope is refused.
pub fn handoff_scope(source: &CheckpointView, phase: i64) -> Result<Vec<String>, ApiError> {
    source.paths.clone().ok_or_else(|| {
        state(
            format!(
                "The handoff of phase {phase} has no recorded path scope, so Refract cannot tell which paths it covers."
            ),
            format!(
                "Capture a new handoff of phase {phase} (a job of the phase, or checkpoint op=capture source=workspace label=handoff), then try again."
            ),
        )
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullResult {
    pub checkpoint: String,
    pub written: Vec<String>,
}

/// Write the paths of the latest handoff of a dependency into the workspace of `phase`, and record the pull.
///
/// The paths are the scope stored with the handoff, not the claims of the producer now, which the producer may have
/// released.
pub async fn pull(
    database: &Database,
    board: &BoardView,
    phase: i64,
    from_phase: i64,
    policy: &CheckpointPolicy,
    worker: bool,
) -> Result<PullResult, ApiError> {
    pull_with(
        database,
        board,
        phase,
        from_phase,
        policy,
        worker,
        CASEFOLD_CLAIMS,
    )
    .await
}

pub(crate) async fn pull_with(
    database: &Database,
    board: &BoardView,
    phase: i64,
    from_phase: i64,
    policy: &CheckpointPolicy,
    worker: bool,
    casefold: bool,
) -> Result<PullResult, ApiError> {
    let Some(consumer) = phase_of(board, phase) else {
        return Err(invalid(
            format!(
                "Phase {phase} does not exist on board {}.",
                python_repr(&board.slug)
            ),
            "Pass a phase number from board_read.",
        ));
    };
    if phase_of(board, from_phase).is_none() {
        return Err(invalid(
            format!(
                "Phase {from_phase} does not exist on board {}.",
                python_repr(&board.slug)
            ),
            "Pass a phase number from board_read.",
        ));
    }
    if !consumer.depends_on.contains(&from_phase) {
        return Err(invalid(
            format!("Phase {from_phase} is not a dependency of phase {phase}."),
            format!(
                "Pull only from a phase in depends_on of phase {phase}: {}.",
                python_int_list(&consumer.depends_on)
            ),
        ));
    }
    let workspace = ready_workspace(database, board, phase).await?;
    let source = latest_handoff(database, board, from_phase, worker).await?;
    let scope = handoff_scope(&source, from_phase)?;
    if scope.is_empty() {
        // A handoff of a phase with no claims holds no files, so nothing is pulled and no pull is recorded.
        return Ok(PullResult {
            checkpoint: source.id,
            written: Vec::new(),
        });
    }
    let store = checkpoint_store(database, &board.project_id);
    // The consumer base lists the tracked files under default-excluded directories, which a pull then keeps in view.
    let written = async {
        let base_paths = base_paths_of(database, &workspace, &store).await?;
        let options = PullOptions {
            exclude: policy.exclude.clone(),
            casefold,
            base_paths,
        };
        let (root, sha) = (PathBuf::from(&workspace.root), source.manifest_sha.clone());
        blocking(move || checkpoints::pull_paths(&store, &root, &sha, &scope, &options)).await
    }
    .await
    .map_err(|error| checkpoint_failure(error, "pull"))?;
    database
        .add_pull(&board.id, phase, from_phase, &source.id)
        .await
        .map_err(api_error)?;
    Ok(PullResult {
        checkpoint: source.id,
        written,
    })
}

/// Python `repr` of a board slug.
fn python_repr(text: &str) -> String {
    crate::store::repr_str(text)
}

/// Python `str(list)` of integers.
fn python_int_list(items: &[i64]) -> String {
    let parts: Vec<String> = items.iter().map(i64::to_string).collect();
    format!("[{}]", parts.join(", "))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffOutcome {
    pub patch_path: PathBuf,
    pub changed: Vec<ChangedPath>,
}

/// Write the patch from a phase base to the current workspace of `phase`, or to the latest handoff of `of_phase`.
pub async fn diff_phase(
    database: &Database,
    board: &BoardView,
    phase: i64,
    of_phase: Option<i64>,
    policy: &CheckpointPolicy,
) -> Result<DiffOutcome, ApiError> {
    diff_phase_with(database, board, phase, of_phase, policy, CASEFOLD_CLAIMS).await
}

pub(crate) async fn diff_phase_with(
    database: &Database,
    board: &BoardView,
    phase: i64,
    of_phase: Option<i64>,
    policy: &CheckpointPolicy,
    casefold: bool,
) -> Result<DiffOutcome, ApiError> {
    let store = checkpoint_store(database, &board.project_id);
    let mut scope: Option<Vec<String>> = None;
    let (base_id, target_sha) = match of_phase {
        None => {
            let workspace = ready_workspace(database, board, phase).await?;
            let target = capture_workspace(database, &workspace, &store, policy)
                .await
                .map_err(|error| checkpoint_failure(error, "diff"))?
                .manifest_sha;
            (Some(workspace.base_checkpoint), target)
        }
        Some(of_phase) => {
            let Some(view) = phase_of(board, of_phase) else {
                return Err(invalid(
                    format!(
                        "Phase {of_phase} does not exist on board {}.",
                        python_repr(&board.slug)
                    ),
                    "Pass a phase number from board_read.",
                ));
            };
            let handoff_row = latest_handoff(database, board, of_phase, false).await?;
            scope = Some(handoff_scope(&handoff_row, of_phase)?);
            (view.base_checkpoint.clone(), handoff_row.manifest_sha)
        }
    };
    let base = match base_id.filter(|id| !id.is_empty()) {
        Some(id) => database.checkpoint(&id).await.map_err(api_error)?,
        None => None,
    }
    .filter(|base| base.board_id == board.id);
    let Some(base) = base else {
        return Err(state(
            format!(
                "Phase {} has no base checkpoint to compare with.",
                of_phase.filter(|number| *number != 0).unwrap_or(phase)
            ),
            "Ask the Coordinator to set base_checkpoint of the phase.",
        ));
    };
    // A handoff holds only the paths of its stored scope, so the patch of a handoff covers only those.
    let (diff_store, patch_exclude) = (store.clone(), policy.patch_exclude.clone());
    let result = blocking(move || {
        checkpoints::diff(
            &diff_store,
            &base.manifest_sha,
            &target_sha,
            scope.as_deref(),
            &patch_exclude,
            casefold,
        )
    })
    .await
    .map_err(|error| checkpoint_failure(error, "diff"))?;
    let directory = store_parent(&store).join("diffs");
    let patch = result.patch;
    let patch_path = tokio::task::spawn_blocking(move || write_patch(&directory, &patch))
        .await
        .unwrap_or_else(|join| Err(io::Error::other(join.to_string())))
        .map_err(|error| ApiError::internal(error.to_string()))?;
    Ok(DiffOutcome {
        patch_path,
        changed: result.changed,
    })
}

/// The Refract home that holds the checkpoint store: the directory of `checkpoints`.
fn store_parent(store: &Path) -> PathBuf {
    store
        .parent()
        .and_then(Path::parent)
        .unwrap_or_else(|| Path::new(""))
        .to_path_buf()
}

pub fn changed_payload(changed: &[ChangedPath]) -> Vec<Value> {
    changed
        .iter()
        .map(|item| json!({"path": item.path, "status": item.status.as_str(), "binary": item.binary}))
        .collect()
}

/// Write the patch to a new owner-only file in `directory`. It ports `write_patch` of `api/mcp/checkpoint_patch.py`.
pub(crate) fn write_patch(directory: &Path, patch: &str) -> io::Result<PathBuf> {
    if !directory.is_dir() {
        if let Some(parent) = directory.parent() {
            std::fs::create_dir_all(parent)?;
        }
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(directory) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    let target = directory.join(format!("{}.patch", uuid::Uuid::new_v4()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut handle = options.open(&target)?;
    handle.write_all(patch.as_bytes())?;
    Ok(target)
}

/// Writes the final handoff of a succeeded worker job. It ports the `_final_handoff` body of `runner/jobs.py`.
pub struct HandoffService {
    database: Arc<Database>,
}

impl HandoffService {
    pub fn new(database: Arc<Database>) -> Self {
        Self { database }
    }
}

impl HandoffWriter for HandoffService {
    fn final_handoff<'a>(
        &'a self,
        board_id: &'a str,
        phase: i64,
        job_id: &'a str,
        project_root: &'a Path,
        config: &'a Config,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let Some(board) = self
                .database
                .board_by_id(board_id)
                .await
                .map_err(|error| error.to_string())?
            else {
                return Ok(());
            };
            let project_config = config::load_project_config(project_root, config)
                .map_err(|error| error.to_string())?;
            let policy = checkpoint_policy(&project_config);
            handoff(&self.database, &board, phase, &policy, job_id)
                .await
                .map(|_| ())
                .map_err(|error| error.message)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;

    use super::*;
    use crate::checkpoints::fixtures::tree;
    use crate::runner::projects::resolve_path;
    use crate::store::boards::PostQuery;
    use crate::store::jobs::NewJob;

    const PHASES: [(i64, &str, &str, &[i64]); 4] = [
        (1, "Code", "src", &[]),
        (2, "Docs", "docs", &[1]),
        (3, "Misc", "misc", &[]),
        (4, "Both", "both", &[1, 2]),
    ];
    const BASE_FILES: &[(&str, &[u8])] = &[
        ("src/a.py", b"one\n"),
        ("src/gone.py", b"gone\n"),
        ("docs/guide.md", b"guide\n"),
        ("misc/m.txt", b"misc\n"),
    ];

    fn policy() -> CheckpointPolicy {
        CheckpointPolicy::new(10_000_000, 1_000_000, Vec::new())
    }

    fn posix(path: &Path) -> String {
        path.to_string_lossy().replace('\\', "/")
    }

    /// A workspaces board with four phases, a base checkpoint, and a ready workspace for phases 1 to 3.
    struct Env {
        dir: tempfile::TempDir,
        db: Arc<Database>,
        board_id: String,
        store: PathBuf,
        roots: BTreeMap<i64, PathBuf>,
    }

    impl Env {
        async fn new() -> Env {
            Env::with_files(BASE_FILES).await
        }

        async fn with_files(base_files: &[(&str, &[u8])]) -> Env {
            let dir = tempfile::tempdir().unwrap();
            let db = Arc::new(Database::open(&dir.path().join("refract.db")).unwrap());
            let project = dir.path().join("project");
            fs::create_dir_all(&project).unwrap();
            db.upsert_project("proj", &posix(&project)).await.unwrap();
            let phases = PHASES
                .iter()
                .map(|(number, title, files, depends_on)| {
                    json!({"number": number, "title": title, "files": [files], "depends_on": depends_on})
                })
                .collect();
            let board = db.create_board("proj", "plan", phases).await.unwrap();
            let board = db
                .write_board_state(
                    &board.id,
                    board.revision,
                    None,
                    Some(json!({"parallel": "workspaces"})),
                )
                .await
                .unwrap();
            let claims = vec![
                (1, vec!["src".to_owned()]),
                (2, vec!["docs".to_owned()]),
                (3, vec!["misc".to_owned()]),
                (4, vec!["both".to_owned()]),
            ];
            db.set_claims(&board.id, board.revision, claims, false)
                .await
                .unwrap();
            let store = checkpoint_store(&db, "proj");
            let base_root = tree(&dir.path().join("base"), base_files);
            let options = CaptureOptions {
                base_paths: base_files
                    .iter()
                    .map(|(name, _)| (*name).to_owned())
                    .collect(),
                ..CaptureOptions::default()
            };
            let captured = checkpoints::capture(&base_root, &store, &policy(), &options).unwrap();
            let base = db
                .add_checkpoint(
                    &board.id,
                    NewCheckpoint {
                        phase: None,
                        label: "base".to_owned(),
                        manifest_sha: captured.manifest_sha,
                        files: captured.files as i64,
                        bytes: captured.bytes as i64,
                        ..NewCheckpoint::default()
                    },
                )
                .await
                .unwrap();
            let mut roots = BTreeMap::new();
            for phase in 1..=3 {
                let current = db.board("proj", "plan").await.unwrap().unwrap();
                let fields =
                    serde_json::Map::from_iter([("base_checkpoint".to_owned(), json!(base.id))]);
                db.update_phase(&current.id, current.revision, phase, fields)
                    .await
                    .unwrap();
                let root = tree(&dir.path().join("ws").join(format!("p{phase}")), base_files);
                let workspace = db
                    .create_workspace(&board.id, phase, &root.to_string_lossy(), &base.id)
                    .await
                    .unwrap();
                db.set_workspace_state(&workspace.id, "ready")
                    .await
                    .unwrap();
                db.create_job(NewJob {
                    job_id: format!("job-{phase}"),
                    project_id: "proj".to_owned(),
                    agent: "worker".to_owned(),
                    profile: "p".to_owned(),
                    prompt: "work".to_owned(),
                    plan_json: "{}".to_owned(),
                    session: "plan".to_owned(),
                    board_id: Some(board.id.clone()),
                    phase: Some(phase),
                    ..NewJob::default()
                })
                .await
                .unwrap();
                roots.insert(phase, root);
            }
            Env {
                dir,
                db,
                board_id: board.id,
                store,
                roots,
            }
        }

        async fn board(&self) -> BoardView {
            self.db.board_by_id(&self.board_id).await.unwrap().unwrap()
        }

        async fn handoffs(&self, phase: i64) -> Vec<CheckpointView> {
            self.db
                .checkpoints(&self.board_id)
                .await
                .unwrap()
                .into_iter()
                .filter(|item| item.phase == Some(phase) && item.label == "handoff")
                .collect()
        }

        async fn pulls(&self) -> Vec<(i64, i64, String)> {
            self.db
                .read(|conn| {
                    let mut statement = conn.prepare(
                        "SELECT consumer_phase, producer_phase, checkpoint_id FROM pulls \
                         ORDER BY consumer_phase, producer_phase",
                    )?;
                    statement
                        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                        .collect()
                })
                .await
                .unwrap()
        }

        async fn handoff(&self, phase: i64) -> Result<HandoffResult, ApiError> {
            handoff(
                &self.db,
                &self.board().await,
                phase,
                &policy(),
                &format!("job-{phase}"),
            )
            .await
        }

        async fn pull(&self, phase: i64, from: i64) -> Result<PullResult, ApiError> {
            pull(&self.db, &self.board().await, phase, from, &policy(), false).await
        }

        async fn diff(&self, phase: i64, of_phase: Option<i64>) -> Result<DiffOutcome, ApiError> {
            diff_phase(&self.db, &self.board().await, phase, of_phase, &policy()).await
        }

        /// Set the claims of a phase to none.
        async fn release_claims(&self, phase: i64) {
            let board = self.board().await;
            self.db
                .set_claims(&board.id, board.revision, vec![(phase, Vec::new())], false)
                .await
                .unwrap();
            assert!(
                self.board()
                    .await
                    .claims
                    .get(&phase)
                    .is_none_or(Vec::is_empty)
            );
        }

        fn root(&self, phase: i64) -> &Path {
            &self.roots[&phase]
        }
    }

    fn change_producer(env: &Env) {
        let root = env.root(1);
        fs::write(root.join("src/a.py"), "two\n").unwrap();
        fs::remove_file(root.join("src/gone.py")).unwrap();
        fs::write(root.join("src/new.py"), "new\n").unwrap();
        fs::write(root.join("docs/guide.md"), "edited outside the claims\n").unwrap();
        fs::write(root.join("extra.txt"), "also outside\n").unwrap();
    }

    fn text(path: &Path) -> String {
        fs::read_to_string(path).unwrap()
    }

    fn names(changed: &[ChangedPath]) -> Vec<&str> {
        changed.iter().map(|item| item.path.as_str()).collect()
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    fn manifest_paths(env: &Env, sha: &str) -> Vec<String> {
        checkpoints::load_manifest(&env.store, sha)
            .unwrap()
            .into_keys()
            .collect()
    }

    // Handoff

    #[tokio::test]
    async fn a_handoff_holds_only_the_claimed_paths_and_lists_the_other_changes() {
        let env = Env::new().await;
        change_producer(&env);
        let result = env.handoff(1).await.unwrap();
        let rows = env.handoffs(1).await;
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(
            (row.source.as_str(), row.phase, row.label.as_str()),
            ("workspace", Some(1), "handoff")
        );
        assert_eq!(result.checkpoint.id, row.id);
        assert_eq!(
            manifest_paths(&env, &row.manifest_sha),
            strings(&["src/a.py", "src/new.py"])
        );
        assert_eq!((row.files, row.bytes), (2, 8));
        assert_eq!(
            result.outside_claims,
            strings(&["docs/guide.md", "extra.txt"])
        );
    }

    #[tokio::test]
    async fn a_handoff_writes_a_post_that_mentions_each_dependent_phase_and_the_coordinator() {
        let env = Env::new().await;
        change_producer(&env);
        let result = env.handoff(1).await.unwrap();
        let query = PostQuery {
            kind: Some("handoff".to_owned()),
            ..PostQuery::default()
        };
        let posts = env.db.posts(&env.board_id, query).await.unwrap();
        assert_eq!(posts.len(), 1);
        let post = &posts[0];
        assert_eq!(result.post.id, post.id);
        assert_eq!(
            (
                post.phase,
                post.author_kind.as_str(),
                post.author_job_id.as_deref()
            ),
            (Some(1), "job", Some("job-1"))
        );
        let mut mentions = post.mentions.clone();
        mentions.sort();
        assert_eq!(
            mentions,
            strings(&["phase:2", "phase:4", "role:coordinator"])
        );
        assert!(post.body.contains(&env.handoffs(1).await[0].id));
        assert!(post.body.contains("Claimed paths: src."));
        assert!(post.body.contains("docs/guide.md"));
    }

    #[tokio::test]
    async fn a_second_handoff_adds_a_newer_checkpoint() {
        let env = Env::new().await;
        env.handoff(1).await.unwrap();
        fs::write(env.root(1).join("src/a.py"), "two\n").unwrap();
        env.handoff(1).await.unwrap();
        let rows = env.handoffs(1).await;
        assert_eq!(rows.len(), 2);
        assert_ne!(rows[0].manifest_sha, rows[1].manifest_sha);
        let query = PostQuery {
            kind: Some("handoff".to_owned()),
            ..PostQuery::default()
        };
        assert_eq!(env.db.posts(&env.board_id, query).await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_handoff_of_a_workspace_that_is_not_ready_gets_invalid_state() {
        let env = Env::new().await;
        let workspace = env.db.workspace(&env.board_id, 1).await.unwrap().unwrap();
        env.db
            .set_workspace_state(&workspace.id, "failed")
            .await
            .unwrap();
        let error = env.handoff(1).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidState);
        assert!(
            error.message.contains("failed, not ready"),
            "{}",
            error.message
        );
        assert!(env.handoffs(1).await.is_empty());
        let missing = env.handoff(4).await.unwrap_err();
        assert_eq!(missing.code, ErrorCode::InvalidState);
        assert_eq!(missing.message, "Phase 4 has no workspace.");
    }

    #[tokio::test]
    async fn a_handoff_stores_the_claimed_paths_of_the_producer() {
        let env = Env::new().await;
        env.handoff(1).await.unwrap();
        assert_eq!(env.handoffs(1).await[0].paths, Some(strings(&["src"])));
    }

    #[tokio::test]
    async fn a_handoff_holds_the_edited_base_files_under_a_default_excluded_directory() {
        let env = Env::with_files(&[
            ("src/a.py", b"one\n"),
            ("build/config.py", b"MODE = 'base'\n"),
        ])
        .await;
        let board = env.board().await;
        env.db
            .set_claims(
                &board.id,
                board.revision,
                vec![(1, strings(&["build"]))],
                false,
            )
            .await
            .unwrap();
        fs::write(env.root(1).join("build/config.py"), "MODE = 'worker'\n").unwrap();
        fs::write(env.root(1).join("build/new.py"), "NEW = 1\n").unwrap();
        let result = env.handoff(1).await.unwrap();
        assert_eq!(
            manifest_paths(&env, &result.checkpoint.manifest_sha),
            strings(&["build/config.py", "build/new.py"])
        );
        assert!(result.outside_claims.is_empty());
    }

    // Capture of a workspace

    #[tokio::test]
    async fn a_workspace_capture_keeps_the_base_files_under_a_default_excluded_directory() {
        let env = Env::with_files(&[
            ("src/a.py", b"one\n"),
            ("build/config.py", b"MODE = 'base'\n"),
        ])
        .await;
        let root = env.root(1);
        fs::write(root.join("build/config.py"), "MODE = 'worker'\n").unwrap();
        fs::write(root.join("build/new.py"), "NEW = 1\n").unwrap();
        tree(root, &[("other/dist/skipped.py", b"not in the base\n")]);
        let workspace = env.db.workspace(&env.board_id, 1).await.unwrap().unwrap();
        let captured = capture_workspace(&env.db, &workspace, &env.store, &policy())
            .await
            .unwrap();
        let entries = checkpoints::load_manifest(&env.store, &captured.manifest_sha).unwrap();
        assert!(entries.contains_key("build/config.py"));
        assert!(entries.contains_key("build/new.py"));
        assert!(!entries.contains_key("other/dist/skipped.py"));
        let stored = checkpoints::read_object(
            &env.store,
            entries["build/config.py"].sha256.as_deref().unwrap(),
        )
        .unwrap();
        assert_eq!(stored, b"MODE = 'worker'\n");
        assert!(
            env.store
                .join(format!("stat-cache-{}.json", workspace.id))
                .is_file()
        );
    }

    // Pull

    #[tokio::test]
    async fn a_pull_writes_the_producer_claims_into_the_workspace_and_records_the_pull() {
        let env = Env::new().await;
        change_producer(&env);
        env.handoff(1).await.unwrap();
        let consumer = env.root(2);
        fs::write(consumer.join("docs/guide.md"), "consumer docs\n").unwrap();
        let pulled = env.pull(2, 1).await.unwrap();
        let handoffs = env.handoffs(1).await;
        assert_eq!(pulled.checkpoint, handoffs[0].id);
        assert_eq!(
            pulled.written,
            strings(&["src/a.py", "src/gone.py", "src/new.py"])
        );
        assert_eq!(text(&consumer.join("src/a.py")), "two\n");
        assert_eq!(text(&consumer.join("src/new.py")), "new\n");
        assert!(!consumer.join("src/gone.py").exists());
        assert_eq!(text(&consumer.join("docs/guide.md")), "consumer docs\n");
        assert!(!consumer.join("extra.txt").exists());
        assert_eq!(env.pulls().await, vec![(2, 1, handoffs[0].id.clone())]);
    }

    #[tokio::test]
    async fn a_pull_after_the_producer_released_its_claims_works_by_the_stored_scope() {
        let env = Env::new().await;
        change_producer(&env);
        env.handoff(1).await.unwrap();
        env.release_claims(1).await;
        let consumer = env.root(2);
        fs::write(consumer.join("docs/guide.md"), "consumer docs\n").unwrap();
        let pulled = env.pull(2, 1).await.unwrap();
        assert_eq!(
            pulled.written,
            strings(&["src/a.py", "src/gone.py", "src/new.py"])
        );
        assert_eq!(text(&consumer.join("src/a.py")), "two\n");
        assert!(!consumer.join("src/gone.py").exists());
        assert_eq!(text(&consumer.join("docs/guide.md")), "consumer docs\n");
        assert_eq!(
            env.pulls().await,
            vec![(2, 1, env.handoffs(1).await[0].id.clone())]
        );
    }

    /// A handoff row of phase 1 that holds the workspace of phase 1 and records no scope.
    async fn handoff_without_scope(env: &Env) {
        change_producer(env);
        let options = CaptureOptions {
            base_paths: BASE_FILES
                .iter()
                .map(|(name, _)| (*name).to_owned())
                .collect(),
            ..CaptureOptions::default()
        };
        let captured = checkpoints::capture(env.root(1), &env.store, &policy(), &options).unwrap();
        env.db
            .add_checkpoint(
                &env.board_id,
                NewCheckpoint {
                    phase: Some(1),
                    label: "handoff".to_owned(),
                    manifest_sha: captured.manifest_sha,
                    files: captured.files as i64,
                    bytes: captured.bytes as i64,
                    source: "workspace".to_owned(),
                    paths: None,
                },
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_pull_of_a_handoff_without_a_stored_scope_is_refused_and_records_nothing() {
        let env = Env::new().await;
        handoff_without_scope(&env).await;
        let error = env.pull(2, 1).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidState);
        assert!(error.message.contains("scope"), "{}", error.message);
        assert!(
            error.next_action.contains("handoff"),
            "{}",
            error.next_action
        );
        assert_eq!(text(&env.root(2).join("src/a.py")), "one\n");
        assert!(env.pulls().await.is_empty());
    }

    #[tokio::test]
    async fn a_pull_of_a_handoff_with_an_empty_scope_writes_nothing_and_records_no_pull() {
        let env = Env::new().await;
        env.release_claims(1).await;
        change_producer(&env);
        env.handoff(1).await.unwrap();
        assert_eq!(env.handoffs(1).await[0].paths, Some(Vec::new()));
        let pulled = env.pull(2, 1).await.unwrap();
        assert!(pulled.written.is_empty());
        assert_eq!(text(&env.root(2).join("src/a.py")), "one\n");
        assert!(env.pulls().await.is_empty());
    }

    #[tokio::test]
    async fn a_pull_deletes_a_base_file_that_the_producer_removed_under_a_default_excluded_directory()
     {
        let env = Env::with_files(&[
            ("src/a.py", b"one\n"),
            ("build/keep.py", b"keep\n"),
            ("build/old.py", b"old\n"),
        ])
        .await;
        let board = env.board().await;
        env.db
            .set_claims(
                &board.id,
                board.revision,
                vec![(1, strings(&["src", "build"]))],
                false,
            )
            .await
            .unwrap();
        fs::remove_file(env.root(1).join("build/old.py")).unwrap();
        fs::write(env.root(1).join("build/keep.py"), "new keep\n").unwrap();
        env.handoff(1).await.unwrap();
        let consumer = env.root(2);
        tree(consumer, &[("node_modules/pkg/index.js", b"local")]);
        let pulled = env.pull(2, 1).await.unwrap();
        assert_eq!(pulled.written, strings(&["build/keep.py", "build/old.py"]));
        assert!(!consumer.join("build/old.py").exists());
        assert_eq!(text(&consumer.join("build/keep.py")), "new keep\n");
        assert_eq!(text(&consumer.join("node_modules/pkg/index.js")), "local");
    }

    #[tokio::test]
    async fn a_pull_before_any_handoff_gets_invalid_state_with_the_waiting_text() {
        let env = Env::new().await;
        let board = env.board().await;
        let worker = pull(&env.db, &board, 2, 1, &policy(), true)
            .await
            .unwrap_err();
        assert_eq!(worker.code, ErrorCode::InvalidState);
        assert!(
            worker.message.contains("end with NEXT: WAITING phase:1"),
            "{}",
            worker.message
        );
        assert!(
            worker
                .next_action
                .starts_with("End with NEXT: WAITING phase:1;")
        );
        let coordinator = env.pull(2, 1).await.unwrap_err();
        assert_eq!(coordinator.message, "Phase 1 has no handoff checkpoint.");
        assert_eq!(
            coordinator.next_action,
            "Wait until phase 1 publishes a handoff, then pull again."
        );
        assert!(env.pulls().await.is_empty());
        assert!(!env.root(2).join("src/new.py").exists());
    }

    #[tokio::test]
    async fn a_pull_of_a_phase_that_is_not_a_dependency_gets_invalid_request() {
        let env = Env::new().await;
        env.handoff(3).await.unwrap();
        for (consumer, producer) in [(2, 3), (1, 2), (3, 1), (1, 1), (1, 9)] {
            let error = env.pull(consumer, producer).await.unwrap_err();
            assert_eq!(
                error.code,
                ErrorCode::InvalidRequest,
                "{consumer} {producer}"
            );
        }
        let error = env.pull(2, 3).await.unwrap_err();
        assert_eq!(error.message, "Phase 3 is not a dependency of phase 2.");
        assert_eq!(
            error.next_action,
            "Pull only from a phase in depends_on of phase 2: [1]."
        );
        let unknown = env.pull(2, 9).await.unwrap_err();
        assert_eq!(unknown.message, "Phase 9 does not exist on board 'plan'.");
        assert!(env.pulls().await.is_empty());
    }

    #[tokio::test]
    async fn a_pull_refuses_a_consumer_without_a_workspace_and_a_producer_without_a_handoff() {
        let env = Env::new().await;
        env.handoff(1).await.unwrap();
        let error = env.pull(4, 1).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidState);
        assert!(error.message.contains("Phase 4 has no workspace"));
        let error = env.pull(4, 2).await.unwrap_err();
        assert!(error.message.contains("Phase 4 has no workspace"));
        let error = env.pull(2, 1).await;
        assert!(error.is_ok());
        let other = Env::new().await;
        let error = other.pull(2, 1).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidState);
        assert!(error.message.contains("Phase 1 has no handoff checkpoint"));
        assert!(other.pulls().await.is_empty());
    }

    #[tokio::test]
    async fn a_newer_handoff_after_a_pull_is_pulled_again_and_keeps_one_pull_row() {
        let env = Env::new().await;
        env.handoff(1).await.unwrap();
        assert!(env.pull(2, 1).await.unwrap().written.is_empty());
        fs::write(env.root(1).join("src/a.py"), "two\n").unwrap();
        env.handoff(1).await.unwrap();
        let pulled = env.pull(2, 1).await.unwrap();
        assert_eq!(pulled.written, strings(&["src/a.py"]));
        assert_eq!(text(&env.root(2).join("src/a.py")), "two\n");
        let latest = env.handoffs(1).await.pop().unwrap();
        assert_eq!(pulled.checkpoint, latest.id);
        assert_eq!(env.pulls().await, vec![(2, 1, latest.id)]);
    }

    #[tokio::test]
    async fn a_pull_that_hits_a_conflict_returns_invalid_state_and_records_nothing() {
        let env = Env::new().await;
        fs::write(env.root(1).join("src/a.py"), "two\n").unwrap();
        env.handoff(1).await.unwrap();
        // A secret file is outside every capture, so the pull may not delete it to write src/a.py.
        let consumer = env.root(2);
        fs::remove_file(consumer.join("src/a.py")).unwrap();
        tree(&consumer.join("src/a.py"), &[(".env", b"TOKEN=keep\n")]);
        let error = env.pull(2, 1).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidState);
        assert!(error.message.contains("in the way"), "{}", error.message);
        assert!(error.next_action.contains("pull"), "{}", error.next_action);
        assert_eq!(text(&consumer.join("src/a.py/.env")), "TOKEN=keep\n");
        assert!(env.pulls().await.is_empty());
    }

    // Diff

    #[tokio::test]
    async fn a_diff_without_a_phase_writes_the_patch_from_the_base_to_the_workspace() {
        let env = Env::new().await;
        change_producer(&env);
        let outcome = env.diff(1, None).await.unwrap();
        let patch = text(&outcome.patch_path);
        assert!(patch.contains("-one") && patch.contains("+two") && patch.contains("+new"));
        let mut changed: Vec<(&str, &str)> = outcome
            .changed
            .iter()
            .map(|item| (item.path.as_str(), item.status.as_str()))
            .collect();
        changed.sort_unstable();
        assert_eq!(
            changed,
            vec![
                ("docs/guide.md", "modified"),
                ("extra.txt", "added"),
                ("src/a.py", "modified"),
                ("src/gone.py", "deleted"),
                ("src/new.py", "added"),
            ]
        );
        assert!(env.handoffs(1).await.is_empty());
        assert_eq!(
            outcome.patch_path.parent().unwrap(),
            env.dir.path().join("diffs")
        );
    }

    #[tokio::test]
    async fn a_diff_of_a_phase_writes_the_patch_from_its_base_to_its_latest_handoff() {
        let env = Env::new().await;
        change_producer(&env);
        env.handoff(1).await.unwrap();
        fs::write(env.root(1).join("src/a.py"), "three\n").unwrap();
        let outcome = env.diff(2, Some(1)).await.unwrap();
        let patch = text(&outcome.patch_path);
        assert!(patch.contains("+two"));
        assert!(!patch.contains("three") && !patch.contains("guide"));
        assert_eq!(
            names(&outcome.changed),
            vec!["src/a.py", "src/gone.py", "src/new.py"]
        );
    }

    #[tokio::test]
    async fn a_diff_of_a_phase_after_the_producer_released_its_claims_uses_the_stored_scope() {
        let env = Env::new().await;
        change_producer(&env);
        env.handoff(1).await.unwrap();
        env.release_claims(1).await;
        let outcome = env.diff(2, Some(1)).await.unwrap();
        assert_eq!(
            names(&outcome.changed),
            vec!["src/a.py", "src/gone.py", "src/new.py"]
        );
    }

    #[tokio::test]
    async fn a_diff_of_a_handoff_without_a_stored_scope_is_refused() {
        let env = Env::new().await;
        handoff_without_scope(&env).await;
        let error = env.diff(2, Some(1)).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidState);
        assert!(error.message.contains("scope"), "{}", error.message);
    }

    #[tokio::test]
    async fn a_diff_of_a_phase_selects_a_claim_in_another_case_when_claims_fold_case() {
        let env = Env::new().await;
        change_producer(&env);
        env.handoff(1).await.unwrap();
        // Same spelling rule as the stored claim: the scope SRC reaches src/a.py.
        let id = env.handoffs(1).await[0].id.clone();
        env.db
            .write(move |tx| {
                tx.execute(
                    "UPDATE checkpoints SET paths='[\"SRC\"]' WHERE id=?1",
                    rusqlite::params![id],
                )
            })
            .await
            .unwrap();
        let board = env.board().await;
        let folded = diff_phase_with(&env.db, &board, 2, Some(1), &policy(), true)
            .await
            .unwrap();
        assert_eq!(
            names(&folded.changed),
            vec!["src/a.py", "src/gone.py", "src/new.py"]
        );
        let exact = diff_phase_with(&env.db, &board, 2, Some(1), &policy(), false)
            .await
            .unwrap();
        assert!(exact.changed.is_empty());
    }

    #[tokio::test]
    async fn a_diff_of_a_phase_without_a_handoff_or_with_a_missing_phase_is_refused() {
        let env = Env::new().await;
        let error = env.diff(2, Some(1)).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidState);
        assert_eq!(error.message, "Phase 1 has no handoff checkpoint.");
        let error = env.diff(2, Some(9)).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidRequest);
        assert_eq!(error.message, "Phase 9 does not exist on board 'plan'.");
        let error = env.diff(4, None).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidState);
    }

    #[tokio::test]
    async fn a_diff_needs_a_base_checkpoint_of_the_board() {
        let env = Env::new().await;
        env.handoff(4).await.unwrap_err();
        env.handoff(3).await.unwrap();
        let board = env.board().await;
        let fields = serde_json::Map::from_iter([("base_checkpoint".to_owned(), json!("nowhere"))]);
        env.db
            .update_phase(&board.id, board.revision, 3, fields)
            .await
            .unwrap();
        let error = env.diff(1, Some(3)).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidState);
        assert_eq!(
            error.message,
            "Phase 3 has no base checkpoint to compare with."
        );
        assert_eq!(
            error.next_action,
            "Ask the Coordinator to set base_checkpoint of the phase."
        );
    }

    #[test]
    fn the_changed_payload_has_the_path_status_and_binary_flag() {
        let changed = vec![
            ChangedPath {
                path: "a.py".to_owned(),
                status: checkpoints::ChangeStatus::Modified,
                binary: false,
                patch_excluded: true,
            },
            ChangedPath {
                path: "b.bin".to_owned(),
                status: checkpoints::ChangeStatus::Added,
                binary: true,
                patch_excluded: false,
            },
        ];
        assert_eq!(
            serde_json::to_string(&changed_payload(&changed)).unwrap(),
            r#"[{"path":"a.py","status":"modified","binary":false},{"path":"b.bin","status":"added","binary":true}]"#
        );
    }

    // Errors, lists, and files

    #[test]
    fn a_checkpoint_failure_maps_to_the_error_that_the_caller_returns() {
        let large = checkpoint_failure(
            CheckpointError::TooLarge {
                total: 90,
                limit: 50,
                largest: vec![("big.bin".to_owned(), 80), ("a.txt".to_owned(), 10)],
            },
            "capture",
        );
        assert_eq!(large.code, ErrorCode::CheckpointTooLarge);
        assert_eq!(
            large.message,
            "Capture needs 90 bytes, above max_bytes 50. Largest: big.bin (80 bytes), a.txt (10 bytes)."
        );
        assert_eq!(
            large.next_action,
            "Add the large paths to [checkpoint] exclude in <repo>/.refract/config.toml, then capture again."
        );
        let conflict = || CheckpointError::Conflict {
            paths: strings(&["a", "b"]),
            reason: "A path is in the way".to_owned(),
        };
        let pulled = checkpoint_failure(conflict(), "pull");
        assert_eq!(
            (pulled.code, pulled.message.as_str()),
            (ErrorCode::InvalidState, "A path is in the way: a, b.")
        );
        assert_eq!(
            pulled.next_action,
            "Move or remove the files that block the pull in the workspace, then pull again."
        );
        assert_eq!(
            checkpoint_failure(conflict(), "restore").next_action,
            "Capture a new checkpoint and pass it as expected, or limit paths to the files to restore."
        );
        let missing = checkpoint_failure(CheckpointError::Missing("gone".to_owned()), "diff");
        assert_eq!(
            (missing.code, missing.next_action.as_str()),
            (ErrorCode::InvalidState, "Capture a new checkpoint.")
        );
        let value = checkpoint_failure(CheckpointError::Value("unsafe".to_owned()), "diff");
        assert_eq!(
            (value.code, value.next_action.as_str()),
            (
                ErrorCode::InvalidRequest,
                "Pass project-relative paths inside the project."
            )
        );
        let passed = ApiError::new(ErrorCode::InvalidPath, "git failed");
        assert_eq!(
            checkpoint_failure(CheckpointError::Api(passed.clone()), "diff"),
            passed
        );
        let io = checkpoint_failure(CheckpointError::Io(io::Error::other("disk")), "diff");
        assert_eq!(io.code, ErrorCode::InternalError);
    }

    #[test]
    fn a_list_of_paths_shows_the_first_twenty_and_counts_the_rest() {
        let paths: Vec<String> = (0..22).map(|index| format!("p{index}")).collect();
        let expected: Vec<String> = (0..20).map(|index| format!("p{index}")).collect();
        assert_eq!(
            listed(&paths),
            format!("{}, and 2 more", expected.join(", "))
        );
        assert_eq!(listed(&paths[..20]), expected.join(", "));
        assert_eq!(listed(&[]), "");
    }

    #[test]
    fn a_patch_goes_to_a_new_owner_only_file() {
        let dir = tempfile::tempdir().unwrap();
        let directory = dir.path().join("home").join("diffs");
        let first = write_patch(&directory, "patch text\n").unwrap();
        let second = write_patch(&directory, "other\n").unwrap();
        assert_ne!(first, second);
        assert_eq!(first.extension().unwrap(), "patch");
        assert_eq!(text(&first), "patch text\n");
        assert_eq!(text(&second), "other\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&directory), 0o700);
            assert_eq!(mode(&first), 0o600);
        }
    }

    // The final handoff

    #[tokio::test]
    async fn the_final_handoff_writes_one_handoff_of_the_claimed_paths() {
        let env = Env::new().await;
        fs::write(env.root(1).join("src/a.py"), "worker\n").unwrap();
        fs::write(env.root(1).join("stray.txt"), "stray\n").unwrap();
        let service = HandoffService::new(env.db.clone());
        let project = resolve_path(&env.dir.path().join("project"));
        let config = Config::new(env.dir.path().join("home"));
        service
            .final_handoff(&env.board_id, 1, "job-1", &project, &config)
            .await
            .unwrap();
        let rows = env.handoffs(1).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(
            manifest_paths(&env, &rows[0].manifest_sha),
            strings(&["src/a.py", "src/gone.py"])
        );
        let query = PostQuery {
            kind: Some("handoff".to_owned()),
            ..PostQuery::default()
        };
        let posts = env.db.posts(&env.board_id, query).await.unwrap();
        let mut mentions = posts[0].mentions.clone();
        mentions.sort();
        assert_eq!(
            mentions,
            strings(&["phase:2", "phase:4", "role:coordinator"])
        );
        assert_eq!(posts[0].author_job_id.as_deref(), Some("job-1"));
        assert!(posts[0].body.contains("stray.txt"));
    }

    #[tokio::test]
    async fn the_final_handoff_reports_a_project_config_that_does_not_load_and_a_missing_board() {
        let env = Env::new().await;
        let service = HandoffService::new(env.db.clone());
        let project = env.dir.path().join("project");
        tree(
            &project,
            &[(".refract/config.toml", b"this is [not toml\n")],
        );
        let config = Config::new(env.dir.path().join("home"));
        let failure = service
            .final_handoff(&env.board_id, 1, "job-1", &project, &config)
            .await
            .unwrap_err();
        assert!(!failure.is_empty());
        assert!(env.handoffs(1).await.is_empty());
        let none = service
            .final_handoff("no-such-board", 1, "job-1", &project, &config)
            .await;
        assert_eq!(none, Ok(()));
    }

    #[test]
    fn the_policy_and_the_store_follow_the_configuration_and_the_database() {
        let mut config = Config::new("/home");
        config.checkpoint.max_bytes = 5;
        config.checkpoint.max_file_bytes = 3;
        config.checkpoint.exclude = strings(&["*.log"]);
        config.checkpoint.patch_exclude = strings(&["*.lock"]);
        assert_eq!(
            checkpoint_policy(&config),
            CheckpointPolicy {
                max_bytes: 5,
                max_file_bytes: 3,
                exclude: strings(&["*.log"]),
                patch_exclude: strings(&["*.lock"]),
            }
        );
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("refract.db")).unwrap();
        assert_eq!(
            checkpoint_store(&db, "proj"),
            dir.path().join("checkpoints").join("proj")
        );
    }
}
