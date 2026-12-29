//! The catalog data that `list` returns: the agent names, the step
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

/// Add `profiles` to `payload`, with the agent map, then as many issues as fit under the response limit and a count of
/// the rest. The oldest `recent` rows make room for the agent map. Without room for it, every row stays.
pub fn profiles_payload(payload: Map<String, Value>, catalog: &Config) -> Map<String, Value> {
    let issues: Vec<Value> = catalog
        .profile_issues
        .iter()
        .map(|((profile, agent), issue)| {
            json!({
                "profile": profile,
                "agent": agent,
                "loc": loc_text(&issue.loc),
                "msg": issue.msg,
            })
        })
        .collect();
    let mut available: Vec<&String> = catalog.profiles.keys().collect();
    available.sort();
    let agents: Map<String, Value> = available
        .iter()
        .map(|&name| {
            let mut agents: Vec<&String> = catalog.profiles[name].keys().collect();
            agents.sort();
            (name.clone(), json!(agents))
        })
        .collect();
    let recent = payload
        .get("recent")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let build = |count: usize, with_agents: bool, rows: usize| {
        let mut shown = Map::new();
        shown.insert("default".into(), json!(catalog.default_profile));
        shown.insert("available".into(), json!(available));
        if with_agents {
            shown.insert("agents".into(), Value::Object(agents.clone()));
        }
        shown.insert("issues".into(), Value::Array(issues[..count].to_vec()));
        if count < issues.len() {
            shown.insert("issues_omitted".into(), json!(issues.len() - count));
        }
        let mut full = payload.clone();
        if rows < recent.len() {
            full.insert("recent".into(), Value::Array(recent[..rows].to_vec()));
        }
        full.insert("profiles".into(), Value::Object(shown));
        full
    };
    // `list` renders with structured content, so measure that size.
    let fits = |payload: Map<String, Value>| {
        fits_response(&json_text(&Value::Object(payload)), false, 0, true)
    };
    // The map goes before the issues and the oldest recent jobs. The rows are newest first.
    let kept = (0..=recent.len())
        .rev()
        .find(|&rows| fits(build(0, true, rows)));
    let (with_agents, rows) = (kept.is_some(), kept.unwrap_or(recent.len()));
    let (mut low, mut high) = (0, issues.len());
    while low < high {
        let middle = (low + high).div_ceil(2);
        if fits(build(middle, with_agents, rows)) {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    build(low, with_agents, rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::mcp::responses::render_payload;
    use crate::config::inspection::{ConfigIssue, Loc, Scope, loc, make_issue};
    use crate::config::models::ProfileIssueKey;
    use crate::config::test_support::{load_ok, sel, tmp};

    fn issue(loc: Loc) -> ConfigIssue {
        make_issue("unknown_target", loc, Scope::Global, None)
    }

    fn catalog(issues: impl IntoIterator<Item = (ProfileIssueKey, ConfigIssue)>) -> Config {
        let mut catalog = Config::new("home");
        catalog.default_profile = "balanced".to_owned();
        catalog
            .profiles
            .insert("balanced".to_owned(), Default::default());
        catalog.profile_issues = issues.into_iter().collect();
        catalog
    }

    #[test]
    fn the_profiles_payload_lists_each_issue() {
        let entry = issue(loc!["profiles", "balanced", "x", "targets", 0usize]);
        let parent = issue(loc!["profiles", "broken", "extends"]);
        let catalog = catalog([
            (("balanced".to_owned(), Some("x".to_owned())), entry.clone()),
            (("broken".to_owned(), None), parent.clone()),
        ]);
        let payload = profiles_payload(Map::new(), &catalog);
        assert_eq!(
            payload["profiles"],
            json!({"default": "balanced", "available": ["balanced"], "agents": {"balanced": []}, "issues": [
                {"profile": "balanced", "agent": "x", "loc": "profiles.balanced.x.targets.0", "msg": entry.msg},
                {"profile": "broken", "agent": null, "loc": "profiles.broken.extends", "msg": parent.msg},
            ]})
        );
    }

    #[test]
    fn the_profiles_payload_cuts_many_issues_to_fit_the_response_limit() {
        let catalog = catalog((0..500).map(|index| {
            let profile = format!("profile-{index}");
            let loc = loc!["profiles", profile.clone(), "agent", "targets", 0usize];
            ((profile, Some("agent".to_owned())), issue(loc))
        }));
        let mut payload = Map::new();
        payload.insert("agents".into(), json!([]));
        let payload = profiles_payload(payload, &catalog);
        let shown = payload["profiles"]["issues"].as_array().unwrap().len();
        assert!(shown > 0 && shown < 500, "{shown}");
        assert_eq!(payload["profiles"]["issues_omitted"], json!(500 - shown));
        // `list` renders with structured content, so that is the size that must fit.
        assert!(render_payload(&Value::Object(payload), None, true).is_ok());
    }

    #[test]
    fn the_profiles_payload_lists_the_sorted_agents_of_each_profile() {
        let mut catalog = catalog([]);
        for (name, agents) in [
            ("zeta", ["worker", "advise"]),
            ("alpha", ["review", "general"]),
        ] {
            let mapping = agents.map(|agent| (agent.to_owned(), sel(&["t1"], 0)));
            catalog
                .profiles
                .insert(name.to_owned(), mapping.into_iter().collect());
        }
        let payload = profiles_payload(Map::new(), &catalog);
        assert_eq!(
            payload["profiles"]["agents"],
            json!({"alpha": ["general", "review"], "balanced": [], "zeta": ["advise", "worker"]})
        );
    }

    #[test]
    fn the_agent_map_has_inherited_agents_and_no_dropped_entry() {
        let dir = tmp();
        let catalog = load_ok(
            dir.path(),
            "schema_version = 4\n\n[daemon]\ndefault_profile = \"b\"\n\n\
             [[targets]]\nid = \"t1\"\nbackend = \"codex\"\n\n\
             [profiles.b]\nworker = \"t1\"\n\n\
             [profiles.child]\nextends = \"b\"\nadvise = \"t1\"\nreview = \"missing\"\n",
        );
        let payload = profiles_payload(Map::new(), &catalog);
        assert_eq!(
            payload["profiles"]["agents"],
            json!({"b": ["worker"], "child": ["advise", "worker"]})
        );
    }

    #[test]
    fn the_agent_map_stays_when_the_issues_are_cut() {
        let catalog = catalog((0..500).map(|index| {
            let profile = format!("profile-{index}");
            let loc = loc!["profiles", profile.clone(), "extends"];
            ((profile, None), issue(loc))
        }));
        let profiles = &profiles_payload(Map::new(), &catalog)["profiles"];
        assert_eq!(profiles["agents"], json!({"balanced": []}));
        assert!(profiles["issues_omitted"].as_u64().unwrap() > 0);
    }

    #[test]
    fn the_oldest_recent_jobs_make_room_for_the_agent_map() {
        let catalog = catalog([]);
        let rows: Vec<Value> = (0..10)
            .map(|index| json!({"id": index, "session": "x".repeat(500)}))
            .collect();
        let mut payload = Map::new();
        payload.insert("active".into(), json!([{"id": "active"}]));
        payload.insert("recent".into(), Value::Array(rows.clone()));
        let payload = profiles_payload(payload, &catalog);
        assert_eq!(payload["profiles"]["agents"], json!({"balanced": []}));
        let recent = payload["recent"].as_array().unwrap();
        assert!(!recent.is_empty() && recent.len() < 10, "{}", recent.len());
        assert_eq!(recent[..], rows[..recent.len()]);
        assert_eq!(payload["active"], json!([{"id": "active"}]));
        assert!(render_payload(&Value::Object(payload), None, true).is_ok());
    }

    #[test]
    fn the_agent_map_that_does_not_fit_is_omitted() {
        let mut catalog = catalog([(
            ("broken".to_owned(), None),
            issue(loc!["profiles", "broken", "extends"]),
        )]);
        for index in 0..100 {
            let mapping = ["advise", "general", "review", "worker"]
                .map(|agent| (format!("{agent}-{index:03}-agent-name"), sel(&["t1"], 0)));
            catalog
                .profiles
                .insert(format!("p{index:03}"), mapping.into_iter().collect());
        }
        let payload = profiles_payload(Map::new(), &catalog);
        let profiles = &payload["profiles"];
        assert_eq!(profiles.get("agents"), None);
        assert_eq!(profiles["default"], "balanced");
        assert_eq!(profiles["available"].as_array().unwrap().len(), 101);
        assert_eq!(profiles["issues"].as_array().unwrap().len(), 1);
        assert!(render_payload(&Value::Object(payload), None, true).is_ok());
    }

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
