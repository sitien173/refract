//! Port of `server/src/refract/config/profile_issues.py`: a bad entry or a broken profile is recorded, not raised.
//!
//! An entry issue removes one agent from one profile. A profile issue removes a profile and each profile
//! that extends it. The loader keeps the rest.

use indexmap::{IndexMap, IndexSet};

use crate::config::inspection::{Scope, loc, make_issue};
use crate::config::models::{
    DEFAULT_STRATEGY, ProfileDeclaration, ProfileFile, ProfileIssues, TargetSelection,
};

/// Find the entry issues and the empty profiles of one file.
pub(crate) fn collect_issues(
    profiles: &IndexMap<String, ProfileFile>,
    target_ids: &IndexSet<String>,
    scope: Scope,
) -> ProfileIssues {
    let mut issues = ProfileIssues::new();
    for (profile_id, profile) in profiles {
        if profile.is_empty() {
            issues.insert(
                (profile_id.clone(), None),
                make_issue("empty_profile", loc!["profiles", profile_id], scope, None),
            );
        }
        for (agent, (code, at)) in &profile.entry_errors {
            let mut full = loc!["profiles", profile_id];
            full.extend(at.iter().cloned());
            issues.insert(
                (profile_id.clone(), Some(agent.clone())),
                make_issue(code, full, scope, None),
            );
        }
        for (agent, selection) in &profile.selections {
            let mut seen: IndexSet<&str> = IndexSet::new();
            for (index, target_id) in selection.targets.iter().enumerate() {
                let code = if !target_ids.contains(target_id) {
                    Some("unknown_target")
                } else if seen.contains(target_id.as_str()) {
                    Some("duplicate_selection_target")
                } else {
                    None
                };
                if let Some(code) = code {
                    let at = loc!["profiles", profile_id, agent, "targets", index];
                    issues.insert(
                        (profile_id.clone(), Some(agent.clone())),
                        make_issue(code, at, scope, None),
                    );
                    break;
                }
                seen.insert(target_id);
            }
        }
    }
    issues
}

/// Normalize each profile and leave out each entry that has an issue.
pub(crate) fn declarations(
    profiles: &IndexMap<String, ProfileFile>,
    issues: &ProfileIssues,
    default_strategy: &str,
) -> IndexMap<String, ProfileDeclaration> {
    profiles
        .iter()
        .map(|(profile_id, profile)| {
            let agents = profile
                .selections
                .iter()
                .filter(|(agent, _)| {
                    !issues.contains_key(&(profile_id.clone(), Some((*agent).clone())))
                })
                .map(|(agent, selection)| {
                    let strategy = selection.strategy.as_deref().unwrap_or(default_strategy);
                    let weights = selection
                        .weights
                        .iter()
                        .flatten()
                        .map(|(target, weight)| (target.clone(), *weight as u64))
                        .collect();
                    (
                        agent.clone(),
                        TargetSelection {
                            targets: selection.targets.clone(),
                            timeout_s: selection.timeout_s as u64,
                            reasoning: selection.reasoning.clone(),
                            strategy: if strategy.is_empty() {
                                DEFAULT_STRATEGY
                            } else {
                                strategy
                            }
                            .to_owned(),
                            weights,
                        },
                    )
                })
                .collect();
            (
                profile_id.clone(),
                ProfileDeclaration {
                    extends: profile.extends.clone(),
                    agents,
                },
            )
        })
        .collect()
}

/// The profile and each profile whose extends chain reaches it, in declaration order.
pub(crate) fn with_descendants(
    declared: &IndexMap<String, ProfileDeclaration>,
    root: &str,
) -> IndexSet<String> {
    let mut found: IndexSet<String> = IndexSet::new();
    found.insert(root.to_owned());
    let mut grown = true;
    while grown {
        grown = false;
        for (name, declaration) in declared {
            if !found.contains(name)
                && declaration
                    .extends
                    .as_ref()
                    .is_some_and(|parent| found.contains(parent))
            {
                found.insert(name.clone());
                grown = true;
            }
        }
    }
    found
}

fn entries(
    issues: &ProfileIssues,
    profile: Option<&str>,
) -> IndexMap<String, crate::config::inspection::ConfigIssue> {
    issues
        .iter()
        .filter(|((name, agent), _)| Some(name.as_str()) == profile && agent.is_some())
        .map(|((_, agent), issue)| (agent.clone().unwrap_or_default(), issue.clone()))
        .collect()
}

/// Give a child the entry issues of its parent, unless the child maps the agent again.
///
/// The caller has already removed each profile that is part of a cycle.
pub(crate) fn inherit_entry_issues(
    declared: &IndexMap<String, ProfileDeclaration>,
    own: &ProfileIssues,
    base: &ProfileIssues,
) -> ProfileIssues {
    type Entries = IndexMap<String, crate::config::inspection::ConfigIssue>;
    let mut done: IndexMap<String, Entries> = IndexMap::new();
    for start in declared.keys() {
        let mut path: Vec<String> = Vec::new();
        let mut name: Option<String> = Some(start.clone());
        while let Some(current) = &name {
            if !declared.contains_key(current)
                || done.contains_key(current)
                || path.contains(current)
            {
                break;
            }
            path.push(current.clone());
            let parent = declared[current].extends.clone();
            name = if parent.as_deref() == path.last().map(String::as_str) {
                None
            } else {
                parent
            };
        }
        for profile in path.iter().rev() {
            let declaration = &declared[profile];
            let parent = declaration.extends.as_deref();
            let inherited: Entries = match parent {
                Some(parent) if declared.contains_key(parent) && parent != profile => {
                    done.get(parent).cloned().unwrap_or_default()
                }
                _ => entries(base, parent),
            };
            let mut merged: Entries = inherited
                .into_iter()
                .filter(|(agent, _)| !declaration.agents.contains_key(agent))
                .collect();
            merged.extend(entries(own, Some(profile)));
            done.insert(profile.clone(), merged);
        }
    }
    done.into_iter()
        .flat_map(|(profile, found)| {
            found
                .into_iter()
                .map(move |(agent, issue)| ((profile.clone(), Some(agent)), issue))
        })
        .collect()
}

/// Translations of the cases of `server/tests/test_profile_issues.py`.
#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use crate::config::Config;
    use crate::config::inspection::loc_text;
    use crate::config::test_support::{load_err, load_ok, load_text, project_ok, sel, tmp};

    const HEAD: &str = "schema_version = 4\n\n[daemon]\ndefault_profile = \"b\"\n\n[[targets]]\nid = \"t1\"\nbackend = \"codex\"\n\n[[targets]]\nid = \"t2\"\nbackend = \"pi\"\n\n[profiles.b]\nworker = \"t1\"\nadvise = \"t2\"\n";

    fn load(dir: &std::path::Path, profiles: &str) -> Config {
        load_ok(dir, &format!("{HEAD}\n{profiles}"))
    }

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    fn profile_names(config: &Config) -> BTreeSet<String> {
        config.profiles.keys().cloned().collect()
    }

    fn agent_names(config: &Config, profile: &str) -> BTreeSet<String> {
        config.profiles[profile].keys().cloned().collect()
    }

    fn key(profile: &str, agent: Option<&str>) -> (String, Option<String>) {
        (profile.to_owned(), agent.map(str::to_owned))
    }

    fn only_advise(config: &Config, profile: &str) -> bool {
        config.profiles[profile].len() == 1
            && config.profiles[profile].get("advise") == Some(&sel(&["t1"], 0))
    }

    #[test]
    fn entry_issue_removes_only_that_entry() {
        let dir = tmp();
        let cases = [
            (
                "invalid-key",
                "Bad = \"t1\"",
                "Bad",
                "invalid_agent_name",
                "profiles.a.Bad",
            ),
            (
                "unknown-target",
                "x = \"zzz\"",
                "x",
                "unknown_target",
                "profiles.a.x.targets.0",
            ),
            (
                "duplicate-target",
                "x = [\"t1\", \"t1\"]",
                "x",
                "duplicate_selection_target",
                "profiles.a.x.targets.1",
            ),
            (
                "bad-timeout",
                "x = { targets = [\"t1\"], timeout_s = -1 }",
                "x",
                "greater_than_equal",
                "profiles.a.x.timeout_s",
            ),
            (
                "bad-reasoning-case",
                "x = { targets = [\"t1\"], reasoning = \"HIGH\" }",
                "x",
                "invalid_reasoning",
                "profiles.a.x.reasoning",
            ),
            (
                "bad-reasoning-unknown",
                "x = { targets = [\"t1\"], reasoning = \"turbo\" }",
                "x",
                "invalid_reasoning",
                "profiles.a.x.reasoning",
            ),
            (
                "bad-reasoning-whitespace",
                "x = { targets = [\"t1\"], reasoning = \" high \" }",
                "x",
                "invalid_reasoning",
                "profiles.a.x.reasoning",
            ),
            (
                "bad-reasoning-type",
                "x = { targets = [\"t1\"], reasoning = 5 }",
                "x",
                "string_type",
                "profiles.a.x.reasoning",
            ),
            (
                "bad-strategy-unknown",
                "x = { targets = [\"t1\"], strategy = \"random\" }",
                "x",
                "invalid_strategy",
                "profiles.a.x.strategy",
            ),
            (
                "bad-strategy-empty",
                "x = { targets = [\"t1\"], strategy = \"\" }",
                "x",
                "invalid_strategy",
                "profiles.a.x.strategy",
            ),
            (
                "bad-strategy-case",
                "x = { targets = [\"t1\"], strategy = \"ROUND-ROBIN\" }",
                "x",
                "invalid_strategy",
                "profiles.a.x.strategy",
            ),
            (
                "bad-strategy-type",
                "x = { targets = [\"t1\"], strategy = 5 }",
                "x",
                "string_type",
                "profiles.a.x.strategy",
            ),
            ("bad-shape", "x = 5", "x", "model_type", "profiles.a.x"),
        ];
        for (name, entry, agent, code, loc) in cases {
            let config = load(
                dir.path(),
                &format!("[profiles.a]\nadvise = \"t1\"\n{entry}\n"),
            );
            let issue = &config.profile_issues[&key("a", Some(agent))];
            assert_eq!(
                (issue.code.as_str(), loc_text(&issue.loc)),
                (code, loc.to_owned()),
                "{name}"
            );
            assert_eq!(
                config.profile_issues.keys().cloned().collect::<Vec<_>>(),
                vec![key("a", Some(agent))],
                "{name}"
            );
            assert!(only_advise(&config, "a"), "{name}");
            assert_eq!(
                agent_names(&config, "b"),
                set(&["worker", "advise"]),
                "{name}"
            );
        }
    }

    #[test]
    fn invalid_weights_drop_only_that_entry() {
        let dir = tmp();
        let invalid = (
            "invalid_weight",
            "Profile agent has invalid weights",
            "Use an integer of at least 1 for each target weight.",
        );
        let mismatch = (
            "weights_strategy_mismatch",
            "Profile agent weights require the weighted strategy",
            "Set strategy to weighted or remove weights.",
        );
        let cases = [
            (
                "zero",
                "strategy = \"weighted\", weights = { t1 = 0 }",
                invalid,
            ),
            (
                "negative",
                "strategy = \"weighted\", weights = { t1 = -1 }",
                invalid,
            ),
            (
                "bool",
                "strategy = \"weighted\", weights = { t1 = true }",
                invalid,
            ),
            (
                "float",
                "strategy = \"weighted\", weights = { t1 = 1.0 }",
                invalid,
            ),
            (
                "string",
                "strategy = \"weighted\", weights = { t1 = \"1\" }",
                invalid,
            ),
            (
                "unselected",
                "strategy = \"weighted\", weights = { t2 = 3 }",
                (
                    "unknown_weight_target",
                    "Profile agent weights reference an unselected target",
                    "Use only target identifiers listed in targets.",
                ),
            ),
            (
                "round-robin",
                "strategy = \"round-robin\", weights = { t1 = 3 }",
                mismatch,
            ),
            ("default", "weights = {}", mismatch),
        ];
        for (name, settings, (code, message, hint)) in cases {
            let config = load(
                dir.path(),
                &format!(
                    "[profiles.a]\nadvise = \"t1\"\nx = {{ targets = [\"t1\"], {settings} }}\n"
                ),
            );
            assert_eq!(
                config.profile_issues.keys().cloned().collect::<Vec<_>>(),
                vec![key("a", Some("x"))],
                "{name}"
            );
            let issue = &config.profile_issues[&key("a", Some("x"))];
            assert_eq!(issue.code, code, "{name}");
            assert_eq!(loc_text(&issue.loc), "profiles.a.x.weights", "{name}");
            assert_eq!(
                (issue.msg.as_str(), issue.hint.as_str()),
                (message, hint),
                "{name}"
            );
            assert!(only_advise(&config, "a"), "{name}");
            assert_eq!(
                agent_names(&config, "b"),
                set(&["worker", "advise"]),
                "{name}"
            );
        }
    }

    #[test]
    fn invalid_reasoning_entry_produces_fixed_message_and_keeps_other_entries() {
        let dir = tmp();
        for raw in ["\"HIGH\"", "\"turbo\"", "\" high \""] {
            let config = load(
                dir.path(),
                &format!(
                    "[profiles.a]\nadvise = \"t1\"\nreview = {{ targets = [\"t1\"], reasoning = {raw} }}\n"
                ),
            );
            assert_eq!(
                config.profile_issues.keys().cloned().collect::<Vec<_>>(),
                vec![key("a", Some("review"))]
            );
            let issue = &config.profile_issues[&key("a", Some("review"))];
            assert_eq!(issue.code, "invalid_reasoning");
            assert_eq!(loc_text(&issue.loc), "profiles.a.review.reasoning");
            assert_eq!(issue.msg, "Profile agent has invalid reasoning");
            assert!(!issue.msg.contains(raw.trim_matches('"')));
            assert!(only_advise(&config, "a"));
        }
    }

    #[test]
    fn non_string_reasoning_entry_reports_reasoning_message() {
        let dir = tmp();
        for raw in ["5", "true"] {
            let config = load(
                dir.path(),
                &format!(
                    "[profiles.a]\nadvise = \"t1\"\nreview = {{ targets = [\"t1\"], reasoning = {raw} }}\n"
                ),
            );
            let issue = &config.profile_issues[&key("a", Some("review"))];
            assert_eq!(issue.code, "string_type");
            assert_eq!(loc_text(&issue.loc), "profiles.a.review.reasoning");
            assert_eq!(issue.msg, "Profile agent reasoning must be a string");
            assert!(only_advise(&config, "a"));
        }
    }

    #[test]
    fn invalid_strategy_entry_produces_fixed_message_and_keeps_other_entries() {
        let dir = tmp();
        for raw in ["\"random\"", "\"\"", "\"ROUND-ROBIN\"", "\" round-robin \""] {
            let config = load(
                dir.path(),
                &format!(
                    "[profiles.a]\nadvise = \"t1\"\nreview = {{ targets = [\"t1\"], strategy = {raw} }}\n"
                ),
            );
            assert_eq!(
                config.profile_issues.keys().cloned().collect::<Vec<_>>(),
                vec![key("a", Some("review"))]
            );
            let issue = &config.profile_issues[&key("a", Some("review"))];
            assert_eq!(issue.code, "invalid_strategy");
            assert_eq!(loc_text(&issue.loc), "profiles.a.review.strategy");
            assert_eq!(issue.msg, "Profile agent has invalid strategy");
            for strategy in [
                "quota-first",
                "round-robin",
                "quota-balanced",
                "weighted",
                "least-active",
            ] {
                assert!(issue.hint.contains(strategy), "{}", issue.hint);
            }
            let value = raw.trim_matches('"');
            if !value.is_empty() {
                assert!(!issue.msg.contains(value));
            }
            assert!(only_advise(&config, "a"));
        }
    }

    #[test]
    fn non_string_strategy_entry_reports_strategy_message() {
        let dir = tmp();
        for raw in ["5", "true"] {
            let config = load(
                dir.path(),
                &format!(
                    "[profiles.a]\nadvise = \"t1\"\nreview = {{ targets = [\"t1\"], strategy = {raw} }}\n"
                ),
            );
            let issue = &config.profile_issues[&key("a", Some("review"))];
            assert_eq!(issue.code, "string_type");
            assert_eq!(loc_text(&issue.loc), "profiles.a.review.strategy");
            assert_eq!(issue.msg, "Profile agent strategy must be a string");
            assert!(only_advise(&config, "a"));
        }
    }

    fn whole_profile_issues(config: &Config) -> BTreeSet<String> {
        config
            .profile_issues
            .keys()
            .filter(|(_, agent)| agent.is_none())
            .map(|(name, _)| name.clone())
            .collect()
    }

    #[test]
    fn cycle_removes_only_the_profiles_in_it() {
        let dir = tmp();
        let config = load(
            dir.path(),
            "[profiles.a]\nextends = \"c\"\n\n[profiles.c]\nextends = \"a\"\n\n[profiles.x]\nextends = \"a\"\n\n[profiles.ok]\nadvise = \"t1\"\n",
        );
        assert_eq!(profile_names(&config), set(&["b", "ok"]));
        assert_eq!(whole_profile_issues(&config), set(&["a", "c", "x"]));
    }

    #[test]
    fn unknown_parent_removes_the_chain_below_it() {
        let dir = tmp();
        let config = load(
            dir.path(),
            "[profiles.a]\nextends = \"nope\"\n\n[profiles.x]\nextends = \"a\"\nadvise = \"t1\"\n",
        );
        assert_eq!(profile_names(&config), set(&["b"]));
        assert_eq!(
            config.profile_issues[&key("x", None)],
            config.profile_issues[&key("a", None)]
        );
        assert_eq!(
            loc_text(&config.profile_issues[&key("a", None)].loc),
            "profiles.a.extends"
        );
    }

    #[test]
    fn empty_profile_removes_it_and_each_child() {
        let dir = tmp();
        let config = load(
            dir.path(),
            "[profiles.a]\n\n[profiles.x]\nextends = \"a\"\nadvise = \"t1\"\n",
        );
        assert_eq!(profile_names(&config), set(&["b"]));
        assert_eq!(config.profile_issues[&key("a", None)].code, "empty_profile");
        assert_eq!(
            loc_text(&config.profile_issues[&key("x", None)].loc),
            "profiles.a"
        );
    }

    #[test]
    fn child_inherits_the_parent_entry_issue_with_the_parent_loc() {
        let dir = tmp();
        let config = load(
            dir.path(),
            "[profiles.a]\nadvise = \"t1\"\nx = \"zzz\"\n\n[profiles.c]\nextends = \"a\"\n",
        );
        assert_eq!(
            config.profile_issues[&key("c", Some("x"))],
            config.profile_issues[&key("a", Some("x"))]
        );
        assert!(
            loc_text(&config.profile_issues[&key("c", Some("x"))].loc).starts_with("profiles.a.x")
        );
        assert_eq!(agent_names(&config, "c"), set(&["advise"]));
    }

    #[test]
    fn child_that_maps_the_agent_again_uses_its_own_entry() {
        let dir = tmp();
        let config = load(
            dir.path(),
            "[profiles.a]\nadvise = \"t1\"\nx = \"zzz\"\n\n[profiles.c]\nextends = \"a\"\nx = \"t2\"\n",
        );
        assert!(!config.profile_issues.contains_key(&key("c", Some("x"))));
        assert_eq!(config.profiles["c"]["x"], sel(&["t2"], 0));
    }

    #[test]
    fn child_entry_issue_hides_the_parent_route() {
        let dir = tmp();
        let config = load(
            dir.path(),
            "[profiles.c]\nextends = \"b\"\nadvise = \"zzz\"\n\n[profiles.d]\nextends = \"c\"\n",
        );
        assert_eq!(agent_names(&config, "c"), set(&["worker"]));
        assert_eq!(agent_names(&config, "d"), set(&["worker"]));
        let issues: BTreeSet<(String, Option<String>)> =
            config.profile_issues.keys().cloned().collect();
        assert_eq!(
            issues,
            [key("c", Some("advise")), key("d", Some("advise"))]
                .into_iter()
                .collect()
        );
    }

    #[test]
    fn clean_config_has_no_profile_issues() {
        let dir = tmp();
        assert!(load(dir.path(), "").profile_issues.is_empty());
    }

    #[test]
    fn whole_config_errors_still_fail_the_load() {
        let dir = tmp();
        let cases = [
            (
                "default-profile",
                HEAD.replace("default_profile = \"b\"", "default_profile = \"zzz\""),
                "unknown_default_profile",
            ),
            ("toml-syntax", format!("{HEAD}[[["), "toml_syntax"),
            (
                "schema-version",
                HEAD.replace("schema_version = 4", "schema_version = 3"),
                "literal_error",
            ),
            (
                "daemon-section",
                HEAD.replace("default_profile = \"b\"", "default_profile = 5"),
                "string_type",
            ),
            (
                "duplicate-target",
                HEAD.replace("[[targets]]\nid = \"t2\"", "[[targets]]\nid = \"t1\""),
                "duplicate_target",
            ),
            (
                "targets-section",
                HEAD.replace("backend = \"pi\"", "backend = \"nope\""),
                "literal_error",
            ),
        ];
        for (name, text, code) in cases {
            let error = load_err(dir.path(), &text);
            assert!(
                error.issues.iter().any(|issue| issue.code == code),
                "{name}: {:?}",
                error.issues
            );
        }
    }

    #[test]
    fn default_profile_with_a_profile_issue_still_loads() {
        let dir = tmp();
        let text = format!("{HEAD}\n[profiles.a]\nextends = \"nope\"\n")
            .replace("default_profile = \"b\"", "default_profile = \"a\"");
        let config = load_text(dir.path(), &text).unwrap();
        assert!(!config.profiles.contains_key("a"));
        assert!(config.profile_issues.contains_key(&key("a", None)));
    }

    #[test]
    fn project_entry_issue_leaves_base_profiles_alone() {
        let dir = tmp();
        let base = load(dir.path(), "[profiles.keep]\nadvise = \"t1\"\n");
        let merged = project_ok(
            dir.path(),
            &base,
            "[profiles.p]\nadvise = \"t1\"\nBad = \"t1\"\n",
        );
        assert_eq!(merged.profiles["keep"], base.profiles["keep"]);
        assert!(only_advise(&merged, "p"));
        assert_eq!(
            loc_text(&merged.profile_issues[&key("p", Some("Bad"))].loc),
            "profiles.p.Bad"
        );
        assert!(base.profile_issues.is_empty());
    }

    #[test]
    fn broken_project_profile_hides_the_base_profile_of_the_same_name() {
        let dir = tmp();
        let base = load(dir.path(), "");
        let merged = project_ok(dir.path(), &base, "[profiles.b]\nextends = \"nope\"\n");
        assert!(!merged.profiles.contains_key("b"));
        assert_eq!(
            loc_text(&merged.profile_issues[&key("b", None)].loc),
            "profiles.b.extends"
        );
    }

    #[test]
    fn project_cycle_removes_only_the_cycle() {
        let dir = tmp();
        let base = load(dir.path(), "");
        let merged = project_ok(
            dir.path(),
            &base,
            "[profiles.a]\nextends = \"c\"\n\n[profiles.c]\nextends = \"a\"\n",
        );
        assert_eq!(profile_names(&merged), set(&["b"]));
        assert_eq!(whole_profile_issues(&merged), set(&["a", "c"]));
    }

    #[test]
    fn project_child_inherits_the_base_entry_issue() {
        let dir = tmp();
        let base = load_ok(
            dir.path(),
            &format!("{HEAD}\n[profiles.keep]\nadvise = \"t1\"\nx = \"zzz\"\n"),
        );
        let merged = project_ok(dir.path(), &base, "[profiles.p]\nextends = \"keep\"\n");
        assert_eq!(
            merged.profile_issues[&key("p", Some("x"))],
            base.profile_issues[&key("keep", Some("x"))]
        );
        assert_eq!(agent_names(&merged, "p"), set(&["advise"]));
    }

    #[test]
    fn project_child_of_a_broken_base_profile_gets_its_issue() {
        let dir = tmp();
        let base = load(dir.path(), "[profiles.a]\nextends = \"nope\"\n");
        let merged = project_ok(
            dir.path(),
            &base,
            "[profiles.p]\nextends = \"a\"\nadvise = \"t1\"\n",
        );
        assert!(!merged.profiles.contains_key("p"));
        assert_eq!(
            merged.profile_issues[&key("p", None)],
            base.profile_issues[&key("a", None)]
        );
    }
}
