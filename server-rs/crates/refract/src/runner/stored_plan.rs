//! Port of `server/src/refract/runner/stored_plan.py`: readers of the plan JSON that a job stores. They give the
//! `review_of` IDs, the reasoning, and the target identities.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::models::{ApiError, ErrorCode};
use crate::runner::agy_catalog::review_identity;

fn config_invalid(message: String, next_action: &str) -> ApiError {
    ApiError::new(ErrorCode::ConfigInvalid, message).with_next_action(next_action)
}

/// The (backend, model) identity of each target of a stored plan, by target ID.
pub fn plan_target_identities(
    plan_json: &str,
    job_id: &str,
) -> Result<BTreeMap<String, (String, String)>, ApiError> {
    let data: Value = serde_json::from_str(plan_json).map_err(|_| {
        config_invalid(
            format!("Stored execution plan for job {job_id} in review_of is invalid."),
            "Inspect the listed job before retrying.",
        )
    })?;
    let raw_targets = data.get("targets").and_then(Value::as_array);
    let raw_overrides = data.get("model_overrides");
    let overrides_valid = raw_overrides.is_none_or(|value| value.is_null() || value.is_object());
    let (Some(raw_targets), true) = (raw_targets, overrides_valid) else {
        let detail = if data.get("targets").and_then(Value::as_array).is_none() {
            "is missing targets"
        } else {
            "has invalid model_overrides"
        };
        return Err(config_invalid(
            format!("Stored execution plan for job {job_id} in review_of {detail}."),
            "Inspect the listed job before retrying.",
        ));
    };
    let mut identities = BTreeMap::new();
    for item in raw_targets {
        let Some(item) = item.as_object() else {
            continue;
        };
        let target_id = item.get("id").and_then(Value::as_str).unwrap_or("");
        let backend = item.get("backend").and_then(Value::as_str).unwrap_or("");
        let model = match item.get("model") {
            None => Some(""),
            Some(value) => value.as_str(),
        };
        let (false, false, Some(model)) = (target_id.is_empty(), backend.is_empty(), model) else {
            continue;
        };
        let variant = raw_overrides
            .and_then(|overrides| overrides.get(target_id))
            .and_then(Value::as_str)
            .filter(|variant| !variant.is_empty());
        identities.insert(
            target_id.to_owned(),
            review_identity(backend, variant.unwrap_or(model)),
        );
    }
    Ok(identities)
}

fn load_plan_dict(
    plan_json: &str,
    job_id: &str,
) -> Result<serde_json::Map<String, Value>, ApiError> {
    if plan_json.is_empty() {
        return Ok(serde_json::Map::new());
    }
    let data: Value = serde_json::from_str(plan_json).map_err(|_| {
        config_invalid(
            format!("Stored execution plan for job {job_id} is invalid."),
            "Submit a new job instead of copying this one.",
        )
    })?;
    Ok(match data {
        Value::Object(map) => map,
        _ => serde_json::Map::new(),
    })
}

/// The `review_of` job IDs of a stored plan.
pub fn stored_review_of(plan_json: &str, job_id: &str) -> Result<Vec<String>, ApiError> {
    let data = load_plan_dict(plan_json, job_id)?;
    let Some(raw) = data.get("review_of") else {
        return Ok(Vec::new());
    };
    let invalid = || {
        config_invalid(
            format!("Stored review_of metadata for job {job_id} is invalid."),
            "Submit a new job instead of copying this one.",
        )
    };
    let items = raw.as_array().ok_or_else(invalid)?;
    let mut out: Vec<String> = Vec::new();
    for item in items {
        let text = item
            .as_str()
            .filter(|text| !crate::config::models::py_strip(text).is_empty())
            .ok_or_else(invalid)?;
        if out.iter().any(|seen| seen == text) {
            return Err(invalid());
        }
        out.push(text.to_owned());
    }
    Ok(out)
}

/// The reasoning override of a stored plan, or an empty text.
pub fn stored_reasoning(plan_json: &str, job_id: &str) -> Result<String, ApiError> {
    let data = load_plan_dict(plan_json, job_id)?;
    let Some(selection) = data.get("selection").and_then(Value::as_object) else {
        return Ok(String::new());
    };
    match selection.get("reasoning") {
        None => Ok(String::new()),
        Some(Value::String(text)) => Ok(text.clone()),
        Some(_) => Err(config_invalid(
            format!("Stored reasoning metadata for job {job_id} is invalid."),
            "Submit a new job instead of copying this one.",
        )),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn code(error: &ApiError) -> ErrorCode {
        error.code
    }

    #[test]
    fn identities_use_the_model_override_before_the_stored_model() {
        let plan = json!({
            "targets": [
                {"id": "a", "backend": "agy", "model": "Base"},
                {"id": "b", "backend": "codex"},
                {"id": "", "backend": "codex"},
                {"id": "c", "backend": "", "model": "x"},
                "not a mapping",
            ],
            "model_overrides": {"a": "Variant (Medium)"},
        })
        .to_string();

        let identities = plan_target_identities(&plan, "job-1").unwrap();

        assert_eq!(identities.keys().collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!(identities["a"], review_identity("agy", "Variant (Medium)"));
        assert_eq!(identities["b"], review_identity("codex", ""));
    }

    #[test]
    fn invalid_identity_data_is_config_invalid_and_names_the_job() {
        for (plan, detail) in [
            ("not json".to_owned(), "is invalid"),
            (
                json!({"model_overrides": {}}).to_string(),
                "is missing targets",
            ),
            (
                json!({"targets": [], "model_overrides": ["x"]}).to_string(),
                "has invalid model_overrides",
            ),
        ] {
            let error = plan_target_identities(&plan, "job-9").unwrap_err();

            assert_eq!(code(&error), ErrorCode::ConfigInvalid, "{detail}");
            assert!(
                error.message.contains("job-9") && error.message.contains(detail),
                "{detail}"
            );
            assert_eq!(error.next_action, "Inspect the listed job before retrying.");
        }
    }

    #[test]
    fn stored_review_of_reads_the_ids_and_rejects_bad_metadata() {
        assert!(stored_review_of("", "j").unwrap().is_empty());
        assert!(stored_review_of("{}", "j").unwrap().is_empty());
        assert!(stored_review_of("[1]", "j").unwrap().is_empty());
        assert_eq!(
            stored_review_of(&json!({"review_of": ["a", "b"]}).to_string(), "j").unwrap(),
            ["a", "b"]
        );
        for bad in [json!("a"), json!([1]), json!([" "]), json!(["a", "a"])] {
            let error =
                stored_review_of(&json!({"review_of": bad}).to_string(), "j-1").unwrap_err();

            assert_eq!(code(&error), ErrorCode::ConfigInvalid);
            assert_eq!(
                error.message,
                "Stored review_of metadata for job j-1 is invalid."
            );
        }
        let error = stored_review_of("not json", "j-2").unwrap_err();
        assert_eq!(
            error.message,
            "Stored execution plan for job j-2 is invalid."
        );
        assert_eq!(
            error.next_action,
            "Submit a new job instead of copying this one."
        );
    }

    #[test]
    fn stored_reasoning_reads_the_selection_level() {
        assert_eq!(stored_reasoning("", "j").unwrap(), "");
        assert_eq!(stored_reasoning("{}", "j").unwrap(), "");
        assert_eq!(
            stored_reasoning(&json!({"selection": {}}).to_string(), "j").unwrap(),
            ""
        );
        assert_eq!(
            stored_reasoning(
                &json!({"selection": {"reasoning": "high"}}).to_string(),
                "j"
            )
            .unwrap(),
            "high"
        );
        let error = stored_reasoning(&json!({"selection": {"reasoning": 5}}).to_string(), "j-3")
            .unwrap_err();
        assert_eq!(code(&error), ErrorCode::ConfigInvalid);
        assert_eq!(
            error.message,
            "Stored reasoning metadata for job j-3 is invalid."
        );
    }
}
