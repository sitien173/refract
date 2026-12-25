//! Port of `server/src/refract/api/mcp/board.py`: the Coordinator board tools board_read, board_write, and
//! board_post.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::api::mcp::responses::{
    ENVELOPE_MARGIN_BYTES, RefractError, ToolError, ToolResult, fits_response, json_text,
    materialize_result, render_payload,
};
use crate::api::mcp::tools::{
    ToolContext, int_list, opt_i64, project_catalog, str_arg, string_list,
};
use crate::board_handoffs::{CASEFOLD_CLAIMS, checkpoint_policy};
use crate::checkpoints::CheckpointPolicy;
use crate::logging_setup::redact_text;
use crate::models::ApiError;
use crate::runtime::Runtime;
use crate::store::board_claims::normalize_claim_value;
use crate::store::board_views::{BoardView, DebtView};
use crate::store::boards::{MAX_POST_BYTES, NewPost, PostQuery};
use crate::store::journal::post_header;
use crate::store::repr_str;

/// The most posts of one read.
pub const MAX_READ_LIMIT: i64 = 200;
/// The most post IDs of one read.
pub const MAX_POST_IDS: usize = 20;
/// The post kinds that only the server writes.
pub const SERVER_POST_KINDS: [&str; 3] = ["question", "answer", "handoff"];
/// The description of the path argument.
pub const PATH_DESCRIPTION: &str =
    "Absolute or home-relative project directory; inside Git, Refract uses the Git root.";
// Rows hold these now; `op=state` cannot write them into the state object.
const ROW_STATE_KEYS: [&str; 2] = ["debt", "completed_phases"];

/// The keys that data may hold for one write operation. None means any key.
fn write_keys(op: &str) -> Option<&'static [&'static str]> {
    match op {
        "create" => Some(&["phases"]),
        "state" => Some(&["state", "status"]),
        "claims" => Some(&["claims"]),
        "release" => Some(&["phase"]),
        "debt_add" => Some(&["item", "owner", "phase"]),
        "debt_remove" => Some(&["id"]),
        _ => None,
    }
}

pub fn invalid(message: impl Into<String>, next_action: impl Into<String>) -> ToolError {
    RefractError::invalid_request(message, next_action).into()
}

/// The refusal of a post kind that only the server writes.
pub fn server_kind_error(kind: &str) -> ToolError {
    if kind == "handoff" {
        return invalid(
            "The server writes handoff posts.",
            "A worker writes one with `refract board handoff`; read the handoff posts with board_read.",
        );
    }
    invalid(
        format!("The server writes {kind} posts."),
        "Answer with the answer tool; do not post question or answer.",
    )
}

/// The directory of the spilled board pages.
pub fn spill_dir(runtime: &Runtime) -> PathBuf {
    runtime
        .database
        .results_dir()
        .parent()
        .map_or_else(|| PathBuf::from("boards"), |parent| parent.join("boards"))
}

fn fits(payload: &Map<String, Value>) -> bool {
    fits_response(
        &json_text(&Value::Object(payload.clone())),
        false,
        ENVELOPE_MARGIN_BYTES,
        false,
    )
}

/// Return `payload` when it fits. Else write it whole to `result_path`, cut the post bodies, then drop trailing items.
pub fn fit(
    payload: Map<String, Value>,
    items_keys: &[&str],
    spill_dir: &std::path::Path,
    prefix: &str,
) -> ToolResult {
    let text = json_text(&Value::Object(payload.clone()));
    if fits(&payload) {
        return Ok(text);
    }
    let digest = Sha256::digest(text.as_bytes());
    let hex: String = digest
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let name = format!("{prefix}-{hex}");
    let path = materialize_result(spill_dir, &name, &text, ".json")?;
    let mut fitted = payload.clone();
    fitted.insert("truncated".into(), json!(true));
    fitted.insert("result_path".into(), json!(path.to_string_lossy()));
    for key in items_keys {
        let Some(Value::Array(source)) = payload.get(*key) else {
            continue;
        };
        let mut items: Vec<Value> = source
            .iter()
            .map(|item| match item {
                Value::Object(object) => Value::Object(
                    object
                        .iter()
                        .filter(|(name, _)| name.as_str() != "body")
                        .map(|(name, value)| (name.clone(), value.clone()))
                        .collect(),
                ),
                other => other.clone(),
            })
            .collect();
        loop {
            fitted.insert((*key).to_owned(), Value::Array(items.clone()));
            if items.is_empty() || fits(&fitted) {
                break;
            }
            items.pop();
        }
    }
    if !fits(&fitted)
        && let Some(Value::Object(board)) = fitted.get("board")
    {
        let summary: Map<String, Value> = ["id", "slug", "status", "revision"]
            .iter()
            .filter_map(|key| {
                board
                    .get(*key)
                    .map(|value| ((*key).to_owned(), value.clone()))
            })
            .collect();
        fitted.insert("board".into(), Value::Object(summary));
        for key in ["checkpoints", "workspaces", "stale_pulls"] {
            fitted.insert(key.into(), json!([]));
        }
    }
    Ok(render_payload(&Value::Object(fitted), None, false)?)
}

/// The board summary of `board_write`.
fn summary(board: &BoardView) -> Value {
    json!({
        "id": board.id, "slug": board.slug, "status": board.status, "revision": board.revision,
        "current_phase": board.state.get("current_phase").cloned().unwrap_or(Value::Null),
        "updated_at": board.updated_at,
    })
}

/// The board of the project with `slug`.
pub async fn board_of(
    runtime: &Runtime,
    project_id: &str,
    slug: &str,
) -> Result<BoardView, ToolError> {
    runtime.database.board(project_id, slug).await?.ok_or_else(|| {
        invalid(
            format!("Board {} does not exist in this project.", repr_str(slug)),
            "List the boards with board_read and no slug, or create the board with board_write op=create.",
        )
    })
}

fn phase_number(value: Option<&Value>, label: &str) -> Result<i64, ToolError> {
    match value {
        Some(Value::Number(number)) if number.as_i64().is_some_and(|number| number >= 1) => {
            Ok(number.as_i64().unwrap_or(1))
        }
        _ => Err(invalid(
            format!("{label} must be a phase number from 1."),
            "Pass a phase number from board_read.",
        )),
    }
}

fn without_board_id<T: serde::Serialize>(item: &T) -> Value {
    let mut value = serde_json::to_value(item).unwrap_or(Value::Null);
    if let Value::Object(object) = &mut value {
        object.shift_remove("board_id");
    }
    value
}

pub async fn board_read(ctx: ToolContext, args: Map<String, Value>) -> ToolResult {
    let runtime = &ctx.runtime;
    let project = runtime.resolve_project(str_arg(&args, "path")).await?;
    let slug = str_arg(&args, "slug");
    let spill = spill_dir(runtime);
    if slug.is_empty() {
        let listed = runtime.database.boards(Some(&project.id)).await?;
        let mut payload = Map::new();
        payload.insert(
            "boards".into(),
            Value::Array(listed.iter().map(summary).collect()),
        );
        payload.insert("truncated".into(), json!(false));
        payload.insert("result_path".into(), Value::Null);
        return fit(
            payload,
            &["boards"],
            &spill,
            &format!("boards-{}", project.id),
        );
    }
    let board = board_of(runtime, &project.id, slug).await?;
    let post_ids = int_list(&args, "post_ids");
    let view = str_arg(&args, "view");
    if !post_ids.is_empty() && !view.is_empty() {
        return Err(invalid(
            "Pass post_ids or view, not both.",
            "Read the posts with post_ids, or the journal with view.",
        ));
    }
    if post_ids.len() > MAX_POST_IDS {
        return Err(invalid(
            format!(
                "post_ids lists {} IDs; the limit is {MAX_POST_IDS}.",
                post_ids.len()
            ),
            format!("Read at most {MAX_POST_IDS} posts for each call; split the IDs across calls."),
        ));
    }
    let phase = opt_i64(&args, "phase");
    if view == "journal" {
        let Some(phase) = phase else {
            return Err(invalid(
                "view=journal needs phase.",
                "Pass phase with a phase number from board_read.",
            ));
        };
        let journal = runtime.database.phase_journal(&board.id, phase).await?;
        let mut payload = journal;
        payload.insert("truncated".into(), json!(false));
        payload.insert("result_path".into(), Value::Null);
        return fit(
            payload,
            &["posts", "jobs"],
            &spill,
            &format!("journal-{}-{phase}", board.id),
        );
    }
    if !post_ids.is_empty() {
        let found = runtime
            .database
            .posts_by_id(&board.id, post_ids.clone())
            .await?;
        let present: std::collections::BTreeSet<i64> = found.iter().map(|item| item.id).collect();
        let wanted: std::collections::BTreeSet<i64> = post_ids.iter().copied().collect();
        let missing: Vec<String> = wanted
            .difference(&present)
            .map(ToString::to_string)
            .collect();
        if !missing.is_empty() {
            return Err(invalid(
                format!(
                    "Posts {} do not exist on board {}.",
                    missing.join(", "),
                    repr_str(slug)
                ),
                "Pass post IDs from the post headers of board_read.",
            ));
        }
        let posts: Vec<Value> = found
            .iter()
            .map(|item| {
                let mut header = post_header(item);
                header.insert("body".into(), json!(item.body));
                Value::Object(header)
            })
            .collect();
        let mut payload = Map::new();
        payload.insert("posts".into(), Value::Array(posts));
        payload.insert("truncated".into(), json!(false));
        payload.insert("result_path".into(), Value::Null);
        return fit(payload, &["posts"], &spill, &format!("posts-{}", board.id));
    }
    let phases: Vec<Value> = board
        .phases
        .iter()
        .filter(|item| phase.is_none_or(|number| item.number == number))
        .map(|item| serde_json::to_value(item).unwrap_or(Value::Null))
        .collect();
    if let Some(number) = phase
        && phases.is_empty()
    {
        return Err(invalid(
            format!("Phase {number} does not exist on board {}.", repr_str(slug)),
            "Pass a phase number from board_read.",
        ));
    }
    let claims: Map<String, Value> = board
        .claims
        .iter()
        .filter(|(number, _)| phase.is_none_or(|wanted| **number == wanted))
        .map(|(number, paths)| (number.to_string(), json!(paths)))
        .collect();
    let checkpoints: Vec<Value> = runtime
        .database
        .checkpoints(&board.id)
        .await?
        .iter()
        .filter(|item| phase.is_none_or(|wanted| item.phase == Some(wanted)))
        .map(without_board_id)
        .collect();
    let debt: Vec<Value> = runtime
        .database
        .debt(&board.id)
        .await?
        .iter()
        .filter(|item: &&DebtView| phase.is_none_or(|wanted| item.phase == wanted))
        .map(without_board_id)
        .collect();
    let workspaces: Vec<Value> = runtime
        .database
        .workspaces(None)
        .await?
        .iter()
        .filter(|item| item.board_id == board.id && phase.is_none_or(|wanted| item.phase == wanted))
        .map(|item| {
            json!({
                "phase": item.phase, "state": item.state, "root": item.root,
                "base_checkpoint": item.base_checkpoint,
            })
        })
        .collect();
    let stale_pulls: Vec<Value> = runtime
        .database
        .stale_pulls(&board.id)
        .await?
        .iter()
        .filter(|item| phase.is_none_or(|wanted| item.consumer_phase == wanted))
        .map(|item| serde_json::to_value(item).unwrap_or(Value::Null))
        .collect();
    let after = args.get("after").and_then(Value::as_i64).unwrap_or(0);
    let limit = args.get("limit").and_then(Value::as_i64).unwrap_or(50);
    let posts: Vec<Value> = runtime
        .database
        .posts(
            &board.id,
            PostQuery {
                phase,
                after,
                limit,
                mention_targets: None,
                kind: None,
            },
        )
        .await?
        .iter()
        .map(|item| Value::Object(post_header(item)))
        .collect();
    let next_after = posts.last().map_or(json!(after), |post| post["id"].clone());
    let mut payload = Map::new();
    payload.insert(
        "board".into(),
        json!({
            "id": board.id, "slug": board.slug, "status": board.status, "revision": board.revision,
            "state": board.state, "phases": phases, "claims": claims,
            "created_at": board.created_at, "updated_at": board.updated_at,
        }),
    );
    payload.insert("checkpoints".into(), Value::Array(checkpoints));
    payload.insert("workspaces".into(), Value::Array(workspaces));
    payload.insert("stale_pulls".into(), Value::Array(stale_pulls));
    payload.insert("debt".into(), Value::Array(debt));
    payload.insert("posts".into(), Value::Array(posts));
    payload.insert("next_after".into(), next_after);
    payload.insert("truncated".into(), json!(false));
    payload.insert("result_path".into(), Value::Null);
    fit(
        payload,
        &["posts", "debt"],
        &spill,
        &format!("board-{}", board.id),
    )
}

/// Remove the workspace of a phase that was set to done, and retry the removals that an earlier write left blocked.
/// When the board is DONE, every workspace of the board that is not `removed` goes too.
async fn remove_workspaces(
    runtime: &Arc<Runtime>,
    board_id: &str,
    done_phase: Option<i64>,
    board_done: bool,
) -> Result<(), ToolError> {
    let mut numbers: std::collections::BTreeSet<i64> = runtime
        .database
        .workspaces(Some("removing"))
        .await?
        .iter()
        .filter(|item| item.board_id == board_id)
        .map(|item| item.phase)
        .collect();
    if board_done {
        numbers.extend(
            runtime
                .database
                .workspaces(None)
                .await?
                .iter()
                .filter(|item| item.board_id == board_id && item.state != "removed")
                .map(|item| item.phase),
        );
    }
    numbers.extend(done_phase);
    for number in numbers {
        runtime.workspaces.remove(board_id, number).await?;
    }
    Ok(())
}

fn required_str<'a>(
    data: &'a Map<String, Value>,
    key: &str,
    label: &str,
) -> Result<&'a str, ToolError> {
    data.get(key).and_then(Value::as_str).ok_or_else(|| {
        invalid(
            format!("{label} must be a string."),
            format!("Pass {label} as a string."),
        )
    })
}

pub async fn board_write(ctx: ToolContext, args: Map<String, Value>) -> ToolResult {
    let runtime = &ctx.runtime;
    let database = &runtime.database;
    let op = str_arg(&args, "op");
    let empty = Map::new();
    let data = args
        .get("data")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let expected_revision = opt_i64(&args, "expected_revision").unwrap_or(0);
    let mut done_phase: Option<i64> = None;
    if op == "state" {
        let state_data = data.get("state").and_then(Value::as_object);
        let found: Vec<&str> = ROW_STATE_KEYS
            .iter()
            .copied()
            .filter(|key| {
                data.contains_key(*key) || state_data.is_some_and(|state| state.contains_key(*key))
            })
            .collect();
        if !found.is_empty() {
            return Err(invalid(
                format!(
                    "op=state does not accept {}; the board keeps them in rows.",
                    found.join(", ")
                ),
                "Record debt with op=debt_add and op=debt_remove, and a completed phase with op=phase status=done and summary.",
            ));
        }
    }
    if let Some(allowed) = write_keys(op) {
        let mut extra: Vec<&str> = data
            .keys()
            .map(String::as_str)
            .filter(|key| !allowed.contains(key))
            .collect();
        extra.sort_unstable();
        if !extra.is_empty() {
            return Err(invalid(
                format!("op={op} does not accept {}.", extra.join(", ")),
                format!("Pass only {} in data.", allowed.join(", ")),
            ));
        }
    }
    let project = runtime.resolve_project(str_arg(&args, "path")).await?;
    let slug = str_arg(&args, "slug");
    let board = if op == "create" {
        let Some(Value::Array(phases)) = data.get("phases") else {
            return Err(invalid(
                "op=create needs data.phases as a list.",
                "Pass data {phases: [{number, title, files, depends_on}]}.",
            ));
        };
        database
            .create_board(&project.id, slug, phases.clone())
            .await?
    } else {
        let current = board_of(runtime, &project.id, slug).await?;
        let board = match op {
            "state" => {
                if data.is_empty() {
                    return Err(invalid(
                        "op=state needs status, state, or both.",
                        "Pass data {status, state}.",
                    ));
                }
                let status = match data.get("status") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(text)) => Some(text.clone()),
                    Some(other) => Some(other.to_string()),
                };
                let state = data.get("state").filter(|value| !value.is_null()).cloned();
                database
                    .write_board_state(&current.id, expected_revision, status.as_deref(), state)
                    .await?
            }
            "phase" => {
                let fields: Map<String, Value> = data
                    .iter()
                    .filter(|(key, _)| key.as_str() != "number")
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect();
                let number = phase_number(data.get("number"), "data.number")?;
                let board = database
                    .update_phase(&current.id, expected_revision, number, fields.clone())
                    .await?;
                done_phase = (fields.get("status").and_then(Value::as_str) == Some("done"))
                    .then_some(number);
                board
            }
            "debt_add" => {
                if !["phase", "item", "owner"]
                    .iter()
                    .all(|key| data.contains_key(*key))
                {
                    return Err(invalid(
                        "op=debt_add needs data.phase, data.item, and data.owner.",
                        "Pass data {phase, item, owner}.",
                    ));
                }
                let number = phase_number(data.get("phase"), "data.phase")?;
                let item = required_str(data, "item", "data.item")?;
                let owner = required_str(data, "owner", "data.owner")?;
                database
                    .add_debt(&current.id, expected_revision, number, item, owner)
                    .await?
            }
            "debt_remove" => {
                let debt_id = match data.get("id") {
                    Some(Value::Number(number)) if number.as_i64().is_some_and(|id| id >= 1) => {
                        number.as_i64().unwrap_or(1)
                    }
                    _ => {
                        return Err(invalid(
                            "op=debt_remove needs data.id as a debt ID from board_read.",
                            "Pass data {id}.",
                        ));
                    }
                };
                database
                    .remove_debt(&current.id, expected_revision, debt_id)
                    .await?
            }
            "claims" => {
                let raw = match data.get("claims") {
                    Some(Value::Object(raw)) if raw.values().all(Value::is_array) => raw,
                    _ => {
                        return Err(invalid(
                            "op=claims needs data.claims as an object of path lists.",
                            "Pass data {claims: {\"1\": [\"src/\"]}}.",
                        ));
                    }
                };
                let mut claims: Vec<(i64, Vec<String>)> = Vec::new();
                for (key, paths) in raw {
                    if key.is_empty() || !key.chars().all(|ch| ch.is_ascii_digit()) {
                        return Err(invalid(
                            format!("Claim key {} is not a phase number.", repr_str(key)),
                            "Key each path list by its phase number, such as \"1\".",
                        ));
                    }
                    let number = phase_number(
                        key.parse::<i64>().ok().map(Value::from).as_ref(),
                        "Claim key",
                    )?;
                    let mut texts = Vec::new();
                    for path in paths.as_array().map(Vec::as_slice).unwrap_or_default() {
                        match path {
                            Value::String(text) => texts.push(text.clone()),
                            other => {
                                texts.push(normalize_claim_value(other).map_err(ToolError::from)?)
                            }
                        }
                    }
                    match claims.iter_mut().find(|(existing, _)| *existing == number) {
                        Some(entry) => entry.1 = texts,
                        None => claims.push((number, texts)),
                    }
                }
                database
                    .set_claims(&current.id, expected_revision, claims, CASEFOLD_CLAIMS)
                    .await?
            }
            _ => {
                let number = phase_number(data.get("phase"), "data.phase")?;
                database
                    .release_claims(&current.id, expected_revision, number)
                    .await?
            }
        };
        remove_workspaces(runtime, &board.id, done_phase, board.status == "DONE").await?;
        board
    };
    Ok(render_payload(
        &json!({"board": summary(&board)}),
        Some((
            "Board write",
            &board.id,
            "Read the board with board_read; do not repeat the write.",
        )),
        false,
    )?)
}

pub async fn board_post(ctx: ToolContext, args: Map<String, Value>) -> ToolResult {
    let runtime = &ctx.runtime;
    let kind = str_arg(&args, "kind");
    if SERVER_POST_KINDS.contains(&kind) {
        return Err(server_kind_error(kind));
    }
    let body = str_arg(&args, "body");
    let size = body.len();
    if size > MAX_POST_BYTES {
        return Err(invalid(
            format!("Post body is {size} bytes; the limit is {MAX_POST_BYTES}."),
            "Post a shorter summary.",
        ));
    }
    let project = runtime.resolve_project(str_arg(&args, "path")).await?;
    let board = board_of(runtime, &project.id, str_arg(&args, "slug")).await?;
    let post = runtime
        .database
        .add_post(
            &board.id,
            NewPost {
                phase: opt_i64(&args, "phase"),
                author_kind: "coordinator".to_owned(),
                author_job_id: None,
                kind: kind.to_owned(),
                body: redact_text(body),
                mentions: string_list(&args, "mentions"),
            },
        )
        .await?;
    runtime.hub.publish("", "board");
    let post_id = post.id.to_string();
    Ok(render_payload(
        &json!({"post": {
            "id": post.id, "phase": post.phase, "kind": post.kind, "mentions": post.mentions,
            "created_at": post.created_at,
        }}),
        Some((
            "Board post",
            &post_id,
            "Read the board with board_read; do not post the same text again.",
        )),
        false,
    )?)
}

/// The checkpoint policy of the project at `root`.
pub async fn policy_of(runtime: &Arc<Runtime>, root: &str) -> Result<CheckpointPolicy, ApiError> {
    let catalog = project_catalog(runtime, root).await?;
    Ok(checkpoint_policy(&catalog))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_server_kind_refusals_match_python() {
        let message = |error: ToolError| match error {
            ToolError::Refract(error) => (error.message, error.next_action),
            ToolError::Internal(text) => panic!("{text}"),
        };
        assert_eq!(
            message(server_kind_error("handoff")),
            (
                "The server writes handoff posts.".to_owned(),
                "A worker writes one with `refract board handoff`; read the handoff posts with board_read.".to_owned()
            )
        );
        assert_eq!(
            message(server_kind_error("question")),
            (
                "The server writes question posts.".to_owned(),
                "Answer with the answer tool; do not post question or answer.".to_owned()
            )
        );
    }

    #[test]
    fn write_keys_name_the_data_of_each_operation() {
        assert_eq!(write_keys("create"), Some(&["phases"][..]));
        assert_eq!(
            write_keys("debt_add"),
            Some(&["item", "owner", "phase"][..])
        );
        assert_eq!(write_keys("phase"), None);
    }

    #[test]
    fn a_page_that_fits_is_returned_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let mut payload = Map::new();
        payload.insert("posts".into(), json!([{"id": 1, "body": "b"}]));
        payload.insert("truncated".into(), json!(false));
        payload.insert("result_path".into(), Value::Null);
        let text = fit(payload.clone(), &["posts"], dir.path(), "posts-x").unwrap();
        assert_eq!(text, json_text(&Value::Object(payload)));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_page_that_does_not_fit_spills_whole_and_loses_bodies_then_items() {
        let dir = tempfile::tempdir().unwrap();
        let posts: Vec<Value> = (1..=40)
            .map(|id| json!({"id": id, "kind": "note", "body": "b".repeat(1_000)}))
            .collect();
        let mut payload = Map::new();
        payload.insert("posts".into(), Value::Array(posts));
        payload.insert("truncated".into(), json!(false));
        payload.insert("result_path".into(), Value::Null);
        let text = fit(payload.clone(), &["posts"], dir.path(), "posts-x").unwrap();
        let page: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(page["truncated"], json!(true));
        let shown = page["posts"].as_array().unwrap();
        assert!(!shown.is_empty() && shown.iter().all(|post| post.get("body").is_none()));
        assert!(crate::api::mcp::responses::envelope_bytes(&text, false, false) < 9_000);
        let spilled = std::fs::read_to_string(page["result_path"].as_str().unwrap()).unwrap();
        assert_eq!(spilled, json_text(&Value::Object(payload)));
        let name = std::path::Path::new(page["result_path"].as_str().unwrap())
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(
            name.starts_with("posts-x-") && name.ends_with(".json"),
            "{name}"
        );
        assert_eq!(name.len(), "posts-x-".len() + 16 + ".json".len());
    }

    #[test]
    fn a_page_that_still_does_not_fit_keeps_only_the_board_summary() {
        let dir = tempfile::tempdir().unwrap();
        let mut payload = Map::new();
        payload.insert(
            "board".into(),
            json!({"id": "b", "slug": "s", "status": "ACTIVE", "revision": 3, "state": {"big": "x".repeat(9_000)}}),
        );
        payload.insert("checkpoints".into(), json!([{"id": "c"}]));
        payload.insert("workspaces".into(), json!([]));
        payload.insert("stale_pulls".into(), json!([]));
        payload.insert("posts".into(), json!([]));
        let text = fit(payload, &["posts"], dir.path(), "board-b").unwrap();
        let page: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            page["board"],
            json!({"id": "b", "slug": "s", "status": "ACTIVE", "revision": 3})
        );
        assert_eq!(page["checkpoints"], json!([]));
    }

    #[test]
    fn a_phase_number_must_be_an_integer_from_one() {
        assert_eq!(phase_number(Some(&json!(3)), "x").unwrap(), 3);
        for bad in [
            json!(0),
            json!(-1),
            json!(true),
            json!("1"),
            json!(1.5),
            Value::Null,
        ] {
            assert!(phase_number(Some(&bad), "x").is_err(), "{bad}");
        }
        assert!(phase_number(None, "x").is_err());
    }
}
