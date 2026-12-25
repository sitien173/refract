//! Port of `server/src/refract/api/mcp/board_checkpoint.py`: the `checkpoint` tool, which captures, diffs, restores, and
//! pulls project files for a plan board.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::api::mcp::board::{board_of, fit, invalid, policy_of, spill_dir};
use crate::api::mcp::checkpoint_patch::write_patch;
use crate::api::mcp::responses::{ToolError, ToolResult, render_payload};
use crate::api::mcp::tools::{ToolContext, opt_i64, str_arg, string_list};
use crate::board_handoffs::{
    CASEFOLD_CLAIMS, capture_workspace, checkpoint_failure, pull, ready_workspace,
};
use crate::checkpoints::{CaptureOptions, CheckpointError, capture, diff, restore};
use crate::runtime::Runtime;
use crate::store::board_claims::claim_key;
use crate::store::board_views::{BoardView, CheckpointView};
use crate::store::boards::NewCheckpoint;

const DIFF_NOTE: &str = "Paths that the checkpoint excludes, such as secrets and [checkpoint] exclude globs, do not appear.";

fn home_of(runtime: &Runtime) -> PathBuf {
    runtime
        .database
        .results_dir()
        .parent()
        .map_or_else(PathBuf::new, Path::to_path_buf)
}

/// The failure of a checkpoint function as the client sees it. An I/O failure is an internal error.
fn failure(error: CheckpointError, op: &str) -> ToolError {
    match error {
        CheckpointError::Io(error) => ToolError::Internal(error.to_string()),
        other => checkpoint_failure(other, op).into(),
    }
}

fn join_error(error: tokio::task::JoinError) -> ToolError {
    ToolError::Internal(error.to_string())
}

async fn checkpoint_row(
    runtime: &Runtime,
    board: &BoardView,
    checkpoint_id: &str,
    label: &str,
) -> Result<CheckpointView, ToolError> {
    let row = if checkpoint_id.is_empty() {
        None
    } else {
        runtime.database.checkpoint(checkpoint_id).await?
    };
    match row {
        Some(row) if row.board_id == board.id => Ok(row),
        _ => Err(invalid(
            format!(
                "{label} is not a checkpoint of board {}.",
                crate::store::repr_str(&board.slug)
            ),
            "Pass a checkpoint ID from board_read.",
        )),
    }
}

async fn pull_paths(
    ctx: &ToolContext,
    board: &BoardView,
    root: &str,
    phase: Option<i64>,
    from_phase: Option<i64>,
) -> ToolResult {
    let runtime = &ctx.runtime;
    let (Some(phase), Some(from_phase)) = (phase, from_phase) else {
        return Err(invalid(
            "op=pull needs phase and from_phase.",
            "Pass phase, the consumer, and from_phase, the producer.",
        ));
    };
    let policy = policy_of(runtime, root).await?;
    let result = pull(&runtime.database, board, phase, from_phase, &policy, false).await?;
    let mut payload = Map::new();
    payload.insert(
        "pull".into(),
        json!({"phase": phase, "from_phase": from_phase, "checkpoint": result.checkpoint}),
    );
    payload.insert("written".into(), json!(result.written));
    payload.insert("truncated".into(), json!(false));
    payload.insert("result_path".into(), Value::Null);
    fit(
        payload,
        &["written"],
        &spill_dir(runtime),
        &format!("pull-{}", result.checkpoint),
    )
}

/// The phase whose claim covers `path`, or None.
pub fn claim_phase(path: &str, claims: &BTreeMap<i64, Vec<String>>) -> Option<i64> {
    let key = claim_key(path, CASEFOLD_CLAIMS);
    for (phase, paths) in claims {
        for claimed in paths {
            let claimed_key = claim_key(claimed, CASEFOLD_CLAIMS);
            if key == claimed_key || key.starts_with(&format!("{claimed_key}/")) {
                return Some(*phase);
            }
        }
    }
    None
}

pub async fn checkpoint(ctx: ToolContext, args: Map<String, Value>) -> ToolResult {
    let runtime = ctx.runtime.clone();
    let path = str_arg(&args, "path");
    let slug = str_arg(&args, "slug");
    let op = str_arg(&args, "op");
    let phase = opt_i64(&args, "phase");
    let label = str_arg(&args, "label");
    let base = str_arg(&args, "base");
    let target = str_arg(&args, "target");
    let expected = str_arg(&args, "expected");
    let paths = string_list(&args, "paths");
    let source = match str_arg(&args, "source") {
        "" => "checkout",
        other => other,
    };
    let from_phase = opt_i64(&args, "from_phase");
    let project = runtime.resolve_project(path).await?;
    let board = board_of(&runtime, &project.id, slug).await?;
    if let Some(phase) = phase
        && board.phases.iter().all(|item| item.number != phase)
    {
        return Err(invalid(
            format!(
                "Phase {phase} does not exist on board {}.",
                crate::store::repr_str(slug)
            ),
            "Pass a phase number from board_read.",
        ));
    }
    if source != "checkout" && op != "capture" {
        return Err(invalid(
            format!("source={source} applies only to op=capture."),
            "Remove source, or use op=capture.",
        ));
    }
    let root = PathBuf::from(&project.root);
    let home = home_of(&runtime);
    let store = home.join("checkpoints").join(&project.id);
    let selected: Option<Vec<String>> = (!paths.is_empty()).then(|| paths.clone());
    match op {
        "pull" => pull_paths(&ctx, &board, &project.root, phase, from_phase).await,
        "capture" => {
            if label.trim().is_empty() {
                return Err(invalid(
                    "op=capture needs a label.",
                    "Pass a label such as base, candidate, or accepted.",
                ));
            }
            let mut workspace = None;
            if source == "workspace" {
                let Some(phase) = phase else {
                    return Err(invalid(
                        "source=workspace needs phase.",
                        "Pass the phase whose workspace to capture.",
                    ));
                };
                workspace = Some(ready_workspace(&runtime.database, &board, phase).await?);
            }
            let policy = policy_of(&runtime, &project.root).await?;
            let captured = match &workspace {
                None => {
                    let (root, store, policy) = (root.clone(), store.clone(), policy.clone());
                    tokio::task::spawn_blocking(move || {
                        capture(&root, &store, &policy, &CaptureOptions::default())
                    })
                    .await
                    .map_err(join_error)?
                }
                Some(workspace) => {
                    capture_workspace(&runtime.database, workspace, &store, &policy).await
                }
            }
            .map_err(|error| failure(error, op))?;
            // A workspace capture of a phase covers the claims that the phase holds now, which a later pull keeps.
            let scope = workspace.is_some().then(|| {
                board
                    .claims
                    .get(&phase.unwrap_or(0))
                    .cloned()
                    .unwrap_or_default()
            });
            let row = runtime
                .database
                .add_checkpoint(
                    &board.id,
                    NewCheckpoint {
                        phase,
                        label: label.trim().to_owned(),
                        manifest_sha: captured.manifest_sha.clone(),
                        files: i64::try_from(captured.files).unwrap_or(i64::MAX),
                        bytes: i64::try_from(captured.bytes).unwrap_or(i64::MAX),
                        source: source.to_owned(),
                        paths: scope,
                    },
                )
                .await?;
            Ok(render_payload(
                &json!({"checkpoint": {
                    "id": row.id, "label": row.label, "phase": row.phase, "files": row.files,
                    "bytes": row.bytes, "excluded": captured.excluded,
                }}),
                None,
                false,
            )?)
        }
        "diff" => {
            let older = checkpoint_row(&runtime, &board, base, "base").await?;
            let newer = checkpoint_row(&runtime, &board, target, "target").await?;
            let policy = policy_of(&runtime, &project.root).await?;
            let (store_path, older_sha, newer_sha) = (
                store.clone(),
                older.manifest_sha.clone(),
                newer.manifest_sha.clone(),
            );
            let patch_exclude = policy.patch_exclude.clone();
            let result = tokio::task::spawn_blocking(move || {
                diff(
                    &store_path,
                    &older_sha,
                    &newer_sha,
                    selected.as_deref(),
                    &patch_exclude,
                    false,
                )
            })
            .await
            .map_err(join_error)?
            .map_err(|error| failure(error, op))?;
            let directory = home.join("diffs");
            let patch = result.patch.clone();
            let patch_path = tokio::task::spawn_blocking(move || write_patch(&directory, &patch))
                .await
                .map_err(join_error)??;
            let changed: Vec<Value> = result
                .changed
                .iter()
                .map(|item| {
                    let mut entry = Map::new();
                    entry.insert("path".into(), json!(item.path));
                    entry.insert("status".into(), json!(item.status.as_str()));
                    entry.insert("binary".into(), json!(item.binary));
                    entry.insert(
                        "phase".into(),
                        json!(claim_phase(&item.path, &board.claims)),
                    );
                    if item.patch_excluded {
                        entry.insert("patch_excluded".into(), json!(true));
                    }
                    Value::Object(entry)
                })
                .collect();
            let left_out = result
                .changed
                .iter()
                .filter(|item| item.patch_excluded)
                .count();
            let unclaimed: Vec<Value> = changed
                .iter()
                .filter(|item| item["phase"].is_null())
                .map(|item| item["path"].clone())
                .collect();
            let stem = patch_path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default();
            let mut payload = Map::new();
            payload.insert("changed".into(), Value::Array(changed));
            payload.insert("unclaimed".into(), Value::Array(unclaimed));
            payload.insert("patch_path".into(), json!(patch_path.to_string_lossy()));
            payload.insert(
                "note".into(),
                json!(format!(
                    "{DIFF_NOTE} {left_out} changed paths match [checkpoint] patch_exclude; the patch has one line and no text for each."
                )),
            );
            payload.insert("truncated".into(), json!(false));
            payload.insert("result_path".into(), Value::Null);
            fit(
                payload,
                &["changed", "unclaimed"],
                &spill_dir(&runtime),
                &format!("diff-{stem}"),
            )
        }
        _ => {
            let wanted = checkpoint_row(&runtime, &board, target, "target").await?;
            let current = checkpoint_row(&runtime, &board, expected, "expected").await?;
            let policy = policy_of(&runtime, &project.root).await?;
            let (store_path, wanted_sha, current_sha) = (
                store.clone(),
                wanted.manifest_sha.clone(),
                current.manifest_sha.clone(),
            );
            let (before, written) = runtime
                .restore_checkpoint(&project.id, move || {
                    restore(
                        &root,
                        &store_path,
                        &policy,
                        &wanted_sha,
                        &current_sha,
                        selected.as_deref(),
                    )
                })
                .await?
                .map_err(|error| failure(error, op))?;
            let row = runtime
                .database
                .add_checkpoint(
                    &board.id,
                    NewCheckpoint {
                        phase,
                        label: "pre-restore".to_owned(),
                        manifest_sha: before.manifest_sha.clone(),
                        files: i64::try_from(before.files).unwrap_or(i64::MAX),
                        bytes: i64::try_from(before.bytes).unwrap_or(i64::MAX),
                        ..NewCheckpoint::default()
                    },
                )
                .await?;
            let mut payload = Map::new();
            payload.insert("pre_restore".into(), json!(row.id));
            payload.insert("written".into(), json!(written));
            payload.insert("truncated".into(), json!(false));
            payload.insert("result_path".into(), Value::Null);
            fit(
                payload,
                &["written"],
                &spill_dir(&runtime),
                &format!("restore-{}", row.id),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_belongs_to_the_phase_whose_claim_covers_it() {
        let claims = BTreeMap::from([
            (1, vec!["src".to_owned()]),
            (2, vec!["docs/a.md".to_owned()]),
        ]);
        assert_eq!(claim_phase("src/main.rs", &claims), Some(1));
        assert_eq!(claim_phase("src", &claims), Some(1));
        assert_eq!(claim_phase("srcs/x", &claims), None);
        assert_eq!(claim_phase("docs/a.md", &claims), Some(2));
        assert_eq!(claim_phase("docs/b.md", &claims), None);
    }

    #[test]
    fn an_io_failure_is_internal_and_a_conflict_is_a_safe_error() {
        let io = CheckpointError::Io(std::io::Error::other("disk"));
        assert!(matches!(failure(io, "capture"), ToolError::Internal(_)));
        let missing = CheckpointError::Missing("abc".to_owned());
        assert!(matches!(failure(missing, "diff"), ToolError::Refract(_)));
    }
}
