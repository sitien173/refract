//! Port of `server/src/refract/runner/planning.py`: the immutable target plan of one submitted job.

use std::fmt;

use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::config::inspection::ConfigError;
use crate::config::models::{DEFAULT_STRATEGY, ROUTE_STRATEGIES, is_valid_agent_name};
use crate::config::{Config, RetryPolicy, TargetConfig, TargetSelection, validate_target_args};

/// The failure of plan parsing or routing. The variants are the Python exceptions, which all derive from
/// `ValueError`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanError {
    /// A plain `ValueError`.
    Invalid(String),
    /// `AgentUnroutedError`: the selected profile maps no targets for the agent.
    Unrouted(String),
    /// `PlanConfigError`: a config problem that blocks routing. The message names the loc.
    Config {
        message: String,
        next_action: String,
    },
    /// `ConfigurationLoadError`.
    Load(ConfigError),
}

impl PlanError {
    fn invalid(message: impl Into<String>) -> Self {
        PlanError::Invalid(message.into())
    }
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlanError::Invalid(message) | PlanError::Unrouted(message) => f.write_str(message),
            PlanError::Config { message, .. } => f.write_str(message),
            PlanError::Load(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for PlanError {}

impl From<ConfigError> for PlanError {
    fn from(error: ConfigError) -> Self {
        PlanError::Load(error)
    }
}

/// The plan of one job: the profile, the agent, its target selection, and the targets in profile order.
#[derive(Clone, Debug, PartialEq)]
pub struct ExecutionPlan {
    pub profile: String,
    pub agent: String,
    pub selection: TargetSelection,
    pub targets: Vec<TargetConfig>,
    pub environment_targets: Vec<String>,
    pub review_of: Vec<String>,
    pub excluded_targets: Vec<String>,
    pub model_overrides: IndexMap<String, String>,
}

impl ExecutionPlan {
    /// A plan without review, exclusion, or model metadata.
    pub fn new(
        profile: impl Into<String>,
        agent: impl Into<String>,
        selection: TargetSelection,
        targets: Vec<TargetConfig>,
        environment_targets: Vec<String>,
    ) -> Self {
        Self {
            profile: profile.into(),
            agent: agent.into(),
            selection,
            targets,
            environment_targets,
            review_of: Vec::new(),
            excluded_targets: Vec::new(),
            model_overrides: IndexMap::new(),
        }
    }

    /// The target with the ID. The ID comes from the selection of the plan, so it exists.
    pub fn target(&self, target_id: &str) -> &TargetConfig {
        self.targets
            .iter()
            .find(|target| target.id == target_id)
            .unwrap_or_else(|| panic!("plan has no target {target_id}"))
    }
}

// Python json.dumps output.

fn write_string(text: &str, ascii: bool, out: &mut String) {
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c if ascii && (c as u32) > 0x7e => {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

struct Style {
    ascii: bool,
    sort_keys: bool,
    item: &'static str,
    key: &'static str,
}

fn write_value(value: &Value, style: &Style, out: &mut String) {
    match value {
        Value::String(text) => write_string(text, style.ascii, out),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(style.item);
                }
                write_value(item, style, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            if style.sort_keys {
                entries.sort_by(|left, right| left.0.cmp(right.0));
            }
            for (index, (name, item)) in entries.into_iter().enumerate() {
                if index > 0 {
                    out.push_str(style.item);
                }
                write_string(name, style.ascii, out);
                out.push_str(style.key);
                write_value(item, style, out);
            }
            out.push('}');
        }
        other => out.push_str(&other.to_string()),
    }
}

/// Python `json.dumps(value, ensure_ascii=False)`: the separators are `", "` and `": "`.
pub fn dumps_unicode(value: &Value) -> String {
    let mut out = String::new();
    let style = Style {
        ascii: false,
        sort_keys: false,
        item: ", ",
        key: ": ",
    };
    write_value(value, &style, &mut out);
    out
}

/// Python `json.dumps(value, sort_keys=True, separators=(",", ":"))`.
fn dumps_compact_sorted(value: &Value) -> String {
    let mut out = String::new();
    let style = Style {
        ascii: true,
        sort_keys: true,
        item: ",",
        key: ":",
    };
    write_value(value, &style, &mut out);
    out
}

fn target_identity_data(target: &TargetConfig) -> Map<String, Value> {
    let mut data = Map::new();
    data.insert("id".into(), json!(target.id));
    data.insert("backend".into(), json!(target.backend));
    data.insert("model".into(), json!(target.model));
    data.insert("backend_profile".into(), json!(target.backend_profile));
    data.insert("reasoning".into(), json!(target.reasoning));
    data.insert("system_prompt".into(), json!(target.system_prompt));
    data.insert("args".into(), json!(target.args));
    data.insert("max_concurrency".into(), json!(target.max_concurrency));
    data
}

fn target_data(target: &TargetConfig) -> Value {
    let mut value = target_identity_data(target);
    if target.retry != RetryPolicy::default() {
        value.insert(
            "retry".into(),
            json!({
                "attempts": target.retry.attempts,
                "codes": target.retry.codes,
                "patterns": target.retry.patterns,
            }),
        );
    }
    Value::Object(value)
}

fn selection_data(selection: &TargetSelection) -> Value {
    let mut value = Map::new();
    value.insert("targets".into(), json!(selection.targets));
    value.insert("timeout_s".into(), json!(selection.timeout_s));
    value.insert("reasoning".into(), json!(selection.reasoning));
    value.insert("strategy".into(), json!(selection.strategy));
    if !selection.weights.is_empty() {
        let weights: Map<String, Value> = selection
            .weights
            .iter()
            .map(|(target, weight)| (target.clone(), json!(weight)))
            .collect();
        value.insert("weights".into(), Value::Object(weights));
    }
    Value::Object(value)
}

/// The JSON of a plan, as the `jobs.plan_json` column stores it.
pub fn execution_plan_data(plan: &ExecutionPlan) -> Value {
    let mut data = Map::new();
    data.insert("profile".into(), json!(plan.profile));
    data.insert("agent".into(), json!(plan.agent));
    data.insert("selection".into(), selection_data(&plan.selection));
    data.insert(
        "targets".into(),
        Value::Array(plan.targets.iter().map(target_data).collect()),
    );
    if !plan.environment_targets.is_empty() {
        data.insert(
            "environment_targets".into(),
            json!(plan.environment_targets),
        );
    }
    if !plan.review_of.is_empty() {
        data.insert("review_of".into(), json!(plan.review_of));
        data.insert("excluded_targets".into(), json!(plan.excluded_targets));
    }
    if !plan.model_overrides.is_empty() {
        let overrides: Map<String, Value> = plan
            .model_overrides
            .iter()
            .map(|(target, model)| (target.clone(), json!(model)))
            .collect();
        data.insert("model_overrides".into(), Value::Object(overrides));
    }
    Value::Object(data)
}

/// A JSON integer that is not a boolean and is not negative.
fn non_negative(value: &Value) -> Option<u64> {
    match value {
        Value::Number(number) => number.as_u64(),
        _ => None,
    }
}

fn is_text(value: &Value) -> bool {
    value.is_string()
}

fn non_empty_text(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.is_empty())
}

fn parse_selection(value: &Value) -> Result<TargetSelection, PlanError> {
    let Value::Object(map) = value else {
        return Err(PlanError::invalid(
            "Execution plan selection must be a mapping",
        ));
    };
    let empty = Value::Array(Vec::new());
    let Value::Array(raw_targets) = map.get("targets").unwrap_or(&empty) else {
        return Err(PlanError::invalid(
            "Execution plan selection targets must be a list",
        ));
    };
    let mut target_ids = Vec::new();
    for item in raw_targets {
        match non_empty_text(item) {
            Some(text) => target_ids.push(text.to_owned()),
            None => {
                return Err(PlanError::invalid(
                    "Execution plan target identifiers must be strings",
                ));
            }
        }
    }
    let invalid = || PlanError::invalid("Execution plan has an invalid target selection");
    let timeout_s = non_negative(map.get("timeout_s").unwrap_or(&json!(0))).ok_or_else(invalid)?;
    let reasoning_value = map.get("reasoning").cloned().unwrap_or_else(|| json!(""));
    let strategy_value = map
        .get("strategy")
        .cloned()
        .unwrap_or_else(|| json!(DEFAULT_STRATEGY));
    let weights_value = map.get("weights").cloned().unwrap_or_else(|| json!({}));
    let mut seen = std::collections::HashSet::new();
    let unique = target_ids.iter().all(|id| seen.insert(id.clone()));
    let strategy = strategy_value.as_str().map(str::to_owned);
    let reasoning = reasoning_value.as_str().map(str::to_owned);
    let (Some(strategy), Some(reasoning), Value::Object(weights_map)) =
        (strategy, reasoning, &weights_value)
    else {
        return Err(invalid());
    };
    if target_ids.is_empty() || !unique || !ROUTE_STRATEGIES.contains(&strategy.as_str()) {
        return Err(invalid());
    }
    let mut weights = Vec::new();
    for (target_id, weight) in weights_map {
        match weight.as_u64() {
            Some(weight) if weight >= 1 => weights.push((target_id.clone(), weight)),
            _ => return Err(invalid()),
        }
    }
    // Pinning and filtering can remove targets after config validation.
    Ok(TargetSelection {
        targets: target_ids,
        timeout_s,
        reasoning,
        strategy,
        weights,
    })
}

fn parse_retry(raw: Option<&Value>) -> Result<RetryPolicy, PlanError> {
    let invalid = || PlanError::invalid("Execution plan target has invalid retry settings");
    let raw = match raw {
        None | Some(Value::Null) => return Ok(RetryPolicy::default()),
        Some(raw) => raw,
    };
    let Value::Object(map) = raw else {
        return Err(invalid());
    };
    if map
        .keys()
        .any(|key| !matches!(key.as_str(), "attempts" | "codes" | "patterns"))
    {
        return Err(invalid());
    }
    let attempts = non_negative(map.get("attempts").unwrap_or(&json!(0))).ok_or_else(invalid)?;
    let empty = Value::Array(Vec::new());
    let (Value::Array(codes), Value::Array(patterns)) = (
        map.get("codes").unwrap_or(&empty),
        map.get("patterns").unwrap_or(&empty),
    ) else {
        return Err(invalid());
    };
    let strings = |items: &Vec<Value>| -> Result<Vec<String>, PlanError> {
        items
            .iter()
            .map(|item| non_empty_text(item).map(str::to_owned).ok_or_else(invalid))
            .collect()
    };
    let codes = strings(codes)?;
    let patterns = strings(patterns)?;
    Ok(RetryPolicy {
        attempts,
        codes,
        patterns,
    })
}

/// Python truthiness of a JSON value.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|value| value != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

fn parse_target(value: &Value) -> Option<TargetConfig> {
    let Value::Object(map) = value else {
        return None;
    };
    let target_id = non_empty_text(map.get("id")?)?;
    let backend = map.get("backend")?.as_str()?;
    let empty = Value::Array(Vec::new());
    let Value::Array(raw_args) = map.get("args").unwrap_or(&empty) else {
        return None;
    };
    let args: Vec<String> = raw_args
        .iter()
        .map(|item| item.as_str().map(str::to_owned))
        .collect::<Option<_>>()?;
    let max_concurrency = map.get("max_concurrency").unwrap_or(&json!(1)).as_u64()?;
    // Plans stored before isolated and read_only were removed must not run without the restrictions they requested.
    if truthy(map.get("isolated")) || truthy(map.get("read_only")) {
        return None;
    }
    let text = |key: &str| -> Option<String> {
        match map.get(key) {
            None => Some(String::new()),
            Some(item) if is_text(item) => item.as_str().map(str::to_owned),
            Some(_) => None,
        }
    };
    let (model, backend_profile, reasoning, system_prompt) = (
        text("model")?,
        text("backend_profile")?,
        text("reasoning")?,
        text("system_prompt")?,
    );
    let retry = parse_retry(map.get("retry")).ok()?;
    if !matches!(backend, "agy" | "codex" | "pi" | "claude") || max_concurrency < 1 {
        return None;
    }
    validate_target_args(target_id, backend, &args).ok()?;
    let mut target = TargetConfig::new(target_id, backend);
    target.model = model;
    target.backend_profile = backend_profile;
    target.reasoning = reasoning;
    target.system_prompt = system_prompt;
    target.args = args;
    target.max_concurrency = max_concurrency;
    target.retry = retry;
    Some(target)
}

fn parse_targets(raw: Option<&Value>) -> Result<Vec<TargetConfig>, PlanError> {
    let Some(Value::Array(items)) = raw else {
        return Err(PlanError::invalid("Execution plan targets must be a list"));
    };
    let mut targets: Vec<TargetConfig> = Vec::new();
    for value in items {
        if !value.is_object() {
            return Err(PlanError::invalid(
                "Execution plan targets must contain mappings",
            ));
        }
        targets.push(
            parse_target(value)
                .ok_or_else(|| PlanError::invalid("Execution plan has an invalid target"))?,
        );
    }
    let mut seen = std::collections::HashSet::new();
    if !targets.iter().all(|target| seen.insert(target.id.clone())) {
        return Err(PlanError::invalid(
            "Execution plan target identifiers must be unique",
        ));
    }
    Ok(targets)
}

fn parse_unique_strings(value: Option<&Value>, label: &str) -> Result<Vec<String>, PlanError> {
    let invalid = || PlanError::invalid(format!("Execution plan has invalid {label}"));
    let empty = Value::Array(Vec::new());
    let Value::Array(items) = value.unwrap_or(&empty) else {
        return Err(invalid());
    };
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for item in items {
        let text = non_empty_text(item).ok_or_else(invalid)?;
        if !seen.insert(text) {
            return Err(invalid());
        }
        out.push(text.to_owned());
    }
    Ok(out)
}

fn parse_model_overrides(
    value: Option<&Value>,
    target_ids: &std::collections::HashSet<String>,
) -> Result<IndexMap<String, String>, PlanError> {
    let invalid = || PlanError::invalid("Execution plan has invalid model_overrides metadata");
    let value = match value {
        None | Some(Value::Null) => return Ok(IndexMap::new()),
        Some(value) => value,
    };
    let Value::Object(map) = value else {
        return Err(invalid());
    };
    let mut overrides = IndexMap::new();
    for (key, item) in map {
        let text = non_empty_text(item).ok_or_else(invalid)?;
        if key.is_empty() || !target_ids.contains(key) {
            return Err(invalid());
        }
        overrides.insert(key.clone(), text.to_owned());
    }
    Ok(overrides)
}

/// Read a plan from its JSON. A failure is a `ValueError` of Python.
pub fn parse_execution_plan(data: &Value) -> Result<ExecutionPlan, PlanError> {
    let Value::Object(map) = data else {
        return Err(PlanError::invalid("Execution plan must be a mapping"));
    };
    let Some(raw_selection) = map.get("selection") else {
        return Err(PlanError::invalid(
            "Execution plan requires one agent selection",
        ));
    };
    let agent = match map.get("agent") {
        None => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => crate::store::repr_value(other),
    };
    if !is_valid_agent_name(&agent) {
        return Err(PlanError::invalid(format!(
            "Unknown agent {}",
            crate::store::repr_str(&agent)
        )));
    }
    let selection = parse_selection(raw_selection)?;
    let targets = parse_targets(map.get("targets"))?;
    let target_ids: std::collections::HashSet<String> =
        targets.iter().map(|target| target.id.clone()).collect();
    if selection.targets.iter().any(|id| !target_ids.contains(id)) {
        return Err(PlanError::invalid(
            "Execution plan references unknown targets",
        ));
    }
    let invalid_environment =
        || PlanError::invalid("Execution plan has invalid environment metadata");
    let empty = Value::Array(Vec::new());
    let Value::Array(raw_environment) = map.get("environment_targets").unwrap_or(&empty) else {
        return Err(invalid_environment());
    };
    let mut environment_targets: Vec<String> = Vec::new();
    for item in raw_environment {
        let text = non_empty_text(item).ok_or_else(invalid_environment)?;
        if environment_targets.iter().any(|seen| seen == text) || !target_ids.contains(text) {
            return Err(invalid_environment());
        }
        environment_targets.push(text.to_owned());
    }
    let review_of = parse_unique_strings(map.get("review_of"), "review_of metadata")?;
    let excluded_targets =
        parse_unique_strings(map.get("excluded_targets"), "excluded_targets metadata")?;
    let model_overrides = parse_model_overrides(map.get("model_overrides"), &target_ids)?;
    let profile = match map.get("profile") {
        None => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => crate::store::repr_value(other),
    };
    Ok(ExecutionPlan {
        profile,
        agent,
        selection,
        targets,
        environment_targets,
        review_of,
        excluded_targets,
        model_overrides,
    })
}

const PROFILE_ACTION: &str = "Fix the config entry named in loc.";

fn profile_error(config: &Config, profile: &str, agent: Option<&str>) -> Option<PlanError> {
    let issue = config
        .profile_issues
        .get(&(profile.to_owned(), agent.map(str::to_owned)))?;
    let loc = crate::config::inspection::loc_text(&issue.loc);
    Some(PlanError::Config {
        message: format!("{} loc={loc}", issue.msg),
        next_action: PROFILE_ACTION.to_owned(),
    })
}

/// Route the agent through its entry in the profile.
pub fn resolve_execution_plan(
    agent: &str,
    config: &Config,
    profile: &str,
) -> Result<ExecutionPlan, PlanError> {
    let mapping = config.profiles.get(profile);
    if let Some(error) = profile_error(config, profile, None) {
        return Err(error);
    }
    let Some(mapping) = mapping else {
        return Err(PlanError::invalid(format!("Unknown profile: {profile}")));
    };
    if let Some(error) = profile_error(config, profile, Some(agent)) {
        return Err(error);
    }
    let Some(selection) = mapping.get(agent) else {
        return Err(PlanError::Unrouted(format!(
            "Profile {} does not map agent {}",
            crate::store::repr_str(profile),
            crate::store::repr_str(agent)
        )));
    };
    let targets: Vec<TargetConfig> = selection
        .targets
        .iter()
        .filter_map(|value| config.targets.iter().find(|target| &target.id == value))
        .cloned()
        .collect();
    let environment = targets
        .iter()
        .filter(|target| !target.env.is_empty())
        .map(|target| target.id.clone())
        .collect();
    Ok(ExecutionPlan::new(
        profile,
        agent,
        selection.clone(),
        targets,
        environment,
    ))
}

/// The key of the sessions of a target. Removed fields keep their former defaults, so existing keys stay stable.
pub fn target_execution_key(target: &TargetConfig) -> String {
    let mut identity = target_identity_data(target);
    identity.insert("isolated".into(), json!(false));
    identity.insert("read_only".into(), json!(false));
    let encoded = dumps_compact_sorted(&Value::Object(identity));
    let digest = Sha256::digest(encoded.as_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{}:{}", target.id, &hex[..16])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::inspection::{LocSeg, Scope, make_issue};
    use crate::config::load_config_at;

    fn primary() -> TargetConfig {
        TargetConfig::new("primary", "codex")
    }

    /// The default catalog of the Python tests: one codex target for the agents of the profile balanced.
    fn catalog() -> Config {
        let mut config = Config::new(std::env::temp_dir().join("refract-planning-tests"));
        config.default_profile = "balanced".to_owned();
        config.targets = vec![primary()];
        let selection = TargetSelection::new(vec!["primary".to_owned()]);
        let agents: IndexMap<String, TargetSelection> = ["worker", "review", "advise", "general"]
            .into_iter()
            .map(|name| (name.to_owned(), selection.clone()))
            .collect();
        config.profiles = IndexMap::from([("balanced".to_owned(), agents)]);
        config
    }

    fn plan_of(agent: &str) -> ExecutionPlan {
        resolve_execution_plan(agent, &catalog(), "balanced").unwrap()
    }

    fn data_of(agent: &str) -> Value {
        execution_plan_data(&plan_of(agent))
    }

    fn rejected(data: &Value) -> String {
        parse_execution_plan(data)
            .expect_err("the plan must be rejected")
            .to_string()
    }

    const BASE: &str = "schema_version = 4\n\n[daemon]\ndefault_profile = \"balanced\"\n\n[[targets]]\nid = \"primary\"\nbackend = \"codex\"\n";

    fn load(dir: &tempfile::TempDir, text: &str) -> Config {
        let path = dir.path().join("config.toml");
        std::fs::write(&path, text).unwrap();
        load_config_at(&path, dir.path()).unwrap()
    }

    fn loc(parts: &[&str]) -> Vec<LocSeg> {
        parts.iter().map(|part| LocSeg::from(*part)).collect()
    }

    // The literals of these tests come from Python (cd server and run the planning module once).

    #[test]
    fn the_target_key_and_the_plan_text_equal_the_python_values() {
        assert_eq!(target_execution_key(&primary()), "primary:fcb7f648a676a587");
        let mut target = TargetConfig::new("ünï", "pi");
        target.model = "gpt-5:high".to_owned();
        target.reasoning = "low".to_owned();
        target.args = ["--verbose", "--system-prompt", "advisory only"]
            .map(str::to_owned)
            .to_vec();
        target.max_concurrency = 3;
        target.retry = RetryPolicy {
            attempts: 2,
            codes: vec!["service_error".to_owned()],
            patterns: vec!["temporarily unavailable".to_owned()],
        };
        assert_eq!(target_execution_key(&target), "ünï:7db9e11d47748fa0");
        let mut selection = TargetSelection::with_timeout(vec!["ünï".to_owned()], 45);
        selection.strategy = "weighted".to_owned();
        selection.reasoning = "high".to_owned();
        selection.weights = vec![("ünï".to_owned(), 3)];
        let mut plan =
            ExecutionPlan::new("balanced", "review", selection, vec![target], Vec::new());
        plan.review_of = vec!["job-1".to_owned(), "job-2".to_owned()];
        plan.excluded_targets = vec!["author".to_owned()];
        plan.model_overrides = IndexMap::from([("ünï".to_owned(), "Gemini 4 (Medium)".to_owned())]);

        let text = dumps_unicode(&execution_plan_data(&plan));

        assert_eq!(
            text,
            r#"{"profile": "balanced", "agent": "review", "selection": {"targets": ["ünï"], "timeout_s": 45, "reasoning": "high", "strategy": "weighted", "weights": {"ünï": 3}}, "targets": [{"id": "ünï", "backend": "pi", "model": "gpt-5:high", "backend_profile": "", "reasoning": "low", "system_prompt": "", "args": ["--verbose", "--system-prompt", "advisory only"], "max_concurrency": 3, "retry": {"attempts": 2, "codes": ["service_error"], "patterns": ["temporarily unavailable"]}}], "review_of": ["job-1", "job-2"], "excluded_targets": ["author"], "model_overrides": {"ünï": "Gemini 4 (Medium)"}}"#
        );
        assert_eq!(
            parse_execution_plan(&execution_plan_data(&plan)).unwrap(),
            plan
        );
    }

    #[test]
    fn a_plan_snapshots_one_workflow_selection() {
        let plan = plan_of("worker");
        let data = execution_plan_data(&plan);

        assert_eq!(data["profile"], "balanced");
        assert_eq!(data["agent"], "worker");
        assert_eq!(
            data["selection"],
            json!({"targets": ["primary"], "timeout_s": 0, "reasoning": "", "strategy": "quota-first"})
        );
        assert!(data["targets"][0].get("capabilities").is_none());
        // Python writes these keys only for a plan that has the data (a default retry policy is left out).
        let mut keys: Vec<&String> = data.as_object().unwrap().keys().collect();
        keys.sort();
        assert_eq!(keys, ["agent", "profile", "selection", "targets"]);
        let mut target_keys: Vec<&String> =
            data["targets"][0].as_object().unwrap().keys().collect();
        target_keys.sort();
        assert_eq!(
            target_keys,
            [
                "args",
                "backend",
                "backend_profile",
                "id",
                "max_concurrency",
                "model",
                "reasoning",
                "system_prompt"
            ]
        );
        let restored = parse_execution_plan(&data).unwrap();
        assert!(restored.selection.weights.is_empty());
        assert_eq!(restored, plan);
        assert_eq!(execution_plan_data(&restored), data);
    }

    #[test]
    fn a_plan_ignores_a_legacy_persisted_context_window_and_capabilities() {
        let plan = plan_of("worker");
        let mut data = execution_plan_data(&plan);
        assert!(data["targets"][0].get("context_window").is_none());
        data["targets"][0]["context_window"] = json!(200_000);
        assert_eq!(parse_execution_plan(&data).unwrap(), plan);
        data["targets"][0]["capabilities"] = json!(["code"]);
        assert_eq!(parse_execution_plan(&data).unwrap(), plan);
    }

    #[test]
    fn another_plan_snapshot_round_trips() {
        let plan = plan_of("general");
        let data = execution_plan_data(&plan);

        assert_eq!(data["agent"], "general");
        assert_eq!(parse_execution_plan(&data).unwrap(), plan);
    }

    #[test]
    fn the_environment_marker_is_structural_and_its_legacy_absence_is_empty() {
        let mut config = catalog();
        config.targets[0]
            .env
            .insert("LOCAL".to_owned(), "SYNTHETIC_TEMPLATE".to_owned());
        let plan = resolve_execution_plan("worker", &config, "balanced").unwrap();
        let mut data = execution_plan_data(&plan);

        assert_eq!(data["environment_targets"], json!(["primary"]));
        assert!(!data.to_string().contains("SYNTHETIC_TEMPLATE"));
        let restored = parse_execution_plan(&data).unwrap();
        assert_eq!(restored.environment_targets, ["primary"]);
        assert!(restored.target("primary").env.is_empty());
        data.as_object_mut().unwrap().remove("environment_targets");
        assert!(
            parse_execution_plan(&data)
                .unwrap()
                .environment_targets
                .is_empty()
        );
    }

    #[test]
    fn a_plan_rejects_an_invalid_environment_marker() {
        for marker in [
            json!("primary"),
            json!(["primary", "primary"]),
            json!(["unknown"]),
            json!([1]),
        ] {
            let mut data = data_of("review");
            data["environment_targets"] = marker.clone();

            assert!(rejected(&data).contains("environment metadata"), "{marker}");
        }
    }

    #[test]
    fn a_plan_rejects_the_legacy_multi_workflow_shape() {
        let mut data = data_of("review");
        let map = data.as_object_mut().unwrap();
        map.remove("selection");
        map.insert("workflows".to_owned(), json!({"review": "primary"}));

        assert!(rejected(&data).contains("selection"));
    }

    #[test]
    fn a_plan_rejects_invalid_persisted_targets() {
        for (field, value) in [
            ("backend", json!("unknown")),
            ("max_concurrency", json!(0)),
            ("isolated", json!(true)),
            ("read_only", json!(true)),
            ("args", json!([1])),
        ] {
            let mut data = data_of("review");
            data["targets"][0][field] = value;

            assert!(rejected(&data).contains("invalid target"), "{field}");
        }
    }

    #[test]
    fn a_plan_rejects_duplicate_target_identifiers() {
        let mut data = data_of("review");
        let first = data["targets"][0].clone();
        data["targets"].as_array_mut().unwrap().push(first);

        assert!(rejected(&data).contains("unique"));
    }

    #[test]
    fn a_partial_profile_rejects_only_the_unmapped_agent_at_plan_resolution() {
        let dir = tempfile::tempdir().unwrap();
        let config = load(
            &dir,
            "schema_version = 4\n\n[daemon]\ndefault_profile = \"consult-only\"\n\n[[targets]]\nid = \"primary\"\nbackend = \"codex\"\n\n[profiles.consult-only]\nadvise = \"primary\"\n",
        );

        assert!(resolve_execution_plan("advise", &config, "consult-only").is_ok());
        for agent in ["worker", "other"] {
            let error = resolve_execution_plan(agent, &config, "consult-only").unwrap_err();

            assert!(matches!(error, PlanError::Unrouted(_)));
            assert!(
                error
                    .to_string()
                    .contains(&format!("does not map agent '{agent}'"))
            );
        }
    }

    #[test]
    fn custom_and_native_target_args_round_trip_in_a_plan() {
        for args in [
            vec!["--verbose", "--system-prompt", "advisory only"],
            vec!["--export", "export.html"],
            vec!["install", "example-source"],
            vec!["--tools", "read,bash,edit,write"],
        ] {
            let mut target = TargetConfig::new("native-with-custom-args", "pi");
            target.args = args.iter().map(|item| (*item).to_owned()).collect();
            let plan = ExecutionPlan::new(
                "balanced",
                "review",
                TargetSelection::new(vec![target.id.clone()]),
                vec![target.clone()],
                Vec::new(),
            );

            let restored = parse_execution_plan(&execution_plan_data(&plan)).unwrap();

            assert_eq!(restored.target(&target.id).args, target.args, "{args:?}");
        }
    }

    fn retry_config(attempts: u32) -> String {
        format!(
            "{BASE}retry = {{ attempts = {attempts}, codes = [\"service_error\"], patterns = [\"temporarily unavailable\"] }}\n\n[profiles.balanced]\nworker = \"primary\"\nreview = \"primary\"\nadvise = \"primary\"\n"
        )
    }

    #[test]
    fn a_plan_snapshots_the_retry_policy_and_survives_config_edits() {
        let dir = tempfile::tempdir().unwrap();
        let config = load(&dir, &retry_config(2));
        let plan = resolve_execution_plan("worker", &config, "balanced").unwrap();
        let policy = plan.target("primary").retry.clone();
        assert_eq!(
            policy,
            RetryPolicy {
                attempts: 2,
                codes: vec!["service_error".to_owned()],
                patterns: vec!["temporarily unavailable".to_owned()],
            }
        );

        let data = execution_plan_data(&plan);
        assert_eq!(
            data["targets"][0]["retry"],
            json!({"attempts": 2, "codes": ["service_error"], "patterns": ["temporarily unavailable"]})
        );
        let restored = parse_execution_plan(&data).unwrap();
        assert_eq!(restored, plan);
        assert_eq!(restored.target("primary").retry, policy);

        // A config edit does not change the stored snapshot.
        let edited = load(&dir, &retry_config(5));
        assert_eq!(edited.targets[0].retry.attempts, 5);
        assert_eq!(plan.target("primary").retry, policy);
        assert_eq!(restored.target("primary").retry, policy);
    }

    #[test]
    fn a_plan_without_a_retry_key_defaults_to_no_retry() {
        let mut data = data_of("worker");
        data["targets"][0].as_object_mut().unwrap().remove("retry");

        let restored = parse_execution_plan(&data).unwrap();

        assert_eq!(restored.target("primary").retry, RetryPolicy::default());
    }

    #[test]
    fn a_plan_rejects_malformed_persisted_retry_data() {
        let dir = tempfile::tempdir().unwrap();
        let config = load(
            &dir,
            &format!(
                "{BASE}retry = {{ attempts = 2, codes = [\"service_error\"] }}\n\n[profiles.balanced]\nworker = \"primary\"\nreview = \"primary\"\nadvise = \"primary\"\n"
            ),
        );
        let data =
            execution_plan_data(&resolve_execution_plan("worker", &config, "balanced").unwrap());
        type Mutation = Box<dyn Fn(&mut Value)>;
        let mutations: Vec<(&str, Mutation)> = vec![
            (
                "not a dict",
                Box::new(|d| d["targets"][0]["retry"] = json!("not a dict")),
            ),
            ("int", Box::new(|d| d["targets"][0]["retry"] = json!(2))),
            (
                "negative attempts",
                Box::new(|d| d["targets"][0]["retry"]["attempts"] = json!(-1)),
            ),
            (
                "string attempts",
                Box::new(|d| d["targets"][0]["retry"]["attempts"] = json!("2")),
            ),
            (
                "bool attempts",
                Box::new(|d| d["targets"][0]["retry"]["attempts"] = json!(true)),
            ),
            (
                "codes text",
                Box::new(|d| d["targets"][0]["retry"]["codes"] = json!("not a list")),
            ),
            (
                "codes int",
                Box::new(|d| d["targets"][0]["retry"]["codes"] = json!([123])),
            ),
            (
                "codes empty",
                Box::new(|d| d["targets"][0]["retry"]["codes"] = json!([""])),
            ),
            (
                "patterns bool",
                Box::new(|d| d["targets"][0]["retry"]["patterns"] = json!([false])),
            ),
            (
                "patterns empty",
                Box::new(|d| d["targets"][0]["retry"]["patterns"] = json!([""])),
            ),
            (
                "unknown field",
                Box::new(|d| d["targets"][0]["retry"]["unknown_field"] = json!("boom")),
            ),
        ];
        assert!(parse_execution_plan(&data).is_ok());
        for (name, mutate) in mutations {
            let mut mutated = data.clone();
            mutate(&mut mutated);

            assert!(parse_execution_plan(&mutated).is_err(), "{name}");
        }
    }

    // Routing errors.

    #[test]
    fn an_unmapped_agent_is_unrouted_and_an_unknown_profile_is_named() {
        let unrouted = resolve_execution_plan("frontend", &catalog(), "balanced").unwrap_err();
        assert!(matches!(unrouted, PlanError::Unrouted(_)));
        assert!(
            unrouted
                .to_string()
                .contains("does not map agent 'frontend'")
        );

        let unknown = resolve_execution_plan("worker", &catalog(), "nope").unwrap_err();

        assert!(matches!(unknown, PlanError::Invalid(_)));
        assert!(unknown.to_string().contains("Unknown profile: nope"));
    }

    #[test]
    fn profile_and_entry_issues_stop_routing_with_their_loc() {
        for (issue_key, agent, id) in [
            (None, "worker", "profile-issue"),
            (Some("frontend"), "frontend", "entry-issue-for-the-agent"),
            (Some("worker"), "worker", "entry-issue-beats-a-direct-route"),
        ] {
            let issue_loc = ["profiles", "balanced", issue_key.unwrap_or("extends")];
            let mut config = catalog();
            config.profile_issues.insert(
                ("balanced".to_owned(), issue_key.map(str::to_owned)),
                make_issue("unknown_target", loc(&issue_loc), Scope::Global, None),
            );

            let error = resolve_execution_plan(agent, &config, "balanced").unwrap_err();

            assert!(matches!(error, PlanError::Config { .. }), "{id}");
            assert!(
                error
                    .to_string()
                    .contains(&format!("loc={}", issue_loc.join("."))),
                "{id}"
            );
        }
    }

    #[test]
    fn a_profile_issue_for_an_unmapped_profile_is_not_an_unknown_profile() {
        let mut config = catalog();
        config.profile_issues.insert(
            ("broken".to_owned(), None),
            make_issue(
                "unknown_parent",
                loc(&["profiles", "broken", "extends"]),
                Scope::Global,
                None,
            ),
        );

        let error = resolve_execution_plan("worker", &config, "broken").unwrap_err();

        assert!(matches!(error, PlanError::Config { .. }));
        assert!(error.to_string().contains("loc=profiles.broken.extends"));
    }

    // Review metadata.

    #[test]
    fn review_of_and_excluded_targets_round_trip() {
        let base = plan_of("review");
        let plain = execution_plan_data(&base);
        assert!(plain.get("review_of").is_none());
        assert!(plain.get("excluded_targets").is_none());
        assert_eq!(parse_execution_plan(&plain).unwrap(), base);

        let mut reviewed = base.clone();
        reviewed.review_of = vec!["job-1".to_owned(), "job-2".to_owned()];
        reviewed.excluded_targets = vec!["author-target".to_owned()];
        let data = execution_plan_data(&reviewed);
        assert_eq!(data["review_of"], json!(["job-1", "job-2"]));
        assert_eq!(data["excluded_targets"], json!(["author-target"]));
        assert_eq!(parse_execution_plan(&data).unwrap(), reviewed);

        let mut no_exclusions = base;
        no_exclusions.review_of = vec!["job-1".to_owned()];
        let data = execution_plan_data(&no_exclusions);
        assert_eq!(data["review_of"], json!(["job-1"]));
        assert_eq!(data["excluded_targets"], json!([]));
        assert_eq!(parse_execution_plan(&data).unwrap(), no_exclusions);
    }

    #[test]
    fn a_stored_plan_without_review_keys_parses_with_empty_defaults() {
        let mut data = data_of("review");
        let map = data.as_object_mut().unwrap();
        map.remove("review_of");
        map.remove("excluded_targets");

        let restored = parse_execution_plan(&data).unwrap();

        assert!(restored.review_of.is_empty() && restored.excluded_targets.is_empty());
    }

    #[test]
    fn a_plan_rejects_invalid_review_metadata() {
        for field in ["review_of", "excluded_targets"] {
            for (bad, id) in [
                (json!("job-1"), "not-a-list"),
                (json!([1]), "non-string-item"),
                (json!([""]), "empty-string"),
                (json!(["dup", "dup"]), "duplicate-item"),
            ] {
                let mut data = data_of("review");
                data[field] = bad;

                assert!(rejected(&data).contains(field), "{field} {id}");
            }
        }
    }

    // Selection reasoning, strategy, weights, and model overrides.

    #[test]
    fn selection_reasoning_round_trips_and_an_omitted_key_parses_empty() {
        let dir = tempfile::tempdir().unwrap();
        let config = load(
            &dir,
            &format!(
                "{BASE}\n[profiles.balanced]\nworker = {{ targets = [\"primary\"], timeout_s = 45, reasoning = \"high\" }}\nreview = \"primary\"\n"
            ),
        );
        assert!(config.profile_issues.is_empty());

        let plan = resolve_execution_plan("worker", &config, "balanced").unwrap();
        let data = execution_plan_data(&plan);

        assert_eq!(
            data["selection"],
            json!({"targets": ["primary"], "timeout_s": 45, "reasoning": "high", "strategy": "quota-first"})
        );
        let restored = parse_execution_plan(&data).unwrap();
        assert_eq!(restored, plan);
        assert_eq!(restored.selection.reasoning, "high");
        let mut legacy =
            execution_plan_data(&resolve_execution_plan("review", &config, "balanced").unwrap());
        legacy["selection"]
            .as_object_mut()
            .unwrap()
            .remove("reasoning");
        assert_eq!(
            parse_execution_plan(&legacy).unwrap().selection.reasoning,
            ""
        );
    }

    #[test]
    fn a_plan_parses_the_selection_reasoning_of_a_serialized_dict() {
        let mut data = data_of("worker");
        data["selection"]["reasoning"] = json!("xhigh");
        assert_eq!(
            parse_execution_plan(&data).unwrap().selection.reasoning,
            "xhigh"
        );

        data["selection"]
            .as_object_mut()
            .unwrap()
            .remove("reasoning");

        assert_eq!(parse_execution_plan(&data).unwrap().selection.reasoning, "");
    }

    #[test]
    fn a_plan_rejects_a_non_string_selection_reasoning() {
        for bad in [
            json!(123),
            json!(true),
            json!(["high"]),
            json!({"level": "high"}),
        ] {
            let mut data = data_of("worker");
            data["selection"]["reasoning"] = bad.clone();

            assert!(
                rejected(&data).contains("invalid target selection"),
                "{bad}"
            );
        }
    }

    #[test]
    fn the_target_key_is_unchanged_by_the_selection_reasoning() {
        let plain_text = format!(
            "{BASE}model = \"gpt-6-astra\"\nreasoning = \"medium\"\n\n[profiles.balanced]\nworker = \"primary\"\n"
        );
        let override_text = plain_text.replace(
            "worker = \"primary\"",
            "worker = { targets = [\"primary\"], reasoning = \"high\" }",
        );
        let (plain_dir, override_dir) =
            (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (plain, overridden) = (
            load(&plain_dir, &plain_text),
            load(&override_dir, &override_text),
        );
        assert!(overridden.profile_issues.is_empty());

        let plan_plain = resolve_execution_plan("worker", &plain, "balanced").unwrap();
        let plan_override = resolve_execution_plan("worker", &overridden, "balanced").unwrap();

        assert_eq!(plan_plain.selection.reasoning, "");
        assert_eq!(plan_override.selection.reasoning, "high");
        assert_eq!(
            execution_plan_data(&plan_override)["targets"],
            execution_plan_data(&plan_plain)["targets"]
        );
        assert_eq!(
            target_execution_key(plan_override.target("primary")),
            target_execution_key(plan_plain.target("primary"))
        );
    }

    #[test]
    fn model_overrides_round_trip_and_an_omitted_key_parses_empty() {
        let base = plan_of("worker");
        let plain = execution_plan_data(&base);
        assert!(plain.get("model_overrides").is_none());
        assert!(base.model_overrides.is_empty());
        assert_eq!(parse_execution_plan(&plain).unwrap(), base);

        let mut overridden = base.clone();
        overridden.model_overrides =
            IndexMap::from([("primary".to_owned(), "Gemini 4 Argon (Medium)".to_owned())]);
        let mut data = execution_plan_data(&overridden);
        assert_eq!(
            data["model_overrides"],
            json!({"primary": "Gemini 4 Argon (Medium)"})
        );
        assert_eq!(data["targets"], plain["targets"]);
        let restored = parse_execution_plan(&data).unwrap();
        assert_eq!(restored, overridden);
        assert_eq!(
            target_execution_key(restored.target("primary")),
            target_execution_key(base.target("primary"))
        );

        data.as_object_mut().unwrap().remove("model_overrides");

        assert!(
            parse_execution_plan(&data)
                .unwrap()
                .model_overrides
                .is_empty()
        );
    }

    #[test]
    fn a_plan_rejects_invalid_model_overrides() {
        for (bad, id) in [
            (json!(["primary"]), "not-a-dict"),
            (json!({"primary": 1}), "non-string-value"),
            (json!({"primary": ""}), "empty-value"),
            (json!({"": "Gemini 4 Argon (Medium)"}), "empty-key"),
            (
                json!({"unknown": "Gemini 4 Argon (Medium)"}),
                "unknown-target",
            ),
        ] {
            let mut data = data_of("worker");
            data["model_overrides"] = bad;

            assert!(rejected(&data).contains("model_overrides"), "{id}");
        }
    }

    #[test]
    fn the_selection_strategy_round_trips_and_an_omitted_key_parses_quota_first() {
        let dir = tempfile::tempdir().unwrap();
        let config = load(
            &dir,
            &format!(
                "{BASE}\n[profiles.balanced]\nworker = {{ targets = [\"primary\"], timeout_s = 45, strategy = \"round-robin\" }}\nreview = \"primary\"\n"
            ),
        );
        assert!(config.profile_issues.is_empty());

        let plan = resolve_execution_plan("worker", &config, "balanced").unwrap();
        let data = execution_plan_data(&plan);

        assert_eq!(
            data["selection"],
            json!({"targets": ["primary"], "timeout_s": 45, "reasoning": "", "strategy": "round-robin"})
        );
        let restored = parse_execution_plan(&data).unwrap();
        assert_eq!(restored, plan);
        assert_eq!(restored.selection.strategy, "round-robin");
        let mut legacy =
            execution_plan_data(&resolve_execution_plan("review", &config, "balanced").unwrap());
        legacy["selection"]
            .as_object_mut()
            .unwrap()
            .remove("strategy");
        assert_eq!(
            parse_execution_plan(&legacy).unwrap().selection.strategy,
            "quota-first"
        );
        legacy["selection"]["strategy"] = json!("quota-first");
        assert_eq!(
            parse_execution_plan(&legacy).unwrap().selection.strategy,
            "quota-first"
        );
    }

    #[test]
    fn a_plan_accepts_the_other_selection_strategies() {
        for strategy in ["quota-balanced", "weighted", "least-active"] {
            let mut data = data_of("worker");
            data["selection"]["strategy"] = json!(strategy);

            assert_eq!(
                parse_execution_plan(&data).unwrap().selection.strategy,
                strategy
            );
        }
    }

    #[test]
    fn selection_weights_round_trip() {
        let mut plan = plan_of("worker");
        plan.selection.strategy = "weighted".to_owned();
        plan.selection.weights = vec![("primary".to_owned(), 3)];

        let data = execution_plan_data(&plan);

        assert_eq!(data["selection"]["weights"], json!({"primary": 3}));
        assert_eq!(parse_execution_plan(&data).unwrap(), plan);
    }

    #[test]
    fn a_plan_keeps_weights_for_targets_removed_from_the_selection() {
        let mut data = data_of("worker");
        data["selection"]["strategy"] = json!("weighted");
        data["selection"]["weights"] = json!({"removed": 3, "primary": 1});

        let restored = parse_execution_plan(&data).unwrap();

        assert_eq!(
            restored.selection.weights,
            [("removed".to_owned(), 3), ("primary".to_owned(), 1)]
        );
        assert_eq!(execution_plan_data(&restored), data);
    }

    #[test]
    fn a_plan_rejects_invalid_selection_weights() {
        for (weight, id) in [
            (json!(0), "zero"),
            (json!(-1), "negative"),
            (json!(true), "bool"),
            (json!(1.0), "float"),
            (json!("1"), "string"),
        ] {
            let mut data = data_of("worker");
            data["selection"]["strategy"] = json!("weighted");
            data["selection"]["weights"] = json!({"primary": weight});

            assert!(rejected(&data).contains("invalid target selection"), "{id}");
        }
    }

    #[test]
    fn a_plan_rejects_an_invalid_selection_strategy() {
        for (bad, id) in [
            (json!("random"), "unknown"),
            (json!(""), "empty"),
            (json!("ROUND-ROBIN"), "uppercase"),
            (Value::Null, "none"),
            (json!(123), "int"),
            (json!(true), "bool"),
            (json!(["round-robin"]), "list"),
        ] {
            let mut data = data_of("worker");
            data["selection"]["strategy"] = bad;

            assert!(rejected(&data).contains("invalid target selection"), "{id}");
        }
    }
}
