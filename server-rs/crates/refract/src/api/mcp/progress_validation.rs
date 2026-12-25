//! Port of `server/src/refract/api/mcp/progress_validation.py`: validation of the title and steps that the
//! Coordinator publishes with `publish_progress`.

use serde_json::Value;

use crate::models::{ApiError, ErrorCode};
use crate::scheduling::progress::ProgressStep;

/// The statuses of a step (`api/http/steps.py` `STEP_STATUSES`).
pub const STEP_STATUSES: [&str; 5] = ["pending", "in_progress", "done", "skipped", "failed"];
/// The most steps of one checklist.
pub const MAX_STEPS: usize = 12;
/// The most characters of a title.
pub const MAX_STEP_TITLE_LENGTH: usize = 80;

fn invalid(message: String, next_action: String) -> ApiError {
    ApiError::new(ErrorCode::InvalidRequest, message).with_next_action(next_action)
}

/// True for the Unicode categories Cc, Zl, and Zp.
fn forbidden_title_char(ch: char) -> bool {
    ch.is_control() || ch == '\u{2028}' || ch == '\u{2029}'
}

/// Validate one title and return it.
pub fn validate_progress_title(value: &Value, label: &str) -> Result<String, ApiError> {
    let Some(text) = value.as_str() else {
        return Err(invalid(
            format!("{label} must be a string."),
            format!(
                "Pass {label} as a non-blank string of at most {MAX_STEP_TITLE_LENGTH} characters."
            ),
        ));
    };
    if text.chars().any(forbidden_title_char) {
        return Err(invalid(
            format!("{label} must not contain control characters."),
            format!("Remove control characters from {label} and retry."),
        ));
    }
    if text.trim().is_empty() {
        return Err(invalid(
            format!("{label} must not be blank."),
            format!("Pass a non-blank {label}."),
        ));
    }
    if text.chars().count() > MAX_STEP_TITLE_LENGTH {
        return Err(invalid(
            format!("{label} must be at most {MAX_STEP_TITLE_LENGTH} characters."),
            format!("Shorten {label} to at most {MAX_STEP_TITLE_LENGTH} characters."),
        ));
    }
    Ok(text.to_owned())
}

/// Validate the steps and return them.
pub fn validate_progress_steps(raw_steps: &Value) -> Result<Vec<ProgressStep>, ApiError> {
    let items = match raw_steps.as_array() {
        Some(items) if (1..=MAX_STEPS).contains(&items.len()) => items,
        _ => {
            return Err(invalid(
                format!("steps must be a list of 1 to {MAX_STEPS} items."),
                format!("Pass between 1 and {MAX_STEPS} step objects."),
            ));
        }
    };
    let mut validated = Vec::with_capacity(items.len());
    for (offset, item) in items.iter().enumerate() {
        let index = offset + 1;
        let object = item.as_object().filter(|object| {
            object.len() == 2 && object.contains_key("title") && object.contains_key("status")
        });
        let Some(object) = object else {
            return Err(invalid(
                format!("step {index} must have only title and status."),
                "Give each step object only title and status keys.".to_owned(),
            ));
        };
        let title = validate_progress_title(&object["title"], &format!("step {index} title"))?;
        let status = object["status"]
            .as_str()
            .filter(|status| STEP_STATUSES.contains(status));
        let Some(status) = status else {
            return Err(invalid(
                format!("step {index} status is invalid."),
                "Use pending, in_progress, done, skipped, or failed for each step status."
                    .to_owned(),
            ));
        };
        validated.push(ProgressStep {
            title,
            status: status.to_owned(),
        });
    }
    Ok(validated)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn message(error: ApiError) -> String {
        error.message
    }

    #[test]
    fn a_valid_checklist_passes_in_order() {
        let steps = validate_progress_steps(&json!([
            {"title": "Read", "status": "done"},
            {"title": "Write", "status": "in_progress"},
        ]))
        .unwrap();
        assert_eq!(steps.len(), 2);
        assert_eq!(
            (steps[1].title.as_str(), steps[1].status.as_str()),
            ("Write", "in_progress")
        );
    }

    #[test]
    fn the_title_rules_match_python() {
        let title = |value: Value| validate_progress_title(&value, "title").map_err(message);
        assert_eq!(title(json!(1)).unwrap_err(), "title must be a string.");
        assert_eq!(
            title(json!("a\nb")).unwrap_err(),
            "title must not contain control characters."
        );
        assert_eq!(
            title(json!("a\u{2028}b")).unwrap_err(),
            "title must not contain control characters."
        );
        assert_eq!(title(json!("  ")).unwrap_err(), "title must not be blank.");
        assert_eq!(
            title(json!("x".repeat(81))).unwrap_err(),
            "title must be at most 80 characters."
        );
        assert_eq!(title(json!("x".repeat(80))).unwrap(), "x".repeat(80));
    }

    #[test]
    fn the_step_rules_match_python() {
        let steps = |value: Value| validate_progress_steps(&value).map_err(message);
        assert_eq!(
            steps(json!([])).unwrap_err(),
            "steps must be a list of 1 to 12 items."
        );
        assert_eq!(
            steps(json!("x")).unwrap_err(),
            "steps must be a list of 1 to 12 items."
        );
        let many: Vec<Value> = (0..13)
            .map(|_| json!({"title": "a", "status": "done"}))
            .collect();
        assert_eq!(
            steps(Value::Array(many)).unwrap_err(),
            "steps must be a list of 1 to 12 items."
        );
        assert_eq!(
            steps(json!([{"title": "a"}])).unwrap_err(),
            "step 1 must have only title and status."
        );
        assert_eq!(
            steps(json!([{"title": "a", "status": "done", "extra": 1}])).unwrap_err(),
            "step 1 must have only title and status."
        );
        assert_eq!(
            steps(json!([{"title": "a", "status": "done"}, {"title": "b", "status": "bogus"}]))
                .unwrap_err(),
            "step 2 status is invalid."
        );
        assert_eq!(
            steps(json!([{"title": "a", "status": "done"}, {"title": " ", "status": "done"}]))
                .unwrap_err(),
            "step 2 title must not be blank."
        );
    }
}
