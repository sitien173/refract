//! One byte limit, byte-safe truncation, result files, and the
//! MCP error shapes.
//!
//! A handler returns `Result<String, ToolError>`. The text is the compact JSON of the payload. The boundary in
//! `app` turns each `ToolError` into a compact JSON `isError` result, so a client never sees a library error text.

use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde_json::{Map, Value, json};

use crate::logging_setup::redact_text;
use crate::models::{ApiError, ErrorCode};
use crate::store::StoreError;

/// The byte limit of one wire result.
pub const MAX_RESPONSE_BYTES: usize = 9_000;
/// `render_result` leaves this room for envelope fields that the transport can add after rendering.
pub const ENVELOPE_MARGIN_BYTES: usize = 512;
/// A wait response carries at most this much job error text.
pub const MAX_ERROR_CHARS: usize = 2_000;
/// The JSON byte cap of the job error text.
pub const MAX_ERROR_JSON_BYTES: usize = 3_000;
/// Redact this much stored error text before the cut. A cut ahead of the redaction could leave a partial secret.
const REDACT_WINDOW_CHARS: usize = 64 * 1024;
/// The marker that ends a cut error text.
pub const ERROR_CUT_MARKER: &str = "... [error text cut]";
/// The message of an argument error.
pub const INVALID_TOOL_ARGUMENTS: &str = "Tool arguments are invalid.";
/// The next action of an argument error.
pub const INVALID_TOOL_ARGUMENTS_ACTION: &str =
    "Correct the arguments using the tool schema and call the tool again.";

/// A safe application error that one compact JSON object represents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefractError {
    pub code: ErrorCode,
    pub message: String,
    pub next_action: String,
    pub retry_after_s: Option<u64>,
}

impl RefractError {
    /// A code that is not an error code becomes `internal_error`. Only `targets_unavailable` keeps `retry_after_s`.
    pub fn new(code: &str, message: impl Into<String>, next_action: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::from_str(code).unwrap_or(ErrorCode::InternalError),
            message: message.into(),
            next_action: next_action.into(),
            retry_after_s: None,
        }
    }

    pub fn invalid_request(message: impl Into<String>, next_action: impl Into<String>) -> Self {
        Self::new("invalid_request", message, next_action)
    }

    pub fn with_retry_after(mut self, seconds: Option<u64>) -> Self {
        self.retry_after_s = seconds.filter(|_| self.code == ErrorCode::TargetsUnavailable);
        self
    }

    pub fn to_payload(&self) -> Value {
        let mut payload = Map::new();
        payload.insert("code".into(), json!(self.code.as_str()));
        payload.insert("message".into(), json!(self.message));
        payload.insert("next_action".into(), json!(self.next_action));
        if self.code == ErrorCode::TargetsUnavailable
            && let Some(seconds) = self.retry_after_s
        {
            payload.insert("retry_after_s".into(), json!(seconds));
        }
        Value::Object(payload)
    }

    pub fn to_json(&self) -> String {
        json_text(&self.to_payload())
    }
}

impl fmt::Display for RefractError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for RefractError {}

impl From<ApiError> for RefractError {
    fn from(error: ApiError) -> Self {
        Self {
            code: error.code,
            message: error.message,
            next_action: error.next_action,
            retry_after_s: None,
        }
        .with_retry_after(error.retry_after_s)
    }
}

/// What a tool handler can fail with.
#[derive(Debug)]
pub enum ToolError {
    /// A safe error. The client sees it.
    Refract(RefractError),
    /// An unexpected failure. The client sees `internal_error` with the request ID. The text stays in the log.
    Internal(String),
}

impl From<RefractError> for ToolError {
    fn from(error: RefractError) -> Self {
        Self::Refract(error)
    }
}

impl From<ApiError> for ToolError {
    fn from(error: ApiError) -> Self {
        Self::Refract(error.into())
    }
}

impl From<StoreError> for ToolError {
    fn from(error: StoreError) -> Self {
        match error.api_error() {
            Some(api) => Self::Refract(api.clone().into()),
            None => Self::Internal(error.to_string()),
        }
    }
}

impl From<std::io::Error> for ToolError {
    fn from(error: std::io::Error) -> Self {
        Self::Internal(error.to_string())
    }
}

impl ToolError {
    /// The error type name for the log line.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Refract(_) => "RefractError",
            Self::Internal(_) => "InternalError",
        }
    }

    /// The error that the client sees.
    pub fn into_refract(self, request_id: &str) -> RefractError {
        match self {
            Self::Refract(error) => error,
            Self::Internal(_) => internal_error(request_id),
        }
    }
}

/// The result of one tool handler: the compact JSON text of the payload.
pub type ToolResult = Result<String, ToolError>;

/// The compact JSON of `payload`, with non-ASCII characters kept (Python `ensure_ascii=False`).
pub fn json_text(payload: &Value) -> String {
    serde_json::to_string(payload).unwrap_or_else(|_| "null".to_owned())
}

/// The first `count` characters of `text`.
fn char_prefix(text: &str, count: usize) -> &str {
    match text.char_indices().nth(count) {
        Some((index, _)) => &text[..index],
        None => text,
    }
}

/// Redact job error text, then cut it to the character and JSON byte caps and end a cut text with the marker.
pub fn cap_error_text(text: &str) -> String {
    let window = char_prefix(text, REDACT_WINDOW_CHARS);
    let redacted = redact_text(window);
    let json_bytes = |value: &str| json_text(&Value::String(value.to_owned())).len();
    if window.len() == text.len()
        && redacted.chars().count() <= MAX_ERROR_CHARS
        && json_bytes(&redacted) <= MAX_ERROR_JSON_BYTES
    {
        return redacted;
    }
    let (mut low, mut high) = (0, MAX_ERROR_CHARS - ERROR_CUT_MARKER.chars().count());
    while low < high {
        let middle = (low + high).div_ceil(2);
        let candidate = format!("{}{ERROR_CUT_MARKER}", char_prefix(&redacted, middle));
        if json_bytes(&candidate) <= MAX_ERROR_JSON_BYTES {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    format!("{}{ERROR_CUT_MARKER}", char_prefix(&redacted, low))
}

fn result_envelope_json(text: &str, is_error: bool, structured: bool) -> String {
    let mut result = Map::new();
    result.insert("content".into(), json!([{"type": "text", "text": text}]));
    if structured {
        result.insert(
            "structuredContent".into(),
            serde_json::from_str(text).unwrap_or(Value::Null),
        );
    }
    result.insert("isError".into(), Value::Bool(is_error));
    json_text(&Value::Object(result))
}

/// Size of the wire envelope of one text result. The byte limit applies to this size.
pub fn envelope_bytes(text: &str, is_error: bool, structured: bool) -> usize {
    result_envelope_json(text, is_error, structured).len()
}

/// True when the envelope of `text` is below the limit minus `margin`.
pub fn fits_response(text: &str, is_error: bool, margin: usize, structured: bool) -> bool {
    envelope_bytes(text, is_error, structured) < MAX_RESPONSE_BYTES - margin
}

fn too_large(message: &str, next_action: &str) -> RefractError {
    RefractError::new("response_too_large", message, next_action)
}

/// The text of an `isError` result for `error`. An error that does not fit becomes `response_too_large`.
pub fn error_result_text(error: &RefractError) -> String {
    let text = error.to_json();
    if fits_response(&text, true, 0, false) {
        return text;
    }
    too_large(
        "The error response exceeded the supported size limit.",
        "Use the dashboard to inspect or reduce the oversized data before retrying.",
    )
    .to_json()
}

/// The text of `payload`, or `response_too_large` when it does not fit.
///
/// `applied` is (operation, root ID, next action) of a write that already happened. Its error says so.
pub fn render_payload(
    payload: &Value,
    applied: Option<(&str, &str, &str)>,
    structured: bool,
) -> Result<String, RefractError> {
    let text = json_text(payload);
    if fits_response(&text, false, 0, structured) {
        return Ok(text);
    }
    match applied {
        None => Err(too_large(
            "The response metadata exceeds the supported size limit.",
            "Use the dashboard to inspect or reduce the oversized data, then retry.",
        )),
        Some((operation, root_id, next_action)) => Err(too_large(
            &format!("{operation} was applied; its response was too large. ID: {root_id}."),
            &next_action.replace("{id}", root_id),
        )),
    }
}

/// The error of an unexpected failure, with the first 128 characters of the request ID.
pub fn internal_error(request_id: &str) -> RefractError {
    let suffix = if request_id.is_empty() {
        String::new()
    } else {
        format!(" Request ID: {}.", char_prefix(request_id, 128))
    };
    RefractError::new(
        "internal_error",
        format!("An unexpected internal error occurred.{suffix}"),
        "Retry once, then report the request ID.",
    )
}

/// Write `<job_id><suffix>` into `results_dir` by temp-file write and rename. The path stays inside `results_dir`.
pub fn materialize_result(
    results_dir: &Path,
    job_id: &str,
    text: &str,
    suffix: &str,
) -> std::io::Result<PathBuf> {
    let invalid =
        |message: &str| std::io::Error::new(std::io::ErrorKind::InvalidInput, message.to_owned());
    let plain_name = !job_id.is_empty()
        && job_id != "."
        && job_id != ".."
        && Path::new(job_id)
            .file_name()
            .is_some_and(|name| name == job_id);
    if !plain_name {
        return Err(invalid("job_id is not a plain file name"));
    }
    let extension = suffix.strip_prefix('.').unwrap_or("");
    if extension.is_empty() || !extension.chars().all(|ch| ch.is_ascii_alphanumeric()) {
        return Err(invalid("suffix is not one file extension"));
    }
    create_private_dir(results_dir)?;
    // The rename of `tempfile` fails on Windows above 260 characters. A canonical path has no such limit.
    let directory = std::fs::canonicalize(results_dir)?;
    let mut file = tempfile::Builder::new()
        .prefix(".result.")
        .suffix(".tmp")
        .tempfile_in(&directory)?;
    file.write_all(text.as_bytes())?;
    file.flush()?;
    let name = format!("{job_id}{suffix}");
    file.persist(directory.join(&name))
        .map_err(|error| error.error)?;
    Ok(results_dir.join(name))
}

/// Create `directory` and its parents. A new directory has mode 0700 on POSIX.
pub fn create_private_dir(directory: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(directory)
}

/// The longest whole-character prefix of `text` of at most `size` bytes.
pub fn prefix_bytes(text: &str, size: usize) -> &str {
    let mut end = size.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn with_error(payload: &Map<String, Value>, error: String) -> Map<String, Value> {
    let mut copy = payload.clone();
    copy.insert("error".into(), Value::String(error));
    copy
}

/// `payload` with `error` cut, ending in the marker, until the payload fits. None when it cannot fit.
fn fit_error(payload: &Map<String, Value>, structured: bool) -> Option<Map<String, Value>> {
    let error = payload.get("error")?.as_str()?;
    let base = error.strip_suffix(ERROR_CUT_MARKER).unwrap_or(error);
    let fitted = |size: usize| {
        with_error(
            payload,
            format!("{}{ERROR_CUT_MARKER}", char_prefix(base, size)),
        )
    };
    let fits = |size: usize| {
        fits_response(
            &json_text(&Value::Object(fitted(size))),
            false,
            ENVELOPE_MARGIN_BYTES,
            structured,
        )
    };
    if !fits(0) {
        return None;
    }
    let (mut low, mut high) = (0, base.chars().count());
    while low < high {
        let middle = (low + high).div_ceil(2);
        if fits(middle) {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    Some(fitted(low))
}

/// Render `payload` whose `result` is `full`. Truncate to fit and add `result_path` when it does not.
///
/// A payload `error` is cut before `response_too_large` is raised, so the error never causes that code. It is raised
/// only when the metadata alone, with an empty result and the marker as `error`, exceeds the byte limit.
pub fn render_result(
    payload: &Map<String, Value>,
    full: &str,
    results_dir: &Path,
    job_id: &str,
    structured: bool,
) -> Result<String, ToolError> {
    let text = json_text(&Value::Object(payload.clone()));
    if fits_response(&text, false, ENVELOPE_MARGIN_BYTES, structured) {
        return Ok(text);
    }
    let mut payload = payload.clone();
    payload.insert("result".into(), Value::String(String::new()));
    payload.insert("truncated".into(), Value::Bool(true));
    payload.insert(
        "result_path".into(),
        Value::String(
            results_dir
                .join(format!("{job_id}.md"))
                .to_string_lossy()
                .into_owned(),
        ),
    );
    let fits = |payload: &Map<String, Value>| {
        fits_response(
            &json_text(&Value::Object(payload.clone())),
            false,
            ENVELOPE_MARGIN_BYTES,
            structured,
        )
    };
    if !fits(&payload) {
        payload = fit_error(&payload, structured).unwrap_or(payload);
    }
    if !fits(&payload) {
        return Err(too_large(
            "The response metadata exceeds the supported size limit.",
            "Use the dashboard to inspect or reduce the oversized data, then retry.",
        )
        .into());
    }
    let path = materialize_result(results_dir, job_id, full, ".md")?;
    payload.insert(
        "result_path".into(),
        Value::String(path.to_string_lossy().into_owned()),
    );
    let (mut low, mut high) = (0, full.len());
    while low < high {
        let middle = (low + high).div_ceil(2);
        payload.insert(
            "result".into(),
            Value::String(prefix_bytes(full, middle).to_owned()),
        );
        if fits(&payload) {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    payload.insert(
        "result".into(),
        Value::String(prefix_bytes(full, low).to_owned()),
    );
    Ok(json_text(&Value::Object(payload)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload_with(result: &str, error: Option<&str>) -> Map<String, Value> {
        let value = json!({
            "job": {"id": "job-1", "state": "succeeded"},
            "result": result,
            "truncated": false,
            "result_path": null,
            "error": error,
        });
        value.as_object().unwrap().clone()
    }

    #[test]
    fn the_error_payload_keeps_retry_after_only_for_targets_unavailable() {
        let error =
            RefractError::new("targets_unavailable", "none", "wait").with_retry_after(Some(7));
        assert_eq!(
            error.to_json(),
            r#"{"code":"targets_unavailable","message":"none","next_action":"wait","retry_after_s":7}"#
        );
        let other = RefractError::new("invalid_state", "m", "a").with_retry_after(Some(7));
        assert_eq!(
            other.to_json(),
            r#"{"code":"invalid_state","message":"m","next_action":"a"}"#
        );
        let unknown = RefractError::new("no_such_code", "m", "a");
        assert_eq!(unknown.code, ErrorCode::InternalError);
    }

    #[test]
    fn an_api_error_keeps_its_fields() {
        let api = ApiError::new(ErrorCode::TargetsUnavailable, "busy")
            .with_next_action("Wait.")
            .with_retry_after(3);
        let error = RefractError::from(api);
        assert_eq!(error.retry_after_s, Some(3));
        assert_eq!(error.next_action, "Wait.");
    }

    #[test]
    fn the_internal_error_names_the_request_id_cut_to_128_characters() {
        let long = "r".repeat(300);
        let error = internal_error(&long);
        assert_eq!(
            error.message,
            format!(
                "An unexpected internal error occurred. Request ID: {}.",
                "r".repeat(128)
            )
        );
        assert_eq!(
            internal_error("").message,
            "An unexpected internal error occurred."
        );
        assert_eq!(error.next_action, "Retry once, then report the request ID.");
    }

    #[test]
    fn a_short_error_text_passes_and_a_long_one_is_cut_with_the_marker() {
        assert_eq!(cap_error_text("short failure"), "short failure");
        let capped = cap_error_text(&"x".repeat(10_000));
        assert!(capped.ends_with(ERROR_CUT_MARKER));
        assert!(capped.chars().count() <= MAX_ERROR_CHARS);
        assert!(json_text(&Value::String(capped)).len() <= MAX_ERROR_JSON_BYTES);
        let wide = cap_error_text(&"\u{1F600}".repeat(1_900));
        assert!(wide.ends_with(ERROR_CUT_MARKER));
        assert!(json_text(&Value::String(wide)).len() <= MAX_ERROR_JSON_BYTES);
    }

    #[test]
    fn the_envelope_counts_the_structured_copy() {
        let text = r#"{"a":1}"#;
        let plain = envelope_bytes(text, false, false);
        let structured = envelope_bytes(text, false, true);
        assert_eq!(structured - plain, r#","structuredContent":{"a":1}"#.len());
        assert!(fits_response(text, false, 0, false));
        assert!(!fits_response(
            &"x".repeat(MAX_RESPONSE_BYTES),
            false,
            0,
            false
        ));
    }

    #[test]
    fn prefix_bytes_never_splits_a_character() {
        assert_eq!(prefix_bytes("a\u{e9}b", 2), "a");
        assert_eq!(prefix_bytes("a\u{e9}b", 3), "a\u{e9}");
        assert_eq!(prefix_bytes("abc", 99), "abc");
        assert_eq!(char_prefix("a\u{e9}b", 2), "a\u{e9}");
    }

    #[test]
    fn a_small_payload_renders_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let payload = payload_with("done", None);
        let text = render_result(&payload, "done", dir.path(), "job-1", true).unwrap();
        assert_eq!(text, json_text(&Value::Object(payload)));
        assert!(!dir.path().join("job-1.md").exists());
    }

    #[test]
    fn a_long_result_is_cut_and_the_full_text_goes_to_the_result_file() {
        let dir = tempfile::tempdir().unwrap();
        let full = "x".repeat(100_000);
        let payload = payload_with(&full, None);
        let text = render_result(&payload, &full, dir.path(), "job-1", true).unwrap();
        let wire = envelope_bytes(&text, false, true);
        assert!(wire < MAX_RESPONSE_BYTES, "{wire}");
        let rendered: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(rendered["truncated"], json!(true));
        let shown = rendered["result"].as_str().unwrap();
        assert!(!shown.is_empty() && shown.len() < full.len());
        assert!(full.starts_with(shown));
        let path = rendered["result_path"].as_str().unwrap();
        assert_eq!(std::fs::read_to_string(path).unwrap(), full);
        assert!(Path::new(path).starts_with(dir.path()));
    }

    #[test]
    fn a_multibyte_result_is_cut_on_a_character_boundary() {
        let dir = tempfile::tempdir().unwrap();
        let full = "\u{e9}\u{1F600}".repeat(20_000);
        let payload = payload_with(&full, None);
        let text = render_result(&payload, &full, dir.path(), "job-1", true).unwrap();
        let rendered: Value = serde_json::from_str(&text).unwrap();
        let shown = rendered["result"].as_str().unwrap();
        assert!(full.starts_with(shown));
        assert!(envelope_bytes(&text, false, true) < MAX_RESPONSE_BYTES);
    }

    #[test]
    fn an_oversized_error_is_cut_before_response_too_large() {
        let dir = tempfile::tempdir().unwrap();
        let error = "e".repeat(2_000);
        let mut payload = payload_with("", Some(&error));
        payload.insert("filler".into(), json!("f".repeat(7_500)));
        let text = render_result(&payload, "", dir.path(), "job-1", false).unwrap();
        let rendered: Value = serde_json::from_str(&text).unwrap();
        assert!(
            rendered["error"]
                .as_str()
                .unwrap()
                .ends_with(ERROR_CUT_MARKER)
        );
        assert!(envelope_bytes(&text, false, false) < MAX_RESPONSE_BYTES);
    }

    #[test]
    fn metadata_that_cannot_fit_raises_response_too_large() {
        let dir = tempfile::tempdir().unwrap();
        let mut payload = payload_with("", None);
        payload.insert("filler".into(), json!("f".repeat(9_500)));
        let error = render_result(&payload, "", dir.path(), "job-1", false).unwrap_err();
        match error {
            ToolError::Refract(error) => assert_eq!(error.code, ErrorCode::ResponseTooLarge),
            ToolError::Internal(text) => panic!("unexpected internal error: {text}"),
        }
    }

    #[test]
    fn metadata_that_fits_only_without_the_result_path_is_too_large_and_writes_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut results = dir.path().to_path_buf();
        results.extend(std::iter::repeat_n("r".repeat(50), 6));
        let metadata = |size: usize, path: Value| {
            json_text(
                &json!({"job": {"id": "x".repeat(size)}, "result": "", "truncated": true,
                              "result_path": path}),
            )
        };
        let limit = MAX_RESPONSE_BYTES - ENVELOPE_MARGIN_BYTES;
        let mut size = limit - 1_000;
        while envelope_bytes(&metadata(size, Value::Null), false, false) < limit - 1 {
            size += 1;
        }
        let with_path = metadata(size, json!(results.join("job-1.md").to_string_lossy()));
        assert!(fits_response(
            &metadata(size, Value::Null),
            false,
            ENVELOPE_MARGIN_BYTES,
            false
        ));
        assert!(!fits_response(
            &with_path,
            false,
            ENVELOPE_MARGIN_BYTES,
            false
        ));
        let full = "Y".repeat(100 * 1024);
        let mut payload = payload_with(&full, None);
        payload.remove("error");
        payload.insert("job".into(), json!({"id": "x".repeat(size)}));

        let error = render_result(&payload, &full, &results, "job-1", false).unwrap_err();

        let error = error.into_refract("request-1");
        assert_eq!(error.code, ErrorCode::ResponseTooLarge);
        assert!(!results.exists());
    }

    #[test]
    fn a_truncated_response_with_a_long_result_path_never_exceeds_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let results = dir.path().join("r".repeat(200));
        let full = "X".repeat(100 * 1024);
        let expected = results.join("job-1.md").to_string_lossy().into_owned();
        let mut rendered = 0;
        for pad in (MAX_RESPONSE_BYTES - 1_500..MAX_RESPONSE_BYTES - 100).step_by(37) {
            let mut payload = payload_with(&full, None);
            payload.insert(
                "job".into(),
                json!({"id": "job-1", "note": "n".repeat(pad)}),
            );
            match render_result(&payload, &full, &results, "job-1", false) {
                Ok(text) => {
                    rendered += 1;
                    assert!(envelope_bytes(&text, false, false) <= MAX_RESPONSE_BYTES);
                    let body: Value = serde_json::from_str(&text).unwrap();
                    assert_eq!(body["result_path"], json!(expected));
                }
                Err(error) => assert_eq!(
                    error.into_refract("request-1").code,
                    ErrorCode::ResponseTooLarge
                ),
            }
        }
        assert!(rendered > 0);
    }

    #[test]
    fn a_truncated_result_leaves_room_for_the_transport_envelope_fields() {
        let dir = tempfile::tempdir().unwrap();
        let full = "Phase \u{2192} done \u{2014} \"quoted\" \\ path\n".repeat(400);
        let payload = payload_with(&full, None);
        let text = render_result(&payload, &full, dir.path(), "job-1", false).unwrap();
        let body: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(body["truncated"], json!(true));
        assert!(envelope_bytes(&text, false, false) < MAX_RESPONSE_BYTES - ENVELOPE_MARGIN_BYTES);
        let wire = json_text(&json!({
            "content": [{"type": "text", "text": text}],
            "isError": false,
            "_meta": {"io.modelcontextprotocol/related-task": {"taskId": "x".repeat(64)},
                      "requestId": "r".repeat(64)},
        }));
        assert!(wire.len() < MAX_RESPONSE_BYTES, "{}", wire.len());
    }

    #[test]
    fn render_payload_names_the_applied_write_when_the_response_is_too_large() {
        let big = json!({"filler": "f".repeat(9_500)});
        let error = render_payload(&big, None, false).unwrap_err();
        assert_eq!(error.code, ErrorCode::ResponseTooLarge);
        assert_eq!(
            error.message,
            "The response metadata exceeds the supported size limit."
        );
        let applied = render_payload(
            &big,
            Some(("Job submission", "job-9", "Use job ID {id} with wait.")),
            false,
        )
        .unwrap_err();
        assert_eq!(
            applied.message,
            "Job submission was applied; its response was too large. ID: job-9."
        );
        assert_eq!(applied.next_action, "Use job ID job-9 with wait.");
    }

    #[test]
    fn an_error_result_that_does_not_fit_becomes_response_too_large() {
        let huge = RefractError::new("invalid_request", "m".repeat(10_000), "a");
        let text = error_result_text(&huge);
        assert!(text.contains("response_too_large"));
        assert!(envelope_bytes(&text, true, false) < MAX_RESPONSE_BYTES);
    }

    #[test]
    fn materialize_result_refuses_a_path_and_a_bad_suffix() {
        let dir = tempfile::tempdir().unwrap();
        for job_id in ["../escape", "a/b", "", ".."] {
            let result = materialize_result(dir.path(), job_id, "x", ".md");
            assert!(result.is_err(), "{job_id:?}");
        }
        assert!(!dir.path().parent().unwrap().join("escape.md").exists());
        for suffix in ["md", "json", "", ".", "/x", ".a/b", "..", ".j son", ".m.d"] {
            let result = materialize_result(dir.path(), "job", "x", suffix);
            assert!(result.is_err(), "{suffix:?}");
        }
        let path = materialize_result(dir.path(), "job", "body", ".json").unwrap();
        assert_eq!(path, dir.path().join("job.json"));
        assert_eq!(std::fs::read_to_string(path).unwrap(), "body");
        let temps: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(".result."))
            .collect();
        assert!(temps.is_empty());
    }
}
