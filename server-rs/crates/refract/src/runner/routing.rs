//! Port of `server/src/refract/runner/routing.py`: the route order of one job. A strategy picks the base order and
//! the quota gate demotes full providers.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use refract_agent_cli::transport::CancelToken;
use serde_json::{Value, json};

use crate::runner::planning::ExecutionPlan;
use crate::runner::{now_micros, parse_iso_micros};

/// Reads the quota of one provider. It may block, so the router calls it on a blocking thread.
pub type QuotaReader = Arc<dyn Fn(&str) -> Result<Value, String> + Send + Sync>;
/// Returns a number in `0..bound`.
pub type RandBelow = Arc<dyn Fn(u64) -> u64 + Send + Sync>;
/// The count of active attempts on a target.
pub type LoadReader = Arc<dyn Fn(&str) -> u64 + Send + Sync>;

pub const ROUND_ROBIN: &str = "round-robin";

/// The quota provider of a backend. `pi` has no quota provider, so its targets are never gated.
pub fn provider_of(backend: &str) -> Option<&'static str> {
    match backend {
        "claude" => Some("claude"),
        "codex" => Some("codex"),
        "agy" => Some("antigravity"),
        _ => None,
    }
}

/// A target that the quota gate moved behind the ungated targets.
#[derive(Clone, Debug, PartialEq)]
pub struct Demotion {
    pub target: String,
    pub provider: String,
    pub used_percent: f64,
}

/// Map each target the gate may move to its quota provider. Env targets bring their own login.
pub fn gateable_targets(plan: &ExecutionPlan) -> BTreeMap<String, String> {
    let mut providers = BTreeMap::new();
    for target_id in &plan.selection.targets {
        let provider = provider_of(&plan.target(target_id).backend);
        if let Some(provider) = provider
            && !plan.environment_targets.contains(target_id)
        {
            providers.insert(target_id.clone(), provider.to_owned());
        }
    }
    providers
}

/// True only when `resets_at` parses and lies in the past. A naive time counts as UTC.
fn reset_has_passed(resets_at: Option<&Value>, now: i128) -> bool {
    resets_at
        .and_then(Value::as_str)
        .and_then(parse_iso_micros)
        .is_some_and(|reset| reset < now)
}

/// The usage of a window, or `None` when the window is malformed or has reset.
fn used_percent(window: &Value, now: i128) -> Option<f64> {
    let window = window.as_object()?;
    let used = window.get("used_percent")?;
    let Value::Number(used) = used else {
        return None;
    };
    let used = used.as_f64()?;
    if reset_has_passed(window.get("resets_at"), now) {
        None
    } else {
        Some(used)
    }
}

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

/// The highest counted window usage for a usable reading, else `None`.
pub fn usage_percent(reading: &Value, now: i128) -> Option<f64> {
    if reading.get("status").and_then(Value::as_str) != Some("ok") || truthy(reading.get("stale")) {
        return None;
    }
    let windows = reading.get("windows")?.as_array()?;
    windows
        .iter()
        .filter_map(|window| used_percent(window, now))
        .fold(None, |best: Option<f64>, used| {
            Some(best.map_or(used, |best| best.max(used)))
        })
}

/// The highest counted window usage when the provider is gated, else `None`.
pub fn gate_percent(reading: &Value, threshold: u8, now: i128) -> Option<f64> {
    usage_percent(reading, now).filter(|highest| *highest >= f64::from(threshold))
}

fn uses_sticky(strategy: &str, targets: &[String], sticky: &str, fresh: bool) -> bool {
    strategy == "quota-first" || (!fresh && targets.iter().any(|target| target == sticky))
}

/// True when the job rotates the round-robin order, so the router counts it.
pub fn advances_counter(strategy: &str, targets: &[String], sticky: &str, fresh: bool) -> bool {
    strategy == ROUND_ROBIN && !uses_sticky(strategy, targets, sticky, fresh)
}

/// The inputs of `order_targets` besides the strategy and the targets.
pub struct OrderInput<'a> {
    pub sticky: &'a str,
    pub fresh: bool,
    pub counter: u64,
    pub providers: &'a BTreeMap<String, String>,
    pub gated: &'a BTreeMap<String, f64>,
    pub usage: Option<&'a BTreeMap<String, f64>>,
    pub weights: &'a [(String, u64)],
    pub randbelow: &'a (dyn Fn(u64) -> u64 + Send + Sync),
    pub load_ratios: Option<&'a BTreeMap<String, f64>>,
}

fn base_order(strategy: &str, targets: &[String], input: &OrderInput<'_>) -> Vec<String> {
    let sticky_first = uses_sticky(strategy, targets, input.sticky, input.fresh)
        && targets.iter().any(|target| target == input.sticky);
    if strategy == ROUND_ROBIN && !sticky_first {
        let offset = (input.counter % targets.len() as u64) as usize;
        return targets[offset..]
            .iter()
            .chain(&targets[..offset])
            .cloned()
            .collect();
    }
    let mut ordered: Vec<String> = targets.to_vec();
    match (strategy, input.usage, input.load_ratios) {
        ("quota-balanced", Some(usage), _) if !usage.is_empty() => {
            ordered.sort_by(|left, right| {
                let key = |target: &String| {
                    (
                        !usage.contains_key(target),
                        usage.get(target).copied().unwrap_or(0.0),
                    )
                };
                let (a, b) = (key(left), key(right));
                a.0.cmp(&b.0)
                    .then(a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
            });
        }
        ("least-active", _, Some(ratios)) if !ratios.is_empty() => {
            ordered.sort_by(|left, right| {
                let (a, b) = (
                    ratios.get(left).copied().unwrap_or(0.0),
                    ratios.get(right).copied().unwrap_or(0.0),
                );
                a.partial_cmp(&b).unwrap_or(std::cmp::Ordering::Equal)
            });
        }
        _ => {}
    }
    if sticky_first {
        let mut out = vec![input.sticky.to_owned()];
        out.extend(ordered.into_iter().filter(|target| target != input.sticky));
        return out;
    }
    if strategy == "weighted" && ordered.len() > 1 {
        let weight_of = |target: &String| {
            input
                .weights
                .iter()
                .rev()
                .find(|(name, _)| name == target)
                .map_or(1, |(_, weight)| *weight)
        };
        let weights: Vec<u64> = ordered.iter().map(weight_of).collect();
        let mut ticket = (input.randbelow)(weights.iter().sum());
        for (index, weight) in weights.iter().enumerate() {
            if ticket < *weight {
                let mut out = vec![ordered[index].clone()];
                out.extend(ordered[..index].iter().cloned());
                out.extend(ordered[index + 1..].iter().cloned());
                return out;
            }
            ticket -= weight;
        }
    }
    ordered
}

/// Apply the strategy, then move targets of gated providers behind the others, keeping each group's order.
pub fn order_targets(
    strategy: &str,
    targets: &[String],
    input: &OrderInput<'_>,
) -> (Vec<String>, Vec<Demotion>) {
    let base = base_order(strategy, targets, input);
    let moved: Vec<Demotion> = base
        .iter()
        .filter_map(|target| {
            let provider = input.providers.get(target)?;
            let used = input.gated.get(provider)?;
            Some(Demotion {
                target: target.clone(),
                provider: provider.clone(),
                used_percent: *used,
            })
        })
        .collect();
    let demoted: BTreeSet<&String> = moved.iter().map(|item| &item.target).collect();
    let mut order: Vec<String> = base
        .iter()
        .filter(|target| !demoted.contains(target))
        .cloned()
        .collect();
    order.extend(moved.iter().map(|item| item.target.clone()));
    (order, moved)
}

fn default_randbelow(bound: u64) -> u64 {
    let mut bytes = [0u8; 8];
    if getrandom::fill(&mut bytes).is_err() {
        return 0;
    }
    u64::from_le_bytes(bytes) % bound.max(1)
}

/// Computes each job's target order once, at job start, and owns the round-robin counters.
pub struct Router {
    reader: Option<QuotaReader>,
    load: Option<LoadReader>,
    randbelow: RandBelow,
    counters: Mutex<HashMap<(String, String), u64>>,
}

impl Router {
    pub fn new(reader: Option<QuotaReader>, load: Option<LoadReader>) -> Self {
        Self {
            reader,
            load,
            randbelow: Arc::new(default_randbelow),
            counters: Mutex::new(HashMap::new()),
        }
    }

    /// Use `randbelow` for the weighted draws.
    #[must_use]
    pub fn with_randbelow(mut self, randbelow: RandBelow) -> Self {
        self.randbelow = randbelow;
        self
    }

    /// The order the job tries its targets in, or `None` when the job is cancelled before or during the reads.
    ///
    /// The arguments follow `route` of `routing.py`.
    #[allow(clippy::too_many_arguments)]
    pub async fn route(
        &self,
        job_id: &str,
        plan: &ExecutionPlan,
        agent: &str,
        sticky: &str,
        fresh: bool,
        threshold: u8,
        cancel: &CancelToken,
    ) -> Option<Vec<String>> {
        if cancel.is_cancelled() {
            return None;
        }
        let targets = &plan.selection.targets;
        let mut providers = if targets.len() > 1 && self.reader.is_some() {
            gateable_targets(plan)
        } else {
            BTreeMap::new()
        };
        let distinct: BTreeSet<&String> = providers.values().collect();
        if providers.len() == targets.len() && distinct.len() == 1 {
            // One provider for every target: a gate would move the whole list and keep its order, so skip the probe.
            providers = BTreeMap::new();
        }
        let wanted: BTreeSet<String> = providers.values().cloned().collect();
        let readings = match &self.reader {
            Some(reader) => self.read_all(reader, &wanted, cancel).await?,
            None => BTreeMap::new(),
        };
        // No await from here to the counter write, so concurrent jobs never share an offset.
        let now = now_micros();
        let gated: BTreeMap<String, f64> = readings
            .iter()
            .filter_map(|(provider, reading)| {
                let percent = gate_percent(reading.as_ref()?, threshold, now)?;
                Some((provider.clone(), percent))
            })
            .collect();
        let strategy = plan.selection.strategy.as_str();
        let mut usage = BTreeMap::new();
        if strategy == "quota-balanced" {
            let provider_usage: BTreeMap<&String, f64> = readings
                .iter()
                .filter_map(|(provider, reading)| {
                    Some((provider, usage_percent(reading.as_ref()?, now)?))
                })
                .collect();
            for (target, provider) in &providers {
                if let Some(percent) = provider_usage.get(provider) {
                    usage.insert(target.clone(), *percent);
                }
            }
        }
        let mut load_ratios = None;
        if strategy == "least-active"
            && targets.len() > 1
            && let Some(load) = &self.load
        {
            load_ratios = Some(
                targets
                    .iter()
                    .map(|target| {
                        let capacity = plan.target(target).max_concurrency.max(1) as f64;
                        (target.clone(), load(target) as f64 / capacity)
                    })
                    .collect::<BTreeMap<String, f64>>(),
            );
        }
        let key = (plan.profile.clone(), plan.agent.clone());
        let mut counters = self
            .counters
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let counter = counters.get(&key).copied().unwrap_or(0);
        let input = OrderInput {
            sticky,
            fresh,
            counter,
            providers: &providers,
            gated: &gated,
            usage: Some(&usage),
            weights: &plan.selection.weights,
            randbelow: self.randbelow.as_ref(),
            load_ratios: load_ratios.as_ref(),
        };
        let (order, moved) = order_targets(strategy, targets, &input);
        if advances_counter(strategy, targets, sticky, fresh) {
            counters.insert(key, counter + 1);
        }
        drop(counters);
        tracing::info!(
            event = "routing.order",
            job_id,
            profile = plan.profile.as_str(),
            agent,
            strategy,
            order = json!(order).to_string().as_str(),
            moved = json!(moved
                .iter()
                .map(|item| json!({"target": item.target, "provider": item.provider, "used_percent": item.used_percent}))
                .collect::<Vec<_>>())
            .to_string()
            .as_str(),
            "Job route order computed"
        );
        Some(order)
    }

    /// Whether the quota gate blocks a resume on `target_id`. `None` when the job is cancelled during the read.
    pub async fn resume_gated(
        &self,
        job_id: &str,
        plan: &ExecutionPlan,
        target_id: &str,
        threshold: u8,
        cancel: &CancelToken,
    ) -> Option<bool> {
        let provider = gateable_targets(plan).get(target_id).cloned();
        let (Some(reader), Some(provider)) = (&self.reader, provider) else {
            return Some(false);
        };
        let wanted = BTreeSet::from([provider.clone()]);
        let readings = self.read_all(reader, &wanted, cancel).await?;
        let percent = readings
            .get(&provider)
            .and_then(Option::as_ref)
            .and_then(|reading| gate_percent(reading, threshold, now_micros()));
        let Some(percent) = percent else {
            return Some(false);
        };
        tracing::info!(
            event = "routing.resume_gated",
            job_id,
            target = target_id,
            provider = provider.as_str(),
            used_percent = percent,
            "Resume blocked by the quota gate"
        );
        Some(true)
    }

    /// Read every provider in parallel. `None` when the cancel signal fires before all reads finish.
    async fn read_all(
        &self,
        reader: &QuotaReader,
        providers: &BTreeSet<String>,
        cancel: &CancelToken,
    ) -> Option<BTreeMap<String, Option<Value>>> {
        if providers.is_empty() {
            return Some(BTreeMap::new());
        }
        // A cancelled job stops waiting for its reads, but the blocking threads finish.
        let handles: Vec<_> = providers
            .iter()
            .map(|provider| {
                (
                    provider.clone(),
                    tokio::spawn(read_provider(reader.clone(), provider.clone())),
                )
            })
            .collect();
        let finished = async {
            let mut out = BTreeMap::new();
            for (provider, handle) in handles {
                out.insert(provider, handle.await.unwrap_or(None));
            }
            out
        };
        tokio::select! {
            readings = finished => (!cancel.is_cancelled()).then_some(readings),
            () = cancel.cancelled() => None,
        }
    }
}

/// One provider reading on a blocking thread. A failed read leaves the provider ungated.
async fn read_provider(reader: QuotaReader, provider: String) -> Option<Value> {
    let name = provider.clone();
    match tokio::task::spawn_blocking(move || reader(&name)).await {
        Ok(Ok(reading)) => Some(reading),
        Ok(Err(_)) => {
            // The message of the reader can hold a token, so the log names the error class only.
            tracing::warn!(
                event = "routing.quota_read_failed",
                provider = provider.as_str(),
                error_type = "QuotaReadError",
                "Quota read failed; the provider is not gated"
            );
            None
        }
        Err(error) => {
            tracing::warn!(
                event = "routing.quota_read_failed",
                provider = provider.as_str(),
                error_type = error.to_string().as_str(),
                "Quota read failed; the provider is not gated"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::thread::ThreadId;
    use std::time::{Duration, Instant};

    use super::*;
    use crate::config::{TargetConfig, TargetSelection};
    use crate::runner::test_support::{capture_logs, events_named};

    fn now() -> i128 {
        parse_iso_micros("2026-01-01T12:00:00+00:00").unwrap()
    }

    fn plan_with(
        backends: &[(&str, &str)],
        strategy: &str,
        environment: &[&str],
        weights: &[(&str, u64)],
    ) -> ExecutionPlan {
        let targets: Vec<TargetConfig> = backends
            .iter()
            .map(|(id, backend)| TargetConfig::new(*id, *backend))
            .collect();
        let selection = TargetSelection {
            strategy: strategy.to_owned(),
            weights: weights
                .iter()
                .map(|(target, weight)| ((*target).to_owned(), *weight))
                .collect(),
            ..TargetSelection::new(targets.iter().map(|t| t.id.clone()).collect())
        };
        ExecutionPlan::new(
            "balanced",
            "worker",
            selection,
            targets,
            environment.iter().map(|id| (*id).to_owned()).collect(),
        )
    }

    fn plan(backends: &[(&str, &str)]) -> ExecutionPlan {
        plan_with(backends, "quota-first", &[], &[])
    }

    fn strategy_plan(backends: &[(&str, &str)], strategy: &str) -> ExecutionPlan {
        plan_with(backends, strategy, &[], &[])
    }

    fn reading(windows: &[(f64, Option<&str>)], status: &str, stale: bool) -> Value {
        let windows: Vec<Value> = windows
            .iter()
            .enumerate()
            .map(|(index, (used, resets))| {
                json!({"id": format!("w{index}"), "label": "w", "used_percent": used,
                       "window_minutes": 300, "resets_at": resets})
            })
            .collect();
        json!({"id": "x", "label": "X", "status": status, "stale": stale, "fetched_at": null,
               "hint": "", "windows": windows})
    }

    fn ok_reading(windows: &[(f64, Option<&str>)]) -> Value {
        reading(windows, "ok", false)
    }

    fn full() -> Value {
        ok_reading(&[(99.0, None)])
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    // The provider map and the gate.

    #[test]
    fn gateable_targets_map_backends_to_providers_and_skip_pi_and_environment_targets() {
        let plan = plan_with(
            &[
                ("c", "claude"),
                ("x", "codex"),
                ("g", "agy"),
                ("p", "pi"),
                ("e", "claude"),
            ],
            "quota-first",
            &["e"],
            &[],
        );

        let expected: BTreeMap<String, String> =
            [("c", "claude"), ("x", "codex"), ("g", "antigravity")]
                .into_iter()
                .map(|(a, b)| (a.to_owned(), b.to_owned()))
                .collect();
        assert_eq!(gateable_targets(&plan), expected);
    }

    #[test]
    fn gate_percent_applies_the_status_stale_and_reset_rules() {
        let past = "2025-12-31T00:00:00";
        let cases: Vec<(&str, Value, Option<f64>)> = vec![
            ("at-threshold", ok_reading(&[(95.0, None)]), Some(95.0)),
            ("below-threshold", ok_reading(&[(94.9, None)]), None),
            (
                "highest-window",
                ok_reading(&[(10.0, None), (97.5, None)]),
                Some(97.5),
            ),
            (
                "error-status",
                reading(&[(99.0, None)], "error", false),
                None,
            ),
            (
                "disabled-status",
                reading(&[(99.0, None)], "disabled", false),
                None,
            ),
            ("stale", reading(&[(99.0, None)], "ok", true), None),
            ("no-windows", ok_reading(&[]), None),
            (
                "past-reset-ignored",
                ok_reading(&[(99.0, Some("2026-01-01T11:59:00+00:00"))]),
                None,
            ),
            (
                "future-reset-counts",
                ok_reading(&[(99.0, Some("2026-01-01T12:01:00+00:00"))]),
                Some(99.0),
            ),
            (
                "unparsable-reset-counts",
                ok_reading(&[(99.0, Some("not a date"))]),
                Some(99.0),
            ),
            (
                "other-window-counts-highest",
                ok_reading(&[(99.0, None), (96.0, Some("2026-01-01T11:00:00+00:00"))]),
                Some(99.0),
            ),
            (
                "expired-window-skipped",
                ok_reading(&[(99.0, Some("2026-01-01T11:00:00+00:00")), (96.0, None)]),
                Some(96.0),
            ),
            ("naive-past-is-utc", ok_reading(&[(99.0, Some(past))]), None),
            (
                "naive-future-is-utc",
                ok_reading(&[(99.0, Some("2026-01-02T00:00:00"))]),
                Some(99.0),
            ),
            (
                "z-suffix-past",
                ok_reading(&[(99.0, Some("2025-12-31T00:00:00Z"))]),
                None,
            ),
        ];
        for (name, reading, expected) in cases {
            assert_eq!(gate_percent(&reading, 95, now()), expected, "{name}");
        }
    }

    // The order of each strategy.

    struct Order<'a> {
        strategy: &'a str,
        targets: Vec<String>,
        sticky: &'a str,
        fresh: bool,
        counter: u64,
        gated: BTreeMap<String, f64>,
        providers: Option<BTreeMap<String, String>>,
    }

    fn order(strategy: &str, targets: &[&str]) -> Order<'static> {
        Order {
            strategy: Box::leak(strategy.to_owned().into_boxed_str()),
            targets: strings(targets),
            sticky: "",
            fresh: true,
            counter: 0,
            gated: BTreeMap::new(),
            providers: None,
        }
    }

    impl Order<'_> {
        fn run(&self) -> (Vec<String>, Vec<Demotion>) {
            let providers = self.providers.clone().unwrap_or_else(|| {
                self.targets
                    .iter()
                    .map(|target| (target.clone(), "claude".to_owned()))
                    .collect()
            });
            order_targets(
                self.strategy,
                &self.targets,
                &OrderInput {
                    sticky: self.sticky,
                    fresh: self.fresh,
                    counter: self.counter,
                    providers: &providers,
                    gated: &self.gated,
                    usage: None,
                    weights: &[],
                    randbelow: &|_stop| 0,
                    load_ratios: None,
                },
            )
        }
    }

    fn providers(items: &[(&str, &str)]) -> Option<BTreeMap<String, String>> {
        Some(
            items
                .iter()
                .map(|(target, provider)| ((*target).to_owned(), (*provider).to_owned()))
                .collect(),
        )
    }

    fn gate(items: &[(&str, f64)]) -> BTreeMap<String, f64> {
        items
            .iter()
            .map(|(provider, used)| ((*provider).to_owned(), *used))
            .collect()
    }

    fn demotion(target: &str, provider: &str, used: f64) -> Demotion {
        Demotion {
            target: target.to_owned(),
            provider: provider.to_owned(),
            used_percent: used,
        }
    }

    #[test]
    fn quota_first_keeps_configured_order_without_a_gated_provider() {
        let (order, moved) = order("quota-first", &["a", "b", "c"]).run();

        assert_eq!((order, moved), (strings(&["a", "b", "c"]), Vec::new()));
    }

    #[test]
    fn quota_first_puts_the_sticky_target_first_for_every_job() {
        for fresh in [true, false] {
            let (order, moved) = Order {
                sticky: "c",
                fresh,
                ..order("quota-first", &["a", "b", "c"])
            }
            .run();

            assert_eq!(
                (order, moved),
                (strings(&["c", "a", "b"]), Vec::new()),
                "{fresh}"
            );
        }
    }

    #[test]
    fn quota_first_ignores_a_sticky_target_outside_the_list() {
        let (order, _) = Order {
            sticky: "z",
            ..order("quota-first", &["a", "b"])
        }
        .run();

        assert_eq!(order, strings(&["a", "b"]));
    }

    #[test]
    fn quota_first_demotes_gated_targets_stably() {
        let (order, moved) = Order {
            providers: providers(&[
                ("a", "codex"),
                ("b", "claude"),
                ("c", "codex"),
                ("d", "claude"),
            ]),
            gated: gate(&[("codex", 97.0)]),
            ..order("quota-first", &["a", "b", "c", "d"])
        }
        .run();

        assert_eq!(order, strings(&["b", "d", "a", "c"]));
        assert_eq!(
            moved,
            vec![demotion("a", "codex", 97.0), demotion("c", "codex", 97.0)]
        );
    }

    #[test]
    fn quota_first_demotes_a_gated_sticky_target() {
        let (order, moved) = Order {
            sticky: "b",
            fresh: false,
            providers: providers(&[("a", "claude"), ("b", "codex")]),
            gated: gate(&[("codex", 99.0)]),
            ..order("quota-first", &["a", "b"])
        }
        .run();

        assert_eq!(order, strings(&["a", "b"]));
        assert_eq!(moved, vec![demotion("b", "codex", 99.0)]);
    }

    #[test]
    fn gate_never_moves_a_target_without_a_provider() {
        let (order, moved) = Order {
            providers: providers(&[("a", "claude")]),
            gated: gate(&[("claude", 99.0)]),
            ..order("quota-first", &["p", "a"])
        }
        .run();

        assert_eq!(order, strings(&["p", "a"]));
        assert_eq!(moved, vec![demotion("a", "claude", 99.0)]);
    }

    #[test]
    fn gate_keeps_order_when_every_target_is_gated() {
        let (order, moved) = Order {
            gated: gate(&[("claude", 98.0)]),
            ..order("quota-first", &["a", "b"])
        }
        .run();

        assert_eq!(order, strings(&["a", "b"]));
        let moved: Vec<String> = moved.into_iter().map(|item| item.target).collect();
        assert_eq!(moved, strings(&["a", "b"]));
    }

    #[test]
    fn round_robin_rotates_the_configured_order_by_counter_modulo() {
        let cases = [
            (0, ["a", "b", "c"]),
            (1, ["b", "c", "a"]),
            (2, ["c", "a", "b"]),
            (3, ["a", "b", "c"]),
            (7, ["b", "c", "a"]),
        ];
        for (counter, expected) in cases {
            let (order, _) = Order {
                counter,
                ..order("round-robin", &["a", "b", "c"])
            }
            .run();

            assert_eq!(order, strings(&expected), "{counter}");
        }
    }

    #[test]
    fn round_robin_ignores_the_sticky_target_on_a_fresh_job() {
        let (order, _) = Order {
            sticky: "c",
            counter: 1,
            ..order("round-robin", &["a", "b", "c"])
        }
        .run();

        assert_eq!(order, strings(&["b", "c", "a"]));
    }

    #[test]
    fn round_robin_puts_the_sticky_target_first_on_a_not_fresh_job() {
        let (order, _) = Order {
            sticky: "b",
            fresh: false,
            counter: 2,
            ..order("round-robin", &["a", "b", "c"])
        }
        .run();

        assert_eq!(order, strings(&["b", "a", "c"]));
    }

    #[test]
    fn round_robin_rotates_when_a_not_fresh_job_has_no_sticky_target() {
        let (order, _) = Order {
            fresh: false,
            counter: 1,
            ..order("round-robin", &["a", "b", "c"])
        }
        .run();

        assert_eq!(order, strings(&["b", "c", "a"]));
    }

    #[test]
    fn round_robin_applies_the_gate_after_the_rotation() {
        let (order, _) = Order {
            counter: 1,
            providers: providers(&[("a", "claude"), ("b", "codex"), ("c", "claude")]),
            gated: gate(&[("codex", 96.0)]),
            ..order("round-robin", &["a", "b", "c"])
        }
        .run();

        assert_eq!(order, strings(&["c", "a", "b"]));
    }

    #[test]
    fn counter_advances_only_for_a_round_robin_rotation() {
        let targets = strings(&["a", "b"]);
        let cases = [
            ("round-robin", "", true, true),
            ("round-robin", "b", true, true),
            ("round-robin", "", false, true),
            ("round-robin", "z", false, true),
            ("round-robin", "b", false, false),
            ("quota-first", "", true, false),
            ("quota-first", "b", false, false),
        ];
        for (strategy, sticky, fresh, expected) in cases {
            assert_eq!(
                advances_counter(strategy, &targets, sticky, fresh),
                expected,
                "{strategy} {sticky} {fresh}"
            );
        }
    }

    #[test]
    fn new_strategies_apply_the_sticky_rule_before_the_gate() {
        let cases = [
            (false, vec![], ["c", "a", "b"], "sticky-first"),
            (true, vec![], ["a", "b", "c"], "fresh-ignores-sticky"),
            (
                false,
                vec![("codex", 99.0)],
                ["a", "b", "c"],
                "gate-demotes-sticky",
            ),
        ];
        for strategy in ["quota-balanced", "weighted", "least-active"] {
            for (fresh, gated, expected, name) in &cases {
                let (order, _) = Order {
                    sticky: "c",
                    fresh: *fresh,
                    counter: 1,
                    providers: providers(&[("c", "codex")]),
                    gated: gate(gated),
                    ..order(strategy, &["a", "b", "c"])
                }
                .run();

                assert_eq!(order, strings(expected), "{strategy} {name}");
            }
        }
    }

    // The Router.

    /// A quota reader with canned readings. It records each call and its thread.
    struct FakeReader {
        readings: HashMap<String, Value>,
        raises: bool,
        calls: Mutex<Vec<(String, ThreadId)>>,
        gate: Option<Gate>,
    }

    struct Gate {
        started: Arc<AtomicBool>,
        release: Arc<AtomicBool>,
    }

    impl FakeReader {
        fn new(readings: &[(&str, Value)]) -> Arc<Self> {
            Arc::new(Self {
                readings: readings
                    .iter()
                    .map(|(provider, value)| ((*provider).to_owned(), value.clone()))
                    .collect(),
                raises: false,
                calls: Mutex::new(Vec::new()),
                gate: None,
            })
        }

        fn raising() -> Arc<Self> {
            Arc::new(Self {
                raises: true,
                ..Arc::try_unwrap(Self::new(&[])).ok().unwrap()
            })
        }

        fn slow(readings: &[(&str, Value)], gate: Gate) -> Arc<Self> {
            Arc::new(Self {
                gate: Some(gate),
                ..Arc::try_unwrap(Self::new(readings)).ok().unwrap()
            })
        }

        fn reader(self: &Arc<Self>) -> QuotaReader {
            let this = self.clone();
            Arc::new(move |provider| {
                this.calls
                    .lock()
                    .unwrap()
                    .push((provider.to_owned(), std::thread::current().id()));
                if let Some(gate) = &this.gate {
                    gate.started.store(true, Ordering::SeqCst);
                    let begun = Instant::now();
                    while !gate.release.load(Ordering::SeqCst)
                        && begun.elapsed() < Duration::from_secs(5)
                    {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
                if this.raises {
                    return Err("token abc123 rejected".to_owned());
                }
                Ok(this
                    .readings
                    .get(provider)
                    .cloned()
                    .unwrap_or_else(|| reading(&[], "disabled", false)))
            })
        }

        fn providers(&self) -> Vec<String> {
            let mut names: Vec<String> = self
                .calls
                .lock()
                .unwrap()
                .iter()
                .map(|(provider, _)| provider.clone())
                .collect();
            names.sort();
            names
        }
    }

    async fn route(
        router: &Router,
        plan: &ExecutionPlan,
        sticky: &str,
        fresh: bool,
    ) -> Vec<String> {
        route_with(router, plan, sticky, fresh, 95, &CancelToken::new())
            .await
            .expect("a route")
    }

    async fn route_with(
        router: &Router,
        plan: &ExecutionPlan,
        sticky: &str,
        fresh: bool,
        threshold: u8,
        cancel: &CancelToken,
    ) -> Option<Vec<String>> {
        router
            .route("job-1", plan, &plan.agent, sticky, fresh, threshold, cancel)
            .await
    }

    async fn first(router: &Router, plan: &ExecutionPlan) -> String {
        route(router, plan, "", true).await[0].clone()
    }

    #[tokio::test]
    async fn quota_first_starts_on_the_second_target_when_the_first_provider_is_gated() {
        let reader = FakeReader::new(&[("codex", full())]);
        let plan = plan(&[("codex-a", "codex"), ("claude-b", "claude")]);

        let order = route(&Router::new(Some(reader.reader()), None), &plan, "", true).await;

        assert_eq!(order, strings(&["claude-b", "codex-a"]));
    }

    #[tokio::test]
    async fn router_gates_at_the_threshold_it_is_given() {
        let reader = FakeReader::new(&[("codex", ok_reading(&[(80.0, None)]))]);
        let plan = plan(&[("codex-a", "codex"), ("claude-b", "claude")]);
        let router = Router::new(Some(reader.reader()), None);
        let cancel = CancelToken::new();

        let at_95 = route_with(&router, &plan, "", true, 95, &cancel)
            .await
            .unwrap();
        let at_80 = route_with(&router, &plan, "", true, 80, &cancel)
            .await
            .unwrap();

        assert_eq!(at_95, strings(&["codex-a", "claude-b"]));
        assert_eq!(at_80, strings(&["claude-b", "codex-a"]));
    }

    #[tokio::test]
    async fn router_without_a_reader_keeps_the_base_order() {
        let plan = plan(&[("a", "claude"), ("b", "claude")]);

        let order = route(&Router::new(None, None), &plan, "b", true).await;

        assert_eq!(order, strings(&["b", "a"]));
    }

    #[tokio::test]
    async fn three_fresh_round_robin_jobs_start_on_three_different_targets() {
        let router = Router::new(Some(FakeReader::new(&[]).reader()), None);
        let plan = strategy_plan(
            &[("a", "claude"), ("b", "codex"), ("c", "agy")],
            "round-robin",
        );

        let mut starts = Vec::new();
        for _ in 0..4 {
            starts.push(first(&router, &plan).await);
        }

        assert_eq!(starts, strings(&["a", "b", "c", "a"]));
    }

    #[tokio::test]
    async fn not_fresh_round_robin_job_starts_on_its_sticky_target_and_leaves_the_counter() {
        let router = Router::new(Some(FakeReader::new(&[]).reader()), None);
        let plan = strategy_plan(
            &[("a", "claude"), ("b", "codex"), ("c", "agy")],
            "round-robin",
        );

        let one = route(&router, &plan, "b", false).await;
        let two = route(&router, &plan, "b", false).await;

        assert_eq!(one, strings(&["b", "a", "c"]));
        assert_eq!(two, strings(&["b", "a", "c"]));
        assert_eq!(first(&router, &plan).await, "a");
        assert_eq!(first(&router, &plan).await, "b");
    }

    #[tokio::test]
    async fn round_robin_counters_are_kept_per_profile_and_agent() {
        let router = Router::new(None, None);
        let base = [("a", "claude"), ("b", "claude")];
        let worker = strategy_plan(&base, "round-robin");
        let mut reviewer = strategy_plan(&base, "round-robin");
        reviewer.agent = "review".to_owned();
        let mut other_profile = strategy_plan(&base, "round-robin");
        other_profile.profile = "fast".to_owned();

        assert_eq!(first(&router, &worker).await, "a");
        assert_eq!(first(&router, &reviewer).await, "a");
        assert_eq!(first(&router, &other_profile).await, "a");
        assert_eq!(first(&router, &worker).await, "b");
    }

    #[tokio::test]
    async fn a_new_router_starts_its_counters_at_zero() {
        let plan = strategy_plan(&[("a", "claude"), ("b", "claude")], "round-robin");
        let old = Router::new(None, None);
        first(&old, &plan).await;

        assert_eq!(first(&Router::new(None, None), &plan).await, "a");
    }

    #[tokio::test]
    async fn a_reader_that_raises_keeps_the_configured_order_and_logs_one_warning() {
        let (_guard, events) = capture_logs();
        let reader = FakeReader::raising();
        let plan = plan(&[("a", "claude"), ("p", "pi")]);

        let order = route(&Router::new(Some(reader.reader()), None), &plan, "", true).await;

        assert_eq!(order, strings(&["a", "p"]));
        let warnings: Vec<_> = events
            .lock()
            .unwrap()
            .iter()
            .filter(|event| event.level == tracing::Level::WARN)
            .cloned()
            .collect();
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].field("event"), "routing.quota_read_failed");
        assert_eq!(warnings[0].field("provider"), "claude");
        let text = format!("{:?}", events.lock().unwrap());
        assert!(!text.contains("abc123"), "{text}");
    }

    #[tokio::test]
    async fn a_failing_provider_does_not_stop_the_gate_for_another_provider() {
        let readings: HashMap<String, Value> = HashMap::from([("codex".to_owned(), full())]);
        let reader: QuotaReader = Arc::new(move |provider| {
            if provider == "claude" {
                return Err("boom".to_owned());
            }
            Ok(readings.get(provider).cloned().unwrap_or_else(full))
        });
        let plan = plan(&[("codex-a", "codex"), ("claude-b", "claude")]);

        let order = route(&Router::new(Some(reader), None), &plan, "", true).await;

        assert_eq!(order, strings(&["claude-b", "codex-a"]));
    }

    #[tokio::test]
    async fn a_one_target_plan_makes_no_reader_call() {
        let reader = FakeReader::new(&[("claude", full())]);

        let order = route(
            &Router::new(Some(reader.reader()), None),
            &plan(&[("a", "claude")]),
            "",
            true,
        )
        .await;

        assert_eq!(order, strings(&["a"]));
        assert!(reader.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn router_reads_each_provider_once_and_skips_pi_and_environment_targets() {
        let reader = FakeReader::new(&[]);
        let plan = plan_with(
            &[
                ("a", "claude"),
                ("b", "claude"),
                ("c", "codex"),
                ("p", "pi"),
                ("e", "agy"),
            ],
            "quota-first",
            &["e"],
            &[],
        );

        route(&Router::new(Some(reader.reader()), None), &plan, "", true).await;

        assert_eq!(reader.providers(), strings(&["claude", "codex"]));
    }

    #[tokio::test]
    async fn router_reads_no_provider_when_every_target_shares_one_provider() {
        let reader = FakeReader::new(&[("claude", full())]);

        let order = route(
            &Router::new(Some(reader.reader()), None),
            &plan(&[("a", "claude"), ("b", "claude")]),
            "",
            true,
        )
        .await;

        assert_eq!(order, strings(&["a", "b"]));
        assert!(reader.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn router_reads_no_provider_when_no_target_can_be_gated() {
        let reader = FakeReader::new(&[]);
        let plan = plan_with(&[("p", "pi"), ("e", "claude")], "quota-first", &["e"], &[]);

        route(&Router::new(Some(reader.reader()), None), &plan, "", true).await;

        assert!(reader.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn router_reads_providers_in_parallel() {
        let arrived = Arc::new(AtomicUsize::new(0));
        let met = Arc::new(AtomicBool::new(false));
        let reader: QuotaReader = {
            let (arrived, met) = (arrived.clone(), met.clone());
            Arc::new(move |_provider| {
                arrived.fetch_add(1, Ordering::SeqCst);
                let begun = Instant::now();
                while arrived.load(Ordering::SeqCst) < 2 && begun.elapsed() < Duration::from_secs(5)
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                if arrived.load(Ordering::SeqCst) >= 2 {
                    met.store(true, Ordering::SeqCst);
                }
                Ok(reading(&[], "disabled", false))
            })
        };
        let plan = plan(&[("a", "claude"), ("b", "codex")]);

        let order = route(&Router::new(Some(reader), None), &plan, "", true).await;

        assert_eq!(order, strings(&["a", "b"]));
        assert!(met.load(Ordering::SeqCst), "the two reads never overlapped");
    }

    #[tokio::test]
    async fn router_reads_off_the_loop() {
        let reader = FakeReader::new(&[]);
        let plan = plan(&[("a", "claude"), ("b", "codex")]);

        route(&Router::new(Some(reader.reader()), None), &plan, "", true).await;

        let calls = reader.calls.lock().unwrap();
        assert!(!calls.is_empty());
        assert!(
            calls
                .iter()
                .all(|(_, thread)| *thread != std::thread::current().id())
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cancel_during_the_reads_returns_none_and_leaves_the_counter() {
        let (started, release) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        let reader = FakeReader::slow(
            &[],
            Gate {
                started: started.clone(),
                release: release.clone(),
            },
        );
        let router = Arc::new(Router::new(Some(reader.reader()), None));
        let plan = Arc::new(strategy_plan(
            &[("a", "claude"), ("p", "pi")],
            "round-robin",
        ));
        let cancel = CancelToken::new();
        let job = {
            let (router, plan, cancel) = (router.clone(), plan.clone(), cancel.clone());
            tokio::spawn(async move { route_with(&router, &plan, "", true, 95, &cancel).await })
        };
        let begun = Instant::now();
        while !started.load(Ordering::SeqCst) {
            assert!(
                begun.elapsed() < Duration::from_secs(2),
                "the reader never started"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        cancel.cancel();
        let result = tokio::time::timeout(Duration::from_secs(2), job)
            .await
            .expect("the cancel did not return")
            .unwrap();
        release.store(true, Ordering::SeqCst);

        assert_eq!(result, None);
        assert_eq!(first(&Router::new(None, None), &plan).await, "a");
        assert_eq!(first(&router, &plan).await, "a");
    }

    #[tokio::test]
    async fn router_logs_one_routing_order_event_with_the_moved_targets() {
        let (_guard, events) = capture_logs();
        let reading = ok_reading(&[(97.0, None), (40.0, None)]);
        let reader = FakeReader::new(&[("codex", reading)]);
        let mut plan = plan(&[("codex-a", "codex"), ("claude-b", "claude")]);
        plan.agent = "review".to_owned();

        let router = Router::new(Some(reader.reader()), None);
        router
            .route("job-7", &plan, "review", "", true, 95, &CancelToken::new())
            .await;

        let logged = events_named(&events, "routing.order");
        assert_eq!(logged.len(), 1);
        let event = &logged[0];
        assert_eq!(event.level, tracing::Level::INFO);
        assert_eq!(
            (
                event.field("job_id"),
                event.field("profile"),
                event.field("agent"),
                event.field("strategy"),
                event.field("order"),
            ),
            (
                "job-7",
                "balanced",
                "review",
                "quota-first",
                "[\"claude-b\",\"codex-a\"]"
            )
        );
        let moved: Value = serde_json::from_str(event.field("moved")).unwrap();
        assert_eq!(
            moved,
            json!([{"target": "codex-a", "provider": "codex", "used_percent": 97.0}])
        );
    }

    #[tokio::test]
    async fn a_cancel_set_before_routing_returns_none_without_a_read_or_a_count() {
        let reader = FakeReader::new(&[]);
        let cancel = CancelToken::new();
        cancel.cancel();
        let router = Router::new(Some(reader.reader()), None);
        let plan = strategy_plan(&[("a", "claude"), ("b", "codex")], "round-robin");

        let result = route_with(&router, &plan, "", true, 95, &cancel).await;

        assert_eq!(result, None);
        assert!(reader.calls.lock().unwrap().is_empty());
        assert_eq!(first(&router, &plan).await, "a");
    }

    // resume_gated.

    async fn resume_gated(
        router: &Router,
        plan: &ExecutionPlan,
        target: &str,
        threshold: u8,
    ) -> Option<bool> {
        router
            .resume_gated("job-1", plan, target, threshold, &CancelToken::new())
            .await
    }

    #[tokio::test]
    async fn resume_gated_is_true_for_a_gated_provider_and_reads_only_that_provider() {
        let reader = FakeReader::new(&[("codex", full()), ("claude", full())]);
        let plan = plan(&[("codex-a", "codex"), ("claude-b", "claude")]);

        let gated = resume_gated(
            &Router::new(Some(reader.reader()), None),
            &plan,
            "codex-a",
            95,
        )
        .await;

        assert_eq!(gated, Some(true));
        assert_eq!(reader.providers(), strings(&["codex"]));
    }

    #[tokio::test]
    async fn resume_gated_is_false_for_an_ungated_provider() {
        let reader = FakeReader::new(&[("codex", ok_reading(&[(80.0, None)]))]);
        let plan = plan(&[("codex-a", "codex"), ("claude-b", "claude")]);

        let gated = resume_gated(
            &Router::new(Some(reader.reader()), None),
            &plan,
            "codex-a",
            95,
        )
        .await;

        assert_eq!(gated, Some(false));
        assert_eq!(reader.providers(), strings(&["codex"]));
    }

    #[tokio::test]
    async fn resume_gated_uses_the_threshold_it_is_given() {
        let reader = FakeReader::new(&[("codex", ok_reading(&[(80.0, None)]))]);
        let plan = plan(&[("codex-a", "codex")]);
        let router = Router::new(Some(reader.reader()), None);

        assert_eq!(
            resume_gated(&router, &plan, "codex-a", 95).await,
            Some(false)
        );
        assert_eq!(
            resume_gated(&router, &plan, "codex-a", 80).await,
            Some(true)
        );
    }

    #[tokio::test]
    async fn resume_gated_is_false_for_a_reading_that_gate_percent_ignores() {
        let readings = [
            ("error-status", reading(&[(99.0, None)], "error", false)),
            ("stale", reading(&[(99.0, None)], "ok", true)),
            ("disabled", reading(&[(99.0, None)], "disabled", false)),
        ];
        for (name, reading) in readings {
            let reader = FakeReader::new(&[("codex", reading)]);

            let gated = resume_gated(
                &Router::new(Some(reader.reader()), None),
                &plan(&[("a", "codex")]),
                "a",
                95,
            )
            .await;

            assert_eq!(gated, Some(false), "{name}");
        }
    }

    #[tokio::test]
    async fn resume_gated_is_false_when_the_reader_raises() {
        let reader = FakeReader::raising();
        let plan = plan(&[("a", "claude"), ("b", "claude")]);

        let gated = resume_gated(&Router::new(Some(reader.reader()), None), &plan, "a", 95).await;

        assert_eq!(gated, Some(false));
        assert_eq!(reader.providers(), strings(&["claude"]));
    }

    #[tokio::test]
    async fn resume_gated_runs_for_a_plan_with_one_target() {
        let reader = FakeReader::new(&[("claude", full())]);

        let gated = resume_gated(
            &Router::new(Some(reader.reader()), None),
            &plan(&[("a", "claude")]),
            "a",
            95,
        )
        .await;

        assert_eq!(gated, Some(true));
    }

    #[tokio::test]
    async fn resume_gated_is_false_without_a_read_for_an_environment_pi_or_unknown_target() {
        let cases = [
            (
                "environment",
                plan_with(
                    &[("a", "claude"), ("b", "claude")],
                    "quota-first",
                    &["a"],
                    &[],
                ),
                "a",
            ),
            ("pi", plan(&[("p", "pi"), ("b", "claude")]), "p"),
            ("unknown", plan(&[("a", "claude")]), "missing"),
        ];
        for (name, plan, target) in cases {
            let reader = FakeReader::new(&[("claude", full())]);

            let gated =
                resume_gated(&Router::new(Some(reader.reader()), None), &plan, target, 95).await;

            assert_eq!(gated, Some(false), "{name}");
            assert!(reader.calls.lock().unwrap().is_empty(), "{name}");
        }
    }

    #[tokio::test]
    async fn resume_gated_is_false_without_a_reader() {
        let gated =
            resume_gated(&Router::new(None, None), &plan(&[("a", "claude")]), "a", 95).await;

        assert_eq!(gated, Some(false));
    }

    #[tokio::test]
    async fn resume_gated_reads_off_the_loop() {
        let reader = FakeReader::new(&[]);

        resume_gated(
            &Router::new(Some(reader.reader()), None),
            &plan(&[("a", "claude")]),
            "a",
            95,
        )
        .await;

        let calls = reader.calls.lock().unwrap();
        assert!(!calls.is_empty());
        assert!(
            calls
                .iter()
                .all(|(_, thread)| *thread != std::thread::current().id())
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cancel_during_the_resume_read_returns_none() {
        let (started, release) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        let reader = FakeReader::slow(
            &[("claude", full())],
            Gate {
                started: started.clone(),
                release: release.clone(),
            },
        );
        let router = Arc::new(Router::new(Some(reader.reader()), None));
        let plan = Arc::new(plan(&[("a", "claude")]));
        let cancel = CancelToken::new();
        let check = {
            let (router, plan, cancel) = (router.clone(), plan.clone(), cancel.clone());
            tokio::spawn(async move { router.resume_gated("job-1", &plan, "a", 95, &cancel).await })
        };
        let begun = Instant::now();
        while !started.load(Ordering::SeqCst) {
            assert!(
                begun.elapsed() < Duration::from_secs(2),
                "the reader never started"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        cancel.cancel();
        let result = tokio::time::timeout(Duration::from_secs(2), check)
            .await
            .expect("the cancel did not return")
            .unwrap();
        release.store(true, Ordering::SeqCst);

        assert_eq!(result, None);
    }

    #[tokio::test]
    async fn resume_gated_logs_one_event_only_when_it_gates() {
        let (_guard, events) = capture_logs();
        let plan = plan(&[("codex-a", "codex"), ("claude-b", "claude")]);
        let reader = FakeReader::new(&[
            ("codex", ok_reading(&[(97.0, None), (40.0, None)])),
            ("claude", ok_reading(&[(10.0, None)])),
        ]);
        let router = Router::new(Some(reader.reader()), None);

        let ungated = router
            .resume_gated("job-8", &plan, "claude-b", 95, &CancelToken::new())
            .await;
        assert_eq!(ungated, Some(false));
        assert!(events_named(&events, "routing.resume_gated").is_empty());
        let gated = router
            .resume_gated("job-8", &plan, "codex-a", 95, &CancelToken::new())
            .await;

        assert_eq!(gated, Some(true));
        let logged = events_named(&events, "routing.resume_gated");
        assert_eq!(logged.len(), 1);
        assert_eq!(logged[0].level, tracing::Level::INFO);
        assert_eq!(
            (
                logged[0].field("job_id"),
                logged[0].field("target"),
                logged[0].field("provider"),
                logged[0].field("used_percent"),
            ),
            ("job-8", "codex-a", "codex", "97.0")
        );
    }

    // quota-balanced, weighted, and least-active through the Router.

    #[tokio::test]
    async fn quota_balanced_ranks_counted_usage_and_keeps_ties_in_configured_order() {
        for fresh in [true, false] {
            let (_guard, events) = capture_logs();
            let reader = FakeReader::new(&[
                ("claude", ok_reading(&[(5.0, None), (60.0, None)])),
                (
                    "codex",
                    ok_reading(&[(98.0, Some("2025-12-31T00:00:00Z")), (20.0, None)]),
                ),
            ]);
            let plan = strategy_plan(
                &[
                    ("pi", "pi"),
                    ("high", "claude"),
                    ("low-z", "codex"),
                    ("low-a", "codex"),
                ],
                "quota-balanced",
            );
            let expected = if fresh {
                strings(&["low-z", "low-a", "high", "pi"])
            } else {
                strings(&["pi", "low-z", "low-a", "high"])
            };

            let order = route(
                &Router::new(Some(reader.reader()), None),
                &plan,
                "pi",
                fresh,
            )
            .await;

            assert_eq!(order, expected, "{fresh}");
            let logged = events_named(&events, "routing.order");
            assert_eq!(logged.len(), 1);
            assert_eq!(logged[0].field("strategy"), "quota-balanced");
            assert_eq!(logged[0].field("order"), json!(expected).to_string());
        }
    }

    #[tokio::test]
    async fn quota_balanced_puts_targets_without_usage_last() {
        for unusable in [
            reading(&[(1.0, None)], "error", false),
            reading(&[(1.0, None)], "ok", true),
        ] {
            let reader = FakeReader::new(&[
                ("claude", unusable),
                ("codex", ok_reading(&[(20.0, None)])),
                ("antigravity", ok_reading(&[(1.0, None)])),
            ]);
            let plan = plan_with(
                &[
                    ("pi", "pi"),
                    ("env", "agy"),
                    ("no-usage", "claude"),
                    ("known", "codex"),
                ],
                "quota-balanced",
                &["env"],
                &[],
            );

            let order = route(&Router::new(Some(reader.reader()), None), &plan, "", true).await;

            assert_eq!(order, strings(&["known", "pi", "env", "no-usage"]));
            assert_eq!(reader.providers(), strings(&["claude", "codex"]));
        }
    }

    #[tokio::test]
    async fn quota_balanced_reads_one_provider_when_some_targets_are_not_gateable() {
        for backend in ["pi", "claude"] {
            let reader = FakeReader::new(&[("claude", ok_reading(&[(20.0, None)]))]);
            let environment: &[&str] = if backend == "claude" { &["other"] } else { &[] };
            let plan = plan_with(
                &[("other", backend), ("known", "claude")],
                "quota-balanced",
                environment,
                &[],
            );

            let order = route(&Router::new(Some(reader.reader()), None), &plan, "", true).await;

            assert_eq!(order, strings(&["known", "other"]), "{backend}");
            assert_eq!(reader.providers(), strings(&["claude"]), "{backend}");
        }
    }

    #[tokio::test]
    async fn quota_balanced_puts_gated_targets_last_in_usage_order() {
        let reader = FakeReader::new(&[
            ("claude", full()),
            ("codex", ok_reading(&[(96.0, None)])),
            ("antigravity", ok_reading(&[(20.0, None)])),
        ]);
        let plan = strategy_plan(
            &[
                ("high", "claude"),
                ("lower", "codex"),
                ("pi", "pi"),
                ("known", "agy"),
            ],
            "quota-balanced",
        );

        let order = route(&Router::new(Some(reader.reader()), None), &plan, "", true).await;

        assert_eq!(order, strings(&["known", "pi", "lower", "high"]));
    }

    #[tokio::test]
    async fn quota_balanced_keeps_configured_order_without_any_usage() {
        let plan = strategy_plan(
            &[("z", "claude"), ("a", "codex"), ("pi", "pi")],
            "quota-balanced",
        );
        let no_usage = FakeReader::new(&[]);
        for reader in [None, Some(no_usage.reader())] {
            let order = route(&Router::new(reader, None), &plan, "", true).await;

            assert_eq!(order, strings(&["z", "a", "pi"]));
        }
    }

    #[tokio::test]
    async fn quota_balanced_skips_the_probe_when_every_target_shares_one_provider() {
        let sets: [&[(&str, &str)]; 2] = [&[("a", "claude")], &[("a", "claude"), ("b", "claude")]];
        for targets in sets {
            let reader = FakeReader::new(&[("claude", full())]);
            let plan = strategy_plan(targets, "quota-balanced");

            let order = route(&Router::new(Some(reader.reader()), None), &plan, "", true).await;

            assert_eq!(order, plan.selection.targets);
            assert!(reader.calls.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn weighted_draw_uses_ticket_ranges_and_leaves_the_rest_in_configured_order() {
        let cases = [
            (0, ["a", "b", "c", "d"]),
            (1, ["a", "b", "c", "d"]),
            (2, ["b", "a", "c", "d"]),
            (4, ["b", "a", "c", "d"]),
            (5, ["c", "a", "b", "d"]),
            (6, ["d", "a", "b", "c"]),
            (7, ["d", "a", "b", "c"]),
        ];
        for (ticket, expected) in cases {
            let draws = Arc::new(Mutex::new(Vec::new()));
            let randbelow: RandBelow = {
                let draws = draws.clone();
                Arc::new(move |stop| {
                    draws.lock().unwrap().push(stop);
                    ticket
                })
            };
            let plan = plan_with(
                &[("a", "pi"), ("b", "pi"), ("c", "pi"), ("d", "pi")],
                "weighted",
                &[],
                &[("d", 2), ("removed", 100), ("a", 2), ("b", 3)],
            );

            let order = route(
                &Router::new(None, None).with_randbelow(randbelow),
                &plan,
                "d",
                true,
            )
            .await;

            assert_eq!(order, strings(&expected), "{ticket}");
            assert_eq!(*draws.lock().unwrap(), [8]);
        }
    }

    #[tokio::test]
    async fn weighted_one_remaining_target_never_draws() {
        let randbelow: RandBelow =
            Arc::new(|_stop| panic!("A one-target route must not draw a ticket"));
        let plan = plan_with(&[("a", "pi")], "weighted", &[], &[("removed", 10)]);

        let order = route(
            &Router::new(None, None).with_randbelow(randbelow),
            &plan,
            "",
            true,
        )
        .await;

        assert_eq!(order, strings(&["a"]));
    }

    #[tokio::test]
    async fn weighted_gate_runs_after_the_first_target_is_picked() {
        for fresh in [true, false] {
            let (_guard, events) = capture_logs();
            let draws = Arc::new(Mutex::new(Vec::new()));
            let randbelow: RandBelow = {
                let draws = draws.clone();
                Arc::new(move |stop| {
                    draws.lock().unwrap().push(stop);
                    2
                })
            };
            let plan = strategy_plan(
                &[("a", "codex"), ("b", "pi"), ("c", "codex"), ("d", "pi")],
                "weighted",
            );
            let reader = FakeReader::new(&[("codex", full())]);
            let router = Router::new(Some(reader.reader()), None).with_randbelow(randbelow);

            let order = route(&router, &plan, "c", fresh).await;

            assert_eq!(order, strings(&["b", "d", "c", "a"]), "{fresh}");
            let expected_draws: Vec<u64> = if fresh { vec![4] } else { Vec::new() };
            assert_eq!(*draws.lock().unwrap(), expected_draws, "{fresh}");
            let logged = events_named(&events, "routing.order");
            assert_eq!(logged.len(), 1);
            assert_eq!(logged[0].field("strategy"), "weighted");
            assert_eq!(logged[0].field("order"), "[\"b\",\"d\",\"c\",\"a\"]");
        }
    }

    #[tokio::test]
    async fn least_active_sorts_by_load_ratio_and_keeps_ties_in_configured_order() {
        let cases = [
            (true, false, ["zero", "tie-z", "tie-a", "busy"]),
            (false, true, ["tie-a", "tie-z", "busy", "zero"]),
        ];
        for (fresh, gated, expected) in cases {
            let (_guard, events) = capture_logs();
            let mut plan = strategy_plan(
                &[
                    ("busy", "pi"),
                    ("tie-z", "pi"),
                    ("tie-a", "pi"),
                    ("zero", "codex"),
                ],
                "least-active",
            );
            for (target, capacity) in plan.targets.iter_mut().zip([2, 8, 4, 1]) {
                target.max_concurrency = capacity;
            }
            let counts: HashMap<&str, u64> =
                HashMap::from([("busy", 1), ("tie-z", 2), ("tie-a", 1), ("zero", 0)]);
            let load: LoadReader = Arc::new(move |target| counts[target]);
            let reader = gated.then(|| FakeReader::new(&[("codex", full())]).reader());

            let order = route(&Router::new(reader, Some(load)), &plan, "tie-a", fresh).await;

            assert_eq!(order, strings(&expected), "{fresh}");
            let logged = events_named(&events, "routing.order");
            assert_eq!(logged.len(), 1);
            assert_eq!(logged[0].field("strategy"), "least-active");
            assert_eq!(logged[0].field("order"), json!(expected).to_string());
        }
    }

    #[tokio::test]
    async fn least_active_keeps_configured_order_without_a_load_reader() {
        let sets: [&[(&str, &str)]; 2] = [&[("z", "pi"), ("a", "pi")], &[("z", "pi")]];
        for targets in sets {
            let plan = strategy_plan(targets, "least-active");

            let order = route(&Router::new(None, None), &plan, "", true).await;

            assert_eq!(order, plan.selection.targets);
        }
    }
}
