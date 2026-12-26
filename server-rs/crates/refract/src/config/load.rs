//! Config file loading, validation, and the project overlay.

use std::fmt;
use std::path::{Path, PathBuf};

use indexmap::{IndexMap, IndexSet};
use toml::Table;

use crate::config::inspection::{
    ConfigError, ConfigIssue, ConfigSource, Scope, issues_from_errors, loc, make_issue,
    read_config_source,
};
use crate::config::models::{
    CONFIG_FILE, CheckpointConfig, Config, LoggingConfig, NotificationsConfig, ProfileDeclaration,
    ProfileFile, ProfileIssues, ProfileMaps, REFRACT_DIR, RetryPolicy, TargetConfig, TargetFile,
    TargetSelection, args_violation, log_path, validate_config, validate_project_config,
};
use crate::config::profile_issues::{
    collect_issues, declarations as valid_declarations, inherit_entry_issues, with_descendants,
};

/// A profile chain error. `code` and `profile` locate it in the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProfileResolutionError {
    pub code: &'static str,
    pub profile: String,
    pub message: String,
}

impl fmt::Display for ProfileResolutionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ProfileResolutionError {}

/// The text that Python `repr()` gives for a string.
pub(crate) fn py_repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(quote);
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_control() => {
                let code = c as u32;
                if code <= 0xff {
                    out.push_str(&format!("\\x{code:02x}"));
                } else {
                    out.push_str(&format!("\\u{code:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

fn home_directory() -> Option<PathBuf> {
    let from_env = |name: &str| {
        std::env::var_os(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    if cfg!(windows) {
        from_env("USERPROFILE").or_else(|| {
            let drive = std::env::var_os("HOMEDRIVE")?;
            let path = std::env::var_os("HOMEPATH")?;
            let mut joined = PathBuf::from(drive);
            joined.push(path);
            Some(joined)
        })
    } else {
        from_env("HOME")
    }
    .or_else(std::env::home_dir)
}

/// Expand a leading `~` like Python `Path.expanduser()`. A path that does not start with it stays as it is.
pub fn expand_user(path: &Path) -> PathBuf {
    let mut parts = path.components();
    let Some(first) = parts.next() else {
        return path.to_owned();
    };
    if first.as_os_str() != "~" {
        return path.to_owned();
    }
    match home_directory() {
        Some(home) => home.join(parts.as_path()),
        None => path.to_owned(),
    }
}

/// The Refract home directory: `REFRACT_HOME` or `~/.refract`.
pub fn refract_home() -> PathBuf {
    let override_value = std::env::var("REFRACT_HOME").unwrap_or_default();
    let trimmed = crate::config::models::py_strip(&override_value);
    if !trimmed.is_empty() {
        return expand_user(Path::new(trimmed));
    }
    home_directory().unwrap_or_default().join(REFRACT_DIR)
}

/// Reject argv that can override transport or workspace boundaries.
pub fn validate_target_args(target_id: &str, backend: &str, args: &[String]) -> Result<(), String> {
    let Some(code) = args_violation(backend, args) else {
        return Ok(());
    };
    let message = match code {
        "args_nul" => "args cannot contain NUL bytes",
        "args_reserved_token" => "args cannot contain the reserved '--' token",
        _ => "args cannot override the workspace root",
    };
    let label = if code == "args_workspace_override" {
        "Codex target"
    } else {
        "Target"
    };
    Err(format!("{label} {} {message}", py_repr(target_id)))
}

// Profile resolution

type AgentMap = IndexMap<String, TargetSelection>;

fn snapshot_base(
    profile_id: &str,
    parent: &str,
    declarations: &IndexMap<String, ProfileDeclaration>,
    snapshots: Option<&ProfileMaps>,
) -> Result<Option<AgentMap>, ProfileResolutionError> {
    let unknown = || ProfileResolutionError {
        code: "unknown_parent",
        profile: profile_id.to_owned(),
        message: format!(
            "Profile {} extends unknown parent {}",
            py_repr(profile_id),
            py_repr(parent)
        ),
    };
    if parent == profile_id {
        let Some(snapshots) = snapshots else {
            return Err(ProfileResolutionError {
                code: "profile_cycle",
                profile: profile_id.to_owned(),
                message: format!("Profile inheritance cycle: {profile_id} -> {profile_id}"),
            });
        };
        return snapshots
            .get(profile_id)
            .cloned()
            .map(Some)
            .ok_or_else(unknown);
    }
    if declarations.contains_key(parent) {
        return Ok(None);
    }
    match snapshots.and_then(|found| found.get(parent)) {
        Some(snapshot) => Ok(Some(snapshot.clone())),
        None => Err(unknown()),
    }
}

fn walk_profile_chain(
    start_profile: &str,
    declarations: &IndexMap<String, ProfileDeclaration>,
    snapshots: Option<&ProfileMaps>,
    memo: &ProfileMaps,
) -> Result<(Vec<String>, AgentMap), ProfileResolutionError> {
    let mut path: Vec<String> = Vec::new();
    let mut profile_id = start_profile.to_owned();
    loop {
        if let Some(found) = memo.get(&profile_id) {
            return Ok((path, found.clone()));
        }
        if let Some(index) = path.iter().position(|name| *name == profile_id) {
            let mut cycle: Vec<&str> = path[index..].iter().map(String::as_str).collect();
            cycle.push(&profile_id);
            return Err(ProfileResolutionError {
                code: "profile_cycle",
                profile: profile_id.clone(),
                message: format!("Profile inheritance cycle: {}", cycle.join(" -> ")),
            });
        }
        let declaration = &declarations[&profile_id];
        path.push(profile_id.clone());
        let Some(parent) = declaration.extends.as_deref() else {
            return Ok((path, AgentMap::new()));
        };
        if let Some(base) = snapshot_base(&profile_id, parent, declarations, snapshots)? {
            return Ok((path, base));
        }
        profile_id = parent.to_owned();
    }
}

/// Resolve every profile to its agent map without recursion. `snapshots` are the profiles of the layer below.
pub(crate) fn resolve_profile_maps(
    declarations: &IndexMap<String, ProfileDeclaration>,
    snapshots: Option<&ProfileMaps>,
) -> Result<ProfileMaps, ProfileResolutionError> {
    let mut memo = ProfileMaps::new();
    for start_profile in declarations.keys() {
        if memo.contains_key(start_profile) {
            continue;
        }
        let (path, mut resolved) =
            walk_profile_chain(start_profile, declarations, snapshots, &memo)?;
        for profile_id in path.iter().rev() {
            resolved.extend(declarations[profile_id].agents.clone());
            memo.insert(profile_id.clone(), resolved.clone());
        }
    }
    Ok(memo)
}

/// Resolve what can be resolved. Each problem becomes an entry in the returned issues.
pub(crate) fn resolve_tolerant(
    profiles: &IndexMap<String, ProfileFile>,
    target_ids: &IndexSet<String>,
    scope: Scope,
    default_strategy: &str,
    base: Option<&Config>,
) -> (
    IndexMap<String, ProfileDeclaration>,
    ProfileMaps,
    ProfileIssues,
) {
    let own = collect_issues(profiles, target_ids, scope);
    let declared = valid_declarations(profiles, &own, default_strategy);
    let no_issues = ProfileIssues::new();
    let base_issues = base.map_or(&no_issues, |config| &config.profile_issues);
    let mut issues = ProfileIssues::new();
    let mut live = declared.clone();

    fn drop_profile(
        live: &mut IndexMap<String, ProfileDeclaration>,
        issues: &mut ProfileIssues,
        root: &str,
        issue: &ConfigIssue,
    ) {
        for name in with_descendants(live, root) {
            issues.insert((name.clone(), None), issue.clone());
            live.shift_remove(&name);
        }
    }

    for ((name, agent), issue) in &own {
        if agent.is_none() {
            drop_profile(&mut live, &mut issues, name, issue);
        }
    }
    let resolved = loop {
        match resolve_profile_maps(&live, base.map(|config| &config.profiles)) {
            Ok(resolved) => break resolved,
            Err(error) => {
                let parent = live
                    .get(&error.profile)
                    .and_then(|found| found.extends.clone());
                let inherited = match (&parent, error.code) {
                    (Some(parent), "unknown_parent") => {
                        base_issues.get(&(parent.clone(), None)).cloned()
                    }
                    _ => None,
                };
                let issue = inherited.unwrap_or_else(|| {
                    make_issue(
                        error.code,
                        loc!["profiles", &error.profile, "extends"],
                        scope,
                        None,
                    )
                });
                drop_profile(&mut live, &mut issues, &error.profile, &issue);
            }
        }
    };
    let entries = inherit_entry_issues(&live, &own, base_issues);
    let routes: ProfileMaps = resolved
        .into_iter()
        .map(|(name, mapping)| {
            let kept: AgentMap = mapping
                .into_iter()
                .filter(|(agent, _)| !entries.contains_key(&(name.clone(), Some(agent.clone()))))
                .collect();
            (name, kept)
        })
        .collect();
    issues.extend(entries);
    (declared, routes, issues)
}

// Runtime values

fn target(item: TargetFile) -> TargetConfig {
    TargetConfig {
        id: item.id,
        backend: item.backend,
        model: item.model,
        backend_profile: item.backend_profile,
        reasoning: item.reasoning,
        system_prompt: item.system_prompt,
        args: item.args,
        max_concurrency: item.max_concurrency as u64,
        retry: RetryPolicy {
            attempts: item.retry.attempts as u64,
            codes: item.retry.codes,
            patterns: item.retry.patterns,
        },
        env: item.env,
    }
}

// Source handling

fn source_error(issue: ConfigIssue, path: &Path, source: Option<&ConfigSource>) -> ConfigError {
    errors_with_source(vec![issue], path, source)
}

fn errors_with_source(
    issues: Vec<ConfigIssue>,
    path: &Path,
    source: Option<&ConfigSource>,
) -> ConfigError {
    ConfigError::new(
        issues,
        path,
        source.map_or("", |found| found.revision.as_str()),
        source.map_or("", |found| found.modification_time.as_str()),
        source.map_or("", |found| found.loaded_at.as_str()),
    )
}

/// The line and column that the Python parser reports for a byte offset, or `None` at the end of the text.
fn error_position(text: &str, offset: usize) -> Option<(usize, usize)> {
    if offset >= text.len() {
        return None;
    }
    let before = &text[..offset];
    let line = before.matches('\n').count() + 1;
    let column = match before.rfind('\n') {
        None => before.chars().count() + 1,
        Some(index) => text[index..offset].chars().count(),
    };
    Some((line, column))
}

fn parse(
    data: &[u8],
    path: &Path,
    source: Option<&ConfigSource>,
    scope: Scope,
) -> Result<Table, ConfigError> {
    let Ok(text) = std::str::from_utf8(data) else {
        let msg = format!("Invalid config file: {}: invalid UTF-8", path.display());
        return Err(source_error(
            make_issue("invalid_utf8", Vec::new(), scope, Some(msg)),
            path,
            source,
        ));
    };
    // The Python parser reads each line break as one character.
    let text = text.replace("\r\n", "\n");
    let syntax = |position: Option<(usize, usize)>| {
        let msg = match position {
            Some((line, column)) => {
                format!("Invalid TOML syntax (at line {line}, column {column})")
            }
            None => "Invalid TOML syntax".to_owned(),
        };
        source_error(
            make_issue("toml_syntax", Vec::new(), scope, Some(msg)),
            path,
            source,
        )
    };
    if text.starts_with('\u{feff}') {
        return Err(syntax(Some((1, 1))));
    }
    text.parse::<Table>().map_err(|error| {
        syntax(
            error
                .span()
                .and_then(|span| error_position(&text, span.start)),
        )
    })
}

// Global config

/// Load `home/config.toml`. The Python loader reads `REFRACT_HOME` for the home. Use `refract_home()` to
/// get the same home.
pub fn load_config(home: &Path) -> Result<Config, ConfigError> {
    load_config_at(&home.join(CONFIG_FILE), home)
}

/// Load the config file at `config_path` with `home` as the Refract home.
pub fn load_config_at(config_path: &Path, home: &Path) -> Result<Config, ConfigError> {
    let source = match read_config_source(config_path) {
        Ok(source) => source,
        Err(error) => {
            let issue = if error.kind() == std::io::ErrorKind::NotFound {
                make_issue(
                    "missing_file",
                    Vec::new(),
                    Scope::Global,
                    Some(format!("Missing config file: {}", config_path.display())),
                )
            } else {
                make_issue(
                    "unreadable_file",
                    Vec::new(),
                    Scope::Global,
                    Some(format!(
                        "Unable to read config file: {}",
                        config_path.display()
                    )),
                )
            };
            return Err(source_error(issue, config_path, None));
        }
    };
    load_config_source(config_path, home, &source)
}

fn load_config_source(
    config_path: &Path,
    home: &Path,
    source: &ConfigSource,
) -> Result<Config, ConfigError> {
    let raw = parse(&source.data, config_path, Some(source), Scope::Global)?;
    let parsed = validate_config(&raw).map_err(|errors| {
        errors_with_source(
            issues_from_errors(&errors, Scope::Global),
            config_path,
            Some(source),
        )
    })?;
    let targets: Vec<TargetConfig> = parsed.targets.into_iter().map(target).collect();
    let mut issues: Vec<ConfigIssue> = Vec::new();
    let mut seen: IndexSet<String> = IndexSet::new();
    for (index, item) in targets.iter().enumerate() {
        if seen.contains(&item.id) {
            issues.push(make_issue(
                "duplicate_target",
                loc!["targets", index],
                Scope::Global,
                None,
            ));
        }
        seen.insert(item.id.clone());
    }
    let daemon = parsed.daemon;
    let (declarations, profiles, profile_issues) = resolve_tolerant(
        &parsed.profiles,
        &seen,
        Scope::Global,
        &daemon.default_strategy,
        None,
    );
    if issues.is_empty() && !parsed.profiles.contains_key(&daemon.default_profile) {
        issues.push(make_issue(
            "unknown_default_profile",
            loc!["daemon", "default_profile"],
            Scope::Global,
            None,
        ));
    }
    if !issues.is_empty() {
        return Err(errors_with_source(issues, config_path, Some(source)));
    }
    Ok(Config {
        home: home.to_owned(),
        config_path: Some(config_path.to_owned()),
        config_revision: source.revision.clone(),
        config_modification_time: source.modification_time.clone(),
        config_loaded_at: source.loaded_at.clone(),
        host: daemon.host,
        port: daemon.port as u16,
        max_jobs: daemon.max_jobs as u64,
        default_profile: daemon.default_profile,
        targets,
        profiles,
        profile_declarations: declarations,
        profile_issues,
        logging: LoggingConfig {
            level: parsed.logging.level,
            file: log_path(parsed.logging.file.as_deref(), home),
            max_bytes: parsed.logging.max_bytes as u64,
            backup_count: parsed.logging.backup_count as u64,
        },
        notifications: NotificationsConfig {
            enabled: parsed.notifications_enabled,
        },
        checkpoint: CheckpointConfig {
            max_bytes: parsed.checkpoint.max_bytes as u64,
            max_file_bytes: parsed.checkpoint.max_file_bytes as u64,
            exclude: parsed.checkpoint.exclude,
            patch_exclude: parsed.checkpoint.patch_exclude,
        },
        breaker_failure_threshold: daemon.breaker_failure_threshold as u64,
        breaker_base_cooldown_s: daemon.breaker_base_cooldown_s as u64,
        breaker_max_cooldown_s: daemon.breaker_max_cooldown_s as u64,
        ask_timeout_s: daemon.ask_timeout_s as u64,
        mcp_auth: daemon.mcp_auth,
        remote_access: daemon.remote_access,
        quota_threshold_percent: daemon.quota_threshold_percent as u8,
        quota_poll_interval_s: daemon.quota_poll_interval_s as u64,
        default_strategy: daemon.default_strategy,
        session_ask_timeout_s: daemon.session_ask_timeout_s as u64,
        host_job_lease_s: daemon.host_job_lease_s as u64,
        telegram_user_id: parsed.telegram_user_id.map(|id| id as u64),
    })
}

// Project overlay

/// Load the project overlay from `<project_root>/.refract/config.toml`. A missing file gives the base.
pub fn load_project_config(project_root: &Path, base: &Config) -> Result<Config, ConfigError> {
    load_project_config_values(project_root, base, None)
}

/// Load the project overlay from candidate bytes.
pub fn load_project_config_bytes(
    project_root: &Path,
    base: &Config,
    data: &[u8],
) -> Result<Config, ConfigError> {
    load_project_config_values(project_root, base, Some(data))
}

fn project_targets(
    parsed: &[crate::config::models::ProjectTargetFile],
    base: &Config,
) -> (Vec<TargetConfig>, Vec<ConfigIssue>) {
    let mut targets = base.targets.clone();
    let index_by_id: IndexMap<&str, usize> = base
        .targets
        .iter()
        .enumerate()
        .map(|(index, item)| (item.id.as_str(), index))
        .collect();
    let mut issues = Vec::new();
    let mut seen: IndexSet<&str> = IndexSet::new();
    for (position, item) in parsed.iter().enumerate() {
        let at = loc!["targets", position, "id"];
        match index_by_id.get(item.id.as_str()) {
            None => issues.push(make_issue(
                "project_unknown_target",
                at,
                Scope::Project,
                None,
            )),
            Some(_) if seen.contains(item.id.as_str()) => {
                issues.push(make_issue(
                    "project_duplicate_target",
                    at,
                    Scope::Project,
                    None,
                ));
            }
            Some(index) => {
                targets[*index].env.extend(item.env.clone());
            }
        }
        seen.insert(&item.id);
    }
    (targets, issues)
}

fn load_project_config_values(
    project_root: &Path,
    base: &Config,
    data: Option<&[u8]>,
) -> Result<Config, ConfigError> {
    let path = project_root.join(REFRACT_DIR).join(CONFIG_FILE);
    let read;
    let data = match data {
        Some(data) => data,
        None => match std::fs::read(&path) {
            Ok(bytes) => {
                read = bytes;
                &read
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(base.clone()),
            Err(_) => {
                let msg = format!("Unable to read config file: {}", path.display());
                let issue = make_issue("unreadable_file", Vec::new(), Scope::Project, Some(msg));
                return Err(source_error(issue, &path, None));
            }
        },
    };
    let raw = parse(data, &path, None, Scope::Project)?;
    let parsed = validate_project_config(&raw).map_err(|errors| {
        errors_with_source(issues_from_errors(&errors, Scope::Project), &path, None)
    })?;
    let (targets, issues) = project_targets(parsed.targets.as_deref().unwrap_or(&[]), base);
    if !issues.is_empty() {
        return Err(errors_with_source(issues, &path, None));
    }
    let mut profiles = base.profiles.clone();
    let mut declarations = base.profile_declarations.clone();
    let mut profile_issues = base.profile_issues.clone();
    if let Some(declared_profiles) = &parsed.profiles {
        let target_ids: IndexSet<String> = targets.iter().map(|item| item.id.clone()).collect();
        let (project_declared, resolved, found) = resolve_tolerant(
            declared_profiles,
            &target_ids,
            Scope::Project,
            &base.default_strategy,
            Some(base),
        );
        for name in declared_profiles.keys() {
            profiles.shift_remove(name);
        }
        profile_issues.retain(|key, _| !declared_profiles.contains_key(&key.0));
        profile_issues.extend(found);
        profiles.extend(resolved);
        declarations.extend(project_declared);
    }
    let mut checkpoint = base.checkpoint.clone();
    if let Some(overlay) = parsed.checkpoint {
        checkpoint.exclude.extend(overlay.exclude);
        checkpoint.patch_exclude.extend(overlay.patch_exclude);
    }
    Ok(Config {
        checkpoint,
        targets,
        profiles,
        profile_declarations: declarations,
        profile_issues,
        ..base.clone()
    })
}

/// The literal environment overrides that a target configures, or `None` for an unknown target id.
pub fn resolve_target_environment(
    catalog: &Config,
    target_id: &str,
) -> Result<IndexMap<String, String>, String> {
    catalog
        .targets
        .iter()
        .find(|item| item.id == target_id)
        .map(|item| item.env.clone())
        .ok_or_else(|| "Unknown target".to_owned())
}

/// Cases that the Python loader answered. The table comes from running the Python loader once on each text.
/// An error case holds the message and the code and location of each issue. A load case holds the first 16
/// hex digits of the SHA-256 of the canonical summary that `summary` builds.
#[cfg(test)]
mod parity {
    use std::fs;
    use std::path::Path;

    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};

    use super::*;
    use crate::config::inspection::as_posix;
    use crate::config::models::ProfileIssueKey;

    type S = &'static str;

    enum Step {
        G(S, S, S, S, Option<S>),
        Gp(S, S),
        Raw(S),
        Rep(S, S, i32),
        Add(S),
    }

    enum Exp {
        E(S, S),
        O(S),
    }

    struct Case {
        name: S,
        steps: &'static [Step],
        project: Option<S>,
        expected: Exp,
    }

    const BASE: &str = "schema_version = 4\n\n[daemon]\ndefault_profile = \"balanced\"\n{daemon}\n\n[[targets]]\nid = \"primary\"\nbackend = \"codex\"\n{target}\n\n[[targets]]\nid = \"secondary\"\nbackend = \"pi\"\n\n[profiles.balanced]\nworker = \"primary\"\nreview = \"primary\"\nadvise = \"primary\"\n{profile}\n{sections}\n";
    const HEADP: &str = "schema_version = 4\n\n[daemon]\ndefault_profile = \"b\"\n{daemon}\n\n[[targets]]\nid = \"t1\"\nbackend = \"codex\"\n\n[[targets]]\nid = \"t2\"\nbackend = \"pi\"\n\n[profiles.b]\nworker = \"t1\"\nadvise = \"t2\"\n";

    const fn c(name: S, steps: &'static [Step], project: Option<S>, expected: Exp) -> Case {
        Case {
            name,
            steps,
            project,
            expected,
        }
    }
    const fn g(daemon: S, target: S, profile: S, sections: S, schema: Option<S>) -> Step {
        Step::G(daemon, target, profile, sections, schema)
    }
    const fn g0() -> Step {
        Step::G("", "", "", "", None)
    }
    const fn gd(daemon: S) -> Step {
        Step::G(daemon, "", "", "", None)
    }
    const fn gt(target: S) -> Step {
        Step::G("", target, "", "", None)
    }
    const fn gs(sections: S) -> Step {
        Step::G("", "", "", sections, None)
    }
    const fn gp(more: S, daemon: S) -> Step {
        Step::Gp(more, daemon)
    }
    const fn raw(text: S) -> Step {
        Step::Raw(text)
    }
    const fn rep(old: S, new: S, count: i32) -> Step {
        Step::Rep(old, new, count)
    }
    const fn add(text: S) -> Step {
        Step::Add(text)
    }
    const fn e(message: S, issues: S) -> Exp {
        Exp::E(message, issues)
    }
    const fn o(digest: S) -> Exp {
        Exp::O(digest)
    }
    /// The global config of the project cases.
    const fn pb() -> Step {
        Step::G(
            "",
            "env = { A = \"global\", B = \"global\" }\nretry = { attempts = 2, codes = [\"service_error\"] }",
            "",
            "[checkpoint]\nmax_bytes = 100\nexclude = [\"*.log\"]\npatch_exclude = [\"dist-gen/\"]\n[profiles.keep]\nadvise = \"primary\"\nx = \"zzz\"\n[profiles.shadow]\nadvise = \"primary\"",
            None,
        )
    }

    fn render(steps: &[Step]) -> String {
        let mut text = String::new();
        for step in steps {
            match step {
                Step::G(daemon, target, profile, sections, schema) => {
                    text = BASE
                        .replace("{daemon}", daemon)
                        .replace("{target}", target)
                        .replace("{profile}", profile)
                        .replace("{sections}", sections);
                    if let Some(schema) = schema {
                        text = text.replace("schema_version = 4\n", schema);
                    }
                }
                Step::Gp(more, daemon) => {
                    text = format!("{}\n{more}", HEADP.replace("{daemon}", daemon));
                }
                Step::Raw(raw) => text = (*raw).to_owned(),
                Step::Rep(old, new, count) => {
                    text = if *count < 0 {
                        text.replace(old, new)
                    } else {
                        text.replacen(old, new, *count as usize)
                    };
                }
                Step::Add(extra) => text.push_str(extra),
            }
        }
        text
    }

    fn selection(selection: &TargetSelection) -> Value {
        let weights: Vec<Value> = selection
            .weights
            .iter()
            .map(|(target, weight)| json!([target, weight]))
            .collect();
        json!({
            "targets": selection.targets,
            "timeout_s": selection.timeout_s,
            "reasoning": selection.reasoning,
            "strategy": selection.strategy,
            "weights": weights,
        })
    }

    fn agents(map: &IndexMap<String, TargetSelection>) -> Vec<Value> {
        map.iter()
            .map(|(agent, found)| json!([agent, selection(found)]))
            .collect()
    }

    fn loc_value(loc: &[crate::config::inspection::LocSeg]) -> Value {
        ConfigIssue {
            code: String::new(),
            loc: loc.to_vec(),
            msg: String::new(),
            hint: String::new(),
        }
        .as_json()["loc"]
            .clone()
    }

    /// The summary that the Python test harness builds from a `DaemonConfig`.
    pub(super) fn summary(config: &Config, with_revision: bool) -> Value {
        let targets: Vec<Value> = config
            .targets
            .iter()
            .map(|t| {
                let env: Vec<Value> = t.env.iter().map(|(key, value)| json!([key, value])).collect();
                json!({
                    "id": t.id, "backend": t.backend, "model": t.model, "backend_profile": t.backend_profile,
                    "reasoning": t.reasoning, "system_prompt": t.system_prompt, "args": t.args,
                    "max_concurrency": t.max_concurrency,
                    "retry": {"attempts": t.retry.attempts, "codes": t.retry.codes, "patterns": t.retry.patterns},
                    "env": env,
                })
            })
            .collect();
        let profiles: Vec<Value> = config
            .profiles
            .iter()
            .map(|(name, map)| json!([name, agents(map)]))
            .collect();
        let declarations: Vec<Value> = config
            .profile_declarations
            .iter()
            .map(|(name, d)| json!([name, d.extends, agents(&d.agents)]))
            .collect();
        let mut issues: Vec<(&ProfileIssueKey, &ConfigIssue)> =
            config.profile_issues.iter().collect();
        issues.sort_by(|a, b| {
            (&a.0.0, a.0.1.as_deref().unwrap_or("")).cmp(&(&b.0.0, b.0.1.as_deref().unwrap_or("")))
        });
        let issues: Vec<Value> = issues
            .into_iter()
            .map(|(key, issue)| {
                json!([
                    key.0,
                    key.1,
                    issue.code,
                    loc_value(&issue.loc),
                    issue.msg,
                    issue.hint
                ])
            })
            .collect();
        let mut out = json!({
            "host": config.host, "port": config.port, "max_jobs": config.max_jobs,
            "default_profile": config.default_profile,
            "targets": targets, "profiles": profiles, "declarations": declarations, "profile_issues": issues,
            "logging": {
                "level": config.logging.level,
                "file": config.logging.file.as_deref().map(as_posix),
                "max_bytes": config.logging.max_bytes, "backup_count": config.logging.backup_count,
            },
            "notifications": config.notifications.enabled,
            "checkpoint": {
                "max_bytes": config.checkpoint.max_bytes, "max_file_bytes": config.checkpoint.max_file_bytes,
                "exclude": config.checkpoint.exclude, "patch_exclude": config.checkpoint.patch_exclude,
            },
            "breaker": [config.breaker_failure_threshold, config.breaker_base_cooldown_s, config.breaker_max_cooldown_s],
            "ask_timeout_s": config.ask_timeout_s, "mcp_auth": config.mcp_auth,
            "remote_access": config.remote_access,
            "quota_threshold_percent": config.quota_threshold_percent,
            "quota_poll_interval_s": config.quota_poll_interval_s,
            "default_strategy": config.default_strategy,
            "session_ask_timeout_s": config.session_ask_timeout_s,
            "host_job_lease_s": config.host_job_lease_s,
            "telegram_user_id": config.telegram_user_id,
        });
        if with_revision {
            out["revision"] = json!(config.config_revision);
        }
        out
    }

    /// The text of `value` with sorted keys and no spaces, like Python `json.dumps(sort_keys=True)`.
    pub(super) fn canonical(value: &Value) -> String {
        match value {
            Value::Object(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                let parts: Vec<String> = keys
                    .into_iter()
                    .map(|key| format!("{}:{}", Value::String(key.clone()), canonical(&map[key])))
                    .collect();
                format!("{{{}}}", parts.join(","))
            }
            Value::Array(items) => format!(
                "[{}]",
                items.iter().map(canonical).collect::<Vec<_>>().join(",")
            ),
            other => other.to_string(),
        }
    }

    fn digest(value: &Value) -> String {
        let text = canonical(value);
        let full = Sha256::digest(text.as_bytes());
        crate::config::inspection::hex(&full)[..16].to_owned()
    }

    fn issue_codes(error: &ConfigError) -> String {
        error
            .issues
            .iter()
            .map(|issue| {
                format!(
                    "{}@{}",
                    issue.code,
                    crate::config::inspection::loc_text(&issue.loc)
                )
            })
            .collect::<Vec<_>>()
            .join(";")
    }

    /// A corpus case where the Rust outcome differs from the Python outcome. No Python test asserts
    /// these cases. The Python tests assert only the `toml_syntax` code, the line, and the start of the
    /// message. The `toml` 0.8 parser reports another column than Python `tomllib`, or rejects an
    /// integer that does not fit in an i64. Any new difference fails the parity test.
    struct Deviation {
        case: &'static str,
        python: &'static str,
        rust: &'static str,
    }

    const KNOWN_DEVIATIONS: &[Deviation] = &[
        Deviation {
            case: "profiles.three-cycle",
            python: "error \"Invalid TOML syntax (at line 23, column 12)\" [toml_syntax@]",
            rust: "error \"Invalid TOML syntax (at line 23, column 1)\" [toml_syntax@]",
        },
        Deviation {
            case: "profiles.tail-into-cycle",
            python: "error \"Invalid TOML syntax (at line 25, column 12)\" [toml_syntax@]",
            rust: "error \"Invalid TOML syntax (at line 25, column 1)\" [toml_syntax@]",
        },
        Deviation {
            case: "syntax.dup-key",
            python: "error \"Invalid TOML syntax (at line 2, column 19)\" [toml_syntax@]",
            rust: "error \"Invalid TOML syntax (at line 2, column 1)\" [toml_syntax@]",
        },
        Deviation {
            case: "syntax.dup-table",
            python: "error \"Invalid TOML syntax (at line 3, column 8)\" [toml_syntax@]",
            rust: "error \"Invalid TOML syntax (at line 3, column 1)\" [toml_syntax@]",
        },
        Deviation {
            case: "syntax.inline-newline",
            python: "error \"Invalid TOML syntax (at line 1, column 13)\" [toml_syntax@]",
            rust: "error \"Invalid TOML syntax (at line 1, column 12)\" [toml_syntax@]",
        },
        Deviation {
            case: "syntax.inline-trailing-comma",
            python: "error \"Invalid TOML syntax (at line 1, column 14)\" [toml_syntax@]",
            rust: "error \"Invalid TOML syntax (at line 1, column 12)\" [toml_syntax@]",
        },
        Deviation {
            case: "syntax.time-no-seconds",
            python: "error \"Invalid TOML syntax (at line 1, column 6)\" [toml_syntax@]",
            rust: "error \"Invalid TOML syntax (at line 1, column 10)\" [toml_syntax@]",
        },
        Deviation {
            case: "syntax.bigint",
            python: "loaded",
            rust: "error \"Invalid TOML syntax (at line 5, column 12)\" [toml_syntax@]",
        },
    ];

    #[test]
    fn rust_loader_matches_the_python_loader_on_every_case() {
        let dir = tempfile::tempdir().unwrap();
        let home = Path::new("/h");
        let global_path = dir.path().join("config.toml");
        let root = dir.path().join("project");
        fs::create_dir_all(root.join(".refract")).unwrap();
        let mut failures: Vec<String> = Vec::new();
        let mut seen: Vec<&str> = Vec::new();
        for case in CASES {
            fs::write(&global_path, render(case.steps)).unwrap();
            let base = load_config_at(&global_path, home);
            let outcome: Result<Value, ConfigError> = match case.project {
                None => base.map(|config| summary(&config, true)),
                Some(project) => base.and_then(|base| {
                    fs::write(root.join(".refract").join("config.toml"), project).unwrap();
                    load_project_config(&root, &base).map(|config| summary(&config, false))
                }),
            };
            let verdict = match (&case.expected, &outcome) {
                (Exp::O(expected), Ok(found)) if digest(found) == *expected => None,
                (Exp::O(expected), Ok(found)) => Some(format!(
                    "digest {} instead of {expected}: {}",
                    digest(found),
                    canonical(found)
                )),
                (Exp::O(_), Err(error)) => {
                    Some(format!("error [{}] {}", issue_codes(error), error))
                }
                (Exp::E(message, issues), Err(error))
                    if error.message() == *message && issue_codes(error) == *issues =>
                {
                    None
                }
                (Exp::E(message, issues), Err(error)) => Some(format!(
                    "error {:?} [{}] instead of {message:?} [{issues}]",
                    error.message(),
                    issue_codes(error)
                )),
                (Exp::E(message, issues), Ok(_)) => {
                    Some(format!("loaded instead of {message:?} [{issues}]"))
                }
            };
            let found_text = match &outcome {
                Ok(_) => "loaded".to_owned(),
                Err(error) => format!("error {:?} [{}]", error.message(), issue_codes(error)),
            };
            let python_text = match &case.expected {
                Exp::O(_) => "loaded".to_owned(),
                Exp::E(message, issues) => format!("error {message:?} [{issues}]"),
            };
            if let Some(deviation) = KNOWN_DEVIATIONS.iter().find(|d| d.case == case.name) {
                seen.push(deviation.case);
                if python_text != deviation.python {
                    failures.push(format!(
                        "{}: table python text {:?} is not the recorded {python_text:?}",
                        case.name, deviation.python
                    ));
                } else if verdict.is_none() {
                    failures.push(format!(
                        "{}: listed as a known deviation but it now matches Python",
                        case.name
                    ));
                } else if found_text != deviation.rust {
                    failures.push(format!(
                        "{}: {found_text:?} instead of the known {:?}",
                        case.name, deviation.rust
                    ));
                }
                continue;
            }
            if let Some(verdict) = verdict {
                failures.push(format!("{}: {verdict}", case.name));
            }
        }
        for deviation in KNOWN_DEVIATIONS {
            if !seen.contains(&deviation.case) {
                failures.push(format!("{}: known deviation has no case", deviation.case));
            }
        }
        assert!(
            failures.is_empty(),
            "{} of {} cases differ:\n{}",
            failures.len(),
            CASES.len(),
            failures.join("\n")
        );
    }

    const CASES: &[Case] = &[
        c(
            "daemon.host=\"\"",
            &[gd("host = \"\"")],
            None,
            e(
                "[daemon].host must be a non-empty string",
                "empty_string@daemon.host",
            ),
        ),
        c(
            "daemon.host=\" \"",
            &[gd("host = \" \"")],
            None,
            e(
                "[daemon].host must be a non-empty string",
                "empty_string@daemon.host",
            ),
        ),
        c(
            "daemon.host=\"example.test\"",
            &[gd("host = \"example.test\"")],
            None,
            o("dd0adbba1c8e4a40"),
        ),
        c(
            "daemon.host=\"  h  \"",
            &[gd("host = \"  h  \"")],
            None,
            o("bf81087c416571bf"),
        ),
        c(
            "daemon.host=5",
            &[gd("host = 5")],
            None,
            e(
                "[daemon].host must be a non-empty string",
                "string_type@daemon.host",
            ),
        ),
        c(
            "daemon.host=true",
            &[gd("host = true")],
            None,
            e(
                "[daemon].host must be a non-empty string",
                "string_type@daemon.host",
            ),
        ),
        c(
            "daemon.port=0",
            &[gd("port = 0")],
            None,
            e(
                "Configuration setting must be a positive integer",
                "greater_than_equal@daemon.port",
            ),
        ),
        c(
            "daemon.port=1",
            &[gd("port = 1")],
            None,
            o("81817ce1dcb6e21e"),
        ),
        c(
            "daemon.port=65535",
            &[gd("port = 65535")],
            None,
            o("04ae579f08f154e7"),
        ),
        c(
            "daemon.port=65536",
            &[gd("port = 65536")],
            None,
            e(
                "[daemon].port must not exceed 65535",
                "less_than_equal@daemon.port",
            ),
        ),
        c(
            "daemon.port=-1",
            &[gd("port = -1")],
            None,
            e(
                "Configuration setting must be a positive integer",
                "greater_than_equal@daemon.port",
            ),
        ),
        c(
            "daemon.port=1.5",
            &[gd("port = 1.5")],
            None,
            e(
                "Configuration setting must be a positive integer",
                "int_type@daemon.port",
            ),
        ),
        c(
            "daemon.port=true",
            &[gd("port = true")],
            None,
            e(
                "Configuration setting must be a positive integer",
                "int_type@daemon.port",
            ),
        ),
        c(
            "daemon.port=\"80\"",
            &[gd("port = \"80\"")],
            None,
            e(
                "Configuration setting must be a positive integer",
                "int_type@daemon.port",
            ),
        ),
        c(
            "daemon.max_jobs=0",
            &[gd("max_jobs = 0")],
            None,
            e(
                "Configuration setting must be a positive integer",
                "greater_than_equal@daemon.max_jobs",
            ),
        ),
        c(
            "daemon.max_jobs=2",
            &[gd("max_jobs = 2")],
            None,
            o("d9e1716803771fc4"),
        ),
        c(
            "daemon.max_jobs=-1",
            &[gd("max_jobs = -1")],
            None,
            e(
                "Configuration setting must be a positive integer",
                "greater_than_equal@daemon.max_jobs",
            ),
        ),
        c(
            "daemon.max_jobs=\"4\"",
            &[gd("max_jobs = \"4\"")],
            None,
            e(
                "Configuration setting must be a positive integer",
                "int_type@daemon.max_jobs",
            ),
        ),
        c(
            "daemon.max_jobs=2.0",
            &[gd("max_jobs = 2.0")],
            None,
            e(
                "Configuration setting must be a positive integer",
                "int_type@daemon.max_jobs",
            ),
        ),
        c(
            "daemon.max_jobs=false",
            &[gd("max_jobs = false")],
            None,
            e(
                "Configuration setting must be a positive integer",
                "int_type@daemon.max_jobs",
            ),
        ),
        c(
            "daemon.default_profile=\"\"",
            &[
                g0(),
                rep(
                    "default_profile = \"balanced\"",
                    "default_profile = \"\"",
                    -1,
                ),
            ],
            None,
            e(
                "[daemon].default_profile must be set",
                "empty_string@daemon.default_profile",
            ),
        ),
        c(
            "daemon.default_profile=5",
            &[
                g0(),
                rep("default_profile = \"balanced\"", "default_profile = 5", -1),
            ],
            None,
            e(
                "[daemon].default_profile must be a non-empty string",
                "string_type@daemon.default_profile",
            ),
        ),
        c(
            "daemon.default_profile=\"missing\"",
            &[
                g0(),
                rep(
                    "default_profile = \"balanced\"",
                    "default_profile = \"missing\"",
                    -1,
                ),
            ],
            None,
            e(
                "Unknown [daemon].default_profile",
                "unknown_default_profile@daemon.default_profile",
            ),
        ),
        c(
            "daemon.default_profile=\" balanced \"",
            &[
                g0(),
                rep(
                    "default_profile = \"balanced\"",
                    "default_profile = \" balanced \"",
                    -1,
                ),
            ],
            None,
            o("72c01aed520916b0"),
        ),
        c(
            "daemon.breaker_failure_threshold=0",
            &[gd("breaker_failure_threshold = 0")],
            None,
            e(
                "Configuration setting must be a positive integer",
                "greater_than_equal@daemon.breaker_failure_threshold",
            ),
        ),
        c(
            "daemon.breaker_failure_threshold=5",
            &[gd("breaker_failure_threshold = 5")],
            None,
            o("801d9021a09c97f9"),
        ),
        c(
            "daemon.breaker_failure_threshold=\"x\"",
            &[gd("breaker_failure_threshold = \"x\"")],
            None,
            e(
                "Configuration setting must be a positive integer",
                "int_type@daemon.breaker_failure_threshold",
            ),
        ),
        c(
            "daemon.breaker_base_cooldown_s=0",
            &[gd("breaker_base_cooldown_s = 0")],
            None,
            e(
                "Configuration setting must be a positive integer",
                "greater_than_equal@daemon.breaker_base_cooldown_s",
            ),
        ),
        c(
            "daemon.breaker_base_cooldown_s=10",
            &[gd("breaker_base_cooldown_s = 10")],
            None,
            o("7f684218e5648014"),
        ),
        c(
            "daemon.breaker_base_cooldown_s=1.5",
            &[gd("breaker_base_cooldown_s = 1.5")],
            None,
            e(
                "Configuration setting must be a positive integer",
                "int_type@daemon.breaker_base_cooldown_s",
            ),
        ),
        c(
            "daemon.breaker_base_cooldown_s=true",
            &[gd("breaker_base_cooldown_s = true")],
            None,
            e(
                "Configuration setting must be a positive integer",
                "int_type@daemon.breaker_base_cooldown_s",
            ),
        ),
        c(
            "daemon.breaker_max_cooldown_s=0",
            &[gd("breaker_max_cooldown_s = 0")],
            None,
            e(
                "Configuration setting must be a positive integer",
                "greater_than_equal@daemon.breaker_max_cooldown_s",
            ),
        ),
        c(
            "daemon.breaker_max_cooldown_s=30",
            &[gd("breaker_max_cooldown_s = 30")],
            None,
            e(
                "[daemon].breaker_max_cooldown_s must be >= breaker_base_cooldown_s",
                "breaker_order@daemon.breaker_max_cooldown_s",
            ),
        ),
        c(
            "daemon.breaker_max_cooldown_s=1000",
            &[gd("breaker_max_cooldown_s = 1000")],
            None,
            o("c3c5b55eff8571e4"),
        ),
        c(
            "daemon.breaker_max_cooldown_s=true",
            &[gd("breaker_max_cooldown_s = true")],
            None,
            e(
                "Configuration setting must be a positive integer",
                "int_type@daemon.breaker_max_cooldown_s",
            ),
        ),
        c(
            "daemon.ask_timeout_s=0",
            &[gd("ask_timeout_s = 0")],
            None,
            e(
                "Configuration setting must be a positive integer",
                "greater_than_equal@daemon.ask_timeout_s",
            ),
        ),
        c(
            "daemon.ask_timeout_s=1",
            &[gd("ask_timeout_s = 1")],
            None,
            o("1c38a39a004ad7a0"),
        ),
        c(
            "daemon.ask_timeout_s=false",
            &[gd("ask_timeout_s = false")],
            None,
            e(
                "Configuration setting must be a positive integer",
                "int_type@daemon.ask_timeout_s",
            ),
        ),
        c(
            "daemon.ask_timeout_s=\"60\"",
            &[gd("ask_timeout_s = \"60\"")],
            None,
            e(
                "Configuration setting must be a positive integer",
                "int_type@daemon.ask_timeout_s",
            ),
        ),
        c(
            "daemon.ask_timeout_s=-5",
            &[gd("ask_timeout_s = -5")],
            None,
            e(
                "Configuration setting must be a positive integer",
                "greater_than_equal@daemon.ask_timeout_s",
            ),
        ),
        c(
            "daemon.ask_timeout_s=3.14",
            &[gd("ask_timeout_s = 3.14")],
            None,
            e(
                "Configuration setting must be a positive integer",
                "int_type@daemon.ask_timeout_s",
            ),
        ),
        c(
            "daemon.mcp_auth=true",
            &[gd("mcp_auth = true")],
            None,
            o("9886d1322a0043a8"),
        ),
        c(
            "daemon.mcp_auth=false",
            &[gd("mcp_auth = false")],
            None,
            o("2e7d026a03fb388e"),
        ),
        c(
            "daemon.mcp_auth=1",
            &[gd("mcp_auth = 1")],
            None,
            e(
                "[daemon].mcp_auth must be true or false",
                "bool_type@daemon.mcp_auth",
            ),
        ),
        c(
            "daemon.mcp_auth=\"yes\"",
            &[gd("mcp_auth = \"yes\"")],
            None,
            e(
                "[daemon].mcp_auth must be true or false",
                "bool_type@daemon.mcp_auth",
            ),
        ),
        c(
            "daemon.remote_access=true",
            &[gd("remote_access = true")],
            None,
            o("81206fd6fe5ba03b"),
        ),
        c(
            "daemon.remote_access=\"yes\"",
            &[gd("remote_access = \"yes\"")],
            None,
            e(
                "[daemon].remote_access must be true or false",
                "bool_type@daemon.remote_access",
            ),
        ),
        c(
            "daemon.remote_access=0",
            &[gd("remote_access = 0")],
            None,
            e(
                "[daemon].remote_access must be true or false",
                "bool_type@daemon.remote_access",
            ),
        ),
        c(
            "daemon.quota_threshold_percent=0",
            &[gd("quota_threshold_percent = 0")],
            None,
            e(
                "[daemon].quota_threshold_percent must be an integer from 1 to 100",
                "greater_than_equal@daemon.quota_threshold_percent",
            ),
        ),
        c(
            "daemon.quota_threshold_percent=1",
            &[gd("quota_threshold_percent = 1")],
            None,
            o("a24238a942298e8a"),
        ),
        c(
            "daemon.quota_threshold_percent=100",
            &[gd("quota_threshold_percent = 100")],
            None,
            o("f04b9c89663a90b0"),
        ),
        c(
            "daemon.quota_threshold_percent=101",
            &[gd("quota_threshold_percent = 101")],
            None,
            e(
                "[daemon].quota_threshold_percent must be an integer from 1 to 100",
                "less_than_equal@daemon.quota_threshold_percent",
            ),
        ),
        c(
            "daemon.quota_threshold_percent=true",
            &[gd("quota_threshold_percent = true")],
            None,
            e(
                "[daemon].quota_threshold_percent must be an integer from 1 to 100",
                "int_type@daemon.quota_threshold_percent",
            ),
        ),
        c(
            "daemon.quota_threshold_percent=95.5",
            &[gd("quota_threshold_percent = 95.5")],
            None,
            e(
                "[daemon].quota_threshold_percent must be an integer from 1 to 100",
                "int_type@daemon.quota_threshold_percent",
            ),
        ),
        c(
            "daemon.quota_threshold_percent=\"95\"",
            &[gd("quota_threshold_percent = \"95\"")],
            None,
            e(
                "[daemon].quota_threshold_percent must be an integer from 1 to 100",
                "int_type@daemon.quota_threshold_percent",
            ),
        ),
        c(
            "daemon.quota_poll_interval_s=0",
            &[gd("quota_poll_interval_s = 0")],
            None,
            e(
                "Configuration setting must be a positive integer",
                "greater_than_equal@daemon.quota_poll_interval_s",
            ),
        ),
        c(
            "daemon.quota_poll_interval_s=60",
            &[gd("quota_poll_interval_s = 60")],
            None,
            o("8685054020c21f2b"),
        ),
        c(
            "daemon.quota_poll_interval_s=\"300\"",
            &[gd("quota_poll_interval_s = \"300\"")],
            None,
            e(
                "Configuration setting must be a positive integer",
                "int_type@daemon.quota_poll_interval_s",
            ),
        ),
        c(
            "daemon.quota_poll_interval_s=-1",
            &[gd("quota_poll_interval_s = -1")],
            None,
            e(
                "Configuration setting must be a positive integer",
                "greater_than_equal@daemon.quota_poll_interval_s",
            ),
        ),
        c(
            "daemon.default_strategy=\"round-robin\"",
            &[gd("default_strategy = \"round-robin\"")],
            None,
            o("6a254dd816839a28"),
        ),
        c(
            "daemon.default_strategy=\"weighted\"",
            &[gd("default_strategy = \"weighted\"")],
            None,
            o("719c1d89dc9f94cf"),
        ),
        c(
            "daemon.default_strategy=\"random\"",
            &[gd("default_strategy = \"random\"")],
            None,
            e(
                "[daemon].default_strategy must be one of: quota-first, round-robin, quota-balanced, weighted, least-active",
                "literal_error@daemon.default_strategy",
            ),
        ),
        c(
            "daemon.default_strategy=5",
            &[gd("default_strategy = 5")],
            None,
            e(
                "[daemon].default_strategy must be one of: quota-first, round-robin, quota-balanced, weighted, least-active",
                "literal_error@daemon.default_strategy",
            ),
        ),
        c(
            "daemon.default_strategy=\"\"",
            &[gd("default_strategy = \"\"")],
            None,
            e(
                "[daemon].default_strategy must be one of: quota-first, round-robin, quota-balanced, weighted, least-active",
                "literal_error@daemon.default_strategy",
            ),
        ),
        c(
            "daemon.default_strategy=\"ROUND-ROBIN\"",
            &[gd("default_strategy = \"ROUND-ROBIN\"")],
            None,
            e(
                "[daemon].default_strategy must be one of: quota-first, round-robin, quota-balanced, weighted, least-active",
                "literal_error@daemon.default_strategy",
            ),
        ),
        c(
            "daemon.session_ask_timeout_s=29",
            &[gd("session_ask_timeout_s = 29")],
            None,
            e(
                "Configuration setting must be a positive integer",
                "greater_than_equal@daemon.session_ask_timeout_s",
            ),
        ),
        c(
            "daemon.session_ask_timeout_s=30",
            &[gd("session_ask_timeout_s = 30")],
            None,
            o("317c182a95f3bdb6"),
        ),
        c(
            "daemon.session_ask_timeout_s=3540",
            &[gd("session_ask_timeout_s = 3540")],
            None,
            o("474797548dc5af06"),
        ),
        c(
            "daemon.session_ask_timeout_s=3541",
            &[gd("session_ask_timeout_s = 3541")],
            None,
            e(
                "Configuration setting must be a positive integer",
                "less_than_equal@daemon.session_ask_timeout_s",
            ),
        ),
        c(
            "daemon.session_ask_timeout_s=\"600\"",
            &[gd("session_ask_timeout_s = \"600\"")],
            None,
            e(
                "Configuration setting must be a positive integer",
                "int_type@daemon.session_ask_timeout_s",
            ),
        ),
        c(
            "daemon.host_job_lease_s=0",
            &[gd("host_job_lease_s = 0")],
            None,
            e(
                "Configuration setting must be a positive integer",
                "greater_than_equal@daemon.host_job_lease_s",
            ),
        ),
        c(
            "daemon.host_job_lease_s=90",
            &[gd("host_job_lease_s = 90")],
            None,
            o("39d856b70bd67a9d"),
        ),
        c(
            "daemon.host_job_lease_s=-1",
            &[gd("host_job_lease_s = -1")],
            None,
            e(
                "Configuration setting must be a positive integer",
                "greater_than_equal@daemon.host_job_lease_s",
            ),
        ),
        c(
            "daemon.host_job_lease_s=\"60\"",
            &[gd("host_job_lease_s = \"60\"")],
            None,
            e(
                "Configuration setting must be a positive integer",
                "int_type@daemon.host_job_lease_s",
            ),
        ),
        c(
            "daemon.unknown_key=1",
            &[gd("unknown_key = 1")],
            None,
            e(
                "Unsupported daemon settings",
                "extra_forbidden@daemon.unknown_key",
            ),
        ),
        c(
            "daemon.history_turns=8",
            &[gd("history_turns = 8")],
            None,
            e(
                "Unsupported daemon settings",
                "extra_forbidden@daemon.history_turns",
            ),
        ),
        c(
            "daemon.max<base",
            &[gd(
                "breaker_base_cooldown_s = 80\nbreaker_max_cooldown_s = 60",
            )],
            None,
            e(
                "[daemon].breaker_max_cooldown_s must be >= breaker_base_cooldown_s",
                "breaker_order@daemon.breaker_max_cooldown_s",
            ),
        ),
        c(
            "daemon.max<base-bad-base",
            &[gd(
                "breaker_base_cooldown_s = \"x\"\nbreaker_max_cooldown_s = 60",
            )],
            None,
            e(
                "Configuration setting must be a positive integer",
                "int_type@daemon.breaker_base_cooldown_s",
            ),
        ),
        c(
            "daemon.max==base",
            &[gd(
                "breaker_base_cooldown_s = 80\nbreaker_max_cooldown_s = 80",
            )],
            None,
            o("680ab48ad4db22ae"),
        ),
        c(
            "daemon.missing",
            &[raw(
                "schema_version = 4\n[[targets]]\nid='a'\nbackend='pi'\n[profiles.p]\nworker='a'\n",
            )],
            None,
            e("Missing required [daemon] section", "missing@daemon"),
        ),
        c(
            "daemon.not-table",
            &[
                g0(),
                rep("[daemon]\ndefault_profile = \"balanced\"", "daemon = 5", -1),
            ],
            None,
            e("[daemon] must be a TOML table", "model_type@daemon"),
        ),
        c(
            "daemon.empty-table",
            &[g0(), rep("default_profile = \"balanced\"", "", -1)],
            None,
            e(
                "[daemon].default_profile must be set",
                "missing@daemon.default_profile",
            ),
        ),
        c(
            "target.id=\"\"",
            &[
                g0(),
                rep(
                    "id = \"primary\"\nbackend = \"codex\"",
                    "id = \"\"\nbackend = \"codex\"",
                    -1,
                ),
            ],
            None,
            e("Invalid target declaration", "empty_string@targets.0.id"),
        ),
        c(
            "target.id=\"  \"",
            &[
                g0(),
                rep(
                    "id = \"primary\"\nbackend = \"codex\"",
                    "id = \"  \"\nbackend = \"codex\"",
                    -1,
                ),
            ],
            None,
            e("Invalid target declaration", "empty_string@targets.0.id"),
        ),
        c(
            "target.id=5",
            &[
                g0(),
                rep(
                    "id = \"primary\"\nbackend = \"codex\"",
                    "id = 5\nbackend = \"codex\"",
                    -1,
                ),
            ],
            None,
            e("Invalid target declaration", "string_type@targets.0.id"),
        ),
        c(
            "target.id=\" x \"",
            &[
                g0(),
                rep(
                    "id = \"primary\"\nbackend = \"codex\"",
                    "id = \" x \"\nbackend = \"codex\"",
                    -1,
                ),
            ],
            None,
            o("9ea4073898c0d8a2"),
        ),
        c(
            "target.backend=\"claude\"",
            &[
                g0(),
                rep(
                    "id = \"primary\"\nbackend = \"codex\"",
                    "id = \"primary\"\nbackend = \"claude\"",
                    -1,
                ),
            ],
            None,
            o("454759254f0f3555"),
        ),
        c(
            "target.backend=\"agy\"",
            &[
                g0(),
                rep(
                    "id = \"primary\"\nbackend = \"codex\"",
                    "id = \"primary\"\nbackend = \"agy\"",
                    -1,
                ),
            ],
            None,
            o("0a95398f36daaeed"),
        ),
        c(
            "target.backend=\"nope\"",
            &[
                g0(),
                rep(
                    "id = \"primary\"\nbackend = \"codex\"",
                    "id = \"primary\"\nbackend = \"nope\"",
                    -1,
                ),
            ],
            None,
            e(
                "Invalid target declaration",
                "literal_error@targets.0.backend",
            ),
        ),
        c(
            "target.backend=3",
            &[
                g0(),
                rep(
                    "id = \"primary\"\nbackend = \"codex\"",
                    "id = \"primary\"\nbackend = 3",
                    -1,
                ),
            ],
            None,
            e(
                "Invalid target declaration",
                "literal_error@targets.0.backend",
            ),
        ),
        c(
            "target.backend=[\"codex\"]",
            &[
                g0(),
                rep(
                    "id = \"primary\"\nbackend = \"codex\"",
                    "id = \"primary\"\nbackend = [\"codex\"]",
                    -1,
                ),
            ],
            None,
            e(
                "Invalid target declaration",
                "literal_error@targets.0.backend",
            ),
        ),
        c(
            "target.backend=true",
            &[
                g0(),
                rep(
                    "id = \"primary\"\nbackend = \"codex\"",
                    "id = \"primary\"\nbackend = true",
                    -1,
                ),
            ],
            None,
            e(
                "Invalid target declaration",
                "literal_error@targets.0.backend",
            ),
        ),
        c(
            "target.model=\"m\"",
            &[gt("model = \"m\"")],
            None,
            o("1678f09d3567cdaf"),
        ),
        c(
            "target.model=1",
            &[gt("model = 1")],
            None,
            e(
                "Target settings must be strings",
                "string_type@targets.0.model",
            ),
        ),
        c(
            "target.model=true",
            &[gt("model = true")],
            None,
            e(
                "Target settings must be strings",
                "string_type@targets.0.model",
            ),
        ),
        c(
            "target.backend_profile=\"p\"",
            &[gt("backend_profile = \"p\"")],
            None,
            o("03574f3e39041e03"),
        ),
        c(
            "target.backend_profile=1.5",
            &[gt("backend_profile = 1.5")],
            None,
            e(
                "Target backend_profile must be a string",
                "string_type@targets.0.backend_profile",
            ),
        ),
        c(
            "target.backend_profile=false",
            &[gt("backend_profile = false")],
            None,
            e(
                "Target backend_profile must be a string",
                "string_type@targets.0.backend_profile",
            ),
        ),
        c(
            "target.reasoning=\"high\"",
            &[gt("reasoning = \"high\"")],
            None,
            o("1a9eb57759069cc2"),
        ),
        c(
            "target.reasoning=5",
            &[gt("reasoning = 5")],
            None,
            e(
                "Target settings must be strings",
                "string_type@targets.0.reasoning",
            ),
        ),
        c(
            "target.reasoning=true",
            &[gt("reasoning = true")],
            None,
            e(
                "Target settings must be strings",
                "string_type@targets.0.reasoning",
            ),
        ),
        c(
            "target.system_prompt=\"sp\"",
            &[gt("system_prompt = \"sp\"")],
            None,
            o("089aa01fcb82a803"),
        ),
        c(
            "target.system_prompt=2",
            &[gt("system_prompt = 2")],
            None,
            e(
                "Target settings must be strings",
                "string_type@targets.0.system_prompt",
            ),
        ),
        c(
            "target.args=[\"--a\", \"b\"]",
            &[gt("args = [\"--a\", \"b\"]")],
            None,
            o("416fb44d7011fb03"),
        ),
        c(
            "target.args=\"--x\"",
            &[gt("args = \"--x\"")],
            None,
            e(
                "Target args must be a list of strings",
                "list_type@targets.0.args",
            ),
        ),
        c(
            "target.args=5",
            &[gt("args = 5")],
            None,
            e(
                "Target args must be a list of strings",
                "list_type@targets.0.args",
            ),
        ),
        c(
            "target.args=[1]",
            &[gt("args = [1]")],
            None,
            e(
                "Target args must be a list of strings",
                "string_type@targets.0.args.0",
            ),
        ),
        c(
            "target.args=[\"a\", false]",
            &[gt("args = [\"a\", false]")],
            None,
            e(
                "Target args must be a list of strings",
                "string_type@targets.0.args.1",
            ),
        ),
        c(
            "target.args=[\"--\"]",
            &[gt("args = [\"--\"]")],
            None,
            e(
                "Target args cannot contain the reserved token",
                "args_reserved_token@targets.0.args",
            ),
        ),
        c(
            "target.args=[\"a\\u0000b\"]",
            &[gt("args = [\"a\\u0000b\"]")],
            None,
            e(
                "Target args cannot contain NUL bytes",
                "args_nul@targets.0.args",
            ),
        ),
        c(
            "target.args=[\"--cd\", \"x\"]",
            &[gt("args = [\"--cd\", \"x\"]")],
            None,
            e(
                "Codex target args cannot override the workspace root",
                "args_workspace_override@targets.0.args",
            ),
        ),
        c(
            "target.args=[\"--cd=x\"]",
            &[gt("args = [\"--cd=x\"]")],
            None,
            e(
                "Codex target args cannot override the workspace root",
                "args_workspace_override@targets.0.args",
            ),
        ),
        c(
            "target.args=[\"-C\", \"x\"]",
            &[gt("args = [\"-C\", \"x\"]")],
            None,
            e(
                "Codex target args cannot override the workspace root",
                "args_workspace_override@targets.0.args",
            ),
        ),
        c(
            "target.args=[\"-Cx\"]",
            &[gt("args = [\"-Cx\"]")],
            None,
            e(
                "Codex target args cannot override the workspace root",
                "args_workspace_override@targets.0.args",
            ),
        ),
        c(
            "target.args=[\"-C\"]",
            &[gt("args = [\"-C\"]")],
            None,
            e(
                "Codex target args cannot override the workspace root",
                "args_workspace_override@targets.0.args",
            ),
        ),
        c(
            "target.max_concurrency=0",
            &[gt("max_concurrency = 0")],
            None,
            e(
                "Target setting must be a positive integer",
                "greater_than_equal@targets.0.max_concurrency",
            ),
        ),
        c(
            "target.max_concurrency=3",
            &[gt("max_concurrency = 3")],
            None,
            o("2bd5548aa661e6f3"),
        ),
        c(
            "target.max_concurrency=-1",
            &[gt("max_concurrency = -1")],
            None,
            e(
                "Target setting must be a positive integer",
                "greater_than_equal@targets.0.max_concurrency",
            ),
        ),
        c(
            "target.max_concurrency=\"2\"",
            &[gt("max_concurrency = \"2\"")],
            None,
            e(
                "Target setting must be a positive integer",
                "int_type@targets.0.max_concurrency",
            ),
        ),
        c(
            "target.max_concurrency=1.0",
            &[gt("max_concurrency = 1.0")],
            None,
            e(
                "Target setting must be a positive integer",
                "int_type@targets.0.max_concurrency",
            ),
        ),
        c(
            "target.max_concurrency=true",
            &[gt("max_concurrency = true")],
            None,
            e(
                "Target setting must be a positive integer",
                "int_type@targets.0.max_concurrency",
            ),
        ),
        c(
            "target.retry={}",
            &[gt("retry = {}")],
            None,
            o("66b3f98fe57ef1bd"),
        ),
        c(
            "target.retry={ attempts = 2, codes = [\"service_error\", \"auth\"], patterns = [\"x\"] }",
            &[gt(
                "retry = { attempts = 2, codes = [\"service_error\", \"auth\"], patterns = [\"x\"] }",
            )],
            None,
            o("7d22eaa29b89baaf"),
        ),
        c(
            "target.retry={ attempts = -1 }",
            &[gt("retry = { attempts = -1 }")],
            None,
            e(
                "Target has invalid retry settings",
                "greater_than_equal@targets.0.retry.attempts",
            ),
        ),
        c(
            "target.retry={ attempts = true }",
            &[gt("retry = { attempts = true }")],
            None,
            e(
                "Target has invalid retry settings",
                "int_type@targets.0.retry.attempts",
            ),
        ),
        c(
            "target.retry={ attempts = 1.5 }",
            &[gt("retry = { attempts = 1.5 }")],
            None,
            e(
                "Target has invalid retry settings",
                "int_type@targets.0.retry.attempts",
            ),
        ),
        c(
            "target.retry={ attempts = \"2\" }",
            &[gt("retry = { attempts = \"2\" }")],
            None,
            e(
                "Target has invalid retry settings",
                "int_type@targets.0.retry.attempts",
            ),
        ),
        c(
            "target.retry={ codes = \"service_error\" }",
            &[gt("retry = { codes = \"service_error\" }")],
            None,
            e(
                "Target has invalid retry settings",
                "list_type@targets.0.retry.codes",
            ),
        ),
        c(
            "target.retry={ codes = [\"nope\"] }",
            &[gt("retry = { codes = [\"nope\"] }")],
            None,
            e(
                "Unknown retry code",
                "literal_error@targets.0.retry.codes.0",
            ),
        ),
        c(
            "target.retry={ codes = [123] }",
            &[gt("retry = { codes = [123] }")],
            None,
            e(
                "Unknown retry code",
                "literal_error@targets.0.retry.codes.0",
            ),
        ),
        c(
            "target.retry={ codes = [\"\"] }",
            &[gt("retry = { codes = [\"\"] }")],
            None,
            e(
                "Unknown retry code",
                "literal_error@targets.0.retry.codes.0",
            ),
        ),
        c(
            "target.retry={ codes = [\"timeout\", \"nope\", 1] }",
            &[gt("retry = { codes = [\"timeout\", \"nope\", 1] }")],
            None,
            e(
                "Unknown retry code",
                "literal_error@targets.0.retry.codes.1;literal_error@targets.0.retry.codes.2",
            ),
        ),
        c(
            "target.retry={ patterns = \"x\" }",
            &[gt("retry = { patterns = \"x\" }")],
            None,
            e(
                "Target has invalid retry settings",
                "list_type@targets.0.retry.patterns",
            ),
        ),
        c(
            "target.retry={ patterns = [1] }",
            &[gt("retry = { patterns = [1] }")],
            None,
            e(
                "Target has invalid retry settings",
                "string_type@targets.0.retry.patterns.0",
            ),
        ),
        c(
            "target.retry={ patterns = [\"\"] }",
            &[gt("retry = { patterns = [\"\"] }")],
            None,
            e(
                "Target has invalid retry settings",
                "string_too_short@targets.0.retry.patterns.0",
            ),
        ),
        c(
            "target.retry={ patterns = [false, \"\"] }",
            &[gt("retry = { patterns = [false, \"\"] }")],
            None,
            e(
                "Target has invalid retry settings",
                "string_type@targets.0.retry.patterns.0;string_too_short@targets.0.retry.patterns.1",
            ),
        ),
        c(
            "target.retry={ unknown = 1 }",
            &[gt("retry = { unknown = 1 }")],
            None,
            e(
                "Target has invalid retry settings",
                "extra_forbidden@targets.0.retry.unknown",
            ),
        ),
        c(
            "target.retry=2",
            &[gt("retry = 2")],
            None,
            e(
                "Target has invalid retry settings",
                "model_type@targets.0.retry",
            ),
        ),
        c(
            "target.retry=\"x\"",
            &[gt("retry = \"x\"")],
            None,
            e(
                "Target has invalid retry settings",
                "model_type@targets.0.retry",
            ),
        ),
        c(
            "target.retry=[1]",
            &[gt("retry = [1]")],
            None,
            e(
                "Target has invalid retry settings",
                "model_type@targets.0.retry",
            ),
        ),
        c(
            "target.env={ A = \"1\", B = \"2\" }",
            &[gt("env = { A = \"1\", B = \"2\" }")],
            None,
            o("944cc46652bf33d7"),
        ),
        c(
            "target.env={ \"\" = \"1\" }",
            &[gt("env = { \"\" = \"1\" }")],
            None,
            e(
                "Environment key cannot be empty",
                "env_key_empty@targets.0.env",
            ),
        ),
        c(
            "target.env={ \"A=B\" = \"1\" }",
            &[gt("env = { \"A=B\" = \"1\" }")],
            None,
            e(
                "Environment key cannot contain '='",
                "env_key_equals@targets.0.env",
            ),
        ),
        c(
            "target.env={ \"A\\u0000\" = \"1\" }",
            &[gt("env = { \"A\\u0000\" = \"1\" }")],
            None,
            e(
                "Environment key cannot contain NUL bytes",
                "env_key_nul@targets.0.env",
            ),
        ),
        c(
            "target.env={ REFRACT_ASK_X = \"1\" }",
            &[gt("env = { REFRACT_ASK_X = \"1\" }")],
            None,
            e(
                "Environment keys cannot use protected prefix",
                "env_key_reserved@targets.0.env",
            ),
        ),
        c(
            "target.env={ REFRACT_TOKEN = \"1\" }",
            &[gt("env = { REFRACT_TOKEN = \"1\" }")],
            None,
            e(
                "Environment keys cannot use protected prefix",
                "env_key_reserved@targets.0.env",
            ),
        ),
        c(
            "target.env={ A = \"x\\u0000\" }",
            &[gt("env = { A = \"x\\u0000\" }")],
            None,
            e(
                "Environment values cannot contain NUL bytes",
                "env_value_nul@targets.0.env",
            ),
        ),
        c(
            "target.env={ A = \"${HOME}\" }",
            &[gt("env = { A = \"${HOME}\" }")],
            None,
            e(
                "Environment values cannot contain '${'; write the literal value",
                "env_value_interpolation@targets.0.env",
            ),
        ),
        c(
            "target.env={ A = \"$literal\" }",
            &[gt("env = { A = \"$literal\" }")],
            None,
            o("a47992fba97eca96"),
        ),
        c(
            "target.env={ A = 1 }",
            &[gt("env = { A = 1 }")],
            None,
            e(
                "Environment values must be strings",
                "string_type@targets.0.env.A",
            ),
        ),
        c(
            "target.env={ A = true }",
            &[gt("env = { A = true }")],
            None,
            e(
                "Environment values must be strings",
                "string_type@targets.0.env.A",
            ),
        ),
        c(
            "target.env={ A = \"ok\", B = 2, C = \"${x}\" }",
            &[gt("env = { A = \"ok\", B = 2, C = \"${x}\" }")],
            None,
            e(
                "Environment values cannot contain '${'; write the literal value",
                "env_value_interpolation@targets.0.env",
            ),
        ),
        c(
            "target.env=5",
            &[gt("env = 5")],
            None,
            e("Target env must be a TOML table", "dict_type@targets.0.env"),
        ),
        c(
            "target.env=\"x\"",
            &[gt("env = \"x\"")],
            None,
            e("Target env must be a TOML table", "dict_type@targets.0.env"),
        ),
        c(
            "target.env=[\"a\"]",
            &[gt("env = [\"a\"]")],
            None,
            e("Target env must be a TOML table", "dict_type@targets.0.env"),
        ),
        c(
            "target.capabilities=[\"code\"]",
            &[gt("capabilities = [\"code\"]")],
            None,
            e(
                "Unsupported target settings",
                "extra_forbidden@targets.0.capabilities",
            ),
        ),
        c(
            "target.profile=\"work\"",
            &[gt("profile = \"work\"")],
            None,
            e(
                "Unsupported target settings",
                "extra_forbidden@targets.0.profile",
            ),
        ),
        c(
            "target.context_window=1000",
            &[gt("context_window = 1000")],
            None,
            e(
                "Unsupported target settings",
                "extra_forbidden@targets.0.context_window",
            ),
        ),
        c(
            "target.missing-id",
            &[g0(), rep("id = \"primary\"\n", "", 1)],
            None,
            e("Invalid target declaration", "missing@targets.0.id"),
        ),
        c(
            "target.missing-backend",
            &[g0(), rep("backend = \"codex\"\n", "", 1)],
            None,
            e("Invalid target declaration", "missing@targets.0.backend"),
        ),
        c(
            "target.dup-id",
            &[gs("[[targets]]\nid = \"primary\"\nbackend = \"pi\"\n")],
            None,
            e(
                "Target identifiers must be unique",
                "duplicate_target@targets.2",
            ),
        ),
        c(
            "target.dup-id-spaces",
            &[gs("[[targets]]\nid = \" primary \"\nbackend = \"pi\"\n")],
            None,
            e(
                "Target identifiers must be unique",
                "duplicate_target@targets.2",
            ),
        ),
        c(
            "target.item-not-table",
            &[
                g0(),
                rep(
                    "[[targets]]\nid = \"secondary\"\nbackend = \"pi\"\n",
                    "targets = [1]\n",
                    -1,
                ),
            ],
            None,
            e(
                "Unsupported target settings",
                "extra_forbidden@targets.0.targets",
            ),
        ),
        c(
            "targets.empty-table",
            &[
                g0(),
                rep(
                    "[[targets]]\nid = \"primary\"\nbackend = \"codex\"\n",
                    "",
                    -1,
                ),
                rep(
                    "[[targets]]\nid = \"secondary\"\nbackend = \"pi\"\n",
                    "[targets]\n",
                    -1,
                ),
            ],
            None,
            e(
                "[targets] must be a TOML array of tables",
                "list_type@targets",
            ),
        ),
        c(
            "targets.empty-list",
            &[
                g0(),
                rep(
                    "[[targets]]\nid = \"primary\"\nbackend = \"codex\"\n",
                    "",
                    -1,
                ),
                rep(
                    "[[targets]]\nid = \"secondary\"\nbackend = \"pi\"\n",
                    "targets = []\n",
                    -1,
                ),
            ],
            None,
            e(
                "Unsupported daemon settings; Missing required [targets] section",
                "extra_forbidden@daemon.targets;missing@targets",
            ),
        ),
        c(
            "targets.missing",
            &[
                g0(),
                rep(
                    "[[targets]]\nid = \"primary\"\nbackend = \"codex\"\n",
                    "",
                    -1,
                ),
                rep(
                    "[[targets]]\nid = \"secondary\"\nbackend = \"pi\"\n",
                    "",
                    -1,
                ),
            ],
            None,
            e("Missing required [targets] section", "missing@targets"),
        ),
        c(
            "targets.string",
            &[
                g0(),
                rep(
                    "[[targets]]\nid = \"primary\"\nbackend = \"codex\"\n",
                    "",
                    -1,
                ),
                rep(
                    "[[targets]]\nid = \"secondary\"\nbackend = \"pi\"\n",
                    "targets = \"x\"\n",
                    -1,
                ),
            ],
            None,
            e(
                "Unsupported daemon settings; Missing required [targets] section",
                "extra_forbidden@daemon.targets;missing@targets",
            ),
        ),
        c(
            "target.args.agy.\"--\"",
            &[
                g0(),
                rep(
                    "backend = \"codex\"",
                    "backend = \"agy\"\nargs = [\"--\"]",
                    -1,
                ),
            ],
            None,
            e(
                "Target args cannot contain the reserved token",
                "args_reserved_token@targets.0.args",
            ),
        ),
        c(
            "target.args.pi.\"a\\u0000b\"",
            &[
                g0(),
                rep(
                    "backend = \"codex\"",
                    "backend = \"pi\"\nargs = [\"a\\u0000b\"]",
                    -1,
                ),
            ],
            None,
            e(
                "Target args cannot contain NUL bytes",
                "args_nul@targets.0.args",
            ),
        ),
        c(
            "target.args.pi.\"--cd\", \"x\", \"-C\"",
            &[
                g0(),
                rep(
                    "backend = \"codex\"",
                    "backend = \"pi\"\nargs = [\"--cd\", \"x\", \"-C\"]",
                    -1,
                ),
            ],
            None,
            o("61efed2a7687aee0"),
        ),
        c(
            "target.args.claude.\"--\"",
            &[
                g0(),
                rep(
                    "backend = \"codex\"",
                    "backend = \"claude\"\nargs = [\"--\"]",
                    -1,
                ),
            ],
            None,
            e(
                "Target args cannot contain the reserved token",
                "args_reserved_token@targets.0.args",
            ),
        ),
        c(
            "target.args.bad-backend-skips-codex-check",
            &[
                g0(),
                rep(
                    "backend = \"codex\"",
                    "backend = \"nope\"\nargs = [\"--cd\", \"x\"]",
                    -1,
                ),
            ],
            None,
            e(
                "Invalid target declaration",
                "literal_error@targets.0.backend",
            ),
        ),
        c(
            "target.multi-error",
            &[gt(
                "model = 1\nreasoning = 2\nunknown = 3\nmax_concurrency = 0",
            )],
            None,
            e(
                "Target settings must be strings; Target setting must be a positive integer; Unsupported target settings",
                "string_type@targets.0.model;string_type@targets.0.reasoning;greater_than_equal@targets.0.max_concurrency;extra_forbidden@targets.0.unknown",
            ),
        ),
        c(
            "target.many-errors-ordering",
            &[
                g0(),
                rep(
                    "id = \"primary\"\nbackend = \"codex\"",
                    "zzz = 1\nenv = 5\nretry = 2\nargs = 1\nmax_concurrency = 0\nbackend = \"x\"\nid = \"\"",
                    -1,
                ),
            ],
            None,
            e(
                "Invalid target declaration; Target args must be a list of strings; Target setting must be a positive integer; Target has invalid retry settings; Target env must be a TOML table; Unsupported target settings",
                "empty_string@targets.0.id;literal_error@targets.0.backend;list_type@targets.0.args;greater_than_equal@targets.0.max_concurrency;model_type@targets.0.retry;dict_type@targets.0.env;extra_forbidden@targets.0.zzz",
            ),
        ),
        c(
            "schema.2",
            &[g("", "", "", "", Some("schema_version = 2\n"))],
            None,
            e(
                "Unsupported schema_version; expected 4",
                "literal_error@schema_version",
            ),
        ),
        c(
            "schema.4",
            &[g("", "", "", "", Some("schema_version = 4\n"))],
            None,
            o("71bd70d793b4c1d6"),
        ),
        c(
            "schema.3",
            &[g("", "", "", "", Some("schema_version = 3\n"))],
            None,
            e(
                "Unsupported schema_version; expected 4",
                "literal_error@schema_version",
            ),
        ),
        c(
            "schema.5",
            &[g("", "", "", "", Some("schema_version = 5\n"))],
            None,
            e(
                "Unsupported schema_version; expected 4",
                "literal_error@schema_version",
            ),
        ),
        c(
            "schema.\"4\"",
            &[g("", "", "", "", Some("schema_version = \"4\"\n"))],
            None,
            e(
                "Unsupported schema_version; expected 4",
                "literal_error@schema_version",
            ),
        ),
        c(
            "schema.true",
            &[g("", "", "", "", Some("schema_version = true\n"))],
            None,
            e(
                "Unsupported schema_version; expected 4",
                "literal_error@schema_version",
            ),
        ),
        c(
            "schema.4.0",
            &[g("", "", "", "", Some("schema_version = 4.0\n"))],
            None,
            e(
                "Unsupported schema_version; expected 4",
                "literal_error@schema_version",
            ),
        ),
        c(
            "schema.[4]",
            &[g("", "", "", "", Some("schema_version = [4]\n"))],
            None,
            e(
                "Unsupported schema_version; expected 4",
                "literal_error@schema_version",
            ),
        ),
        c(
            "schema.0",
            &[g("", "", "", "", Some("schema_version = 0\n"))],
            None,
            e(
                "Unsupported schema_version; expected 4",
                "literal_error@schema_version",
            ),
        ),
        c(
            "schema.missing",
            &[g("", "", "", "", Some(""))],
            None,
            e("Missing required schema_version", "missing@schema_version"),
        ),
        c(
            "schema.missing+missing-daemon",
            &[raw("x = 1\n")],
            None,
            e(
                "Missing required schema_version; Missing required [daemon] section; Missing required [targets] section; Missing required [profiles] section; Unsupported config sections",
                "missing@schema_version;missing@daemon;missing@targets;missing@profiles;extra_forbidden@x",
            ),
        ),
        c(
            "top.empty",
            &[raw("")],
            None,
            e(
                "Missing required schema_version; Missing required [daemon] section; Missing required [targets] section; Missing required [profiles] section",
                "missing@schema_version;missing@daemon;missing@targets;missing@profiles",
            ),
        ),
        c(
            "top.unknown-sections",
            &[gs("[unknown_section]\nfoo = \"bar\"\n[another]\nx=1\n")],
            None,
            e(
                "Unsupported config sections",
                "extra_forbidden@unknown_section;extra_forbidden@another",
            ),
        ),
        c(
            "top.removed.[langfuse]",
            &[gs("[langfuse]\nenabled = true\n")],
            None,
            e("Unsupported config sections", "extra_forbidden@langfuse"),
        ),
        c(
            "top.removed.[envs.shared]",
            &[gs("[envs.shared]\nA = \"1\"\n")],
            None,
            e("Unsupported config sections", "extra_forbidden@envs"),
        ),
        c(
            "top.removed.[telemetry]",
            &[gs("[telemetry]\nenabled = true\n")],
            None,
            e("Unsupported config sections", "extra_forbidden@telemetry"),
        ),
        c(
            "top.removed.[pricing]",
            &[gs("[pricing]\ncurrency = \"EUR\"\n")],
            None,
            e("Unsupported config sections", "extra_forbidden@pricing"),
        ),
        c(
            "top.removed.[[workspace_setup]]",
            &[gs(
                "[[workspace_setup]]\nroot = \"/repo/a\"\ncopy = [\".env\"]\n",
            )],
            None,
            e(
                "Unsupported config sections",
                "extra_forbidden@workspace_setup",
            ),
        ),
        c(
            "top.removed.routing_profiles = 1",
            &[gs("routing_profiles = 1\n")],
            None,
            o("07e8549d70fa88bc"),
        ),
        c(
            "logging.level = \" debug \"",
            &[gs("[logging]\nlevel = \" debug \"")],
            None,
            o("7c91b70e9b81dea4"),
        ),
        c(
            "logging.level = \"LOUD\"",
            &[gs("[logging]\nlevel = \"LOUD\"")],
            None,
            e("Invalid logging level", "log_level@logging.level"),
        ),
        c(
            "logging.level = \"\"",
            &[gs("[logging]\nlevel = \"\"")],
            None,
            e("Invalid logging level", "log_level@logging.level"),
        ),
        c(
            "logging.level = 5",
            &[gs("[logging]\nlevel = 5")],
            None,
            e("Invalid logging level", "string_type@logging.level"),
        ),
        c(
            "logging.level = true",
            &[gs("[logging]\nlevel = true")],
            None,
            e("Invalid logging level", "string_type@logging.level"),
        ),
        c(
            "logging.level = \"warning\"",
            &[gs("[logging]\nlevel = \"warning\"")],
            None,
            o("d82107900b41ab88"),
        ),
        c(
            "logging.level = \"CRITICAL\"",
            &[gs("[logging]\nlevel = \"CRITICAL\"")],
            None,
            o("75d026893620a4ee"),
        ),
        c(
            "logging.level = \"WARN\"",
            &[gs("[logging]\nlevel = \"WARN\"")],
            None,
            e("Invalid logging level", "log_level@logging.level"),
        ),
        c(
            "logging.file = false",
            &[gs("[logging]\nfile = false")],
            None,
            o("ec92ad46834e3c4f"),
        ),
        c(
            "logging.file = true",
            &[gs("[logging]\nfile = true")],
            None,
            e(
                "logging.file must be a path string or false",
                "log_file_type@logging.file",
            ),
        ),
        c(
            "logging.file = 5",
            &[gs("[logging]\nfile = 5")],
            None,
            e(
                "logging.file must be a path string or false",
                "log_file_type@logging.file",
            ),
        ),
        c(
            "logging.file = ['a']",
            &[gs("[logging]\nfile = ['a']")],
            None,
            e(
                "logging.file must be a path string or false",
                "log_file_type@logging.file",
            ),
        ),
        c(
            "logging.file = \"logs/app.log\"",
            &[gs("[logging]\nfile = \"logs/app.log\"")],
            None,
            o("48063be9ebf4d41c"),
        ),
        c(
            "logging.file = \"\"",
            &[gs("[logging]\nfile = \"\"")],
            None,
            o("e77b0f2e128fbf72"),
        ),
        c(
            "logging.file = \"none\"",
            &[gs("[logging]\nfile = \"none\"")],
            None,
            o("ce10e1b4c04922ab"),
        ),
        c(
            "logging.file = \"None\"",
            &[gs("[logging]\nfile = \"None\"")],
            None,
            o("1599f5312eb2973c"),
        ),
        c(
            "logging.file = \"OFF\"",
            &[gs("[logging]\nfile = \"OFF\"")],
            None,
            o("bee14c828c376b4c"),
        ),
        c(
            "logging.file = \"-\"",
            &[gs("[logging]\nfile = \"-\"")],
            None,
            o("694151c2306680d3"),
        ),
        c(
            "logging.file = \"  \"",
            &[gs("[logging]\nfile = \"  \"")],
            None,
            o("17a5631551a00f37"),
        ),
        c(
            "logging.file = \"false\"",
            &[gs("[logging]\nfile = \"false\"")],
            None,
            o("db4e1635490b178f"),
        ),
        c(
            "logging.max_bytes = 0",
            &[gs("[logging]\nmax_bytes = 0")],
            None,
            e(
                "logging.max_bytes must be at least 1",
                "greater_than_equal@logging.max_bytes",
            ),
        ),
        c(
            "logging.max_bytes = \"5\"",
            &[gs("[logging]\nmax_bytes = \"5\"")],
            None,
            e(
                "Logging retention settings must be integers",
                "int_type@logging.max_bytes",
            ),
        ),
        c(
            "logging.max_bytes = 1.9",
            &[gs("[logging]\nmax_bytes = 1.9")],
            None,
            e(
                "Logging retention settings must be integers",
                "int_type@logging.max_bytes",
            ),
        ),
        c(
            "logging.max_bytes = true",
            &[gs("[logging]\nmax_bytes = true")],
            None,
            e(
                "Logging retention settings must be integers",
                "int_type@logging.max_bytes",
            ),
        ),
        c(
            "logging.max_bytes = 5",
            &[gs("[logging]\nmax_bytes = 5")],
            None,
            o("2973b309df7b9e8f"),
        ),
        c(
            "logging.backup_count = -1",
            &[gs("[logging]\nbackup_count = -1")],
            None,
            e(
                "logging.backup_count must be at least 0",
                "greater_than_equal@logging.backup_count",
            ),
        ),
        c(
            "logging.backup_count = 0",
            &[gs("[logging]\nbackup_count = 0")],
            None,
            o("6e38dbb3d68cfa75"),
        ),
        c(
            "logging.backup_count = 2.7",
            &[gs("[logging]\nbackup_count = 2.7")],
            None,
            e(
                "Logging retention settings must be integers",
                "int_type@logging.backup_count",
            ),
        ),
        c(
            "logging.backup_count = \"1\"",
            &[gs("[logging]\nbackup_count = \"1\"")],
            None,
            e(
                "Logging retention settings must be integers",
                "int_type@logging.backup_count",
            ),
        ),
        c(
            "logging.format = \"json\"",
            &[gs("[logging]\nformat = \"json\"")],
            None,
            e(
                "Unsupported logging settings",
                "extra_forbidden@logging.format",
            ),
        ),
        c(
            "logging.console = true",
            &[gs("[logging]\nconsole = true")],
            None,
            e(
                "Unsupported logging settings",
                "extra_forbidden@logging.console",
            ),
        ),
        c(
            "logging.capture_warnings = true",
            &[gs("[logging]\ncapture_warnings = true")],
            None,
            e(
                "Unsupported logging settings",
                "extra_forbidden@logging.capture_warnings",
            ),
        ),
        c(
            "logging.level = \"info\";max_bytes = 0;unknown = 1",
            &[gs(
                "[logging]\nlevel = \"info\"\nmax_bytes = 0\nunknown = 1",
            )],
            None,
            e(
                "logging.max_bytes must be at least 1; Unsupported logging settings",
                "greater_than_equal@logging.max_bytes;extra_forbidden@logging.unknown",
            ),
        ),
        c(
            "logging.not-table",
            &[gs("logging = 5")],
            None,
            o("170bb58d99abe9ff"),
        ),
        c(
            "logging.empty",
            &[gs("[logging]\n")],
            None,
            o("d036031763e7a67a"),
        ),
        c(
            "notifications.enabled = true",
            &[gs("[notifications]\nenabled = true")],
            None,
            o("69f4cfdeaabf35ae"),
        ),
        c(
            "notifications.enabled = false",
            &[gs("[notifications]\nenabled = false")],
            None,
            o("4a0ed5fdd714e146"),
        ),
        c(
            "notifications.enabled = \"yes\"",
            &[gs("[notifications]\nenabled = \"yes\"")],
            None,
            e(
                "notifications.enabled must be true or false",
                "bool_type@notifications.enabled",
            ),
        ),
        c(
            "notifications.enabled = 1",
            &[gs("[notifications]\nenabled = 1")],
            None,
            e(
                "notifications.enabled must be true or false",
                "bool_type@notifications.enabled",
            ),
        ),
        c(
            "notifications.extra = 1",
            &[gs("[notifications]\nextra = 1")],
            None,
            e(
                "Unsupported notifications settings",
                "extra_forbidden@notifications.extra",
            ),
        ),
        c(
            "notifications.scalar",
            &[gs("notifications = 1")],
            None,
            o("f16dd79cbb9e28b2"),
        ),
        c(
            "checkpoint.max_bytes = 100",
            &[gs("[checkpoint]\nmax_bytes = 100")],
            None,
            o("8cbfa17a2ab86071"),
        ),
        c(
            "checkpoint.max_bytes = 0",
            &[gs("[checkpoint]\nmax_bytes = 0")],
            None,
            e(
                "Invalid configuration",
                "greater_than_equal@checkpoint.max_bytes",
            ),
        ),
        c(
            "checkpoint.max_bytes = \"1\"",
            &[gs("[checkpoint]\nmax_bytes = \"1\"")],
            None,
            e("Invalid configuration", "int_type@checkpoint.max_bytes"),
        ),
        c(
            "checkpoint.max_file_bytes = 5",
            &[gs("[checkpoint]\nmax_file_bytes = 5")],
            None,
            o("1a6e0d9e8ce0afce"),
        ),
        c(
            "checkpoint.max_file_bytes = -1",
            &[gs("[checkpoint]\nmax_file_bytes = -1")],
            None,
            e(
                "Invalid configuration",
                "greater_than_equal@checkpoint.max_file_bytes",
            ),
        ),
        c(
            "checkpoint.exclude = [\"*.log\"]",
            &[gs("[checkpoint]\nexclude = [\"*.log\"]")],
            None,
            o("f9488d813f7f7434"),
        ),
        c(
            "checkpoint.exclude = [\" \"]",
            &[gs("[checkpoint]\nexclude = [\" \"]")],
            None,
            e("Invalid configuration", "exclude_glob@checkpoint.exclude"),
        ),
        c(
            "checkpoint.exclude = [\"\"]",
            &[gs("[checkpoint]\nexclude = [\"\"]")],
            None,
            e("Invalid configuration", "exclude_glob@checkpoint.exclude"),
        ),
        c(
            "checkpoint.exclude = [\"a\\u0000b\"]",
            &[gs("[checkpoint]\nexclude = [\"a\\u0000b\"]")],
            None,
            e("Invalid configuration", "exclude_glob@checkpoint.exclude"),
        ),
        c(
            "checkpoint.exclude = \"x\"",
            &[gs("[checkpoint]\nexclude = \"x\"")],
            None,
            e("Invalid configuration", "list_type@checkpoint.exclude"),
        ),
        c(
            "checkpoint.exclude = [1]",
            &[gs("[checkpoint]\nexclude = [1]")],
            None,
            e("Invalid configuration", "string_type@checkpoint.exclude.0"),
        ),
        c(
            "checkpoint.exclude = [1, \" \"]",
            &[gs("[checkpoint]\nexclude = [1, \" \"]")],
            None,
            e("Invalid configuration", "exclude_glob@checkpoint.exclude"),
        ),
        c(
            "checkpoint.exclude = [\" \", 1]",
            &[gs("[checkpoint]\nexclude = [\" \", 1]")],
            None,
            e("Invalid configuration", "exclude_glob@checkpoint.exclude"),
        ),
        c(
            "checkpoint.patch_exclude = [\"gen/\"]",
            &[gs("[checkpoint]\npatch_exclude = [\"gen/\"]")],
            None,
            o("f144de3b3a67bd15"),
        ),
        c(
            "checkpoint.patch_exclude = [\" \"]",
            &[gs("[checkpoint]\npatch_exclude = [\" \"]")],
            None,
            e(
                "Invalid configuration",
                "exclude_glob@checkpoint.patch_exclude",
            ),
        ),
        c(
            "checkpoint.patch_exclude = [\"\"]",
            &[gs("[checkpoint]\npatch_exclude = [\"\"]")],
            None,
            e(
                "Invalid configuration",
                "exclude_glob@checkpoint.patch_exclude",
            ),
        ),
        c(
            "checkpoint.patch_exclude = [\"a\\u0000b\"]",
            &[gs("[checkpoint]\npatch_exclude = [\"a\\u0000b\"]")],
            None,
            e(
                "Invalid configuration",
                "exclude_glob@checkpoint.patch_exclude",
            ),
        ),
        c(
            "checkpoint.patch_exclude = 5",
            &[gs("[checkpoint]\npatch_exclude = 5")],
            None,
            e(
                "Invalid configuration",
                "list_type@checkpoint.patch_exclude",
            ),
        ),
        c(
            "checkpoint.unknown = 1",
            &[gs("[checkpoint]\nunknown = 1")],
            None,
            e(
                "Unsupported checkpoint settings",
                "extra_forbidden@checkpoint.unknown",
            ),
        ),
        c(
            "checkpoint.exclude = [\"a\", \"b\"];patch_exclude = [\"c\"]",
            &[gs(
                "[checkpoint]\nexclude = [\"a\", \"b\"]\npatch_exclude = [\"c\"]",
            )],
            None,
            o("f5fd9fd0089397e5"),
        ),
        c(
            "checkpoint.scalar",
            &[gs("checkpoint = 1")],
            None,
            o("54b6f3b61c9bb6eb"),
        ),
        c(
            "telegram.user_id = 42",
            &[gs("[telegram]\nuser_id = 42")],
            None,
            o("b86c0d2cc691d789"),
        ),
        c(
            "telegram.user_id = 0",
            &[gs("[telegram]\nuser_id = 0")],
            None,
            e(
                "Invalid configuration",
                "greater_than_equal@telegram.user_id",
            ),
        ),
        c(
            "telegram.user_id = -1",
            &[gs("[telegram]\nuser_id = -1")],
            None,
            e(
                "Invalid configuration",
                "greater_than_equal@telegram.user_id",
            ),
        ),
        c(
            "telegram.user_id = \"42\"",
            &[gs("[telegram]\nuser_id = \"42\"")],
            None,
            e("Invalid configuration", "int_type@telegram.user_id"),
        ),
        c(
            "telegram.user_id = 4.5",
            &[gs("[telegram]\nuser_id = 4.5")],
            None,
            e("Invalid configuration", "int_type@telegram.user_id"),
        ),
        c(
            "telegram.",
            &[gs("[telegram]\n")],
            None,
            e("Missing required setting", "missing@telegram.user_id"),
        ),
        c(
            "telegram.user_id = 42;port = 8080",
            &[gs("[telegram]\nuser_id = 42\nport = 8080")],
            None,
            e(
                "Unsupported telegram settings",
                "extra_forbidden@telegram.port",
            ),
        ),
        c(
            "telegram.user_id = 42;host = \"x\"",
            &[gs("[telegram]\nuser_id = 42\nhost = \"x\"")],
            None,
            e(
                "Unsupported telegram settings",
                "extra_forbidden@telegram.host",
            ),
        ),
        c(
            "telegram.user_id = 42;public_url = \"x\"",
            &[gs("[telegram]\nuser_id = 42\npublic_url = \"x\"")],
            None,
            e(
                "Unsupported telegram settings",
                "extra_forbidden@telegram.public_url",
            ),
        ),
        c(
            "telegram.scalar",
            &[gs("telegram = 5")],
            None,
            o("abfb80e1bd326870"),
        ),
        c(
            "entry.Bad = \"t1\"",
            &[gp("[profiles.a]\nadvise = \"t1\"\nBad = \"t1\"\n", "")],
            None,
            o("5ce10dae5f997c6b"),
        ),
        c(
            "entry.x = \"zzz\"",
            &[gp("[profiles.a]\nadvise = \"t1\"\nx = \"zzz\"\n", "")],
            None,
            o("3f7358ad79b6a174"),
        ),
        c(
            "entry.x = [\"t1\", \"t1\"]",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = [\"t1\", \"t1\"]\n",
                "",
            )],
            None,
            o("8122b6220b668e27"),
        ),
        c(
            "entry.x = { targets = [\"t1\"], timeout_s = -1 }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], timeout_s = -1 }\n",
                "",
            )],
            None,
            o("6d879189fb5073c9"),
        ),
        c(
            "entry.x = { targets = [\"t1\"], reasoning = \"HIGH\" }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], reasoning = \"HIGH\" }\n",
                "",
            )],
            None,
            o("6549c99fed54fbe4"),
        ),
        c(
            "entry.x = { targets = [\"t1\"], reasoning = \"turbo\" }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], reasoning = \"turbo\" }\n",
                "",
            )],
            None,
            o("09d5b62363a9887b"),
        ),
        c(
            "entry.x = { targets = [\"t1\"], reasoning = \" high \" }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], reasoning = \" high \" }\n",
                "",
            )],
            None,
            o("48ee1eb2ad626dec"),
        ),
        c(
            "entry.x = { targets = [\"t1\"], reasoning = 5 }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], reasoning = 5 }\n",
                "",
            )],
            None,
            o("8b90041ac61e69d4"),
        ),
        c(
            "entry.x = { targets = [\"t1\"], reasoning = \"high\" }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], reasoning = \"high\" }\n",
                "",
            )],
            None,
            o("f97755daa25a8e15"),
        ),
        c(
            "entry.x = { targets = [\"t1\"], strategy = \"random\" }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], strategy = \"random\" }\n",
                "",
            )],
            None,
            o("94f4f171fbaeb78a"),
        ),
        c(
            "entry.dstrat.x = { targets = [\"t1\"], strategy = \"random\" }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], strategy = \"random\" }\n",
                "default_strategy = \"weighted\"",
            )],
            None,
            o("28f5cade706ffb3d"),
        ),
        c(
            "entry.x = { targets = [\"t1\"], strategy = \"\" }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], strategy = \"\" }\n",
                "",
            )],
            None,
            o("347f45f39b2c5327"),
        ),
        c(
            "entry.dstrat.x = { targets = [\"t1\"], strategy = \"\" }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], strategy = \"\" }\n",
                "default_strategy = \"weighted\"",
            )],
            None,
            o("3c88b10d573e5df8"),
        ),
        c(
            "entry.x = { targets = [\"t1\"], strategy = \"ROUND-ROBIN\" }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], strategy = \"ROUND-ROBIN\" }\n",
                "",
            )],
            None,
            o("73f2be8144fc18a3"),
        ),
        c(
            "entry.dstrat.x = { targets = [\"t1\"], strategy = \"ROUND-ROBIN\" }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], strategy = \"ROUND-ROBIN\" }\n",
                "default_strategy = \"weighted\"",
            )],
            None,
            o("b6ed2187214b7290"),
        ),
        c(
            "entry.x = { targets = [\"t1\"], strategy = 5 }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], strategy = 5 }\n",
                "",
            )],
            None,
            o("73c979c7cf153c20"),
        ),
        c(
            "entry.dstrat.x = { targets = [\"t1\"], strategy = 5 }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], strategy = 5 }\n",
                "default_strategy = \"weighted\"",
            )],
            None,
            o("362df01098bed493"),
        ),
        c(
            "entry.x = { targets = [\"t1\"], strategy = \"weighted\" }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], strategy = \"weighted\" }\n",
                "",
            )],
            None,
            o("c2d25881438db0e9"),
        ),
        c(
            "entry.dstrat.x = { targets = [\"t1\"], strategy = \"weighted\" }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], strategy = \"weighted\" }\n",
                "default_strategy = \"weighted\"",
            )],
            None,
            o("6477202a963ad1b9"),
        ),
        c(
            "entry.x = 5",
            &[gp("[profiles.a]\nadvise = \"t1\"\nx = 5\n", "")],
            None,
            o("c9fea74723b43863"),
        ),
        c(
            "entry.x = true",
            &[gp("[profiles.a]\nadvise = \"t1\"\nx = true\n", "")],
            None,
            o("95c1f56780082fd7"),
        ),
        c(
            "entry.x = 1.5",
            &[gp("[profiles.a]\nadvise = \"t1\"\nx = 1.5\n", "")],
            None,
            o("bf93e7eecc80c8de"),
        ),
        c(
            "entry.x = \"\"",
            &[gp("[profiles.a]\nadvise = \"t1\"\nx = \"\"\n", "")],
            None,
            o("f09f4cb77681ab02"),
        ),
        c(
            "entry.x = []",
            &[gp("[profiles.a]\nadvise = \"t1\"\nx = []\n", "")],
            None,
            o("d56e299d26fa8e2c"),
        ),
        c(
            "entry.x = {}",
            &[gp("[profiles.a]\nadvise = \"t1\"\nx = {}\n", "")],
            None,
            o("13e8653630c33dca"),
        ),
        c(
            "entry.x = { targets = [] }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [] }\n",
                "",
            )],
            None,
            o("e89bcb4bdf47e051"),
        ),
        c(
            "entry.x = { targets = [1] }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [1] }\n",
                "",
            )],
            None,
            o("87a1200d4ca2230e"),
        ),
        c(
            "entry.x = { targets = \"t1\" }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = \"t1\" }\n",
                "",
            )],
            None,
            o("2c455b493647db2e"),
        ),
        c(
            "entry.x = { targets = \"zzz\" }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = \"zzz\" }\n",
                "",
            )],
            None,
            o("311ca039a1aabe3f"),
        ),
        c(
            "entry.x = { targets = [\"t1\"], extra = 1 }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], extra = 1 }\n",
                "",
            )],
            None,
            o("edbb823b979988b2"),
        ),
        c(
            "entry.x = { targets = [\"t1\"], timeout_s = true }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], timeout_s = true }\n",
                "",
            )],
            None,
            o("c799ba3cc7586af4"),
        ),
        c(
            "entry.x = { targets = [\"t1\"], timeout_s = 1.5 }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], timeout_s = 1.5 }\n",
                "",
            )],
            None,
            o("f73c15b952bf9b2e"),
        ),
        c(
            "entry.x = { targets = [\"t1\"], timeout_s = \"5\" }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], timeout_s = \"5\" }\n",
                "",
            )],
            None,
            o("a264a33964fcaba3"),
        ),
        c(
            "entry.x = { timeout_s = 5 }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { timeout_s = 5 }\n",
                "",
            )],
            None,
            o("ad4ca2b4329734ce"),
        ),
        c(
            "entry.x = { targets = [\" t1 \", \"t2\"] }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\" t1 \", \"t2\"] }\n",
                "",
            )],
            None,
            o("2736a771a87498fe"),
        ),
        c(
            "entry.x = \" t1 \"",
            &[gp("[profiles.a]\nadvise = \"t1\"\nx = \" t1 \"\n", "")],
            None,
            o("b3226423a32d5635"),
        ),
        c(
            "entry.x = [\" t1 \"]",
            &[gp("[profiles.a]\nadvise = \"t1\"\nx = [\" t1 \"]\n", "")],
            None,
            o("627b7be7ce99804b"),
        ),
        c(
            "entry.x = { targets = [\"t1\", \"t2\"], timeout_s = 30, reasoning = \"low\", strategy = \"least-active\" }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\", \"t2\"], timeout_s = 30, reasoning = \"low\", strategy = \"least-active\" }\n",
                "",
            )],
            None,
            o("69a879ab13da2df4"),
        ),
        c(
            "entry.dstrat.x = { targets = [\"t1\", \"t2\"], timeout_s = 30, reasoning = \"low\", strategy = \"least-active\" }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\", \"t2\"], timeout_s = 30, reasoning = \"low\", strategy = \"least-active\" }\n",
                "default_strategy = \"weighted\"",
            )],
            None,
            o("9ca274e6e470f0b2"),
        ),
        c(
            "entry.x = { targets = [\"t1\", \"t2\"], strategy = \"weighted\", weights = { t2 = 3, t1 = 1 } }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\", \"t2\"], strategy = \"weighted\", weights = { t2 = 3, t1 = 1 } }\n",
                "",
            )],
            None,
            o("eb24d7bc5c0e0217"),
        ),
        c(
            "entry.dstrat.x = { targets = [\"t1\", \"t2\"], strategy = \"weighted\", weights = { t2 = 3, t1 = 1 } }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\", \"t2\"], strategy = \"weighted\", weights = { t2 = 3, t1 = 1 } }\n",
                "default_strategy = \"weighted\"",
            )],
            None,
            o("f7da473c8ddf975e"),
        ),
        c(
            "entry.x = { targets = [\"t1\"], strategy = \"weighted\", weights = { t1 = 0 } }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], strategy = \"weighted\", weights = { t1 = 0 } }\n",
                "",
            )],
            None,
            o("f91621e278331405"),
        ),
        c(
            "entry.dstrat.x = { targets = [\"t1\"], strategy = \"weighted\", weights = { t1 = 0 } }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], strategy = \"weighted\", weights = { t1 = 0 } }\n",
                "default_strategy = \"weighted\"",
            )],
            None,
            o("6aef95a989cf02a7"),
        ),
        c(
            "entry.x = { targets = [\"t1\"], strategy = \"weighted\", weights = { t1 = -1 } }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], strategy = \"weighted\", weights = { t1 = -1 } }\n",
                "",
            )],
            None,
            o("cc42a7b0e4e73cbe"),
        ),
        c(
            "entry.dstrat.x = { targets = [\"t1\"], strategy = \"weighted\", weights = { t1 = -1 } }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], strategy = \"weighted\", weights = { t1 = -1 } }\n",
                "default_strategy = \"weighted\"",
            )],
            None,
            o("a7dad42a3fd16f9d"),
        ),
        c(
            "entry.x = { targets = [\"t1\"], strategy = \"weighted\", weights = { t1 = true } }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], strategy = \"weighted\", weights = { t1 = true } }\n",
                "",
            )],
            None,
            o("908f2d8e8eeba9e6"),
        ),
        c(
            "entry.dstrat.x = { targets = [\"t1\"], strategy = \"weighted\", weights = { t1 = true } }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], strategy = \"weighted\", weights = { t1 = true } }\n",
                "default_strategy = \"weighted\"",
            )],
            None,
            o("a313f97129f3d9d3"),
        ),
        c(
            "entry.x = { targets = [\"t1\"], strategy = \"weighted\", weights = { t1 = 1.0 } }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], strategy = \"weighted\", weights = { t1 = 1.0 } }\n",
                "",
            )],
            None,
            o("9b1d527725ff456e"),
        ),
        c(
            "entry.dstrat.x = { targets = [\"t1\"], strategy = \"weighted\", weights = { t1 = 1.0 } }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], strategy = \"weighted\", weights = { t1 = 1.0 } }\n",
                "default_strategy = \"weighted\"",
            )],
            None,
            o("6f7380e3a5d4c7f9"),
        ),
        c(
            "entry.x = { targets = [\"t1\"], strategy = \"weighted\", weights = { t1 = \"1\" } }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], strategy = \"weighted\", weights = { t1 = \"1\" } }\n",
                "",
            )],
            None,
            o("8462a7fa2e45c70f"),
        ),
        c(
            "entry.dstrat.x = { targets = [\"t1\"], strategy = \"weighted\", weights = { t1 = \"1\" } }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], strategy = \"weighted\", weights = { t1 = \"1\" } }\n",
                "default_strategy = \"weighted\"",
            )],
            None,
            o("130e6b7fb8873ac0"),
        ),
        c(
            "entry.x = { targets = [\"t1\"], strategy = \"weighted\", weights = { t2 = 3 } }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], strategy = \"weighted\", weights = { t2 = 3 } }\n",
                "",
            )],
            None,
            o("a15cc14b66096c98"),
        ),
        c(
            "entry.dstrat.x = { targets = [\"t1\"], strategy = \"weighted\", weights = { t2 = 3 } }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], strategy = \"weighted\", weights = { t2 = 3 } }\n",
                "default_strategy = \"weighted\"",
            )],
            None,
            o("f64733e9f2d007aa"),
        ),
        c(
            "entry.x = { targets = [\"t1\"], strategy = \"round-robin\", weights = { t1 = 3 } }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], strategy = \"round-robin\", weights = { t1 = 3 } }\n",
                "",
            )],
            None,
            o("cf237601206d2e99"),
        ),
        c(
            "entry.dstrat.x = { targets = [\"t1\"], strategy = \"round-robin\", weights = { t1 = 3 } }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], strategy = \"round-robin\", weights = { t1 = 3 } }\n",
                "default_strategy = \"weighted\"",
            )],
            None,
            o("afb5b6d819501e04"),
        ),
        c(
            "entry.x = { targets = [\"t1\"], weights = {} }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], weights = {} }\n",
                "",
            )],
            None,
            o("e70787eb5d8b6547"),
        ),
        c(
            "entry.dstrat.x = { targets = [\"t1\"], weights = {} }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], weights = {} }\n",
                "default_strategy = \"weighted\"",
            )],
            None,
            o("dab11eb2c751c761"),
        ),
        c(
            "entry.x = { targets = [\"t1\"], strategy = \"weighted\", weights = {} }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], strategy = \"weighted\", weights = {} }\n",
                "",
            )],
            None,
            o("6ab2be936f03b37c"),
        ),
        c(
            "entry.dstrat.x = { targets = [\"t1\"], strategy = \"weighted\", weights = {} }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], strategy = \"weighted\", weights = {} }\n",
                "default_strategy = \"weighted\"",
            )],
            None,
            o("e4a5340c6e2ea340"),
        ),
        c(
            "entry.x = { targets = [\"t1\"], strategy = \"weighted\", weights = 5 }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], strategy = \"weighted\", weights = 5 }\n",
                "",
            )],
            None,
            o("d811401d51d9e22e"),
        ),
        c(
            "entry.dstrat.x = { targets = [\"t1\"], strategy = \"weighted\", weights = 5 }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], strategy = \"weighted\", weights = 5 }\n",
                "default_strategy = \"weighted\"",
            )],
            None,
            o("6da7982beb75fcf3"),
        ),
        c(
            "entry.x = { targets = [\"t1\"], strategy = \"weighted\", weights = [1] }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], strategy = \"weighted\", weights = [1] }\n",
                "",
            )],
            None,
            o("676ab23cd828f14e"),
        ),
        c(
            "entry.dstrat.x = { targets = [\"t1\"], strategy = \"weighted\", weights = [1] }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], strategy = \"weighted\", weights = [1] }\n",
                "default_strategy = \"weighted\"",
            )],
            None,
            o("2e13e738a39e240d"),
        ),
        c(
            "entry.x = { targets = [\"t1\"], strategy = \"nope\", weights = { t1 = 1 } }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], strategy = \"nope\", weights = { t1 = 1 } }\n",
                "",
            )],
            None,
            o("fbb043bd50578710"),
        ),
        c(
            "entry.dstrat.x = { targets = [\"t1\"], strategy = \"nope\", weights = { t1 = 1 } }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], strategy = \"nope\", weights = { t1 = 1 } }\n",
                "default_strategy = \"weighted\"",
            )],
            None,
            o("2152ddc43b9d3511"),
        ),
        c(
            "entry.x = { targets = [1], strategy = \"weighted\", weights = { t2 = 1 } }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [1], strategy = \"weighted\", weights = { t2 = 1 } }\n",
                "",
            )],
            None,
            o("ffed5ed7c72f4dce"),
        ),
        c(
            "entry.dstrat.x = { targets = [1], strategy = \"weighted\", weights = { t2 = 1 } }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [1], strategy = \"weighted\", weights = { t2 = 1 } }\n",
                "default_strategy = \"weighted\"",
            )],
            None,
            o("087a9269533e77bf"),
        ),
        c(
            "entry.x = { targets = [\"zzz\"], strategy = \"weighted\", weights = { zzz = 1 } }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"zzz\"], strategy = \"weighted\", weights = { zzz = 1 } }\n",
                "",
            )],
            None,
            o("36e2fc468b2f7dfc"),
        ),
        c(
            "entry.dstrat.x = { targets = [\"zzz\"], strategy = \"weighted\", weights = { zzz = 1 } }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"zzz\"], strategy = \"weighted\", weights = { zzz = 1 } }\n",
                "default_strategy = \"weighted\"",
            )],
            None,
            o("cc925dba852aaf72"),
        ),
        c(
            "entry.x = { strategy = \"weighted\" }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { strategy = \"weighted\" }\n",
                "",
            )],
            None,
            o("8ce531ec117d79df"),
        ),
        c(
            "entry.dstrat.x = { strategy = \"weighted\" }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { strategy = \"weighted\" }\n",
                "default_strategy = \"weighted\"",
            )],
            None,
            o("04c0dbffa5c75581"),
        ),
        c(
            "entry.x = { targets = [\"t1\"], reasoning = \"\", strategy = \"quota-first\" }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], reasoning = \"\", strategy = \"quota-first\" }\n",
                "",
            )],
            None,
            o("71163e137cf916cc"),
        ),
        c(
            "entry.dstrat.x = { targets = [\"t1\"], reasoning = \"\", strategy = \"quota-first\" }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = { targets = [\"t1\"], reasoning = \"\", strategy = \"quota-first\" }\n",
                "default_strategy = \"weighted\"",
            )],
            None,
            o("9e0c7a9febb8b9b3"),
        ),
        c(
            "entry.\"\" = \"t1\"",
            &[gp("[profiles.a]\nadvise = \"t1\"\n\"\" = \"t1\"\n", "")],
            None,
            o("895a41092034b8af"),
        ),
        c(
            "entry.\"a b\" = \"t1\"",
            &[gp("[profiles.a]\nadvise = \"t1\"\n\"a b\" = \"t1\"\n", "")],
            None,
            o("88f9dd6169594932"),
        ),
        c(
            "entry.\"_x\" = \"t1\"",
            &[gp("[profiles.a]\nadvise = \"t1\"\n\"_x\" = \"t1\"\n", "")],
            None,
            o("19a35663a3eb00f8"),
        ),
        c(
            "entry.\"UP\" = \"t1\"",
            &[gp("[profiles.a]\nadvise = \"t1\"\n\"UP\" = \"t1\"\n", "")],
            None,
            o("5f4a07b597294810"),
        ),
        c(
            "entry.\"a_b\" = \"t1\"",
            &[gp("[profiles.a]\nadvise = \"t1\"\n\"a_b\" = \"t1\"\n", "")],
            None,
            o("b27003e8a40f4333"),
        ),
        c(
            "entry.\"0abc\" = \"t1\"",
            &[gp("[profiles.a]\nadvise = \"t1\"\n\"0abc\" = \"t1\"\n", "")],
            None,
            o("9c967586a98b25a1"),
        ),
        c(
            "entry.\"-abc\" = \"t1\"",
            &[gp("[profiles.a]\nadvise = \"t1\"\n\"-abc\" = \"t1\"\n", "")],
            None,
            o("387f5259f2dccb98"),
        ),
        c(
            "entry.\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\" = \"t1\"",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\n\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\" = \"t1\"\n",
                "",
            )],
            None,
            o("a4acdd9699d0e784"),
        ),
        c(
            "entry.\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\" = \"t1\"",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\n\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\" = \"t1\"\n",
                "",
            )],
            None,
            o("73bd86a41a025316"),
        ),
        c(
            "entry.general = \"t1\";custom-agent = { targets = [\"t1\"], timeout_s = 30 }",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\ngeneral = \"t1\"\ncustom-agent = { targets = [\"t1\"], timeout_s = 30 }\n",
                "",
            )],
            None,
            o("0e2831a991439785"),
        ),
        c(
            "profile.",
            &[gp("[profiles.q]\n\n", "")],
            None,
            o("bb1e97aee1b92df6"),
        ),
        c(
            "profile.extends = \"missing\"",
            &[gp("[profiles.q]\nextends = \"missing\"\n", "")],
            None,
            o("ea8ad6e0c2526019"),
        ),
        c(
            "profile.extends = \"\"",
            &[gp("[profiles.q]\nextends = \"\"\n", "")],
            None,
            e(
                "Profile declaration must use a non-empty string",
                "empty_string@profiles.q.extends",
            ),
        ),
        c(
            "profile.extends = 3",
            &[gp("[profiles.q]\nextends = 3\n", "")],
            None,
            e(
                "Profile declaration must use a non-empty string",
                "string_type@profiles.q.extends",
            ),
        ),
        c(
            "profile.extends = \" b \"",
            &[gp("[profiles.q]\nextends = \" b \"\n", "")],
            None,
            o("2119c16b1f663916"),
        ),
        c(
            "profile.extends = \"a\"",
            &[gp("[profiles.q]\nextends = \"a\"\n", "")],
            None,
            o("02003fbe6b88e6e2"),
        ),
        c(
            "profile.extends = \"b\"",
            &[gp("[profiles.q]\nextends = \"b\"\n", "")],
            None,
            o("222ec60efa400906"),
        ),
        c(
            "profile.extends = true",
            &[gp("[profiles.q]\nextends = true\n", "")],
            None,
            e(
                "Profile declaration must use a non-empty string",
                "string_type@profiles.q.extends",
            ),
        ),
        c(
            "profile.extends = [\"b\"]",
            &[gp("[profiles.q]\nextends = [\"b\"]\n", "")],
            None,
            e(
                "Profile declaration must use a non-empty string",
                "string_type@profiles.q.extends",
            ),
        ),
        c(
            "profile.extends = \"b\";x = \"zzz\"",
            &[gp("[profiles.q]\nextends = \"b\"\nx = \"zzz\"\n", "")],
            None,
            o("661652195e9c420b"),
        ),
        c(
            "profile.extends = \"b\";worker = \"t2\"",
            &[gp("[profiles.q]\nextends = \"b\"\nworker = \"t2\"\n", "")],
            None,
            o("e551c2da4d4f5f4b"),
        ),
        c(
            "profile.extends = \"b\";worker = \"zzz\"",
            &[gp("[profiles.q]\nextends = \"b\"\nworker = \"zzz\"\n", "")],
            None,
            o("08638747b591c950"),
        ),
        c(
            "profile.extends = \"b\";advise = { targets = [\"t1\"], weights = { t1 = 1 } }",
            &[gp(
                "[profiles.q]\nextends = \"b\"\nadvise = { targets = [\"t1\"], weights = { t1 = 1 } }\n",
                "",
            )],
            None,
            o("e3f5e6948fb5dc45"),
        ),
        c(
            "profiles.cycle2",
            &[gp(
                "[profiles.a]\nextends = \"c\"\n\n[profiles.c]\nextends = \"a\"\n\n[profiles.x]\nextends = \"a\"\n\n[profiles.ok]\nadvise = \"t1\"\n",
                "",
            )],
            None,
            o("c8620b2875e92562"),
        ),
        c(
            "profiles.unknown-parent-chain",
            &[gp(
                "[profiles.a]\nextends = \"nope\"\n\n[profiles.x]\nextends = \"a\"\nadvise = \"t1\"\n",
                "",
            )],
            None,
            o("e1a0b7c904d57910"),
        ),
        c(
            "profiles.empty-parent",
            &[gp(
                "[profiles.a]\n\n[profiles.x]\nextends = \"a\"\nadvise = \"t1\"\n",
                "",
            )],
            None,
            o("d996162ac0ae7ea6"),
        ),
        c(
            "profiles.inherit-entry-issue",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = \"zzz\"\n\n[profiles.c]\nextends = \"a\"\n",
                "",
            )],
            None,
            o("fafa6d496e50e363"),
        ),
        c(
            "profiles.child-remaps",
            &[gp(
                "[profiles.a]\nadvise = \"t1\"\nx = \"zzz\"\n\n[profiles.c]\nextends = \"a\"\nx = \"t2\"\n",
                "",
            )],
            None,
            o("7b7edfd16c5a41cb"),
        ),
        c(
            "profiles.child-issue-hides-parent",
            &[gp(
                "[profiles.c]\nextends = \"b\"\nadvise = \"zzz\"\n\n[profiles.d]\nextends = \"c\"\n",
                "",
            )],
            None,
            o("32d94c5090c12433"),
        ),
        c(
            "profiles.self-extends",
            &[gp(
                "[profiles.self]\nextends = \"self\"\nadvise = \"t1\"\n",
                "",
            )],
            None,
            o("cab714a7eed109d3"),
        ),
        c(
            "profiles.decl-order",
            &[gp(
                "[profiles.c]\nextends = \"m\"\nadvise = \"t1\"\n\n[profiles.m]\nextends = \"base\"\nreview = \"t1\"\n\n[profiles.base]\nworker = \"t1\"\n",
                "",
            )],
            None,
            o("d41494450fcb7f07"),
        ),
        c(
            "profiles.extends-only",
            &[gp(
                "[profiles.base]\nworker = \"t1\"\n\n[profiles.child]\nextends = \"base\"\n",
                "",
            )],
            None,
            o("8a6f188aac3326f0"),
        ),
        c(
            "profiles.three-cycle",
            &[gp(
                "[profiles.a]\nextends = \"b\"\nadvise = \"t1\"\n\n[profiles.b]\nextends = \"c\"\n\n[profiles.c]\nextends = \"a\"\n",
                "",
            )],
            None,
            e(
                "Invalid TOML syntax (at line 23, column 12)",
                "toml_syntax@",
            ),
        ),
        c(
            "profiles.tail-into-cycle",
            &[gp(
                "[profiles.x]\nextends = \"a\"\n\n[profiles.a]\nextends = \"b\"\n\n[profiles.b]\nextends = \"a\"\n",
                "",
            )],
            None,
            e(
                "Invalid TOML syntax (at line 25, column 12)",
                "toml_syntax@",
            ),
        ),
        c(
            "profiles.default-with-issue",
            &[
                gp("[profiles.a]\nextends = \"nope\"\n", ""),
                rep("default_profile = \"b\"", "default_profile = \"a\"", -1),
            ],
            None,
            o("5887296ec222df3c"),
        ),
        c(
            "profiles.default-unknown",
            &[
                gp("", ""),
                rep("default_profile = \"b\"", "default_profile = \"zzz\"", -1),
            ],
            None,
            e(
                "Unknown [daemon].default_profile",
                "unknown_default_profile@daemon.default_profile",
            ),
        ),
        c(
            "profiles.default-unknown+dup",
            &[
                gp("", ""),
                rep("default_profile = \"b\"", "default_profile = \"zzz\"", -1),
                rep("id = \"t2\"", "id = \"t1\"", -1),
            ],
            None,
            e(
                "Target identifiers must be unique",
                "duplicate_target@targets.1",
            ),
        ),
        c(
            "profiles.empty-table",
            &[
                g0(),
                rep(
                    "[profiles.balanced]\nworker = \"primary\"\nreview = \"primary\"\nadvise = \"primary\"",
                    "[profiles]",
                    -1,
                ),
            ],
            None,
            e(
                "[profiles] must contain at least one profile",
                "too_short@profiles",
            ),
        ),
        c(
            "profiles.missing",
            &[
                g0(),
                rep(
                    "[profiles.balanced]\nworker = \"primary\"\nreview = \"primary\"\nadvise = \"primary\"",
                    "",
                    -1,
                ),
            ],
            None,
            e("Missing required [profiles] section", "missing@profiles"),
        ),
        c(
            "profiles.scalar",
            &[
                g0(),
                rep(
                    "[profiles.balanced]\nworker = \"primary\"\nreview = \"primary\"\nadvise = \"primary\"",
                    "profiles = 5",
                    -1,
                ),
            ],
            None,
            e(
                "Unsupported target settings; Missing required [profiles] section",
                "extra_forbidden@targets.1.profiles;missing@profiles",
            ),
        ),
        c(
            "profiles.array",
            &[
                g0(),
                rep(
                    "[profiles.balanced]\nworker = \"primary\"\nreview = \"primary\"\nadvise = \"primary\"",
                    "profiles = [1]",
                    -1,
                ),
            ],
            None,
            e(
                "Unsupported target settings; Missing required [profiles] section",
                "extra_forbidden@targets.1.profiles;missing@profiles",
            ),
        ),
        c(
            "profiles.not-table-item",
            &[
                g0(),
                rep(
                    "[profiles.balanced]\nworker = \"primary\"\nreview = \"primary\"\nadvise = \"primary\"",
                    "[profiles]\nbad = 5\n",
                    -1,
                ),
            ],
            None,
            e(
                "Profile declaration must declare extends or an agent",
                "model_type@profiles.bad",
            ),
        ),
        c(
            "profiles.array-item",
            &[
                g0(),
                rep(
                    "[profiles.balanced]\nworker = \"primary\"\nreview = \"primary\"\nadvise = \"primary\"",
                    "[profiles]\nbad = [1]\n",
                    -1,
                ),
            ],
            None,
            e(
                "Profile declaration must declare extends or an agent",
                "model_type@profiles.bad",
            ),
        ),
        c(
            "profiles.dotted",
            &[
                g0(),
                rep(
                    "[profiles.balanced]\nworker = \"primary\"\nreview = \"primary\"\nadvise = \"primary\"",
                    "profiles.balanced.worker = \"primary\"\nprofiles.balanced.review.targets = [\"primary\"]\nprofiles.balanced.review.timeout_s = 5",
                    -1,
                ),
            ],
            None,
            e(
                "Unsupported target settings; Missing required [profiles] section",
                "extra_forbidden@targets.1.profiles;missing@profiles",
            ),
        ),
        c(
            "syntax.empty-value",
            &[raw("schema_version = \n")],
            None,
            e("Invalid TOML syntax (at line 1, column 18)", "toml_syntax@"),
        ),
        c(
            "syntax.bracket",
            &[g0(), add("[[[")],
            None,
            e("Invalid TOML syntax (at line 22, column 3)", "toml_syntax@"),
        ),
        c(
            "syntax.bare",
            &[raw("[daemon]\nSECRET_VALUE\n")],
            None,
            e("Invalid TOML syntax (at line 2, column 13)", "toml_syntax@"),
        ),
        c(
            "syntax.unclosed-string",
            &[raw("schema_version = 4\nx = \"abc\n")],
            None,
            e("Invalid TOML syntax (at line 2, column 9)", "toml_syntax@"),
        ),
        c(
            "syntax.unclosed-array",
            &[raw("schema_version = 4\nx = [1, 2\n")],
            None,
            e("Invalid TOML syntax", "toml_syntax@"),
        ),
        c(
            "syntax.dup-key",
            &[raw("schema_version = 4\nschema_version = 4\n")],
            None,
            e("Invalid TOML syntax (at line 2, column 19)", "toml_syntax@"),
        ),
        c(
            "syntax.dup-table",
            &[raw("[daemon]\na=1\n[daemon]\nb=2\n")],
            None,
            e("Invalid TOML syntax (at line 3, column 8)", "toml_syntax@"),
        ),
        c(
            "syntax.bad-key",
            &[raw("a b = 1\n")],
            None,
            e("Invalid TOML syntax (at line 1, column 3)", "toml_syntax@"),
        ),
        c(
            "syntax.eof-in-table",
            &[raw("[daemon")],
            None,
            e("Invalid TOML syntax", "toml_syntax@"),
        ),
        c(
            "syntax.crlf",
            &[g0(), rep("\n", "\r\n", -1)],
            None,
            o("05a7aafdaa78f16f"),
        ),
        c(
            "syntax.crlf-error",
            &[raw("a = 1\r\nb = \r\nc = 2\r\n")],
            None,
            e("Invalid TOML syntax (at line 2, column 5)", "toml_syntax@"),
        ),
        c(
            "syntax.bom",
            &[raw(
                "\u{feff}schema_version = 4\n\n[daemon]\ndefault_profile = \"balanced\"\n\n\n[[targets]]\nid = \"primary\"\nbackend = \"codex\"\n\n\n[[targets]]\nid = \"secondary\"\nbackend = \"pi\"\n\n[profiles.balanced]\nworker = \"primary\"\nreview = \"primary\"\nadvise = \"primary\"\n\n\n",
            )],
            None,
            e("Invalid TOML syntax (at line 1, column 1)", "toml_syntax@"),
        ),
        c(
            "syntax.control-char",
            &[raw("a = \"x\u{1}y\"\n")],
            None,
            e("Invalid TOML syntax (at line 1, column 7)", "toml_syntax@"),
        ),
        c(
            "syntax.int-leading-zero",
            &[raw("a = 01\n")],
            None,
            e("Invalid TOML syntax (at line 1, column 6)", "toml_syntax@"),
        ),
        c(
            "syntax.multi-line-error-col",
            &[raw("a = 1\n  b = \n")],
            None,
            e("Invalid TOML syntax (at line 2, column 7)", "toml_syntax@"),
        ),
        c(
            "syntax.non-ascii-col",
            &[raw("é = \"ü\" \"x\"\n")],
            None,
            e("Invalid TOML syntax (at line 1, column 1)", "toml_syntax@"),
        ),
        c(
            "syntax.inline-newline",
            &[raw("a = { b = 1,\n c = 2 }\n")],
            None,
            e("Invalid TOML syntax (at line 1, column 13)", "toml_syntax@"),
        ),
        c(
            "syntax.inline-trailing-comma",
            &[raw("a = { b = 1, }\n")],
            None,
            e("Invalid TOML syntax (at line 1, column 14)", "toml_syntax@"),
        ),
        c(
            "syntax.escape-e",
            &[raw("a = \"\\e\"\n")],
            None,
            e("Invalid TOML syntax (at line 1, column 8)", "toml_syntax@"),
        ),
        c(
            "syntax.escape-x",
            &[raw("a = \"\\x41\"\n")],
            None,
            e("Invalid TOML syntax (at line 1, column 8)", "toml_syntax@"),
        ),
        c(
            "syntax.time-no-seconds",
            &[raw("a = 07:32\n")],
            None,
            e("Invalid TOML syntax (at line 1, column 6)", "toml_syntax@"),
        ),
        c(
            "syntax.datetime-value",
            &[gs("when = 1979-05-27T07:32:00Z\n")],
            None,
            o("fceaff97a664d437"),
        ),
        c(
            "syntax.bigint",
            &[gd("max_jobs = 99999999999999999999")],
            None,
            o("00ac68ab81bddcca"),
        ),
        c(
            "syntax.int-hex",
            &[gd("max_jobs = 0x10")],
            None,
            o("62c1f3a2af128340"),
        ),
        c(
            "syntax.int-underscore",
            &[gd("max_jobs = 1_0")],
            None,
            o("c27cd13829f6d8fe"),
        ),
        c(
            "syntax.float-inf",
            &[gd("max_jobs = inf")],
            None,
            e(
                "Configuration setting must be a positive integer",
                "int_type@daemon.max_jobs",
            ),
        ),
        c(
            "syntax.nul-in-text",
            &[raw("a = \"x\u{0}y\"\n")],
            None,
            e("Invalid TOML syntax (at line 1, column 7)", "toml_syntax@"),
        ),
        c(
            "syntax.quoted-key-section",
            &[gs("[\"quoted section\"]\nx=1\n")],
            None,
            e(
                "Unsupported config sections",
                "extra_forbidden@quoted section",
            ),
        ),
        c(
            "syntax.comment-and-blank",
            &[raw("# only a comment\n")],
            None,
            e(
                "Missing required schema_version; Missing required [daemon] section; Missing required [targets] section; Missing required [profiles] section",
                "missing@schema_version;missing@daemon;missing@targets;missing@profiles",
            ),
        ),
        c("project.empty", &[pb()], Some(""), o("1d1d6455cb5fe646")),
        c(
            "project.schema4",
            &[pb()],
            Some("schema_version = 4\n"),
            o("1d1d6455cb5fe646"),
        ),
        c(
            "project.schema3",
            &[pb()],
            Some("schema_version = 3\n"),
            e(
                "Unsupported schema_version; expected 4",
                "literal_error@schema_version",
            ),
        ),
        c(
            "project.schema-true",
            &[pb()],
            Some("schema_version = true\n"),
            e(
                "Unsupported schema_version; expected 4",
                "literal_error@schema_version",
            ),
        ),
        c(
            "project.schema-4.0",
            &[pb()],
            Some("schema_version = 4.0\n"),
            e(
                "Unsupported schema_version; expected 4",
                "literal_error@schema_version",
            ),
        ),
        c(
            "project.schema-str",
            &[pb()],
            Some("schema_version = \"4\"\n"),
            e(
                "Unsupported schema_version; expected 4",
                "literal_error@schema_version",
            ),
        ),
        c(
            "project.schema-2",
            &[pb()],
            Some("schema_version = 2\n"),
            e(
                "Unsupported schema_version; expected 4",
                "literal_error@schema_version",
            ),
        ),
        c(
            "project.env-merge",
            &[pb()],
            Some("[[targets]]\nid = \"primary\"\nenv = { B = \"project\", C = \"project\" }\n"),
            o("616f27679cfeba57"),
        ),
        c(
            "project.env-merge-secondary",
            &[pb()],
            Some("[[targets]]\nid = \"secondary\"\nenv = { Z = \"z\" }\n"),
            o("4014c52882c1291b"),
        ),
        c(
            "project.env-empty",
            &[pb()],
            Some("[[targets]]\nid = \"primary\"\n"),
            o("1d1d6455cb5fe646"),
        ),
        c(
            "project.targets-empty",
            &[pb()],
            Some("targets = []\n"),
            o("1d1d6455cb5fe646"),
        ),
        c(
            "project.target-unknown",
            &[pb()],
            Some("[[targets]]\nid = \"local\"\nenv = { A = \"1\" }\n"),
            e(
                "Project config cannot add targets",
                "project_unknown_target@targets.0.id",
            ),
        ),
        c(
            "project.target-dup",
            &[pb()],
            Some("[[targets]]\nid = \"primary\"\n[[targets]]\nid = \"primary\"\n"),
            e(
                "Duplicate project target override",
                "project_duplicate_target@targets.1.id",
            ),
        ),
        c(
            "project.target-dup-unknown",
            &[pb()],
            Some(
                "[[targets]]\nid = \"x\"\n[[targets]]\nid = \"x\"\n[[targets]]\nid = \"primary\"\n",
            ),
            e(
                "Project config cannot add targets",
                "project_unknown_target@targets.0.id;project_unknown_target@targets.1.id",
            ),
        ),
        c(
            "project.target-id-spaces",
            &[pb()],
            Some("[[targets]]\nid = \" primary \"\n"),
            o("1d1d6455cb5fe646"),
        ),
        c(
            "project.target-id-empty",
            &[pb()],
            Some("[[targets]]\nid = \"\"\n"),
            e("Invalid target declaration", "empty_string@targets.0.id"),
        ),
        c(
            "project.target-id-missing",
            &[pb()],
            Some("[[targets]]\nenv = { A = \"1\" }\n"),
            e("Project config cannot add targets", "missing@targets.0.id"),
        ),
        c(
            "project.target-id-int",
            &[pb()],
            Some("[[targets]]\nid = 5\n"),
            e("Invalid target declaration", "string_type@targets.0.id"),
        ),
        c(
            "project.target-args",
            &[pb()],
            Some("[[targets]]\nid = \"primary\"\nargs = [\"--yolo\"]\n"),
            e(
                "Unsupported project target settings",
                "extra_forbidden@targets.0.args",
            ),
        ),
        c(
            "project.target-retry",
            &[pb()],
            Some("[[targets]]\nid = \"primary\"\nretry = { attempts = 5 }\n"),
            e(
                "Unsupported project target settings",
                "extra_forbidden@targets.0.retry",
            ),
        ),
        c(
            "project.target-env-interp",
            &[pb()],
            Some("[[targets]]\nid = \"primary\"\nenv = { A = \"${HOME}\" }\n"),
            e(
                "Environment values cannot contain '${'; write the literal value",
                "env_value_interpolation@targets.0.env",
            ),
        ),
        c(
            "project.target-env-int",
            &[pb()],
            Some("[[targets]]\nid = \"primary\"\nenv = { A = 1 }\n"),
            e(
                "Environment values must be strings",
                "string_type@targets.0.env.A",
            ),
        ),
        c(
            "project.target-env-scalar",
            &[pb()],
            Some("[[targets]]\nid = \"primary\"\nenv = 5\n"),
            e("Target env must be a TOML table", "dict_type@targets.0.env"),
        ),
        c(
            "project.target-env-reserved",
            &[pb()],
            Some("[[targets]]\nid = \"primary\"\nenv = { REFRACT_ASK_URL = \"x\" }\n"),
            e(
                "Environment keys cannot use protected prefix",
                "env_key_reserved@targets.0.env",
            ),
        ),
        c(
            "project.target-envs",
            &[pb()],
            Some("[[targets]]\nid = \"primary\"\nenvs = { A = \"1\" }\n"),
            e(
                "Unsupported project target settings",
                "extra_forbidden@targets.0.envs",
            ),
        ),
        c(
            "project.targets-string",
            &[pb()],
            Some("targets = \"primary\"\n"),
            e(
                "[targets] must be a TOML array of tables",
                "list_type@targets",
            ),
        ),
        c(
            "project.targets-int",
            &[pb()],
            Some("targets = 5\n"),
            e(
                "[targets] must be a TOML array of tables",
                "list_type@targets",
            ),
        ),
        c(
            "project.targets-ints",
            &[pb()],
            Some("targets = [1]\n"),
            e("Each target must be a TOML table", "model_type@targets.0"),
        ),
        c(
            "project.targets-table",
            &[pb()],
            Some("[targets]\nid = \"primary\"\n"),
            e(
                "[targets] must be a TOML array of tables",
                "list_type@targets",
            ),
        ),
        c(
            "project.section-daemon",
            &[pb()],
            Some("[daemon]\nmax_jobs = 9\n"),
            e(
                "Unsupported project config sections",
                "extra_forbidden@daemon",
            ),
        ),
        c(
            "project.section-project",
            &[pb()],
            Some("[project]\nx = 1\n"),
            e(
                "Unsupported project config sections",
                "extra_forbidden@project",
            ),
        ),
        c(
            "project.section-envs",
            &[pb()],
            Some("[envs.shared]\nA = \"1\"\n"),
            e(
                "Unsupported project config sections",
                "extra_forbidden@envs",
            ),
        ),
        c(
            "project.section-telemetry",
            &[pb()],
            Some("[telemetry]\nenabled = true\n"),
            e(
                "Unsupported project config sections",
                "extra_forbidden@telemetry",
            ),
        ),
        c(
            "project.section-pricing",
            &[pb()],
            Some("[pricing]\ncurrency = 'USD'\n"),
            e(
                "Unsupported project config sections",
                "extra_forbidden@pricing",
            ),
        ),
        c(
            "project.section-notifications",
            &[pb()],
            Some("[notifications]\nenabled = true\n"),
            e(
                "Unsupported project config sections",
                "extra_forbidden@notifications",
            ),
        ),
        c(
            "project.section-retry",
            &[pb()],
            Some("[retry]\nattempts = 1\n"),
            e(
                "Unsupported project config sections",
                "extra_forbidden@retry",
            ),
        ),
        c(
            "project.section-logging",
            &[pb()],
            Some("[logging]\nlevel = \"info\"\n"),
            e(
                "Unsupported project config sections",
                "extra_forbidden@logging",
            ),
        ),
        c(
            "project.section-telegram",
            &[pb()],
            Some("[telegram]\nuser_id = 1\n"),
            e(
                "Unsupported project config sections",
                "extra_forbidden@telegram",
            ),
        ),
        c(
            "project.checkpoint-append",
            &[pb()],
            Some("[checkpoint]\nexclude = [\"tmp/\"]\n"),
            o("f9613ef196af9c2e"),
        ),
        c(
            "project.checkpoint-patch",
            &[pb()],
            Some("[checkpoint]\nexclude = [\"tmp/\"]\npatch_exclude = [\"*.min.js\", \"gen/\"]\n"),
            o("0019feb357a166af"),
        ),
        c(
            "project.checkpoint-only-patch",
            &[pb()],
            Some("[checkpoint]\npatch_exclude = [\"gen/\"]\n"),
            o("8e2ff25e2b902330"),
        ),
        c(
            "project.checkpoint-max",
            &[pb()],
            Some("[checkpoint]\nmax_bytes = 1\n"),
            e(
                "Unsupported checkpoint settings",
                "extra_forbidden@checkpoint.max_bytes",
            ),
        ),
        c(
            "project.checkpoint-empty-glob",
            &[pb()],
            Some("[checkpoint]\nexclude = [\" \"]\n"),
            e("Invalid configuration", "exclude_glob@checkpoint.exclude"),
        ),
        c(
            "project.checkpoint-nul",
            &[pb()],
            Some("[checkpoint]\npatch_exclude = [\"a\\u0000b\"]\n"),
            e(
                "Invalid configuration",
                "exclude_glob@checkpoint.patch_exclude",
            ),
        ),
        c(
            "project.checkpoint-empty-str",
            &[pb()],
            Some("[checkpoint]\npatch_exclude = [\"\"]\n"),
            e(
                "Invalid configuration",
                "exclude_glob@checkpoint.patch_exclude",
            ),
        ),
        c(
            "project.checkpoint-scalar",
            &[pb()],
            Some("checkpoint = 1\n"),
            e("Invalid configuration", "model_type@checkpoint"),
        ),
        c(
            "project.checkpoint-type",
            &[pb()],
            Some("[checkpoint]\nexclude = \"x\"\n"),
            e("Invalid configuration", "list_type@checkpoint.exclude"),
        ),
        c(
            "project.checkpoint-empty-table",
            &[pb()],
            Some("[checkpoint]\n"),
            o("1d1d6455cb5fe646"),
        ),
        c(
            "project.profile-add",
            &[pb()],
            Some("[profiles.fast]\nextends = \"keep\"\nreview = \"primary\"\n"),
            o("16a11ee82a4a9220"),
        ),
        c(
            "project.profile-replace",
            &[pb()],
            Some("[profiles.shadow]\nreview = \"primary\"\n"),
            o("89e699bc78a0c7bb"),
        ),
        c(
            "project.profile-extends-base",
            &[pb()],
            Some("[profiles.child]\nextends = \"balanced\"\nadvise = \"primary\"\n"),
            o("0b56cede75b5f857"),
        ),
        c(
            "project.profile-self-extends",
            &[pb()],
            Some("[profiles.balanced]\nextends = \"balanced\"\nadvise = \"primary\"\n"),
            o("a79b19268720c680"),
        ),
        c(
            "project.profile-self-extends-missing",
            &[pb()],
            Some("[profiles.missing]\nextends = \"missing\"\nadvise = \"primary\"\n"),
            o("a412be21a9d831dc"),
        ),
        c(
            "project.profile-child-of-project-shadow",
            &[pb()],
            Some(
                "[profiles.shadow]\nreview = \"primary\"\n\n[profiles.child]\nextends = \"shadow\"\nadvise = \"primary\"\n",
            ),
            o("bb756b64c601d990"),
        ),
        c(
            "project.profile-cycle",
            &[pb()],
            Some("[profiles.a]\nextends = \"b\"\n\n[profiles.b]\nextends = \"a\"\n"),
            o("acea4375dcac984b"),
        ),
        c(
            "project.profile-unknown-parent",
            &[pb()],
            Some("[profiles.b]\nextends = \"nope\"\n"),
            o("75c2cca664117afd"),
        ),
        c(
            "project.profile-child-of-broken-base",
            &[pb()],
            Some("[profiles.p]\nextends = \"keep\"\n"),
            o("94f4b2fba9a01276"),
        ),
        c(
            "project.profile-entry-issues",
            &[pb()],
            Some("[profiles.p]\nadvise = \"primary\"\nBad = \"primary\"\nu = \"nope\"\n"),
            o("dd18b11479684c87"),
        ),
        c(
            "project.profile-target-unknown",
            &[pb()],
            Some("[profiles.p]\nadvise = \"zzz\"\n"),
            o("704ceace88ccdd19"),
        ),
        c(
            "project.profile-default-strategy",
            &[pb()],
            Some("[profiles.local]\ngeneral = \"primary\"\n"),
            o("de38057e0b24eb02"),
        ),
        c(
            "project.profiles-empty",
            &[pb()],
            Some("[profiles]\n"),
            e(
                "[profiles] must contain at least one profile",
                "too_short@profiles",
            ),
        ),
        c(
            "project.profiles-scalar",
            &[pb()],
            Some("profiles = 5\n"),
            e(
                "[profiles] must contain at least one profile",
                "dict_type@profiles",
            ),
        ),
        c(
            "project.profiles-bad-extends",
            &[pb()],
            Some("[profiles.q]\nextends = \"\"\n"),
            e(
                "Profile declaration must use a non-empty string",
                "empty_string@profiles.q.extends",
            ),
        ),
        c(
            "project.profiles-bad-extends2",
            &[pb()],
            Some("[profiles.q]\nextends = 3\n"),
            e(
                "Profile declaration must use a non-empty string",
                "string_type@profiles.q.extends",
            ),
        ),
        c(
            "project.profiles-not-table",
            &[pb()],
            Some("[profiles]\nq = 1\n"),
            e(
                "Profile declaration must declare extends or an agent",
                "model_type@profiles.q",
            ),
        ),
        c(
            "project.syntax",
            &[pb()],
            Some("[[["),
            e("Invalid TOML syntax (at line 1, column 3)", "toml_syntax@"),
        ),
        c(
            "project.multi",
            &[pb()],
            Some("schema_version = 9\nbad = 1\n[daemon]\n"),
            e(
                "Unsupported schema_version; expected 4; Unsupported project config sections",
                "literal_error@schema_version;extra_forbidden@bad;extra_forbidden@daemon",
            ),
        ),
        c(
            "project.default-strategy",
            &[
                g0(),
                rep(
                    "[daemon]\n",
                    "[daemon]\ndefault_strategy = \"round-robin\"\n",
                    -1,
                ),
            ],
            Some("[profiles.local]\ngeneral = \"primary\"\n"),
            o("4eec2fa8a12464e7"),
        ),
        c(
            "project.base-issue-parent",
            &[gs("[profiles.a]\nextends = \"nope\"\n")],
            Some("[profiles.p]\nextends = \"a\"\nadvise = \"primary\"\n"),
            o("19caf3273a38a8a7"),
        ),
        c(
            "project.broken-hides-base",
            &[g0()],
            Some("[profiles.balanced]\nextends = \"nope\"\n"),
            o("a36eb3a8c9bc6613"),
        ),
        c(
            "project.cycle-keeps-base",
            &[g0()],
            Some("[profiles.a]\nextends = \"c\"\n\n[profiles.c]\nextends = \"a\"\n"),
            o("062ac28a8e549ab5"),
        ),
    ];
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;

    use indexmap::IndexMap;
    use serde_json::json;

    use super::*;
    use crate::config::inspection::loc_text;
    use crate::config::models::{ProfileMaps, RetryPolicy, TargetSelection};
    use crate::config::test_support::{
        explicit_config, global, load_err, load_ok, pair, pairs, plain, project_err, project_ok,
        project_text, sel, strings, tmp, with_daemon, with_profile, with_sections, with_target,
    };

    fn expect_message(error: &ConfigError, expected: &str) {
        assert!(
            error.message().contains(expected),
            "message {:?} lacks {expected:?}",
            error.message()
        );
    }

    fn rejects(text: &str, expected: &str) {
        let dir = tmp();
        expect_message(&load_err(dir.path(), text), expected);
    }

    #[test]
    fn default_builtin_workflows_resolve_to_the_primary_target() {
        let dir = tmp();
        let config = load_ok(dir.path(), &explicit_config());
        for name in ["worker", "review", "advise"] {
            assert_eq!(
                config.profiles["balanced"][name].targets,
                strings(&["primary"])
            );
        }
    }

    #[test]
    fn explicit_other_profile_mapping_loads() {
        let dir = tmp();
        let text = explicit_config().replace(
            "advise = \"primary\"",
            "advise = \"primary\"\ngeneral = \"primary\"",
        );
        let config = load_ok(dir.path(), &text);
        assert_eq!(
            config.profiles["balanced"]["general"].targets,
            strings(&["primary"])
        );
    }

    #[test]
    fn target_context_window_is_rejected() {
        let text = explicit_config().replace(
            "backend = \"codex\"",
            "backend = \"codex\"\ncontext_window = 200000",
        );
        rejects(&text, "Unsupported target settings");
    }

    #[test]
    fn missing_config_file_is_rejected() {
        let dir = tmp();
        let error = load_config_at(&dir.path().join("config.toml"), dir.path()).unwrap_err();
        expect_message(&error, "Missing config file");
    }

    #[test]
    fn required_config_sections_must_be_present() {
        let no_targets = "schema_version = 4\n\n[daemon]\ndefault_profile = \"balanced\"\n[profiles.balanced]\nimpl = \"primary\"\nreview = \"primary\"\nadvise = \"primary\"\n";
        let no_profiles = "schema_version = 4\n\n[daemon]\ndefault_profile = \"balanced\"\n[[targets]]\nid = \"primary\"\nbackend = \"codex\"\n";
        rejects(no_targets, "targets");
        rejects(no_profiles, "profiles");
    }

    #[test]
    fn required_config_sections_must_not_be_empty() {
        let empty_targets = "schema_version = 4\n\n[daemon]\ndefault_profile = \"balanced\"\n[targets]\n[profiles.balanced]\nimpl = \"primary\"\nreview = \"primary\"\nadvise = \"primary\"\n";
        let empty_profiles = "schema_version = 4\n\n[daemon]\ndefault_profile = \"balanced\"\n[[targets]]\nid = \"primary\"\nbackend = \"codex\"\n[profiles]\n";
        rejects(empty_targets, "targets");
        rejects(empty_profiles, "profiles");
    }

    #[test]
    fn default_profile_must_be_explicit_and_known() {
        for daemon in [
            "[daemon]",
            "schema_version = 4\n\n[daemon]\ndefault_profile = \"missing\"",
        ] {
            let text = explicit_config().replace(
                "schema_version = 4\n\n[daemon]\ndefault_profile = \"balanced\"",
                daemon,
            );
            rejects(&text, "default_profile");
        }
    }

    #[test]
    fn removed_global_profile_aliases_are_rejected() {
        let legacy_profiles = ["routing_", "profiles"].concat();
        let legacy_default = ["default_", "routing_", "profile"].concat();
        rejects(
            &format!("[{legacy_profiles}.balanced]\n{legacy_default} = \"balanced\"\n"),
            "Unsupported",
        );
    }

    #[test]
    fn removed_project_profile_aliases_are_rejected() {
        let dir = tmp();
        let base = load_ok(dir.path(), &explicit_config());
        let legacy_profiles = ["routing_", "profiles"].concat();
        let error = project_err(
            dir.path(),
            &base,
            &format!("[{legacy_profiles}.quality]\nimpl = \"primary\"\n"),
        );
        expect_message(&error, "Unsupported");
    }

    #[test]
    fn project_config_overlays_profiles() {
        let dir = tmp();
        let base = load_ok(dir.path(), &explicit_config());
        let resolved = project_ok(
            dir.path(),
            &base,
            "[profiles.quality]\nworker = \"primary\"\nreview = \"primary\"\nadvise = \"primary\"\n",
        );
        assert_eq!(
            resolved.profiles["quality"]["worker"].targets,
            strings(&["primary"])
        );
    }

    fn profile_chain_config(profiles: &str) -> String {
        format!(
            "schema_version = 4\n\n[daemon]\ndefault_profile = \"child\"\n\n[[targets]]\nid = \"primary\"\nbackend = \"codex\"\n\n{profiles}\n"
        )
    }

    fn deep_profile_config(count: usize, cycle: bool) -> String {
        let indices: Vec<usize> = if cycle {
            (0..count).collect()
        } else {
            (0..count).rev().collect()
        };
        let mut declarations: Vec<String> = Vec::new();
        for index in indices {
            declarations.push(format!("[profiles.p{index}]"));
            if cycle {
                let next = if index == count - 1 { 0 } else { index + 1 };
                declarations.push(format!("extends = \"p{next}\""));
            } else if index > 0 {
                declarations.push(format!("extends = \"p{}\"", index - 1));
            } else {
                declarations.push("advise = \"primary\"".to_owned());
            }
            declarations.push(String::new());
        }
        let default = if cycle { 0 } else { count - 1 };
        profile_chain_config(&declarations.join("\n")).replace(
            "default_profile = \"child\"",
            &format!("default_profile = \"p{default}\""),
        )
    }

    fn keys(map: &IndexMap<String, TargetSelection>) -> BTreeSet<String> {
        map.keys().cloned().collect()
    }

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    fn cycle_profiles(config: &Config) -> BTreeSet<String> {
        config
            .profile_issues
            .keys()
            .filter(|(_, agent)| agent.is_none())
            .map(|(name, _)| name.clone())
            .collect()
    }

    #[test]
    fn profiles_resolve_chains_without_declaration_order() {
        let dir = tmp();
        let text = profile_chain_config(
            "[profiles.child]\nextends = \"middle\"\nadvise = \"primary\"\n\n[profiles.middle]\nextends = \"base\"\nreview = \"primary\"\n\n[profiles.base]\nworker = \"primary\"\n",
        );
        let config = load_ok(dir.path(), &text);
        assert_eq!(
            keys(&config.profiles["child"]),
            set(&["worker", "review", "advise"])
        );
        assert_eq!(
            config.profile_declarations["child"].extends.as_deref(),
            Some("middle")
        );
        assert_eq!(
            keys(&config.profile_declarations["child"].agents),
            set(&["advise"])
        );
    }

    #[test]
    fn deep_valid_profile_chain_does_not_use_recursion() {
        let dir = tmp();
        let config = load_ok(dir.path(), &deep_profile_config(1100, false));
        assert_eq!(keys(&config.profiles["p1099"]), set(&["advise"]));
    }

    #[test]
    fn deep_profile_cycle_reports_ordered_closed_cycle() {
        let dir = tmp();
        let config = load_ok(dir.path(), &deep_profile_config(1100, true));
        assert!(config.profiles.is_empty());
        assert!(
            config
                .profile_issues
                .values()
                .all(|issue| issue.msg == "Profile inheritance cycle")
        );
        assert_eq!(config.profile_issues.len(), 1100);
    }

    #[test]
    fn extends_only_profile_loads() {
        let dir = tmp();
        let text = profile_chain_config(
            "[profiles.base]\nworker = \"primary\"\n\n[profiles.child]\nextends = \"base\"\n",
        );
        let config = load_ok(dir.path(), &text);
        assert_eq!(config.profiles["child"], config.profiles["base"]);
    }

    #[test]
    fn extends_must_be_non_empty_string() {
        for profile in [
            "extends = \"\"\nadvise = \"primary\"",
            "extends = 1\nadvise = \"primary\"",
        ] {
            rejects(
                &profile_chain_config(&format!("[profiles.child]\n{profile}\n")),
                "non-empty string",
            );
        }
    }

    fn profile_issue<'a>(
        config: &'a Config,
        profile: &str,
        agent: Option<&str>,
    ) -> &'a ConfigIssue {
        &config.profile_issues[&(profile.to_owned(), agent.map(str::to_owned))]
    }

    #[test]
    fn empty_no_parent_profile_becomes_a_profile_issue() {
        let dir = tmp();
        let config = load_ok(dir.path(), &profile_chain_config("[profiles.child]\n"));
        assert!(!config.profiles.contains_key("child"));
        let issue = profile_issue(&config, "child", None);
        assert!(
            issue.msg.contains("declare extends or an agent"),
            "{}",
            issue.msg
        );
    }

    #[test]
    fn unknown_profile_parent_becomes_a_profile_issue() {
        let dir = tmp();
        let config = load_ok(
            dir.path(),
            &profile_chain_config("[profiles.child]\nextends = \"missing\"\n"),
        );
        assert!(!config.profiles.contains_key("child"));
        assert_eq!(
            profile_issue(&config, "child", None).msg,
            "Profile extends unknown parent"
        );
    }

    #[test]
    fn unknown_profile_workflow_key_becomes_an_entry_issue() {
        let dir = tmp();
        let text = profile_chain_config("[profiles.balanced]\nUnknown = \"primary\"\n").replace(
            "default_profile = \"child\"",
            "default_profile = \"balanced\"",
        );
        let config = load_ok(dir.path(), &text);
        assert_eq!(
            profile_issue(&config, "balanced", Some("Unknown")).msg,
            "Profile key must be a valid agent name"
        );
    }

    #[test]
    fn profile_inheritance_cycle_removes_each_profile_in_it() {
        let dir = tmp();
        let text = profile_chain_config(
            "[profiles.a]\nextends = \"b\"\nadvise = \"primary\"\n\n[profiles.b]\nextends = \"c\"\n\n[profiles.c]\nextends = \"a\"\n",
        )
        .replace("default_profile = \"child\"", "default_profile = \"a\"");
        let config = load_ok(dir.path(), &text);
        assert!(config.profiles.is_empty());
        assert_eq!(cycle_profiles(&config), set(&["a", "b", "c"]));
        assert!(
            config
                .profile_issues
                .values()
                .all(|issue| issue.msg == "Profile inheritance cycle")
        );
    }

    fn layered_base_config(dir: &Path) -> Config {
        let text = profile_chain_config(
            "[profiles.base]\nworker = \"primary\"\nreview = \"primary\"\n\n[profiles.shadow]\nadvise = \"primary\"\n",
        )
        .replace("default_profile = \"child\"", "default_profile = \"base\"");
        load_ok(dir, &text)
    }

    #[test]
    fn consult_only_profile_is_partial() {
        let dir = tmp();
        let config = layered_base_config(dir.path());
        assert_eq!(keys(&config.profiles["shadow"]), set(&["advise"]));
    }

    #[test]
    fn project_profile_replaces_same_name_base_profile() {
        let dir = tmp();
        let base = layered_base_config(dir.path());
        let resolved = project_ok(
            dir.path(),
            &base,
            "[profiles.shadow]\nreview = \"primary\"\n",
        );
        assert_eq!(keys(&resolved.profiles["shadow"]), set(&["review"]));
        assert_eq!(keys(&base.profiles["shadow"]), set(&["advise"]));
    }

    #[test]
    fn project_profile_extends_base_profile_across_layers() {
        let dir = tmp();
        let base = layered_base_config(dir.path());
        let resolved = project_ok(
            dir.path(),
            &base,
            "[profiles.child]\nextends = \"base\"\nadvise = \"primary\"\n",
        );
        assert_eq!(
            keys(&resolved.profiles["child"]),
            set(&["worker", "review", "advise"])
        );
    }

    #[test]
    fn project_self_extends_uses_shadowed_base_snapshot() {
        let dir = tmp();
        let base = layered_base_config(dir.path());
        let resolved = project_ok(
            dir.path(),
            &base,
            "[profiles.base]\nextends = \"base\"\nadvise = \"primary\"\n",
        );
        assert_eq!(
            keys(&resolved.profiles["base"]),
            set(&["worker", "review", "advise"])
        );
    }

    #[test]
    fn project_self_extends_without_base_parent_becomes_a_profile_issue() {
        let dir = tmp();
        let base = layered_base_config(dir.path());
        let resolved = project_ok(
            dir.path(),
            &base,
            "[profiles.missing]\nextends = \"missing\"\nadvise = \"primary\"\n",
        );
        assert!(!resolved.profiles.contains_key("missing"));
        assert_eq!(
            profile_issue(&resolved, "missing", None).msg,
            "Profile extends unknown parent"
        );
    }

    #[test]
    fn project_child_inherits_project_shadow_not_base_snapshot() {
        let dir = tmp();
        let base = layered_base_config(dir.path());
        let resolved = project_ok(
            dir.path(),
            &base,
            "[profiles.base]\nadvise = \"primary\"\n\n[profiles.child]\nextends = \"base\"\nreview = \"primary\"\n",
        );
        assert_eq!(
            keys(&resolved.profiles["child"]),
            set(&["advise", "review"])
        );
    }

    #[test]
    fn child_workflow_override_replaces_selection_policy() {
        let dir = tmp();
        let text = profile_chain_config(
            "[profiles.base]\nworker = { targets = [\"primary\"], timeout_s = 10 }\n\n[profiles.child]\nextends = \"base\"\nworker = { targets = [\"primary\"], timeout_s = 3 }\n",
        );
        let config = load_ok(dir.path(), &text);
        assert_eq!(config.profiles["child"]["worker"].timeout_s, 3);
    }

    #[test]
    fn global_self_extends_is_a_cycle_issue() {
        let dir = tmp();
        let text =
            profile_chain_config("[profiles.self]\nextends = \"self\"\nadvise = \"primary\"\n")
                .replace("default_profile = \"child\"", "default_profile = \"self\"");
        let config = load_ok(dir.path(), &text);
        assert_eq!(
            profile_issue(&config, "self", None).msg,
            "Profile inheritance cycle"
        );
    }

    #[test]
    fn project_cycles_are_profile_issues_with_base_snapshots() {
        let dir = tmp();
        let base = layered_base_config(dir.path());
        let resolved = project_ok(
            dir.path(),
            &base,
            "[profiles.a]\nextends = \"b\"\n\n[profiles.b]\nextends = \"a\"\n",
        );
        assert_eq!(cycle_profiles(&resolved), set(&["a", "b"]));
        let found: BTreeSet<String> = resolved.profiles.keys().cloned().collect();
        let expected: BTreeSet<String> = base.profiles.keys().cloned().collect();
        assert_eq!(found, expected);
    }

    #[test]
    fn project_load_does_not_mutate_base_declarations() {
        let dir = tmp();
        let base = layered_base_config(dir.path());
        let before = (base.profiles.clone(), base.profile_declarations.clone());
        project_ok(dir.path(), &base, "[profiles.child]\nextends = \"base\"\n");
        assert_eq!(
            (base.profiles.clone(), base.profile_declarations.clone()),
            before
        );
    }

    #[test]
    fn config_rejects_reserved_target_args() {
        for (backend, args) in [
            ("agy", vec!["--"]),
            ("codex", vec!["--cd", "/other"]),
            ("pi", vec!["--"]),
            ("claude", vec!["--"]),
        ] {
            assert!(
                validate_target_args("unsafe", backend, &strings(&args)).is_err(),
                "{backend} {args:?}"
            );
        }
    }

    #[test]
    fn claude_target_loads_without_error() {
        let dir = tmp();
        let config = load_ok(
            dir.path(),
            &explicit_config().replace("backend = \"codex\"", "backend = \"claude\""),
        );
        assert_eq!(config.targets[0].backend, "claude");
    }

    #[test]
    fn custom_target_defaults_support_all_semantic_workflows() {
        let dir = tmp();
        let text = "schema_version = 4\n[[targets]]\nid = \"primary\"\nbackend = \"codex\"\n[daemon]\ndefault_profile = \"balanced\"\n[profiles.balanced]\nworker = \"primary\"\nreview = \"primary\"\nadvise = \"primary\"\ngeneral = \"primary\"\n";
        let config = load_ok(dir.path(), text);
        for name in ["worker", "review", "advise", "general"] {
            assert_eq!(
                config.profiles["balanced"][name].targets,
                strings(&["primary"]),
                "{name}"
            );
        }
    }

    #[test]
    fn target_policy_types_are_strict() {
        for (setting, value, expected) in [
            ("max_concurrency", "0", "positive integer"),
            ("backend_profile", "false", "must be a string"),
        ] {
            let text = explicit_config().replace(
                "backend = \"codex\"",
                &format!("backend = \"codex\"\n{setting} = {value}"),
            );
            rejects(&text, expected);
        }
    }

    #[test]
    fn daemon_integer_types_are_strict() {
        for (setting, value, expected) in [
            ("port", "65536", "must not exceed"),
            ("max_jobs", "\"4\"", "positive integer"),
        ] {
            rejects(
                &with_daemon(&explicit_config(), &format!("{setting} = {value}")),
                expected,
            );
        }
    }

    #[test]
    fn removed_history_and_reader_settings_fail_load() {
        for setting in ["history_turns", "history_bytes", "max_project_readers"] {
            rejects(
                &with_daemon(&explicit_config(), &format!("{setting} = 8")),
                "Unsupported daemon settings",
            );
        }
    }

    #[test]
    fn breaker_config_defaults() {
        let dir = tmp();
        let text = explicit_config().replace(
            "worker = \"primary\"",
            "worker = { targets = [\"primary\"] }",
        );
        let config = load_ok(dir.path(), &text);
        assert_eq!(config.breaker_failure_threshold, 3);
        assert_eq!(config.breaker_base_cooldown_s, 60);
        assert_eq!(config.breaker_max_cooldown_s, 900);
        assert_eq!(
            config.profiles["balanced"]["worker"].targets,
            strings(&["primary"])
        );
    }

    #[test]
    fn breaker_max_cooldown_must_not_be_below_base() {
        let text = with_daemon(
            &explicit_config(),
            "breaker_base_cooldown_s = 80\nbreaker_max_cooldown_s = 60",
        );
        rejects(
            &text,
            "breaker_max_cooldown_s must be >= breaker_base_cooldown_s",
        );
    }

    #[test]
    fn notifications_config_defaults_disabled_when_absent_or_empty() {
        let dir = tmp();
        assert!(
            !load_ok(dir.path(), &explicit_config())
                .notifications
                .enabled
        );
        assert!(
            !load_ok(
                dir.path(),
                &format!("{}\n[notifications]\n", explicit_config())
            )
            .notifications
            .enabled
        );
        assert!(!NotificationsConfig::default().enabled);
    }

    #[test]
    fn notifications_config_parses_boolean_flag() {
        let dir = tmp();
        for (setting, expected) in [("enabled = true", true), ("enabled = false", false)] {
            let text = format!("{}\n[notifications]\n{setting}\n", explicit_config());
            assert_eq!(load_ok(dir.path(), &text).notifications.enabled, expected);
        }
    }

    #[test]
    fn notifications_config_strict_validation() {
        for content in [
            "[notifications]\nextra = 1\n",
            "[notifications]\nenabled = \"yes\"\n",
            "[notifications]\nenabled = 1\n",
            "notifications = 1\n",
        ] {
            let dir = tmp();
            load_err(dir.path(), &format!("{content}\n{}", explicit_config()));
        }
    }

    #[test]
    fn project_config_rejects_notifications() {
        let dir = tmp();
        let base = load_ok(dir.path(), &explicit_config());
        let error = project_err(dir.path(), &base, "[notifications]\nenabled = true\n");
        expect_message(&error, "Unsupported project config sections");
    }

    #[test]
    fn ask_timeout_default_and_custom() {
        let dir = tmp();
        assert_eq!(load_ok(dir.path(), &explicit_config()).ask_timeout_s, 300);
        let custom = with_daemon(&explicit_config(), "ask_timeout_s = 60");
        assert_eq!(load_ok(dir.path(), &custom).ask_timeout_s, 60);
    }

    #[test]
    fn ask_timeout_invalid_values_are_rejected() {
        for value in ["false", "true", "\"60\"", "0", "-5", "3.14"] {
            rejects(
                &with_daemon(&explicit_config(), &format!("ask_timeout_s = {value}")),
                "positive integer",
            );
        }
    }

    #[test]
    fn project_overlay_retains_global_retry_and_rejects_project_retry() {
        let dir = tmp();
        let text = explicit_config().replace(
            "backend = \"codex\"",
            "backend = \"codex\"\nretry = { attempts = 2, codes = [\"service_error\"] }",
        );
        let base = load_ok(dir.path(), &text);
        let expected = RetryPolicy {
            attempts: 2,
            codes: strings(&["service_error"]),
            patterns: vec![],
        };
        assert_eq!(base.targets[0].retry, expected);

        let overlaid = project_ok(
            dir.path(),
            &base,
            "[[targets]]\nid = \"primary\"\nenv = { A = \"1\" }\n",
        );
        assert_eq!(overlaid.targets[0].retry, base.targets[0].retry);

        let error = project_err(
            dir.path(),
            &base,
            "[[targets]]\nid = \"primary\"\nretry = { attempts = 5 }\n",
        );
        expect_message(&error, "Unsupported project target settings");
        let error = project_err(dir.path(), &base, "[retry]\nattempts = 1\n");
        expect_message(&error, "Unsupported project config sections");
    }

    #[test]
    fn target_rejects_retry_policy_alias() {
        let text = explicit_config().replace(
            "backend = \"codex\"",
            "backend = \"codex\"\nretry_policy = \"transient\"",
        );
        rejects(&text, "Unsupported target settings");
    }

    #[test]
    fn environment_declarations_preserve_source_revision_metadata() {
        let dir = tmp();
        let text = explicit_config().replace(
            "backend = \"codex\"",
            "backend = \"codex\"\nenv = { LOCAL = \"loc\" }",
        );
        let config = load_ok(dir.path(), &text);
        assert_ne!(config.config_revision, "");
        assert_eq!(
            config.targets[0].env,
            IndexMap::from([("LOCAL".to_owned(), "loc".to_owned())])
        );
    }

    #[test]
    fn removed_tracing_config_section_fails_as_unsupported_section() {
        let removed = ["[lang", "fuse]\nenabled = true\n"].concat();
        rejects(
            &format!("{}\n{removed}", explicit_config()),
            "Unsupported config sections",
        );
    }

    // Characterization of the profile resolver.

    fn selection_config(workflow_value: &str, profiles_extra: &str) -> String {
        format!(
            "schema_version = 4\n\n[daemon]\ndefault_profile = \"p\"\n\n[[targets]]\nid = \"a\"\nbackend = \"codex\"\n\n[[targets]]\nid = \"b\"\nbackend = \"pi\"\n\n[profiles.p]\n{workflow_value}\n{profiles_extra}"
        )
    }

    #[test]
    fn profile_selection_shapes_load() {
        let dir = tmp();
        let cases: [(&str, TargetSelection); 5] = [
            ("worker = \"a\"", sel(&["a"], 0)),
            ("worker = \" a \"", sel(&["a"], 0)),
            ("worker = [\"a\", \"b\"]", sel(&["a", "b"], 0)),
            ("worker = { targets = \"a\" }", sel(&["a"], 0)),
            (
                "worker = { targets = [\"b\"], timeout_s = 30 }",
                sel(&["b"], 30),
            ),
        ];
        for (value, expected) in cases {
            let config = load_ok(dir.path(), &selection_config(value, ""));
            assert_eq!(config.profiles["p"]["worker"], expected, "{value}");
        }
    }

    #[test]
    fn profile_selection_errors_carry_code_and_loc() {
        let dir = tmp();
        let cases = [
            (
                "worker = \"zzz\"",
                "unknown_target",
                "profiles.p.worker.targets.0",
                "worker",
            ),
            (
                "worker = [\"a\", \"a\"]",
                "duplicate_selection_target",
                "profiles.p.worker.targets.1",
                "worker",
            ),
            (
                "worker = \"\"",
                "unknown_target",
                "profiles.p.worker.targets.0",
                "worker",
            ),
            (
                "worker = []",
                "too_short",
                "profiles.p.worker.targets",
                "worker",
            ),
            (
                "worker = { targets = [1] }",
                "string_type",
                "profiles.p.worker.targets.0",
                "worker",
            ),
            (
                "worker = { targets = [\"a\"], timeout_s = -1 }",
                "greater_than_equal",
                "profiles.p.worker.timeout_s",
                "worker",
            ),
            (
                "worker = { targets = [\"a\"], extra = 1 }",
                "extra_forbidden",
                "profiles.p.worker.extra",
                "worker",
            ),
            ("worker = 5", "model_type", "profiles.p.worker", "worker"),
            (
                "worker = \"a\"\nBogus = \"a\"",
                "invalid_agent_name",
                "profiles.p.Bogus",
                "Bogus",
            ),
        ];
        for (value, code, loc, agent) in cases {
            let config = load_ok(dir.path(), &selection_config(value, ""));
            let found: Vec<_> = config.profile_issues.keys().cloned().collect();
            assert_eq!(
                found,
                vec![("p".to_owned(), Some(agent.to_owned()))],
                "{value}"
            );
            let issue = profile_issue(&config, "p", Some(agent));
            assert_eq!(
                (issue.code.as_str(), loc_text(&issue.loc)),
                (code, loc.to_owned()),
                "{value}"
            );
            assert!(!config.profiles["p"].contains_key(agent), "{value}");
        }
    }

    #[test]
    fn profile_declaration_errors_carry_code_and_loc() {
        let dir = tmp();
        for (body, code, loc) in [
            ("extends = \"\"", "empty_string", "profiles.q.extends"),
            ("extends = 3", "string_type", "profiles.q.extends"),
        ] {
            let text = selection_config("worker = \"a\"", &format!("\n[profiles.q]\n{body}\n"));
            assert_eq!(
                pairs(&load_err(dir.path(), &text)),
                vec![pair(code, loc)],
                "{body}"
            );
        }
    }

    #[test]
    fn profile_issues_carry_code_and_loc() {
        let dir = tmp();
        for (body, code, loc) in [
            ("", "empty_profile", "profiles.q"),
            (
                "extends = \"missing\"",
                "unknown_parent",
                "profiles.q.extends",
            ),
        ] {
            let config = load_ok(
                dir.path(),
                &selection_config("worker = \"a\"", &format!("\n[profiles.q]\n{body}\n")),
            );
            let issue = profile_issue(&config, "q", None);
            assert_eq!(
                (issue.code.as_str(), loc_text(&issue.loc)),
                (code, loc.to_owned())
            );
            assert_eq!(
                config.profiles.keys().cloned().collect::<Vec<_>>(),
                vec!["p".to_owned()]
            );
        }
    }

    #[test]
    fn debug_output_holds_no_environment_name_or_value() {
        let dir = tmp();
        let config = load_ok(
            dir.path(),
            &with_target("env = { TARGET_SECRET = \"super-secret-target-marker-67890\" }"),
        );
        assert!(config.targets[0].env.contains_key("TARGET_SECRET"));
        for shown in [format!("{config:?}"), format!("{:?}", config.targets[0])] {
            assert!(
                !shown.contains("super-secret-target-marker-67890"),
                "{shown}"
            );
            assert!(!shown.contains("TARGET_SECRET"), "{shown}");
        }
    }

    #[test]
    fn an_empty_project_env_keeps_the_inherited_env() {
        let dir = tmp();
        let base = load_ok(dir.path(), &with_target("env = { KEEP_ME = \"val\" }"));
        let resolved = project_ok(
            dir.path(),
            &base,
            "[[targets]]\nid = \"primary\"\nenv = {}\n",
        );
        assert_eq!(
            resolved.targets[0].env,
            IndexMap::from([("KEEP_ME".to_owned(), "val".to_owned())])
        );
    }

    #[test]
    fn an_empty_environment_value_is_accepted() {
        let dir = tmp();
        let config = load_ok(dir.path(), &with_target("env = { EMPTY = \"\" }"));
        assert_eq!(
            config.targets[0].env,
            IndexMap::from([("EMPTY".to_owned(), String::new())])
        );
    }

    #[test]
    fn names_that_resemble_a_protected_prefix_are_accepted() {
        let dir = tmp();
        let names = [
            "REFRACT_ASK",
            "REFRACT_ASKED",
            "refract_ask_token",
            "XREFRACT_ASK_TOKEN",
        ];
        let env = names.map(|name| format!("{name} = \"v\"")).join(", ");
        let config = load_ok(dir.path(), &with_target(&format!("env = {{ {env} }}")));
        let found: BTreeSet<&str> = config.targets[0].env.keys().map(String::as_str).collect();
        assert_eq!(found, BTreeSet::from(names));
    }

    #[test]
    fn target_env_errors_carry_code() {
        let dir = tmp();
        let cases = [
            ("{ \"\" = \"1\" }", "env_key_empty"),
            ("{ \"A=B\" = \"1\" }", "env_key_equals"),
            ("{ \"A\\u0000\" = \"1\" }", "env_key_nul"),
            ("{ REFRACT_ASK_X = \"1\" }", "env_key_reserved"),
            ("{ A = \"x\\u0000\" }", "env_value_nul"),
            ("{ A = \"${HOME}\" }", "env_value_interpolation"),
            ("{ A = 1 }", "string_type"),
            ("{ A = true }", "string_type"),
        ];
        for (env, code) in cases {
            let text = selection_config("worker = \"a\"", "").replace(
                "id = \"a\"\nbackend = \"codex\"\n",
                &format!("id = \"a\"\nbackend = \"codex\"\nenv = {env}\n"),
            );
            let error = load_err(dir.path(), &text);
            let found = pairs(&error);
            assert_eq!(
                found
                    .iter()
                    .map(|(code, _)| code.as_str())
                    .collect::<Vec<_>>(),
                vec![code],
                "{env}"
            );
            assert!(
                found
                    .iter()
                    .all(|(_, loc)| loc.starts_with("targets.0.env")),
                "{env}"
            );
        }
    }

    #[test]
    fn every_load_error_maps_to_config_invalid_payload() {
        let dir = tmp();
        let text = selection_config("worker = \"a\"", "").replacen("\"p\"", "\"zzz\"", 1);
        let payload = load_err(dir.path(), &text).payload();
        assert_eq!(payload["code"], "config_invalid");
        for entry in payload["errors"].as_array().unwrap() {
            let mut names: Vec<&String> = entry.as_object().unwrap().keys().collect();
            names.sort();
            assert_eq!(names, ["code", "hint", "loc", "msg"]);
        }
        let entries: Vec<_> = payload["errors"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| (e["code"].clone(), e["loc"].clone()))
            .collect();
        assert_eq!(
            entries,
            vec![(
                json!("unknown_default_profile"),
                json!(["daemon", "default_profile"])
            )]
        );
    }

    type Agents = &'static [(&'static str, &'static str)];
    type Decl = (&'static str, Option<&'static str>, Agents);
    type Snap = (&'static str, Agents);

    fn declarations(items: &[Decl]) -> IndexMap<String, ProfileDeclaration> {
        items
            .iter()
            .map(|(name, extends, agents)| {
                let agents = agents
                    .iter()
                    .map(|(agent, target)| ((*agent).to_owned(), sel(&[target], 0)))
                    .collect();
                (
                    (*name).to_owned(),
                    ProfileDeclaration {
                        extends: extends.map(str::to_owned),
                        agents,
                    },
                )
            })
            .collect()
    }

    fn maps(items: &[Snap]) -> ProfileMaps {
        items
            .iter()
            .map(|(name, agents)| {
                let agents = agents
                    .iter()
                    .map(|(agent, target)| ((*agent).to_owned(), sel(&[target], 0)))
                    .collect();
                ((*name).to_owned(), agents)
            })
            .collect()
    }

    struct ResolveCase {
        name: &'static str,
        declarations: &'static [Decl],
        snapshots: Option<&'static [Snap]>,
        expected: Result<&'static [Snap], &'static str>,
    }

    const W1: Agents = &[("worker", "t1")];
    const R2: Agents = &[("review", "t2")];
    const A3: Agents = &[("advise", "t3")];
    const WR: Agents = &[("worker", "t1"), ("review", "t1")];

    #[test]
    fn resolve_profile_maps_characterization() {
        let cases = [
            ResolveCase {
                name: "chain",
                declarations: &[("a", None, W1), ("b", Some("a"), R2), ("c", Some("b"), A3)],
                snapshots: None,
                expected: Ok(&[
                    ("a", &[("worker", "t1")]),
                    ("b", &[("worker", "t1"), ("review", "t2")]),
                    ("c", &[("worker", "t1"), ("review", "t2"), ("advise", "t3")]),
                ]),
            },
            ResolveCase {
                name: "chain_child_first",
                declarations: &[("c", Some("b"), A3), ("b", Some("a"), R2), ("a", None, W1)],
                snapshots: None,
                expected: Ok(&[
                    ("a", &[("worker", "t1")]),
                    ("b", &[("worker", "t1"), ("review", "t2")]),
                    ("c", &[("worker", "t1"), ("review", "t2"), ("advise", "t3")]),
                ]),
            },
            ResolveCase {
                name: "no_extends",
                declarations: &[("a", None, W1)],
                snapshots: None,
                expected: Ok(&[("a", &[("worker", "t1")])]),
            },
            ResolveCase {
                name: "override",
                declarations: &[("a", None, WR), ("b", Some("a"), &[("worker", "t2")])],
                snapshots: None,
                expected: Ok(&[
                    ("a", &[("worker", "t1"), ("review", "t1")]),
                    ("b", &[("worker", "t2"), ("review", "t1")]),
                ]),
            },
            ResolveCase {
                name: "shared_parent",
                declarations: &[
                    ("a", None, W1),
                    ("b", Some("a"), R2),
                    ("c", Some("a"), &[("review", "t3")]),
                ],
                snapshots: None,
                expected: Ok(&[
                    ("a", &[("worker", "t1")]),
                    ("b", &[("worker", "t1"), ("review", "t2")]),
                    ("c", &[("worker", "t1"), ("review", "t3")]),
                ]),
            },
            ResolveCase {
                name: "self_extends_no_snapshots",
                declarations: &[("a", Some("a"), W1)],
                snapshots: None,
                expected: Err("Profile inheritance cycle: a -> a"),
            },
            ResolveCase {
                name: "self_extends_snapshot",
                declarations: &[("a", Some("a"), R2)],
                snapshots: Some(&[("a", W1)]),
                expected: Ok(&[("a", &[("worker", "t1"), ("review", "t2")])]),
            },
            ResolveCase {
                name: "self_extends_snapshot_missing",
                declarations: &[("a", Some("a"), R2)],
                snapshots: Some(&[("b", &[])]),
                expected: Err("Profile 'a' extends unknown parent 'a'"),
            },
            ResolveCase {
                name: "self_extends_empty_snapshots",
                declarations: &[("a", Some("a"), R2)],
                snapshots: Some(&[]),
                expected: Err("Profile 'a' extends unknown parent 'a'"),
            },
            ResolveCase {
                name: "parent_in_snapshots",
                declarations: &[("a", Some("base"), R2)],
                snapshots: Some(&[("base", W1)]),
                expected: Ok(&[("a", &[("worker", "t1"), ("review", "t2")])]),
            },
            ResolveCase {
                name: "parent_unknown_no_snapshots",
                declarations: &[("a", Some("nope"), R2)],
                snapshots: None,
                expected: Err("Profile 'a' extends unknown parent 'nope'"),
            },
            ResolveCase {
                name: "parent_unknown_with_snapshots",
                declarations: &[("a", Some("nope"), R2)],
                snapshots: Some(&[("base", &[])]),
                expected: Err("Profile 'a' extends unknown parent 'nope'"),
            },
            ResolveCase {
                name: "parent_in_declarations_and_snapshots",
                declarations: &[("a", None, W1), ("b", Some("a"), &[])],
                snapshots: Some(&[("a", &[("worker", "old")])]),
                expected: Ok(&[("a", &[("worker", "t1")]), ("b", &[("worker", "t1")])]),
            },
            ResolveCase {
                name: "two_cycle",
                declarations: &[("a", Some("b"), &[]), ("b", Some("a"), &[])],
                snapshots: None,
                expected: Err("Profile inheritance cycle: a -> b -> a"),
            },
            ResolveCase {
                name: "three_cycle",
                declarations: &[
                    ("a", Some("b"), &[]),
                    ("b", Some("c"), &[]),
                    ("c", Some("a"), &[]),
                ],
                snapshots: None,
                expected: Err("Profile inheritance cycle: a -> b -> c -> a"),
            },
            ResolveCase {
                name: "tail_into_cycle",
                declarations: &[
                    ("x", Some("a"), &[]),
                    ("a", Some("b"), &[]),
                    ("b", Some("a"), &[]),
                ],
                snapshots: None,
                expected: Err("Profile inheritance cycle: a -> b -> a"),
            },
            ResolveCase {
                name: "chain_ends_unknown",
                declarations: &[("a", Some("b"), &[]), ("b", Some("nope"), &[])],
                snapshots: None,
                expected: Err("Profile 'b' extends unknown parent 'nope'"),
            },
            ResolveCase {
                name: "chain_ends_in_snapshot",
                declarations: &[("a", Some("b"), &[]), ("b", Some("snap"), &[])],
                snapshots: Some(&[("snap", &[("review", "t9")])]),
                expected: Ok(&[("b", &[("review", "t9")]), ("a", &[("review", "t9")])]),
            },
            ResolveCase {
                name: "empty",
                declarations: &[],
                snapshots: None,
                expected: Ok(&[]),
            },
            ResolveCase {
                name: "memo_after_error_order",
                declarations: &[
                    ("a", None, W1),
                    ("b", Some("nope"), &[]),
                    ("c", Some("a"), &[]),
                ],
                snapshots: None,
                expected: Err("Profile 'b' extends unknown parent 'nope'"),
            },
            ResolveCase {
                name: "snapshot_not_mutated_value",
                declarations: &[("a", Some("snap"), &[("worker", "t2")])],
                snapshots: Some(&[("snap", WR)]),
                expected: Ok(&[("a", &[("worker", "t2"), ("review", "t1")])]),
            },
        ];
        for case in cases {
            let declared = declarations(case.declarations);
            let snapshots = case.snapshots.map(maps);
            let outcome = resolve_profile_maps(&declared, snapshots.as_ref());
            match (&outcome, &case.expected) {
                (Ok(found), Ok(expected)) => assert_eq!(found, &maps(expected), "{}", case.name),
                (Err(error), Err(expected)) => {
                    assert_eq!(error.to_string(), *expected, "{}", case.name)
                }
                (found, expected) => panic!("{}: {found:?} instead of {expected:?}", case.name),
            }
            assert_eq!(
                snapshots,
                case.snapshots.map(maps),
                "{} changed the snapshots",
                case.name
            );
        }
    }

    #[test]
    fn retry_code_list_matches_library_codes() {
        use refract_agent_cli::ErrorCode;

        // Codes that never reach a retryable failure: limits and parser errors are target fatal, the rest are warnings.
        let excluded = [
            "cancelled",
            "idle_timeout",
            "max_turns",
            "budget",
            "parser_error",
            "no_session_id",
            "line_too_long",
            "cleanup_incomplete",
        ];
        let library: BTreeSet<&str> = ErrorCode::ALL
            .iter()
            .map(|code| code.as_str())
            .filter(|code| !excluded.contains(code))
            .collect();
        let configured: BTreeSet<&str> = crate::config::models::RETRY_CODES.into_iter().collect();
        assert_eq!(library, configured);
    }

    #[test]
    fn load_config_rejects_unsafe_target_args() {
        let dir = tmp();
        let cases = [
            ("agy", "\"--\""),
            ("codex", "\"--\""),
            ("pi", "\"a\\u0000b\""),
            ("codex", "\"--cd\", \"x\""),
            ("codex", "\"--cd=x\""),
            ("codex", "\"-C\", \"x\""),
            ("codex", "\"-Cx\""),
        ];
        for (backend, arg) in cases {
            let text = selection_config("worker = \"a\"", "").replace(
                "id = \"a\"\nbackend = \"codex\"",
                &format!("id = \"a\"\nbackend = \"{backend}\"\nargs = [{arg}]"),
            );
            let error = load_err(dir.path(), &text);
            let locs: Vec<String> = error
                .issues
                .iter()
                .map(|issue| loc_text(&issue.loc))
                .collect();
            assert_eq!(locs, vec!["targets.0.args".to_owned()], "{backend} {arg}");
            assert_eq!(error.payload()["code"], "config_invalid");
        }
    }

    #[test]
    fn load_config_accepts_permitted_non_codex_args() {
        let dir = tmp();
        let text = selection_config("worker = \"a\"", "").replace(
            "id = \"a\"\nbackend = \"codex\"",
            "id = \"a\"\nbackend = \"pi\"\nargs = [\"--cd\", \"x\", \"-C\"]",
        );
        assert_eq!(
            load_ok(dir.path(), &text).targets[0].args,
            strings(&["--cd", "x", "-C"])
        );
    }

    #[test]
    fn non_integer_workflow_timeouts_become_profile_issues() {
        let dir = tmp();
        for timeout in ["true", "1.5", "\"5\""] {
            let text = selection_config(
                &format!("worker = {{ targets = [\"a\"], timeout_s = {timeout} }}"),
                "",
            );
            let config = load_ok(dir.path(), &text);
            let locs: Vec<String> = config
                .profile_issues
                .values()
                .map(|issue| loc_text(&issue.loc))
                .collect();
            assert_eq!(
                locs,
                vec!["profiles.p.worker.timeout_s".to_owned()],
                "{timeout}"
            );
        }
    }

    #[test]
    fn empty_target_list_in_table_form_becomes_a_profile_issue() {
        let dir = tmp();
        let config = load_ok(
            dir.path(),
            &selection_config("worker = { targets = [] }", ""),
        );
        let found: Vec<(String, String)> = config
            .profile_issues
            .values()
            .map(|issue| (issue.code.clone(), loc_text(&issue.loc)))
            .collect();
        assert_eq!(found, vec![pair("too_short", "profiles.p.worker.targets")]);
    }

    #[test]
    fn global_config_rejects_the_removed_workspace_setup_table() {
        let dir = tmp();
        let text = format!(
            "{}\n[[workspace_setup]]\nroot = \"/repo/a\"\ncopy = [\".env\"]\n",
            explicit_config()
        );
        assert_eq!(
            pairs(&load_err(dir.path(), &text)),
            vec![pair("extra_forbidden", "workspace_setup")]
        );
    }

    fn removed_key_cases() -> Vec<(String, &'static str, &'static str, String)> {
        let lf = ["lang", "fuse"].concat();
        let hist = ["history", "_turns"].concat();
        let hist_bytes = ["history", "_bytes"].concat();
        let policies = ["retry", "Policies"].concat();
        let policy = ["retry", "Policy"].concat();
        let env_sets = ["envs", "_vars"].concat();
        let window = ["context", "Window"].concat();
        let literal = "Environment values cannot contain '${'; write the literal value";
        let mut cases: Vec<(String, &'static str, &'static str, String)> = vec![
            (
                format!("[{lf}]"),
                "Unsupported config sections",
                "global",
                with_sections(&format!("[{lf}]\nenabled = true\n")),
            ),
            (
                format!("[daemon].{hist}"),
                "Unsupported daemon settings",
                "global",
                with_daemon(&plain(), &format!("{hist} = 8")),
            ),
            (
                format!("[daemon].{hist_bytes}"),
                "Unsupported daemon settings",
                "global",
                with_daemon(&plain(), &format!("{hist_bytes} = 8")),
            ),
            (
                format!("[{policies}]"),
                "Unsupported config sections",
                "global",
                with_sections(&format!("[{policies}.fast]\nretry_attempt = 1\n")),
            ),
            (
                "[envs]".to_owned(),
                "Unsupported config sections",
                "global",
                with_sections("[envs.shared]\nA = \"1\"\n"),
            ),
            (
                "[telemetry]".to_owned(),
                "Unsupported config sections",
                "global",
                with_sections("[telemetry]\nenabled = true\n"),
            ),
            (
                format!("targets[].{policy}"),
                "Unsupported target settings",
                "global",
                with_target(&format!("{policy} = \"fast\"")),
            ),
            (
                format!("targets[].{env_sets}"),
                "Unsupported target settings",
                "global",
                with_target(&format!("{env_sets} = [\"shared\"]")),
            ),
            (
                "targets[].envs".to_owned(),
                "Unsupported target settings",
                "global",
                with_target("envs = { A = \"1\" }"),
            ),
            (
                format!("targets[].{window}"),
                "Unsupported target settings",
                "global",
                with_target(&format!("{window} = 1000")),
            ),
            (
                "targets[].profile".to_owned(),
                "Unsupported target settings",
                "global",
                with_target("profile = \"work\""),
            ),
            (
                "${NAME} in targets[].env".to_owned(),
                "",
                "global",
                with_target("env = { A = \"${HOME}\" }"),
            ),
            (
                "[logging].format".to_owned(),
                "Unsupported logging settings",
                "global",
                with_sections("[logging]\nformat = \"json\"\n"),
            ),
            (
                "[logging].console".to_owned(),
                "Unsupported logging settings",
                "global",
                with_sections("[logging]\nconsole = true\n"),
            ),
            (
                "[logging].capture_warnings".to_owned(),
                "Unsupported logging settings",
                "global",
                with_sections("[logging]\ncapture_warnings = true\n"),
            ),
            (
                "[project]".to_owned(),
                "Unsupported project config sections",
                "project",
                "[project]\ndefault_profile = \"balanced\"\n".to_owned(),
            ),
            (
                "[envs]".to_owned(),
                "Unsupported project config sections",
                "project",
                "[envs.shared]\nA = \"1\"\n".to_owned(),
            ),
            (
                format!("targets[].{env_sets}"),
                "Unsupported project target settings",
                "project",
                format!("[[targets]]\nid = \"primary\"\n{env_sets} = [\"shared\"]\n"),
            ),
            (
                "targets[].envs".to_owned(),
                "Unsupported project target settings",
                "project",
                "[[targets]]\nid = \"primary\"\nenvs = { A = \"1\" }\n".to_owned(),
            ),
            (
                "${NAME} in targets[].env".to_owned(),
                "",
                "project",
                "[[targets]]\nid = \"primary\"\nenv = { A = \"${HOME}\" }\n".to_owned(),
            ),
        ];
        for case in &mut cases {
            if case.1.is_empty() {
                case.1 = literal;
            }
        }
        cases
    }

    #[test]
    fn removed_key_fails_load_with_generic_error() {
        for (key, expected, layer, text) in removed_key_cases() {
            let dir = tmp();
            let error = if layer == "global" {
                load_err(dir.path(), &text)
            } else {
                let base = load_ok(dir.path(), &plain());
                project_err(dir.path(), &base, &text)
            };
            assert!(
                error.message().ends_with(expected),
                "{layer}:{key}: {}",
                error.message()
            );
        }
    }

    #[test]
    fn inline_retry_and_literal_env_load() {
        let dir = tmp();
        let config = load_ok(
            dir.path(),
            &with_target(
                "retry = { attempts = 2, codes = [\"service_error\"], patterns = [\"overloaded\"] }\nenv = { API_URL = \"https://example.invalid\", MODE = \"$literal\" }",
            ),
        );
        let target = &config.targets[0];
        let retry = RetryPolicy {
            attempts: 2,
            codes: strings(&["service_error"]),
            patterns: strings(&["overloaded"]),
        };
        assert_eq!(target.retry, retry);
        let env = IndexMap::from([
            ("API_URL".to_owned(), "https://example.invalid".to_owned()),
            ("MODE".to_owned(), "$literal".to_owned()),
        ]);
        assert_eq!(target.env, env);
        assert_eq!(resolve_target_environment(&config, "primary").unwrap(), env);
        assert_eq!(
            resolve_target_environment(&config, "nope"),
            Err("Unknown target".to_owned())
        );
    }

    #[test]
    fn retry_defaults_to_no_retry() {
        let dir = tmp();
        let target = load_ok(dir.path(), &plain()).targets.remove(0);
        assert_eq!(target.retry, RetryPolicy::default());
        assert!(target.env.is_empty());
        let target = load_ok(dir.path(), &with_target("retry = {}"))
            .targets
            .remove(0);
        assert_eq!(
            target.retry,
            RetryPolicy {
                attempts: 0,
                codes: vec![],
                patterns: vec![]
            }
        );
    }

    #[test]
    fn non_code_retry_entries_are_unknown_codes() {
        for codes in ["[123]", "[\"\"]", "[\"no_agent_messages\"]"] {
            rejects(
                &with_target(&format!("retry = {{ codes = {codes} }}")),
                "Unknown retry code",
            );
        }
    }

    #[test]
    fn malformed_inline_retry_is_rejected() {
        for retry in [
            "{ attempts = -1 }",
            "{ attempts = true }",
            "{ attempts = false }",
            "{ attempts = 1.5 }",
            "{ attempts = \"2\" }",
            "{ codes = \"service_error\" }",
            "{ patterns = \"temporarily unavailable\" }",
            "{ patterns = [1] }",
            "{ patterns = [false] }",
            "{ patterns = [\"\"] }",
            "{ unknown = 1 }",
            "2",
        ] {
            rejects(
                &with_target(&format!("retry = {retry}")),
                "Target has invalid retry settings",
            );
        }
    }

    #[test]
    fn unknown_target_setting_is_rejected() {
        rejects(
            &with_target("capabilities = [\"code\"]"),
            "Unsupported target settings",
        );
    }

    #[test]
    fn project_overlay_adds_profile_and_merges_existing_target_env() {
        let dir = tmp();
        let base = load_ok(
            dir.path(),
            &with_target("env = { A = \"global\", B = \"global\" }"),
        );
        let resolved = project_ok(
            dir.path(),
            &base,
            "[profiles.fast]\nextends = \"balanced\"\nreview = \"primary\"\n\n[[targets]]\nid = \"primary\"\nenv = { B = \"project\", C = \"project\" }\n",
        );
        assert_eq!(
            resolved.profiles["fast"]["worker"].targets,
            strings(&["primary"])
        );
        let merged = [("A", "global"), ("B", "project"), ("C", "project")];
        let expected: IndexMap<String, String> = merged
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        assert_eq!(resolved.targets[0].env, expected);
        let original: IndexMap<String, String> = [("A", "global"), ("B", "global")]
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        assert_eq!(base.targets[0].env, original);
    }

    #[test]
    fn checkpoint_defaults_and_project_exclude_append() {
        let dir = tmp();
        let base = load_ok(dir.path(), &plain());
        assert_eq!(
            (
                base.checkpoint.max_bytes,
                base.checkpoint.max_file_bytes,
                base.checkpoint.exclude.clone()
            ),
            (1_073_741_824, 52_428_800, Vec::<String>::new())
        );
        let tuned = load_ok(
            dir.path(),
            &format!(
                "{}\n[checkpoint]\nmax_bytes = 100\nexclude = [\"*.log\"]\n",
                plain()
            ),
        );
        let resolved = project_ok(dir.path(), &tuned, "[checkpoint]\nexclude = [\"tmp/\"]\n");
        assert_eq!(resolved.checkpoint.exclude, strings(&["*.log", "tmp/"]));
        assert_eq!(resolved.checkpoint.max_bytes, 100);
    }

    #[test]
    fn project_patch_exclude_appends_to_the_daemon_patterns() {
        let dir = tmp();
        let base = load_ok(dir.path(), &plain());
        assert!(base.checkpoint.patch_exclude.is_empty());
        let tuned = load_ok(
            dir.path(),
            &format!(
                "{}\n[checkpoint]\nexclude = [\"*.log\"]\npatch_exclude = [\"dist-gen/\"]\n",
                plain()
            ),
        );
        assert_eq!(tuned.checkpoint.patch_exclude, strings(&["dist-gen/"]));
        let resolved = project_ok(
            dir.path(),
            &tuned,
            "[checkpoint]\nexclude = [\"tmp/\"]\npatch_exclude = [\"*.min.js\", \"gen/\"]\n",
        );
        assert_eq!(
            resolved.checkpoint.patch_exclude,
            strings(&["dist-gen/", "*.min.js", "gen/"])
        );
        assert_eq!(resolved.checkpoint.exclude, strings(&["*.log", "tmp/"]));
        let only_patch = project_ok(
            dir.path(),
            &tuned,
            "[checkpoint]\npatch_exclude = [\"gen/\"]\n",
        );
        assert_eq!(only_patch.checkpoint.exclude, tuned.checkpoint.exclude);
        assert_eq!(
            only_patch.checkpoint.patch_exclude,
            strings(&["dist-gen/", "gen/"])
        );
    }

    #[test]
    fn patch_exclude_rejects_an_empty_or_nul_pattern_in_both_files() {
        let dir = tmp();
        let base = load_ok(dir.path(), &plain());
        for value in ["\"\"", "\" \"", "\"a\\u0000b\""] {
            load_err(
                dir.path(),
                &format!("{}\n[checkpoint]\npatch_exclude = [{value}]\n", plain()),
            );
            project_err(
                dir.path(),
                &base,
                &format!("[checkpoint]\npatch_exclude = [{value}]\n"),
            );
        }
    }

    #[test]
    fn project_checkpoint_accepts_only_exclude() {
        let dir = tmp();
        let base = load_ok(dir.path(), &plain());
        project_err(dir.path(), &base, "[checkpoint]\nmax_bytes = 1\n");
    }

    #[test]
    fn checkpoint_rejects_an_empty_glob_and_a_zero_limit() {
        let dir = tmp();
        for text in [
            "[checkpoint]\nexclude = [\" \"]\n",
            "[checkpoint]\nmax_bytes = 0\n",
        ] {
            load_err(dir.path(), &format!("{}\n{text}", plain()));
        }
    }

    #[test]
    fn project_overlay_rejects_what_it_does_not_accept() {
        let dir = tmp();
        let base = load_ok(dir.path(), &plain());
        let cases = [
            (
                "[[targets]]\nid = \"local\"\nenv = { A = \"1\" }\n",
                "Project config cannot add targets",
            ),
            (
                "[[targets]]\nid = \"primary\"\nargs = [\"--yolo\"]\n",
                "Unsupported project target settings",
            ),
            (
                "[daemon]\nmax_jobs = 9\n",
                "Unsupported project config sections",
            ),
            (
                "[telemetry]\nenabled = true\n",
                "Unsupported project config sections",
            ),
            (
                "[pricing]\ncurrency = 'USD'\n",
                "Unsupported project config sections",
            ),
        ];
        for (text, expected) in cases {
            expect_message(&project_err(dir.path(), &base, text), expected);
        }
    }

    #[test]
    fn global_config_rejects_pricing_section() {
        let text = format!(
            "{}\n[pricing]\ncurrency = \"EUR\"\n[pricing.models.m]\ninput = \"bad\"\n",
            plain()
        );
        rejects(&text, "Unsupported config sections");
    }

    /// One leaf of a TOML document: a path of table keys and array-of-tables indexes.
    #[derive(Clone, Debug)]
    enum Step {
        Key(String),
        Index(usize),
    }

    fn leaves(table: &toml::Table, path: &mut Vec<Step>, out: &mut Vec<Vec<Step>>) {
        for (key, value) in table {
            path.push(Step::Key(key.clone()));
            match value {
                toml::Value::Table(inner) => leaves(inner, path, out),
                toml::Value::Array(items)
                    if !items.is_empty() && items.iter().all(toml::Value::is_table) =>
                {
                    for (index, item) in items.iter().enumerate() {
                        path.push(Step::Index(index));
                        leaves(item.as_table().unwrap(), path, out);
                        path.pop();
                    }
                }
                _ => out.push(path.clone()),
            }
            path.pop();
        }
    }

    fn change(value: &toml::Value) -> toml::Value {
        match value {
            toml::Value::String(text) => toml::Value::String(format!("{text}x")),
            toml::Value::Integer(number) => toml::Value::Integer(number + 1),
            toml::Value::Float(number) => toml::Value::Float(number + 1.0),
            toml::Value::Boolean(flag) => toml::Value::Boolean(!flag),
            toml::Value::Array(items) => {
                let mut longer = items.clone();
                longer.push(match items.first() {
                    Some(first) => change(first),
                    None => toml::Value::String("x".to_owned()),
                });
                toml::Value::Array(longer)
            }
            other => {
                panic!("the example config has a value that this test cannot change: {other:?}")
            }
        }
    }

    fn change_at(table: &mut toml::Table, path: &[Step]) {
        let Step::Key(key) = &path[0] else {
            panic!("a path starts with a key")
        };
        if path.len() == 1 {
            let changed = change(&table[key]);
            table.insert(key.clone(), changed);
            return;
        }
        match (&mut table[key], &path[1]) {
            (toml::Value::Table(inner), _) => change_at(inner, &path[1..]),
            (toml::Value::Array(items), Step::Index(index)) => {
                change_at(items[*index].as_table_mut().unwrap(), &path[2..]);
            }
            _ => panic!("bad path"),
        }
    }

    fn comparable(mut config: Config) -> Config {
        config.config_revision.clear();
        config.config_modification_time.clear();
        config.config_loaded_at.clear();
        config
    }

    fn example_path() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../server/config.v4.toml")
    }

    #[test]
    fn example_v4_config_loads_and_every_key_is_read() {
        let dir = tmp();
        let text = std::fs::read_to_string(example_path()).unwrap();
        let raw: toml::Table = text.parse().unwrap();
        let config = load_ok(dir.path(), &text);

        // Values that the example sets.
        let backends: BTreeSet<&str> = config
            .targets
            .iter()
            .map(|target| target.backend.as_str())
            .collect();
        assert_eq!(
            backends,
            ["agy", "codex", "pi", "claude"].into_iter().collect()
        );
        assert_eq!(config.session_ask_timeout_s, 600);
        assert_eq!(config.host_job_lease_s, 3600);
        assert!(!config.remote_access);
        assert_eq!(
            raw["telegram"].as_table().unwrap()["user_id"].as_integer(),
            Some(123_456_789)
        );
        assert_eq!(config.telegram_user_id, Some(123_456_789));
        assert_eq!(config.quota_threshold_percent, 95);
        assert_eq!(config.quota_poll_interval_s, 300);
        assert_eq!(config.default_strategy, "quota-first");
        assert_eq!(
            config.checkpoint.patch_exclude,
            strings(&["example-generated/"])
        );
        assert_eq!(
            config.checkpoint.max_bytes as i64,
            raw["checkpoint"]["max_bytes"].as_integer().unwrap()
        );
        assert!(
            config.profile_issues.is_empty(),
            "{:?}",
            config.profile_issues
        );
        assert_eq!(config.profiles["openai"]["worker"].strategy, "round-robin");
        let review = &config.profiles["openai"]["review"];
        assert_eq!(review.strategy, "weighted");
        assert_eq!(review.weights, vec![("codex/terra-high".to_owned(), 3)]);
        assert!(
            config
                .profiles
                .values()
                .flat_map(|mapping| mapping.values())
                .any(|s| !s.reasoning.is_empty())
        );
        for removed in ["telemetry", "pricing"] {
            assert!(!raw.contains_key(removed), "{removed}");
        }
        // REFRACT_DISABLE is a non-secret switch. Every other env value stays a placeholder.
        let env_values: Vec<&String> = config
            .targets
            .iter()
            .flat_map(|target| target.env.iter())
            .filter(|(key, _)| key.as_str() != "REFRACT_DISABLE")
            .map(|(_, value)| value)
            .collect();
        assert!(!env_values.is_empty());
        assert!(
            env_values
                .iter()
                .all(|value| value.contains("example") || value.contains("replace-me"))
        );

        // Every key must be read: change each value in turn and expect another config or an error.
        let baseline = {
            let again = toml::to_string(&raw).unwrap();
            comparable(load_ok(dir.path(), &again))
        };
        assert_eq!(baseline, comparable(config));
        let mut paths = Vec::new();
        leaves(&raw, &mut Vec::new(), &mut paths);
        assert!(paths.len() > 60, "only {} keys found", paths.len());
        let mut unread: Vec<String> = Vec::new();
        for path in &paths {
            let mut changed = raw.clone();
            change_at(&mut changed, path);
            let outcome = crate::config::test_support::load_text(
                dir.path(),
                &toml::to_string(&changed).unwrap(),
            );
            let same = matches!(&outcome, Ok(found) if comparable(found.clone()) == baseline);
            if same {
                unread.push(format!("{path:?}"));
            }
        }
        assert!(
            unread.is_empty(),
            "keys that the loader does not read: {unread:?}"
        );
    }

    #[test]
    fn example_v4_config_has_one_agy_target_with_reasoning() {
        use crate::config::reasoning::backend_reasoning_values;

        let dir = tmp();
        let config = load_ok(
            dir.path(),
            &std::fs::read_to_string(example_path()).unwrap(),
        );
        let agy_values = backend_reasoning_values("agy").unwrap();
        let matches: Vec<_> = config
            .targets
            .iter()
            .filter(|target| {
                target.backend == "agy"
                    && !target.model.is_empty()
                    && agy_values.contains(&target.reasoning.as_str())
            })
            .collect();
        assert_eq!(matches.len(), 1, "{matches:?}");
        assert_eq!(matches[0].args, strings(&["--print-timeout", "60m"]));
        assert_eq!(
            matches[0].env,
            IndexMap::from([("REFRACT_DISABLE".to_owned(), "1".to_owned())])
        );
    }

    #[test]
    fn remote_access_defaults_to_false_and_loads_true() {
        let dir = tmp();
        assert!(!load_ok(dir.path(), &plain()).remote_access);
        assert!(load_ok(dir.path(), &with_daemon(&plain(), "remote_access = true")).remote_access);
    }

    #[test]
    fn remote_access_rejects_non_boolean_value() {
        let dir = tmp();
        let error = load_err(
            dir.path(),
            &with_daemon(&plain(), "remote_access = \"yes\""),
        );
        assert_eq!(
            pairs(&error),
            vec![pair("bool_type", "daemon.remote_access")]
        );
        assert_eq!(
            error.issues[0].msg,
            "[daemon].remote_access must be true or false"
        );
    }

    #[test]
    fn session_ask_timeout_and_telegram_defaults() {
        let dir = tmp();
        let config = load_ok(dir.path(), &plain());
        assert_eq!(config.session_ask_timeout_s, 600);
        assert_eq!(config.telegram_user_id, None);
    }

    #[test]
    fn host_job_lease_defaults_and_loads_from_the_daemon_table() {
        let dir = tmp();
        assert_eq!(load_ok(dir.path(), &plain()).host_job_lease_s, 3600);
        assert_eq!(
            load_ok(dir.path(), &with_daemon(&plain(), "host_job_lease_s = 90")).host_job_lease_s,
            90
        );
    }

    #[test]
    fn host_job_lease_rejects_non_positive_and_non_integer_values() {
        let dir = tmp();
        for value in ["0", "-1", "\"60\""] {
            load_err(
                dir.path(),
                &with_daemon(&plain(), &format!("host_job_lease_s = {value}")),
            );
        }
    }

    #[test]
    fn telegram_user_id_loads() {
        let dir = tmp();
        let config = load_ok(dir.path(), &with_sections("[telegram]\nuser_id = 42\n"));
        assert_eq!(config.telegram_user_id, Some(42));
    }

    #[test]
    fn telegram_rejects_keys_other_than_user_id() {
        let dir = tmp();
        for key in ["public_url", "port", "host"] {
            let value = if key == "port" {
                "8080"
            } else {
                "\"https://example.test\""
            };
            load_err(
                dir.path(),
                &with_sections(&format!("[telegram]\nuser_id = 42\n{key} = {value}\n")),
            );
        }
    }

    #[test]
    fn session_ask_timeout_accepts_the_range() {
        let dir = tmp();
        for value in [30, 600, 3540] {
            let config = load_ok(
                dir.path(),
                &with_daemon(&plain(), &format!("session_ask_timeout_s = {value}")),
            );
            assert_eq!(config.session_ask_timeout_s, value);
        }
    }

    #[test]
    fn session_ask_timeout_rejects_values_outside_the_range() {
        let dir = tmp();
        for value in [29, 3541] {
            load_err(
                dir.path(),
                &with_daemon(&plain(), &format!("session_ask_timeout_s = {value}")),
            );
        }
    }

    #[test]
    fn load_project_config_without_file_returns_base() {
        let dir = tmp();
        let base = load_ok(dir.path(), &plain());
        assert_eq!(
            load_project_config(&dir.path().join("noproject"), &base).unwrap(),
            base
        );
    }

    #[test]
    fn load_config_rejects_env_expansion_with_direct_message() {
        rejects(&with_target("env = { TOKEN = \"${HOME}\" }"), "${");
    }

    // Pydantic loader contract: schema_version, unknown keys, and error code and loc.

    #[test]
    fn schema_version_loads() {
        let dir = tmp();
        assert_eq!(load_ok(dir.path(), &plain()).default_profile, "balanced");
    }

    #[test]
    fn missing_schema_version_reports_code_loc_and_fix() {
        let dir = tmp();
        let error = load_err(dir.path(), &global("", "", "", ""));
        assert_eq!(pairs(&error), vec![pair("missing", "schema_version")]);
        assert!(error.issues[0].hint.contains("schema_version = 4"));
    }

    #[test]
    fn wrong_schema_version_reports_literal_error() {
        let dir = tmp();
        let error = load_err(dir.path(), &global("schema_version = 2\n\n", "", "", ""));
        assert_eq!(pairs(&error), vec![pair("literal_error", "schema_version")]);
    }

    #[test]
    fn unknown_top_level_key_reports_extra_forbidden_at_key() {
        let dir = tmp();
        let error = load_err(
            dir.path(),
            &with_sections("[unknown_section]\nfoo = \"bar\"\n"),
        );
        assert_eq!(
            pairs(&error),
            vec![pair("extra_forbidden", "unknown_section")]
        );
    }

    #[test]
    fn unknown_retry_code_reports_exact_loc() {
        let dir = tmp();
        let text = with_target("retry = { attempts = 1, codes = [\"service_error\", \"nope\"] }");
        assert_eq!(
            pairs(&load_err(dir.path(), &text)),
            vec![pair("literal_error", "targets.0.retry.codes.1")]
        );
    }

    #[test]
    fn every_documented_retry_code_loads() {
        let dir = tmp();
        let codes = [
            "timeout",
            "service_error",
            "execution_error",
            "stdin_failed",
            "no_output",
            "context_overflow",
            "bad_cwd",
            "invalid_prompt",
            "invalid_args",
            "unsupported_option",
            "invalid_model",
            "missing_cli",
            "spawn_failed",
            "auth",
        ];
        let quoted: Vec<String> = codes.iter().map(|code| format!("\"{code}\"")).collect();
        let text = with_target(&format!(
            "retry = {{ attempts = 1, codes = [{}] }}",
            quoted.join(", ")
        ));
        assert_eq!(
            load_ok(dir.path(), &text).targets[0].retry.codes,
            strings(&codes)
        );
    }

    #[test]
    fn project_overlay_error_carries_code_and_loc() {
        let dir = tmp();
        let base = load_ok(dir.path(), &plain());
        let error = project_err(dir.path(), &base, "[project]\nx = 1\n");
        assert_eq!(pairs(&error), vec![pair("extra_forbidden", "project")]);
    }

    #[test]
    fn toml_syntax_error_carries_code_and_empty_loc() {
        let dir = tmp();
        assert_eq!(
            pairs(&load_err(dir.path(), "schema_version = \n")),
            vec![pair("toml_syntax", "")]
        );
    }

    #[test]
    fn logging_file_sentinels_disable_file_logging() {
        let dir = tmp();
        for sentinel in ["false", "", "none", "None", "OFF", "-", "  "] {
            let config = load_ok(
                dir.path(),
                &with_sections(&format!("[logging]\nfile = \"{sentinel}\"")),
            );
            assert_eq!(config.logging.file, None, "{sentinel:?}");
        }
    }

    #[test]
    fn logging_level_is_trimmed_and_uppercased() {
        let dir = tmp();
        let config = load_ok(dir.path(), &with_sections("[logging]\nlevel = \" debug \""));
        assert_eq!(config.logging.level, "DEBUG");
    }

    #[test]
    fn logging_retention_rejects_coerced_values() {
        for setting in [
            "max_bytes = \"5\"",
            "max_bytes = 1.9",
            "backup_count = 2.7",
            "max_bytes = true",
        ] {
            let dir = tmp();
            load_err(dir.path(), &with_sections(&format!("[logging]\n{setting}")));
        }
    }

    // Schema version type strictness, both loaders.

    #[test]
    fn global_schema_version_requires_integer_four() {
        let dir = tmp();
        for value in ["true", "4.0", "\"4\"", "2"] {
            let error = load_err(
                dir.path(),
                &global(&format!("schema_version = {value}\n\n"), "", "", ""),
            );
            assert_eq!(
                pairs(&error),
                vec![pair("literal_error", "schema_version")],
                "{value}"
            );
            assert!(error.issues[0].hint.contains("schema_version = 4"));
        }
    }

    #[test]
    fn project_schema_version_requires_integer_four() {
        let dir = tmp();
        let base = load_ok(dir.path(), &plain());
        for value in ["true", "4.0", "\"4\"", "2"] {
            let error = project_err(dir.path(), &base, &format!("schema_version = {value}\n"));
            assert_eq!(
                pairs(&error),
                vec![pair("literal_error", "schema_version")],
                "{value}"
            );
            assert!(error.issues[0].hint.contains("schema_version = 4"));
        }
        assert_eq!(project_ok(dir.path(), &base, "schema_version = 4\n"), base);
    }

    // Target identity and type validation through the public loader.

    const TARGET: &str = "id = \"primary\"\nbackend = \"codex\"";

    #[test]
    fn duplicate_target_ids_are_rejected() {
        let dir = tmp();
        let extra = "\n[[targets]]\nid = \"primary\"\nbackend = \"pi\"\n";
        let error = load_err(dir.path(), &with_sections(extra));
        assert_eq!(pairs(&error), vec![pair("duplicate_target", "targets.1")]);
        assert_eq!(error.payload()["code"], "config_invalid");
    }

    #[test]
    fn target_identity_and_type_errors_carry_code_and_loc() {
        let dir = tmp();
        let cases = [
            ("backend = \"codex\"".to_owned(), "missing", "targets.0.id"),
            (
                "id = \"\"\nbackend = \"codex\"".to_owned(),
                "empty_string",
                "targets.0.id",
            ),
            (
                "id = \"  \"\nbackend = \"codex\"".to_owned(),
                "empty_string",
                "targets.0.id",
            ),
            (
                "id = \"primary\"".to_owned(),
                "missing",
                "targets.0.backend",
            ),
            (
                "id = \"primary\"\nbackend = \"nope\"".to_owned(),
                "literal_error",
                "targets.0.backend",
            ),
            (
                "id = \"primary\"\nbackend = 3".to_owned(),
                "literal_error",
                "targets.0.backend",
            ),
            (
                format!("{TARGET}\nargs = \"--x\""),
                "list_type",
                "targets.0.args",
            ),
            (format!("{TARGET}\nargs = 5"), "list_type", "targets.0.args"),
            (
                format!("{TARGET}\nargs = [1]"),
                "string_type",
                "targets.0.args.0",
            ),
            (
                format!("{TARGET}\nargs = [\"a\", false]"),
                "string_type",
                "targets.0.args.1",
            ),
            (
                format!("{TARGET}\nmodel = 1"),
                "string_type",
                "targets.0.model",
            ),
            (
                format!("{TARGET}\nreasoning = true"),
                "string_type",
                "targets.0.reasoning",
            ),
            (
                format!("{TARGET}\nsystem_prompt = 2"),
                "string_type",
                "targets.0.system_prompt",
            ),
            (
                format!("{TARGET}\nbackend_profile = 1.5"),
                "string_type",
                "targets.0.backend_profile",
            ),
        ];
        for (body, code, loc) in cases {
            let text = plain().replace(TARGET, &body);
            let error = load_err(dir.path(), &text);
            assert_eq!(pairs(&error), vec![pair(code, loc)], "{body}");
            assert_eq!(error.payload()["code"], "config_invalid");
        }
    }

    // Logging validation through the public loader.

    fn logging(dir: &Path, body: &str) -> Result<Config, ConfigError> {
        crate::config::test_support::load_text(dir, &with_sections(&format!("[logging]\n{body}")))
    }

    #[test]
    fn logging_file_false_disables_log_file() {
        let dir = tmp();
        assert_eq!(
            logging(dir.path(), "file = false").unwrap().logging.file,
            None
        );
    }

    #[test]
    fn logging_file_rejects_non_string_paths() {
        let dir = tmp();
        for value in ["true", "5", "['a']"] {
            let error = logging(dir.path(), &format!("file = {value}")).unwrap_err();
            assert_eq!(
                pairs(&error),
                vec![pair("log_file_type", "logging.file")],
                "{value}"
            );
        }
    }

    #[test]
    fn logging_file_defaults_and_resolves_relative_to_home() {
        let dir = tmp();
        let config = logging(dir.path(), "file = \"logs/app.log\"").unwrap();
        assert_eq!(
            config.logging.file,
            Some(config.home.join("logs").join("app.log"))
        );
        assert!(load_ok(dir.path(), &plain()).logging.file.is_some());
    }

    #[test]
    fn logging_file_keeps_absolute_path() {
        let dir = tmp();
        let target = dir.path().join("abs").join("app.log");
        let config = logging(dir.path(), &format!("file = '{}'", target.display())).unwrap();
        assert_eq!(config.logging.file, Some(target));
    }

    #[test]
    fn logging_level_rejects_invalid_and_non_string() {
        let dir = tmp();
        for level in ["\"LOUD\"", "\"\"", "5", "true"] {
            let error = logging(dir.path(), &format!("level = {level}")).unwrap_err();
            assert!(
                pairs(&error).iter().all(|(_, loc)| loc == "logging.level"),
                "{level}"
            );
            assert!(!error.issues.is_empty());
        }
    }

    #[test]
    fn logging_retention_rejects_out_of_range() {
        let dir = tmp();
        for (setting, loc) in [
            ("max_bytes = 0", "logging.max_bytes"),
            ("backup_count = -1", "logging.backup_count"),
        ] {
            let error = logging(dir.path(), setting).unwrap_err();
            assert_eq!(pairs(&error), vec![pair("greater_than_equal", loc)]);
        }
        assert_eq!(
            logging(dir.path(), "backup_count = 0")
                .unwrap()
                .logging
                .backup_count,
            0
        );
    }

    // Project overlay edge cases.

    #[test]
    fn empty_project_file_and_empty_targets_preserve_base() {
        let dir = tmp();
        let base = load_ok(dir.path(), &plain());
        assert_eq!(project_ok(dir.path(), &base, ""), base);
        assert_eq!(project_ok(dir.path(), &base, "targets = []\n"), base);
    }

    #[test]
    fn malformed_project_target_container_is_rejected() {
        let dir = tmp();
        let base = load_ok(dir.path(), &plain());
        let cases = [
            ("targets = \"primary\"\n", "list_type", "targets"),
            ("targets = 5\n", "list_type", "targets"),
            ("targets = [1]\n", "model_type", "targets.0"),
            ("[targets]\nid = \"primary\"\n", "list_type", "targets"),
        ];
        for (text, code, loc) in cases {
            assert_eq!(
                pairs(&project_err(dir.path(), &base, text)),
                vec![pair(code, loc)],
                "{text}"
            );
        }
    }

    #[test]
    fn schema_version_4_loads_with_dynamic_agent_keys() {
        let dir = tmp();
        let text = "schema_version = 4\n\n[daemon]\ndefault_profile = \"balanced\"\n\n[[targets]]\nid = \"primary\"\nbackend = \"codex\"\n\n[profiles.balanced]\nworker = \"primary\"\nreview = [\"primary\"]\ncustom-agent = { targets = [\"primary\"], timeout_s = 30 }\n";
        let config = load_ok(dir.path(), text);
        let expected: IndexMap<String, TargetSelection> = [
            ("worker", sel(&["primary"], 0)),
            ("review", sel(&["primary"], 0)),
            ("custom-agent", sel(&["primary"], 30)),
        ]
        .into_iter()
        .map(|(name, selection)| (name.to_owned(), selection))
        .collect();
        assert_eq!(config.profiles["balanced"], expected);
    }

    #[test]
    fn non_v4_schema_version_fails_with_rename_hint() {
        let dir = tmp();
        for version in ["1", "3", "5", "\"4\"", "true"] {
            let text = format!(
                "schema_version = {version}\n\n[daemon]\ndefault_profile = \"balanced\"\n\n[[targets]]\nid = \"primary\"\nbackend = \"codex\"\n\n[profiles.balanced]\nworker = \"primary\"\n"
            );
            let error = load_err(dir.path(), &text);
            assert_eq!(error.payload()["code"], "config_invalid");
            let issue = &error.issues[0];
            assert_eq!(loc_text(&issue.loc), "schema_version", "{version}");
            assert!(issue.hint.contains("schema_version = 4"));
        }
    }

    #[test]
    fn invalid_agent_key_in_profile_is_an_entry_issue_at_loc() {
        let dir = tmp();
        let too_long = "a".repeat(65);
        let cases: [(&str, &str); 5] = [
            ("BadAgent", "BadAgent"),
            ("_leading", "_leading"),
            ("has_underscore", "has_underscore"),
            ("", ""),
            (&too_long, &too_long),
        ];
        for (bad_key, expected_key) in cases {
            let text = format!(
                "schema_version = 4\n\n[daemon]\ndefault_profile = \"balanced\"\n\n[[targets]]\nid = \"primary\"\nbackend = \"codex\"\n\n[profiles.balanced]\n\"{bad_key}\" = \"primary\"\n"
            );
            let config = load_ok(dir.path(), &text);
            let issue = profile_issue(&config, "balanced", Some(expected_key));
            assert_eq!(issue.code, "invalid_agent_name");
            assert_eq!(
                loc_text(&issue.loc),
                format!("profiles.balanced.{expected_key}")
            );
        }
    }

    #[test]
    fn extends_inherits_and_overrides_dynamic_agent_keys() {
        let dir = tmp();
        let text = "schema_version = 4\n\n[daemon]\ndefault_profile = \"child\"\n\n[[targets]]\nid = \"primary\"\nbackend = \"codex\"\n\n[[targets]]\nid = \"secondary\"\nbackend = \"codex\"\n\n[profiles.base]\nworker = \"primary\"\nadvise = \"primary\"\n\n[profiles.child]\nextends = \"base\"\nadvise = \"secondary\"\nmy-custom-agent = \"secondary\"\n";
        let config = load_ok(dir.path(), text);
        let expected: IndexMap<String, TargetSelection> = [
            ("worker", sel(&["primary"], 0)),
            ("advise", sel(&["secondary"], 0)),
            ("my-custom-agent", sel(&["secondary"], 0)),
        ]
        .into_iter()
        .map(|(name, selection)| (name.to_owned(), selection))
        .collect();
        assert_eq!(config.profiles["child"], expected);
    }

    #[test]
    fn target_env_rejects_refract_token_in_global_and_project_config() {
        let dir = tmp();
        let error = load_err(
            dir.path(),
            &with_target("env = { REFRACT_TOKEN = \"secret\" }"),
        );
        assert_eq!(
            pairs(&error),
            vec![pair("env_key_reserved", "targets.0.env")]
        );

        let base = load_ok(dir.path(), &plain());
        let error = project_err(
            dir.path(),
            &base,
            "[[targets]]\nid = \"primary\"\nenv = { REFRACT_TOKEN = \"secret\" }\n",
        );
        assert_eq!(
            pairs(&error),
            vec![pair("env_key_reserved", "targets.0.env")]
        );

        let loaded = load_ok(
            dir.path(),
            &with_target("env = { REFRACT_TOKEN_OTHER = \"ok\", MY_REFRACT_TOKEN = \"ok\" }"),
        );
        let expected: IndexMap<String, String> =
            [("REFRACT_TOKEN_OTHER", "ok"), ("MY_REFRACT_TOKEN", "ok")]
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect();
        assert_eq!(loaded.targets[0].env, expected);
    }

    #[test]
    fn profile_entry_reasoning_loads_and_defaults_to_empty() {
        let dir = tmp();
        let text = "schema_version = 4\n\n[daemon]\ndefault_profile = \"balanced\"\n\n[[targets]]\nid = \"primary\"\nbackend = \"codex\"\n\n[profiles.balanced]\nworker = \"primary\"\nreview = [\"primary\"]\nadvise = { targets = [\"primary\"], reasoning = \"high\" }\ngeneral = { targets = [\"primary\"], timeout_s = 60, reasoning = \"\" }\n";
        let config = load_ok(dir.path(), text);
        assert!(config.profile_issues.is_empty());
        let advise = &config.profiles["balanced"]["advise"];
        assert_eq!(
            (
                advise.targets.clone(),
                advise.timeout_s,
                advise.reasoning.as_str()
            ),
            (strings(&["primary"]), 0, "high")
        );
        for name in ["worker", "review", "general"] {
            assert_eq!(config.profiles["balanced"][name].reasoning, "", "{name}");
        }
    }

    #[test]
    fn profile_entry_accepts_every_backend_reasoning_value() {
        let dir = tmp();
        for value in [
            "off",
            "none",
            "minimal",
            "low",
            "medium",
            "high",
            "xhigh",
            "max",
            "ultra",
            "persistent",
        ] {
            let text = with_profile(&format!(
                "general = {{ targets = [\"primary\"], reasoning = \"{value}\" }}"
            ));
            let config = load_ok(dir.path(), &text);
            assert!(config.profile_issues.is_empty(), "{value}");
            assert_eq!(config.profiles["balanced"]["general"].reasoning, value);
        }
    }

    const INHERIT_HEAD: &str = "schema_version = 4\n\n[daemon]\ndefault_profile = \"child\"\n\n[[targets]]\nid = \"primary\"\nbackend = \"codex\"\n\n[[targets]]\nid = \"secondary\"\nbackend = \"codex\"\n\n";

    #[test]
    fn extends_inherits_entry_reasoning_unless_child_maps_agent_again() {
        let dir = tmp();
        let text = format!(
            "{INHERIT_HEAD}[profiles.base]\nworker = {{ targets = [\"primary\"], timeout_s = 30, reasoning = \"high\" }}\nreview = {{ targets = [\"primary\"], reasoning = \"medium\" }}\nadvise = {{ targets = [\"primary\"], reasoning = \"xhigh\" }}\n\n[profiles.child]\nextends = \"base\"\nreview = \"secondary\"\nadvise = {{ targets = [\"secondary\"], reasoning = \"low\" }}\n"
        );
        let config = load_ok(dir.path(), &text);
        assert!(config.profile_issues.is_empty());
        let child = &config.profiles["child"];
        assert_eq!(
            (
                child["worker"].targets.clone(),
                child["worker"].timeout_s,
                child["worker"].reasoning.as_str()
            ),
            (strings(&["primary"]), 30, "high")
        );
        assert_eq!(
            (
                child["review"].targets.clone(),
                child["review"].reasoning.as_str()
            ),
            (strings(&["secondary"]), "")
        );
        assert_eq!(
            (
                child["advise"].targets.clone(),
                child["advise"].reasoning.as_str()
            ),
            (strings(&["secondary"]), "low")
        );

        let project = project_ok(
            dir.path(),
            &config,
            "[profiles.local]\nextends = \"base\"\nreview = [\"secondary\"]\n",
        );
        assert!(project.profile_issues.is_empty());
        assert_eq!(project.profiles["local"]["worker"].reasoning, "high");
        assert_eq!(project.profiles["local"]["review"].reasoning, "");
    }

    #[test]
    fn profile_entry_strategy_loads_and_defaults_to_quota_first() {
        let dir = tmp();
        let text = "schema_version = 4\n\n[daemon]\ndefault_profile = \"balanced\"\n\n[[targets]]\nid = \"primary\"\nbackend = \"codex\"\n\n[profiles.balanced]\nworker = \"primary\"\nreview = [\"primary\"]\nadvise = { targets = [\"primary\"], strategy = \"round-robin\" }\ngeneral = { targets = \"primary\", timeout_s = 60, strategy = \"quota-first\" }\ncustom-agent = { targets = [\"primary\"], timeout_s = 30 }\n";
        let config = load_ok(dir.path(), text);
        assert!(config.profile_issues.is_empty());
        let balanced = &config.profiles["balanced"];
        for (name, strategy) in [
            ("worker", "quota-first"),
            ("review", "quota-first"),
            ("advise", "round-robin"),
            ("general", "quota-first"),
            ("custom-agent", "quota-first"),
        ] {
            assert_eq!(balanced[name].strategy, strategy, "{name}");
        }
    }

    #[test]
    fn new_profile_entry_strategies_load() {
        let dir = tmp();
        for strategy in ["quota-balanced", "weighted", "least-active"] {
            let entry =
                format!("general = {{ targets = [\"primary\"], strategy = \"{strategy}\" }}");
            let config = load_ok(dir.path(), &with_profile(&entry));
            assert!(config.profile_issues.is_empty(), "{strategy}");
            assert_eq!(config.profiles["balanced"]["general"].strategy, strategy);
        }
    }

    #[test]
    fn weighted_profile_entry_keeps_weights_in_table_order() {
        let dir = tmp();
        let text = global(
            "schema_version = 4\n\n",
            "\n[[targets]]\nid = \"secondary\"\nbackend = \"codex\"\n",
            "general = { targets = [\"primary\", \"secondary\"], strategy = \"weighted\", weights = { secondary = 3, primary = 1 } }",
            "",
        );
        let config = load_ok(dir.path(), &text);
        assert!(config.profile_issues.is_empty());
        let selection = &config.profiles["balanced"]["general"];
        assert_eq!(
            selection.weights,
            vec![("secondary".to_owned(), 3), ("primary".to_owned(), 1)]
        );
    }

    #[test]
    fn extends_inherits_entry_strategy_unless_child_maps_agent_again() {
        let dir = tmp();
        let text = format!(
            "{INHERIT_HEAD}[profiles.base]\nworker = {{ targets = [\"primary\"], timeout_s = 30, strategy = \"round-robin\" }}\nreview = {{ targets = [\"primary\"], strategy = \"round-robin\" }}\nadvise = {{ targets = [\"primary\"], strategy = \"round-robin\" }}\n\n[profiles.child]\nextends = \"base\"\nreview = \"secondary\"\nadvise = {{ targets = [\"secondary\"], strategy = \"quota-first\" }}\n"
        );
        let config = load_ok(dir.path(), &text);
        assert!(config.profile_issues.is_empty());
        let child = &config.profiles["child"];
        assert_eq!(
            (
                child["worker"].targets.clone(),
                child["worker"].timeout_s,
                child["worker"].strategy.as_str()
            ),
            (strings(&["primary"]), 30, "round-robin")
        );
        assert_eq!(
            (
                child["review"].targets.clone(),
                child["review"].strategy.as_str()
            ),
            (strings(&["secondary"]), "quota-first")
        );
        assert_eq!(
            (
                child["advise"].targets.clone(),
                child["advise"].strategy.as_str()
            ),
            (strings(&["secondary"]), "quota-first")
        );

        let project = project_ok(
            dir.path(),
            &config,
            "[profiles.local]\nextends = \"base\"\nreview = [\"secondary\"]\n",
        );
        assert!(project.profile_issues.is_empty());
        assert_eq!(project.profiles["local"]["worker"].strategy, "round-robin");
        assert_eq!(project.profiles["local"]["review"].strategy, "quota-first");
    }

    fn round_robin(text: &str) -> String {
        text.replace(
            "[daemon]\n",
            "[daemon]\ndefault_strategy = \"round-robin\"\n",
        )
    }

    #[test]
    fn profile_entry_uses_daemon_default_strategy() {
        let dir = tmp();
        for entry in [
            "\"primary\"",
            "[\"primary\"]",
            "{ targets = [\"primary\"] }",
        ] {
            let config = load_ok(
                dir.path(),
                &round_robin(&with_profile(&format!("general = {entry}"))),
            );
            assert_eq!(config.default_strategy, "round-robin");
            assert_eq!(
                config.profiles["balanced"]["general"].strategy, "round-robin",
                "{entry}"
            );
        }
    }

    #[test]
    fn explicit_profile_strategy_wins_over_daemon_default_strategy() {
        let dir = tmp();
        let text = round_robin(&with_profile(
            "general = { targets = [\"primary\"], strategy = \"quota-first\" }",
        ));
        assert_eq!(
            load_ok(dir.path(), &text).profiles["balanced"]["general"].strategy,
            "quota-first"
        );
    }

    #[test]
    fn project_profile_entry_uses_global_daemon_default_strategy() {
        let dir = tmp();
        let base = load_ok(dir.path(), &round_robin(&plain()));
        let project = project_ok(
            dir.path(),
            &base,
            "[profiles.local]\ngeneral = \"primary\"\n",
        );
        assert_eq!(project.default_strategy, "round-robin");
        assert_eq!(project.profiles["local"]["general"].strategy, "round-robin");
    }

    #[test]
    fn child_profile_inherits_parent_entry_with_daemon_default_strategy() {
        let dir = tmp();
        let text = round_robin(&with_sections("[profiles.child]\nextends = \"balanced\"\n"));
        let config = load_ok(dir.path(), &text);
        assert_eq!(
            config.profiles["balanced"]["advise"].strategy,
            "round-robin"
        );
        assert_eq!(
            config.profiles["child"]["advise"],
            config.profiles["balanced"]["advise"]
        );
    }

    #[test]
    fn omitting_daemon_default_strategy_keeps_quota_first() {
        let dir = tmp();
        let config = load_ok(dir.path(), &plain());
        assert_eq!(config.default_strategy, "quota-first");
        assert_eq!(
            config.profiles["balanced"]["advise"].strategy,
            "quota-first"
        );
    }

    #[test]
    fn daemon_weighted_default_strategy_does_not_allow_implicit_weighted_entries() {
        let dir = tmp();
        let text = with_profile("general = { targets = [\"primary\"], weights = { primary = 1 } }")
            .replace("[daemon]\n", "[daemon]\ndefault_strategy = \"weighted\"\n");
        let config = load_ok(dir.path(), &text);
        assert_eq!(
            profile_issue(&config, "balanced", Some("general")).code,
            "weights_strategy_mismatch"
        );
        assert!(!config.profiles["balanced"].contains_key("general"));
    }

    #[test]
    fn invalid_daemon_default_strategy_lists_supported_strategies() {
        let dir = tmp();
        for value in ["\"random\"", "5"] {
            let text = plain().replace(
                "[daemon]\n",
                &format!("[daemon]\ndefault_strategy = {value}\n"),
            );
            let error = load_err(dir.path(), &text);
            assert_eq!(error.payload()["code"], "config_invalid");
            assert_eq!(error.issues.len(), 1);
            let issue = &error.issues[0];
            assert_eq!(loc_text(&issue.loc), "daemon.default_strategy");
            assert!(
                issue.msg.contains("[daemon].default_strategy"),
                "{}",
                issue.msg
            );
            for strategy in [
                "quota-first",
                "round-robin",
                "quota-balanced",
                "weighted",
                "least-active",
            ] {
                assert!(issue.msg.contains(strategy), "{}", issue.msg);
            }
        }
    }

    #[test]
    fn daemon_quota_threshold_percent_defaults_and_accepts_bounds() {
        let dir = tmp();
        assert_eq!(load_ok(dir.path(), &plain()).quota_threshold_percent, 95);
        for value in [1, 100] {
            let config = load_ok(
                dir.path(),
                &with_daemon(&plain(), &format!("quota_threshold_percent = {value}")),
            );
            assert_eq!(config.quota_threshold_percent, value);
        }
    }

    #[test]
    fn daemon_quota_poll_interval_defaults_and_accepts_override() {
        let dir = tmp();
        assert_eq!(load_ok(dir.path(), &plain()).quota_poll_interval_s, 300);
        assert_eq!(
            load_ok(
                dir.path(),
                &with_daemon(&plain(), "quota_poll_interval_s = 60")
            )
            .quota_poll_interval_s,
            60
        );
    }

    #[test]
    fn daemon_quota_poll_interval_rejects_non_positive_and_non_int() {
        let dir = tmp();
        for raw in ["0", "-1", "\"300\""] {
            let error = load_err(
                dir.path(),
                &with_daemon(&plain(), &format!("quota_poll_interval_s = {raw}")),
            );
            assert!(
                pairs(&error)
                    .iter()
                    .all(|(_, loc)| loc == "daemon.quota_poll_interval_s"),
                "{raw}"
            );
            assert!(!error.issues.is_empty());
        }
    }

    #[test]
    fn daemon_quota_threshold_percent_rejects_out_of_range_and_non_int() {
        let dir = tmp();
        let cases = [
            ("0", "greater_than_equal"),
            ("-1", "greater_than_equal"),
            ("101", "less_than_equal"),
            ("true", "int_type"),
            ("\"95\"", "int_type"),
            ("95.5", "int_type"),
        ];
        for (raw, code) in cases {
            let error = load_err(
                dir.path(),
                &with_daemon(&plain(), &format!("quota_threshold_percent = {raw}")),
            );
            assert_eq!(
                pairs(&error),
                vec![pair(code, "daemon.quota_threshold_percent")],
                "{raw}"
            );
            assert!(error.message().contains("quota_threshold_percent"));
            assert!(!error.message().contains("port"));
        }
    }

    #[test]
    fn project_text_helper_keeps_the_project_directory() {
        // The shared helper writes under <dir>/project/.refract, as the Python helper does.
        let dir = tmp();
        let base = load_ok(dir.path(), &plain());
        project_text(dir.path(), &base, "").unwrap();
        assert!(
            dir.path()
                .join("project")
                .join(".refract")
                .join("config.toml")
                .is_file()
        );
    }
}
