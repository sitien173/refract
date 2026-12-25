//! Port of `server/src/refract/runner/agy_catalog.py`: read, parse, cache, and resolve model variants from
//! `agy models`.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::process::Command;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use refract_agent_cli::args::py_repr;
use refract_agent_cli::platform::{process_path, which};

use crate::config::reasoning::backend_reasoning_values;
use crate::models::{ApiError, ErrorCode};
pub use crate::runner::processes::CommandError;
use crate::runner::processes::{prepare_command, process_group_command, run_captured};

pub const CATALOG_TIMEOUT_S: f64 = 30.0;
pub const CATALOG_TTL_S: f64 = 3600.0;
pub const INVALID_MODEL_MARKER: &str = "invalid model selection";
/// The most model names that a missing-model error lists.
pub const MAX_LISTED_MODELS: usize = 12;

const DISPLAY_LEVEL_SUFFIXES: [(&str, &str); 4] = [
    (" (Low)", "low"),
    (" (Medium)", "medium"),
    (" (High)", "high"),
    (" (XHigh)", "xhigh"),
];
const ID_LEVEL_SUFFIXES: [(&str, &str); 4] = [
    ("-low", "low"),
    ("-medium", "medium"),
    ("-high", "high"),
    ("-xhigh", "xhigh"),
];

/// The catalog cannot be read or holds no model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgyCatalogError(pub String);

impl std::fmt::Display for AgyCatalogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AgyCatalogError {}

/// Why a lookup of variants did not finish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveError {
    /// The catalog is not cached. The caller loads it outside its lock and tries again. It ports NeedsAgyCatalog.
    NeedsCatalog,
    Api(ApiError),
}

/// The result of resolving an agy target model and reasoning level against the catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariantResolution {
    pub variant: Option<String>,
    pub available_levels: Vec<String>,
}

/// The parsed (id, display) model pairs that `agy models` returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgyCatalog {
    pub entries: Vec<(String, String)>,
}

impl AgyCatalog {
    pub fn resolve(&self, model: &str, level: &str) -> VariantResolution {
        resolve_variant(&self.entries, model, level)
    }
}

/// Strip a level suffix. The name stays whole when no suffix fits or the suffix is the whole name.
fn strip_suffix<'a>(
    name: &'a str,
    suffixes: &[(&'static str, &'static str)],
) -> (&'a str, &'static str) {
    for (suffix, level) in suffixes {
        if name.ends_with(suffix) && name.chars().count() > suffix.chars().count() {
            return (&name[..name.len() - suffix.len()], level);
        }
    }
    (name, "")
}

/// Parse `<id>\t<display>` lines from `agy models`. Lines without a tab are skipped.
pub fn parse_catalog(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let (id, display) = line.split_once('\t')?;
            let (id, display) = (id.trim(), display.trim());
            (!id.is_empty() && !display.is_empty()).then(|| (id.to_owned(), display.to_owned()))
        })
        .collect()
}

/// Split an agy model name into (base, level) when a recognized level suffix is present.
pub fn split_model_level(model: &str) -> (&str, &'static str) {
    let (base, level) = strip_suffix(model, &DISPLAY_LEVEL_SUFFIXES);
    if !level.is_empty() {
        return (base, level);
    }
    strip_suffix(model, &ID_LEVEL_SUFFIXES)
}

/// The model name without a recognized agy level suffix.
pub fn base_model_name(model: &str) -> &str {
    split_model_level(model).0
}

fn ordered_levels(variants: &BTreeMap<&'static str, String>) -> Vec<String> {
    backend_reasoning_values("agy")
        .unwrap_or_default()
        .iter()
        .filter(|level| variants.contains_key(*level))
        .map(|level| (*level).to_owned())
        .collect()
}

fn variants_by_base(
    entries: &[(String, String)],
    index: usize,
    suffixes: &[(&'static str, &'static str)],
    base: &str,
) -> BTreeMap<&'static str, String> {
    let mut variants: BTreeMap<&'static str, String> = BTreeMap::new();
    for entry in entries {
        let candidate = if index == 0 { &entry.0 } else { &entry.1 };
        let (candidate_base, candidate_level) = strip_suffix(candidate, suffixes);
        if !candidate_level.is_empty()
            && candidate_base == base
            && !variants.contains_key(candidate_level)
        {
            variants.insert(candidate_level, candidate.clone());
        }
    }
    variants
}

/// Resolve `model` to the catalog entry that matches its base and form for `level`.
pub fn resolve_variant(
    entries: &[(String, String)],
    model: &str,
    level: &str,
) -> VariantResolution {
    let pick = |variants: BTreeMap<&'static str, String>| VariantResolution {
        variant: variants.get(level).cloned(),
        available_levels: ordered_levels(&variants),
    };
    if model.is_empty() {
        return VariantResolution {
            variant: None,
            available_levels: Vec::new(),
        };
    }
    let (display_base, display_level) = strip_suffix(model, &DISPLAY_LEVEL_SUFFIXES);
    if !display_level.is_empty() {
        return pick(variants_by_base(
            entries,
            1,
            &DISPLAY_LEVEL_SUFFIXES,
            display_base,
        ));
    }
    let (id_base, id_level) = strip_suffix(model, &ID_LEVEL_SUFFIXES);
    if !id_level.is_empty() {
        return pick(variants_by_base(entries, 0, &ID_LEVEL_SUFFIXES, id_base));
    }
    let id_variants = variants_by_base(entries, 0, &ID_LEVEL_SUFFIXES, model);
    if !id_variants.is_empty() {
        return pick(id_variants);
    }
    pick(variants_by_base(entries, 1, &DISPLAY_LEVEL_SUFFIXES, model))
}

/// Run `agy` with literal `args` and the search path `path`. Return (code, stdout, stderr), or None when agy is
/// not on the path. A run that outlives `timeout` loses its whole process tree and returns `TimedOut`.
pub fn run_agy_command_in(
    path: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<Option<(i32, String, String)>, CommandError> {
    let Some(executable) = which("agy", path) else {
        return Ok(None);
    };
    let mut argv: Vec<OsString> = vec![executable.into_os_string()];
    argv.extend(args.iter().map(OsString::from));
    // A standalone .cmd or .bat shim without a companion .ps1 is safe with fixed literal args.
    let argv = prepare_command(&argv).unwrap_or(argv);
    let mut command = Command::new(&argv[0]);
    command.args(&argv[1..]);
    run_captured(process_group_command(&mut command), timeout).map(Some)
}

/// Run `agy` on the search path of the process.
pub fn run_agy_command(
    args: &[&str],
    timeout: Duration,
) -> Result<Option<(i32, String, String)>, CommandError> {
    run_agy_command_in(&process_path(), args, timeout)
}

/// Format a float like Python `{value:g}` for the values that timeouts use.
fn format_g(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        format!("{value}")
    }
}

/// Run `agy models` on `path` and return its output.
pub fn run_agy_models_in(path: &str, timeout_s: f64) -> Result<String, AgyCatalogError> {
    let result = run_agy_command_in(path, &["models"], Duration::from_secs_f64(timeout_s));
    let (code, stdout, stderr) = match result {
        Err(CommandError::TimedOut) => {
            return Err(AgyCatalogError(format!(
                "agy models timed out after {}s.",
                format_g(timeout_s)
            )));
        }
        Err(CommandError::Io(error)) => {
            return Err(AgyCatalogError(format!(
                "Failed to run agy models: {error}"
            )));
        }
        Ok(None) => {
            return Err(AgyCatalogError(
                "agy executable was not found on PATH.".to_owned(),
            ));
        }
        Ok(Some(output)) => output,
    };
    if code != 0 {
        let first_line = stderr.trim().lines().next().unwrap_or("");
        let detail = if first_line.is_empty() {
            String::new()
        } else {
            format!(": {first_line}")
        };
        return Err(AgyCatalogError(format!(
            "agy models exited with code {code}{detail}."
        )));
    }
    Ok(stdout)
}

/// The monotonic clock of a cache, in seconds.
pub type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;

/// Reads the text of `agy models` with a timeout in seconds.
pub type CatalogRunner = Arc<dyn Fn(f64) -> Result<String, AgyCatalogError> + Send + Sync>;

fn monotonic_clock() -> Clock {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    Arc::new(|| START.elapsed().as_secs_f64())
}

fn default_runner() -> CatalogRunner {
    Arc::new(|timeout_s| run_agy_models_in(&process_path(), timeout_s))
}

struct CacheState {
    catalog: Option<AgyCatalog>,
    loaded_at: f64,
    generation: u64,
    ttl_s: f64,
    timeout_s: f64,
    clock: Clock,
    runner: CatalogRunner,
}

impl CacheState {
    fn fresh(&self) -> Option<AgyCatalog> {
        let catalog = self.catalog.as_ref()?;
        ((self.clock)() - self.loaded_at < self.ttl_s).then(|| catalog.clone())
    }
}

/// A thread-safe cache with a time to live for the parsed `agy models` catalog.
pub struct AgyCatalogCache {
    state: Mutex<CacheState>,
}

impl Default for AgyCatalogCache {
    fn default() -> Self {
        Self::new(CATALOG_TTL_S, CATALOG_TIMEOUT_S, monotonic_clock(), None)
    }
}

impl AgyCatalogCache {
    pub fn new(ttl_s: f64, timeout_s: f64, clock: Clock, runner: Option<CatalogRunner>) -> Self {
        Self {
            state: Mutex::new(CacheState {
                catalog: None,
                loaded_at: 0.0,
                generation: 0,
                ttl_s,
                timeout_s,
                clock,
                runner: runner.unwrap_or_else(default_runner),
            }),
        }
    }

    /// The cached catalog when it is fresh, or None. It never runs agy.
    pub fn get_cached(&self) -> Option<AgyCatalog> {
        self.state.lock().unwrap().fresh()
    }

    /// The cached catalog when it is fresh. Otherwise run `agy models` and cache the result.
    pub fn load(&self) -> Result<AgyCatalog, AgyCatalogError> {
        let (generation, runner, timeout_s) = {
            let state = self.state.lock().unwrap();
            if let Some(catalog) = state.fresh() {
                return Ok(catalog);
            }
            (state.generation, state.runner.clone(), state.timeout_s)
        };
        let output = runner(timeout_s)?;
        let entries = parse_catalog(&output);
        if entries.is_empty() {
            return Err(AgyCatalogError(
                "agy models returned no model entries.".to_owned(),
            ));
        }
        let catalog = AgyCatalog { entries };
        let mut state = self.state.lock().unwrap();
        if state.generation == generation {
            state.catalog = Some(catalog.clone());
            state.loaded_at = (state.clock)();
        }
        Ok(catalog)
    }

    /// Drop the cached catalog. A load that is in flight does not store its result.
    pub fn clear(&self) {
        let mut state = self.state.lock().unwrap();
        state.catalog = None;
        state.loaded_at = 0.0;
        state.generation += 1;
    }

    /// Clear the cache and replace its settings.
    pub fn reset(&self, ttl_s: f64, timeout_s: f64, clock: Clock, runner: Option<CatalogRunner>) {
        let mut state = self.state.lock().unwrap();
        state.catalog = None;
        state.loaded_at = 0.0;
        state.generation += 1;
        state.clock = clock;
        state.runner = runner.unwrap_or_else(default_runner);
        state.ttl_s = ttl_s;
        state.timeout_s = timeout_s;
    }
}

static DEFAULT_CACHE: LazyLock<AgyCatalogCache> = LazyLock::new(AgyCatalogCache::default);

pub fn get_cached_catalog() -> Option<AgyCatalog> {
    DEFAULT_CACHE.get_cached()
}

pub fn load_catalog() -> Result<AgyCatalog, AgyCatalogError> {
    DEFAULT_CACHE.load()
}

pub fn clear_cache() {
    DEFAULT_CACHE.clear();
}

/// Clear the default cache and give it the default settings, a clock, and a runner.
pub fn reset_cache(clock: Option<Clock>, runner: Option<CatalogRunner>) {
    DEFAULT_CACHE.reset(
        CATALOG_TTL_S,
        CATALOG_TIMEOUT_S,
        clock.unwrap_or_else(monotonic_clock),
        runner,
    );
}

/// The (backend, model) identity for the independence checks of `review_of`.
pub fn review_identity(backend: &str, model: &str) -> (String, String) {
    let name = if backend == "agy" {
        base_model_name(model)
    } else {
        model
    };
    (backend.to_owned(), name.to_owned())
}

/// Load the agy catalog, or fail with `targets_unavailable` and `retry_after_s` 60.
pub fn load_catalog_or_unavailable() -> Result<AgyCatalog, ApiError> {
    load_catalog().map_err(|error| {
        ApiError::new(
            ErrorCode::TargetsUnavailable,
            format!("Cannot read agy model catalog: {error}"),
        )
        .with_next_action("Ensure agy is installed and responsive, then retry.")
        .with_retry_after(60)
    })
}

/// Call `call` and, on `NeedsCatalog`, load the catalog outside the lock of the caller and call once more.
pub fn run_with_catalog<T>(
    mut call: impl FnMut(Option<&AgyCatalog>) -> Result<T, ResolveError>,
) -> Result<T, ApiError> {
    match call(None) {
        Ok(value) => Ok(value),
        Err(ResolveError::Api(error)) => Err(error),
        Err(ResolveError::NeedsCatalog) => {
            let catalog = load_catalog_or_unavailable()?;
            match call(Some(&catalog)) {
                Ok(value) => Ok(value),
                Err(ResolveError::Api(error)) => Err(error),
                Err(ResolveError::NeedsCatalog) => Err(ApiError::new(
                    ErrorCode::TargetsUnavailable,
                    "The agy model catalog changed while it was read.",
                )
                .with_retry_after(60)),
            }
        }
    }
}

/// The variant overrides by target ID, and the IDs of the targets that the catalog has no model for.
pub type ResolvedVariants = (BTreeMap<String, String>, BTreeSet<String>);

/// Resolve (target ID, model, level) entries against a given or cached agy catalog.
pub fn resolve_target_variants(
    agy_targets: &[(String, String, String)],
    catalog: Option<&AgyCatalog>,
) -> Result<ResolvedVariants, ResolveError> {
    if agy_targets.is_empty() {
        return Ok((BTreeMap::new(), BTreeSet::new()));
    }
    let cached;
    let resolved = match catalog {
        Some(catalog) => catalog,
        None => {
            cached = get_cached_catalog().ok_or(ResolveError::NeedsCatalog)?;
            &cached
        }
    };
    let mut overrides = BTreeMap::new();
    let mut missing = BTreeSet::new();
    for (target_id, model, level) in agy_targets {
        let found = resolved.resolve(model, level);
        let Some(variant) = found.variant else {
            if found.available_levels.is_empty() {
                clear_cache();
                if catalog.is_none() {
                    return Err(ResolveError::NeedsCatalog);
                }
                missing.insert(target_id.clone());
                tracing::warn!(
                    event = "agy_catalog.model_missing",
                    target_id = target_id.as_str(),
                    model = model.as_str(),
                    "Agy catalog has no entry for target {target_id} model {model}"
                );
                continue;
            }
            let levels = found.available_levels.join(", ");
            return Err(ResolveError::Api(
                ApiError::new(
                    ErrorCode::InvalidRequest,
                    format!(
                        "Agy target {} model {} has no variant for reasoning {}; catalog levels: {levels}.",
                        py_repr(target_id),
                        py_repr(model),
                        py_repr(level)
                    ),
                )
                .with_next_action("Pick one of the catalog reasoning levels or choose another profile."),
            ));
        };
        overrides.insert(target_id.clone(), variant);
    }
    Ok((overrides, missing))
}

/// The models of the catalog without level suffixes, as "<id base> (<display base>)", in catalog order.
pub fn catalog_models(catalog: &AgyCatalog) -> Vec<String> {
    let mut models: Vec<String> = Vec::new();
    for (id, display) in &catalog.entries {
        let name = format!("{} ({})", base_model_name(id), base_model_name(display));
        if !models.contains(&name) {
            models.push(name);
        }
    }
    models
}

/// Remove the targets that the catalog has no model for. `describe` gives the ID and the model of a target.
/// When no target remains, the error is `targets_unavailable`.
pub fn drop_missing_targets<T>(
    targets: Vec<T>,
    missing: &BTreeSet<String>,
    catalog: Option<&AgyCatalog>,
    describe: impl Fn(&T) -> (String, String),
) -> Result<Vec<T>, ApiError> {
    let names: Vec<String> = targets
        .iter()
        .map(|target| {
            let (id, model) = describe(target);
            format!("{} model {}", py_repr(&id), py_repr(&model))
        })
        .collect();
    let remaining: Vec<T> = targets
        .into_iter()
        .filter(|target| !missing.contains(&describe(target).0))
        .collect();
    if !remaining.is_empty() {
        return Ok(remaining);
    }
    let listed = catalog.map(catalog_models).unwrap_or_default();
    let mut shown = listed
        .iter()
        .take(MAX_LISTED_MODELS)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if listed.len() > MAX_LISTED_MODELS {
        shown.push_str(", ...");
    }
    let note = if listed.is_empty() {
        String::new()
    } else {
        format!(" Catalog models: {shown}.")
    };
    Err(ApiError::new(
        ErrorCode::TargetsUnavailable,
        format!("The agy model catalog has no entry for these models: {}.{note}", names.join(", ")),
    )
    .with_retry_after(60)
    .with_next_action(
        "Set the target model to a catalog model ID or name, or check that `agy models` lists the model, \
         then retry after retry_after_s, or choose another profile.",
    ))
}

/// Clear the default cache when an agy attempt fails with an invalid model selection error.
pub fn clear_cache_on_error(backend: &str, outcome: &str, error: &str) -> bool {
    if backend == "agy"
        && outcome != "SUCCESS"
        && error.to_lowercase().contains(INVALID_MODEL_MARKER)
    {
        clear_cache();
        tracing::info!(
            event = "agy_catalog.cache_cleared",
            "Cleared agy model catalog cache after invalid model selection"
        );
        return true;
    }
    false
}

/// Tests that read or reset the default cache hold this lock, because the cache is shared.
#[cfg(test)]
pub(crate) static DEFAULT_CACHE_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::json;

    use super::*;
    use crate::runner::test_support::stub_cli;

    const LINES: [&str; 16] = [
        "Fetching available models...",
        "gemini-4-neon-high\tGemini 4 Neon (High)",
        "gemini-4-neon-xhigh\tGemini 4 Neon (XHigh)",
        "gemini-4-neon-medium\tGemini 4 Neon (Medium)",
        "gemini-4-neon-low\tGemini 4 Neon (Low)",
        "gemini-4-carbon-medium\tGemini 4 Carbon (Medium)",
        "gemini-4-carbon-high\tGemini 4 Carbon (High)",
        "gemini-4-carbon-low\tGemini 4 Carbon (Low)",
        "gemini-4-argon-high\tGemini 4 Argon (High)",
        "gemini-4-argon-medium\tGemini 4 Argon (Medium)",
        "gemini-pro-orchestrator-neon\tOrchestrator (Neon)",
        "gemini-pro-orchestrator\tOrchestrator (Carbon)",
        "claude-opus-5-5-low\tClaude Opus 5.5 (Low)",
        "claude-opus-5-5-medium\tClaude Opus 5.5 (Medium)",
        "claude-opus-5-5-high\tClaude Opus 5.5 (High)",
        "claude-opus-4-6-thinking\tClaude Opus 4.6 (Thinking)",
    ];

    fn crlf() -> String {
        format!("{}\r\n", LINES.join("\r\n"))
    }

    fn entries() -> Vec<(String, String)> {
        parse_catalog(&crlf())
    }

    fn levels(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    fn clock_at(now: &Arc<Mutex<f64>>) -> Clock {
        let now = now.clone();
        Arc::new(move || *now.lock().unwrap())
    }

    fn runner_counting(calls: &Arc<AtomicUsize>) -> CatalogRunner {
        let calls = calls.clone();
        Arc::new(move |_timeout| {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(crlf())
        })
    }

    #[test]
    fn parse_catalog_accepts_crlf_and_skips_progress_and_non_tab_lines() {
        let text = format!("Fetching available models...\r\n\r\n{}Done.\r\n", crlf());
        let parsed = parse_catalog(&text);
        assert_eq!(parsed.len(), 15);
        assert_eq!(
            parsed[0],
            (
                "gemini-4-neon-high".to_string(),
                "Gemini 4 Neon (High)".to_string()
            )
        );
        assert_eq!(
            parsed[6],
            (
                "gemini-4-carbon-low".to_string(),
                "Gemini 4 Carbon (Low)".to_string()
            )
        );
        assert!(parsed.contains(&(
            "gemini-pro-orchestrator-neon".to_string(),
            "Orchestrator (Neon)".to_string()
        )));
        assert!(parsed.contains(&(
            "claude-opus-4-6-thinking".to_string(),
            "Claude Opus 4.6 (Thinking)".to_string()
        )));
        assert!(
            parsed
                .iter()
                .all(|(id, display)| !id.contains('\r') && !display.contains('\r'))
        );
        assert!(parse_catalog("\tonly display\nonly id\t\n").is_empty());
    }

    #[test]
    fn split_model_level_and_base_model_name() {
        let cases = [
            ("Gemini 4 Neon (Low)", "Gemini 4 Neon", "low"),
            ("Gemini 4 Neon (Medium)", "Gemini 4 Neon", "medium"),
            ("Gemini 4 Neon (High)", "Gemini 4 Neon", "high"),
            ("Gemini 4 Neon (XHigh)", "Gemini 4 Neon", "xhigh"),
            ("gemini-4-neon-low", "gemini-4-neon", "low"),
            ("gemini-4-neon-medium", "gemini-4-neon", "medium"),
            ("gemini-4-neon-high", "gemini-4-neon", "high"),
            ("gemini-4-neon-xhigh", "gemini-4-neon", "xhigh"),
            ("Orchestrator (Neon)", "Orchestrator (Neon)", ""),
            ("Orchestrator (Carbon)", "Orchestrator (Carbon)", ""),
            (
                "Claude Opus 4.6 (Thinking)",
                "Claude Opus 4.6 (Thinking)",
                "",
            ),
            (
                "gemini-pro-orchestrator-neon",
                "gemini-pro-orchestrator-neon",
                "",
            ),
            ("Gemini 4 Carbon", "Gemini 4 Carbon", ""),
            ("gemini-4-carbon", "gemini-4-carbon", ""),
            ("Gemini 4 Carbon (high)", "Gemini 4 Carbon (high)", ""),
            ("-low", "-low", ""),
            (" (Low)", " (Low)", ""),
            ("", "", ""),
        ];
        for (model, base, level) in cases {
            assert_eq!(split_model_level(model), (base, level), "{model:?}");
            assert_eq!(base_model_name(model), base, "{model:?}");
        }
    }

    #[test]
    fn resolve_variant_preserves_all_four_name_forms() {
        let cases = [
            (
                "Gemini 4 Carbon",
                "low",
                "Gemini 4 Carbon (Low)",
                &["low", "medium", "high"][..],
            ),
            (
                "Gemini 4 Argon (High)",
                "medium",
                "Gemini 4 Argon (Medium)",
                &["medium", "high"][..],
            ),
            (
                "gemini-4-carbon",
                "low",
                "gemini-4-carbon-low",
                &["low", "medium", "high"][..],
            ),
            (
                "gemini-4-carbon-high",
                "medium",
                "gemini-4-carbon-medium",
                &["low", "medium", "high"][..],
            ),
            (
                "Gemini 4 Neon",
                "xhigh",
                "Gemini 4 Neon (XHigh)",
                &["low", "medium", "high", "xhigh"][..],
            ),
            (
                "gemini-4-neon-low",
                "xhigh",
                "gemini-4-neon-xhigh",
                &["low", "medium", "high", "xhigh"][..],
            ),
            (
                "Claude Opus 5.5",
                "high",
                "Claude Opus 5.5 (High)",
                &["low", "medium", "high"][..],
            ),
            (
                "claude-opus-5-5-low",
                "medium",
                "claude-opus-5-5-medium",
                &["low", "medium", "high"][..],
            ),
        ];
        for (model, level, variant, available) in cases {
            assert_eq!(
                resolve_variant(&entries(), model, level),
                VariantResolution {
                    variant: Some(variant.to_string()),
                    available_levels: levels(available)
                },
                "{model} {level}"
            );
        }
    }

    #[test]
    fn resolve_variant_returns_the_available_levels_when_missing() {
        let cases = [
            ("Gemini 4 Carbon", "xhigh", &["low", "medium", "high"][..]),
            (
                "Gemini 4 Carbon (High)",
                "xhigh",
                &["low", "medium", "high"][..],
            ),
            ("gemini-4-carbon", "xhigh", &["low", "medium", "high"][..]),
            (
                "gemini-4-carbon-high",
                "xhigh",
                &["low", "medium", "high"][..],
            ),
            ("Gemini 4 Argon (High)", "low", &["medium", "high"][..]),
            ("Orchestrator (Neon)", "high", &[][..]),
            ("gemini-pro-orchestrator-neon", "high", &[][..]),
            ("Claude Opus 4.6 (Thinking)", "medium", &[][..]),
            ("claude-opus-4-6-thinking", "medium", &[][..]),
            ("Unknown Model", "low", &[][..]),
            ("", "low", &[][..]),
        ];
        for (model, level, available) in cases {
            assert_eq!(
                resolve_variant(&entries(), model, level),
                VariantResolution {
                    variant: None,
                    available_levels: levels(available)
                },
                "{model} {level}"
            );
        }
    }

    #[test]
    fn the_cache_reuses_entries_for_one_hour_and_refreshes_after_the_ttl() {
        let now = Arc::new(Mutex::new(100.0));
        let calls = Arc::new(AtomicUsize::new(0));
        let cache = AgyCatalogCache::new(
            CATALOG_TTL_S,
            CATALOG_TIMEOUT_S,
            clock_at(&now),
            Some(runner_counting(&calls)),
        );
        assert_eq!(cache.get_cached(), None);

        let first = cache.load().unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(cache.get_cached(), Some(first.clone()));

        *now.lock().unwrap() += CATALOG_TTL_S - 0.1;
        assert_eq!(cache.get_cached(), Some(first.clone()));
        assert_eq!(cache.load().unwrap(), first);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        *now.lock().unwrap() += 0.1;
        assert_eq!(cache.get_cached(), None);
        assert_eq!(cache.load().unwrap(), first);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn the_default_cache_clears_on_an_invalid_model_error_only() {
        let _guard = DEFAULT_CACHE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let calls = Arc::new(AtomicUsize::new(0));
        let now = Arc::new(Mutex::new(10.0));
        reset_cache(Some(clock_at(&now)), Some(runner_counting(&calls)));
        let loaded = load_catalog().unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(get_cached_catalog(), Some(loaded.clone()));

        assert!(!clear_cache_on_error(
            "claude",
            "TARGET_FATAL",
            "invalid model selection"
        ));
        assert!(!clear_cache_on_error(
            "agy",
            "SUCCESS",
            "invalid model selection"
        ));
        assert!(!clear_cache_on_error("agy", "RETRYABLE", "rate limit"));
        assert_eq!(get_cached_catalog(), Some(loaded));

        assert!(clear_cache_on_error(
            "agy",
            "TARGET_FATAL",
            "invalid model selection (foo): --model foo conflicts with --effort=low"
        ));
        assert_eq!(get_cached_catalog(), None);

        load_catalog().unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        clear_cache();
        assert_eq!(get_cached_catalog(), None);
        reset_cache(None, None);
    }

    #[test]
    fn a_clear_during_an_in_flight_load_does_not_cache_stale_entries() {
        let cache: Arc<Mutex<Option<Arc<AgyCatalogCache>>>> = Arc::default();
        let slot = cache.clone();
        let runner: CatalogRunner = Arc::new(move |_timeout| {
            slot.lock().unwrap().as_ref().unwrap().clear();
            Ok(crlf())
        });
        let built = Arc::new(AgyCatalogCache::new(
            CATALOG_TTL_S,
            CATALOG_TIMEOUT_S,
            Arc::new(|| 1.0),
            Some(runner),
        ));
        *cache.lock().unwrap() = Some(built.clone());
        let loaded = built.load().unwrap();
        assert_eq!(loaded.entries.len(), 15);
        assert_eq!(built.get_cached(), None);
    }

    #[test]
    fn the_cache_fails_on_zero_parsed_lines() {
        let runner: CatalogRunner =
            Arc::new(|_timeout| Ok("Fetching available models...\r\n\r\n".to_string()));
        let cache = AgyCatalogCache::new(
            CATALOG_TTL_S,
            CATALOG_TIMEOUT_S,
            Arc::new(|| 0.0),
            Some(runner),
        );
        let error = cache.load().unwrap_err();
        assert!(error.0.contains("no model"), "{error}");
        assert_eq!(cache.get_cached(), None);
    }

    fn cache_over(path: String, timeout_s: f64) -> AgyCatalogCache {
        let runner: CatalogRunner = Arc::new(move |timeout| run_agy_models_in(&path, timeout));
        AgyCatalogCache::new(CATALOG_TTL_S, timeout_s, Arc::new(|| 0.0), Some(runner))
    }

    fn path_of(dir: &std::path::Path) -> String {
        dir.to_string_lossy().into_owned()
    }

    #[test]
    fn the_catalog_runs_fake_agy_models_with_crlf_and_caches() {
        require_python!();
        let dir = tempfile::tempdir().unwrap();
        let count_file = dir.path().join("models-count.txt");
        let bin = stub_cli(
            dir.path(),
            "agy",
            json!({"models_lines": LINES, "models_crlf": true, "models_count_file": count_file}),
        );
        let search = format!(
            "{}{}{}",
            bin.display(),
            if cfg!(windows) { ";" } else { ":" },
            process_path()
        );
        let cache = cache_over(search, 60.0);

        let first = cache.load().unwrap();
        let second = cache.load().unwrap();

        assert_eq!(first, second);
        assert_eq!(first.entries.len(), 15);
        assert_eq!(
            first
                .resolve("Gemini 4 Argon (High)", "medium")
                .variant
                .as_deref(),
            Some("Gemini 4 Argon (Medium)")
        );
        assert_eq!(
            first.resolve("gemini-4-carbon", "low").variant.as_deref(),
            Some("gemini-4-carbon-low")
        );
        assert_eq!(std::fs::read_to_string(count_file).unwrap(), "1");
    }

    #[test]
    fn the_catalog_fails_when_agy_is_missing_on_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let error = cache_over(path_of(dir.path()), 5.0).load().unwrap_err();
        assert!(error.0.contains("PATH"), "{error}");
        assert!(
            run_agy_command_in(
                &path_of(dir.path()),
                &["usage", "--json"],
                Duration::from_secs(20)
            )
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn the_catalog_fails_on_a_nonzero_exit_code_with_the_first_stderr_line() {
        require_python!();
        let dir = tempfile::tempdir().unwrap();
        let bin = stub_cli(
            dir.path(),
            "agy",
            json!({"models_exit_code": 2, "models_stderr_lines": ["auth token expired", "second"]}),
        );
        let error = cache_over(path_of(&bin), 60.0).load().unwrap_err();
        assert_eq!(
            error.0,
            "agy models exited with code 2: auth token expired."
        );
    }

    #[test]
    fn the_catalog_fails_on_a_timeout() {
        require_python!();
        let dir = tempfile::tempdir().unwrap();
        let bin = stub_cli(
            dir.path(),
            "agy",
            json!({"models_lines": LINES, "models_sleep_s": 90.0}),
        );
        let search = format!(
            "{}{}{}",
            bin.display(),
            if cfg!(windows) { ";" } else { ":" },
            process_path()
        );
        let started = Instant::now();
        let error = cache_over(search, 0.1).load().unwrap_err();
        assert_eq!(error.0, "agy models timed out after 0.1s.");
        // The stub sleeps 90 s. A loaded host can be slow to stop the process, but it must not wait for the sleep.
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn run_agy_command_runs_the_fake_cli_end_to_end() {
        require_python!();
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("record.json");
        let bin = stub_cli(
            dir.path(),
            "agy",
            json!({"lines": ["{\"status\":\"SUCCESS\"}"], "stderr_lines": ["notice"], "exit_code": 0, "record": record}),
        );
        let search = format!(
            "{}{}{}",
            bin.display(),
            if cfg!(windows) { ";" } else { ":" },
            process_path()
        );

        let (code, stdout, stderr) =
            run_agy_command_in(&search, &["usage", "--json"], Duration::from_secs(60))
                .unwrap()
                .unwrap();

        assert_eq!(code, 0);
        assert_eq!(stdout.trim(), "{\"status\":\"SUCCESS\"}");
        assert_eq!(stderr.trim(), "notice");
        let recorded: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(record).unwrap()).unwrap();
        let argv: Vec<&str> = recorded["argv"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(&argv[argv.len() - 2..], ["usage", "--json"]);
        assert_eq!(recorded["stdin"], "");
    }

    #[test]
    fn a_timed_out_command_loses_its_process_tree() {
        require_python!();
        let dir = tempfile::tempdir().unwrap();
        let bin = stub_cli(dir.path(), "agy", json!({"lines": [], "sleep_s": 30.0}));
        let search = format!(
            "{}{}{}",
            bin.display(),
            if cfg!(windows) { ";" } else { ":" },
            process_path()
        );
        let started = Instant::now();
        let result = run_agy_command_in(&search, &["usage"], Duration::from_millis(1500));
        assert!(matches!(result, Err(CommandError::TimedOut)), "{result:?}");
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_missing_model_error_lists_the_catalog_models() {
        let catalog = AgyCatalog {
            entries: parse_catalog(&LINES.join("\n")),
        };
        let models = catalog_models(&catalog);
        assert_eq!(
            models[..2],
            [
                "gemini-4-neon (Gemini 4 Neon)",
                "gemini-4-carbon (Gemini 4 Carbon)"
            ]
        );
        assert_eq!(models.len(), models.iter().collect::<BTreeSet<_>>().len());

        let targets = vec![("agy/neon".to_string(), "Gemini Neon X".to_string())];
        let describe = |target: &(String, String)| target.clone();
        let missing: BTreeSet<String> = ["agy/neon".to_string()].into();
        let error =
            drop_missing_targets(targets.clone(), &missing, Some(&catalog), describe).unwrap_err();
        assert_eq!(
            (error.code, error.retry_after_s),
            (ErrorCode::TargetsUnavailable, Some(60))
        );
        assert!(
            error.message.contains("'agy/neon' model 'Gemini Neon X'"),
            "{}",
            error.message
        );
        assert!(
            error.message.contains(
                "Catalog models: gemini-4-neon (Gemini 4 Neon), gemini-4-carbon (Gemini 4 Carbon)"
            ),
            "{}",
            error.message
        );
        let without = drop_missing_targets(targets, &missing, None, describe).unwrap_err();
        assert!(!without.message.contains("Catalog models"));
    }

    #[test]
    fn drop_missing_targets_keeps_the_other_targets() {
        let targets = vec![
            ("a".to_string(), "m1".to_string()),
            ("b".to_string(), "m2".to_string()),
        ];
        let missing: BTreeSet<String> = ["a".to_string()].into();
        let kept = drop_missing_targets(targets, &missing, None, |target: &(String, String)| {
            target.clone()
        })
        .unwrap();
        assert_eq!(kept, [("b".to_string(), "m2".to_string())]);
    }

    #[test]
    fn the_listing_of_catalog_models_stops_after_twelve() {
        let entries = (0..14)
            .map(|n| (format!("m{n}"), format!("M{n}")))
            .collect();
        let catalog = AgyCatalog { entries };
        let targets = vec![("t".to_string(), "x".to_string())];
        let missing: BTreeSet<String> = ["t".to_string()].into();
        let error =
            drop_missing_targets(targets, &missing, Some(&catalog), |t: &(String, String)| {
                t.clone()
            })
            .unwrap_err();
        assert!(
            error.message.contains("m11 (M11), ..."),
            "{}",
            error.message
        );
        assert!(!error.message.contains("m12 (M12)"), "{}", error.message);
    }

    #[test]
    fn review_identity_uses_the_base_model_for_agy_only() {
        assert_eq!(
            review_identity("agy", "Gemini 4 Neon (High)"),
            ("agy".to_string(), "Gemini 4 Neon".to_string())
        );
        assert_eq!(
            review_identity("claude", "model-high"),
            ("claude".to_string(), "model-high".to_string())
        );
    }

    fn agy_target(id: &str, model: &str, level: &str) -> (String, String, String) {
        (id.to_string(), model.to_string(), level.to_string())
    }

    #[test]
    fn resolve_target_variants_needs_the_catalog_when_none_is_cached() {
        let _guard = DEFAULT_CACHE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        reset_cache(None, None);
        assert_eq!(
            resolve_target_variants(&[], None),
            Ok((BTreeMap::new(), BTreeSet::new()))
        );
        let targets = [agy_target("t", "Gemini 4 Carbon", "low")];
        assert_eq!(
            resolve_target_variants(&targets, None),
            Err(ResolveError::NeedsCatalog)
        );
    }

    #[test]
    fn resolve_target_variants_resolves_overrides_and_reports_missing_models_and_levels() {
        let _guard = DEFAULT_CACHE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let catalog = AgyCatalog { entries: entries() };
        let targets = [
            agy_target("a", "Gemini 4 Carbon", "low"),
            agy_target("b", "gemini-4-neon-low", "xhigh"),
            agy_target("c", "Unknown Model", "low"),
        ];
        let (overrides, missing) = resolve_target_variants(&targets, Some(&catalog)).unwrap();
        assert_eq!(
            overrides.get("a").map(String::as_str),
            Some("Gemini 4 Carbon (Low)")
        );
        assert_eq!(
            overrides.get("b").map(String::as_str),
            Some("gemini-4-neon-xhigh")
        );
        assert_eq!(missing, BTreeSet::from(["c".to_string()]));

        let Err(ResolveError::Api(error)) = resolve_target_variants(
            &[agy_target("d", "Gemini 4 Carbon", "xhigh")],
            Some(&catalog),
        ) else {
            panic!("expected an API error");
        };
        assert_eq!(error.code, ErrorCode::InvalidRequest);
        assert_eq!(
            error.message,
            "Agy target 'd' model 'Gemini 4 Carbon' has no variant for reasoning 'xhigh'; catalog levels: low, medium, high."
        );
    }

    #[test]
    fn run_with_catalog_loads_the_catalog_once_after_a_needs_signal() {
        let _guard = DEFAULT_CACHE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let calls = Arc::new(AtomicUsize::new(0));
        reset_cache(None, Some(runner_counting(&calls)));
        let mut seen: Vec<bool> = Vec::new();
        let found = run_with_catalog(|catalog| {
            seen.push(catalog.is_some());
            match catalog {
                None => Err(ResolveError::NeedsCatalog),
                Some(catalog) => Ok(catalog.entries.len()),
            }
        })
        .unwrap();
        assert_eq!(
            (found, seen, calls.load(Ordering::SeqCst)),
            (15, vec![false, true], 1)
        );
        reset_cache(None, None);
    }

    #[test]
    fn run_with_catalog_reports_an_unreadable_catalog_as_targets_unavailable() {
        let _guard = DEFAULT_CACHE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let runner: CatalogRunner = Arc::new(|_timeout| Err(AgyCatalogError("boom".to_string())));
        reset_cache(None, Some(runner));
        let error = run_with_catalog::<()>(|_| Err(ResolveError::NeedsCatalog)).unwrap_err();
        assert_eq!(
            (error.code, error.retry_after_s),
            (ErrorCode::TargetsUnavailable, Some(60))
        );
        assert_eq!(error.message, "Cannot read agy model catalog: boom");
        reset_cache(None, None);
    }
}
