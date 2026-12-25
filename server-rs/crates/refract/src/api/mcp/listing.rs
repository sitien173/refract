//! Port of `server/src/refract/api/mcp/listing.py`: the catalog data that `list` returns: the agent names, the step
//! summaries, and the profile issues.

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};

use crate::api::mcp::responses::{fits_response, json_text};
use crate::config::Config;
use crate::config::inspection::loc_text;
use crate::store::attempts::parse_steps;

/// Each agent name that at least one profile maps, sorted.
pub fn agent_names(catalog: &Config) -> Vec<String> {
    let names: BTreeSet<&String> = catalog
        .profiles
        .values()
        .flat_map(|mapping| mapping.keys())
        .collect();
    names.into_iter().cloned().collect()
}

/// The compact progress summary of the latest attempt's steps for an active `list` row.
pub fn steps_summary(raw: Option<&str>) -> Value {
    let Some(Value::Array(steps)) = parse_steps(raw) else {
        return Value::Null;
    };
    if steps.is_empty() {
        return Value::Null;
    }
    let status_of = |item: &Value| {
        item.get("status")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    let done = steps
        .iter()
        .filter(|item| status_of(item) == "done")
        .count();
    let current = steps
        .iter()
        .filter(|item| status_of(item) == "in_progress")
        .find_map(|item| item.get("title").and_then(Value::as_str));
    json!({"done": done, "total": steps.len(), "current": current})
}

/// Add `profiles` to `payload`, with as many issues as fit under the response limit and a count of the rest.
pub fn profiles_payload(payload: Map<String, Value>, catalog: &Config) -> Map<String, Value> {
    let issues: Vec<Value> = catalog
        .profile_issues
        .iter()
        .map(|((profile, agent), issue)| {
            json!({
                "profile": profile,
                "agent": agent.clone().unwrap_or_default(),
                "loc": loc_text(&issue.loc),
                "msg": issue.msg,
            })
        })
        .collect();
    let mut available: Vec<&String> = catalog.profiles.keys().collect();
    available.sort();
    let build = |count: usize| {
        let mut shown = Map::new();
        shown.insert("default".into(), json!(catalog.default_profile));
        shown.insert("available".into(), json!(available));
        shown.insert("issues".into(), Value::Array(issues[..count].to_vec()));
        if count < issues.len() {
            shown.insert("issues_omitted".into(), json!(issues.len() - count));
        }
        let mut full = payload.clone();
        full.insert("profiles".into(), Value::Object(shown));
        full
    };
    let (mut low, mut high) = (0, issues.len());
    while low < high {
        let middle = (low + high).div_ceil(2);
        if fits_response(&json_text(&Value::Object(build(middle))), false, 0, false) {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    build(low)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_steps_summary_counts_done_and_names_the_first_current_step() {
        let raw = json!([
            {"title": "One", "status": "done"},
            {"title": "Two", "status": "in_progress"},
            {"title": "Three", "status": "in_progress"},
            {"title": "Four", "status": "pending"},
        ])
        .to_string();
        assert_eq!(
            steps_summary(Some(&raw)),
            json!({"done": 1, "total": 4, "current": "Two"})
        );
    }

    #[test]
    fn a_steps_summary_is_null_without_steps() {
        assert_eq!(steps_summary(None), Value::Null);
        assert_eq!(steps_summary(Some("[]")), Value::Null);
        assert_eq!(steps_summary(Some("not json")), Value::Null);
        assert_eq!(steps_summary(Some("{}")), Value::Null);
    }

    #[test]
    fn a_summary_without_a_current_step_has_a_null_current() {
        let raw = json!([{"title": "One", "status": "done"}]).to_string();
        assert_eq!(
            steps_summary(Some(&raw)),
            json!({"done": 1, "total": 1, "current": null})
        );
    }
}
