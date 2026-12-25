//! The runner package. It ports `server/src/refract/runner/__init__.py`, an empty package marker, and holds the
//! worker process, driver adapter, and token modules that Phase 9 ports.

/// Skip the calling test, with a message, when no Python interpreter can run the fake CLIs.
#[cfg(test)]
macro_rules! require_python {
    () => {
        if $crate::runner::test_support::python().is_none() {
            eprintln!(
                "skipped: no Python interpreter for the fake CLIs; set REFRACT_TEST_PYTHON or create server/.venv"
            );
            return;
        }
    };
}

pub mod agy_catalog;
pub mod attempts;
pub mod drivers;
pub mod instructions;
pub mod invocation;
pub mod jobs;
pub mod notify;
pub mod outcomes;
pub mod planning;
pub mod processes;
pub mod projects;
pub mod recovery;
pub mod replay;
pub mod routing;
pub mod session_scope;
pub mod stored_plan;
pub mod submission;
pub mod targets;
pub mod tokens;
pub mod workspaces;

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use refract_agent_cli::transport::CancelToken;

use crate::config::Config;
use crate::config::catalog::Catalog;
use crate::models::ApiError;
use crate::runner::attempts::{AskRegistry, EnvResolver, TargetExecutor};
use crate::runner::drivers::Drivers;
use crate::runner::jobs::{
    HandoffWriter, JobOutcome, JobRunner, StartedCallback, TerminalCallback, WorkspaceProvider,
};
use crate::runner::notify::JobNotifier;
use crate::runner::routing::QuotaReader;
use crate::runner::submission::Admission;
use crate::store::{Database, StoreError};

/// The optional parts of a `RunnerContext`.
#[derive(Default)]
pub struct RunnerOptions {
    pub ask_registry: Option<Arc<dyn AskRegistry>>,
    pub quota_reader: Option<QuotaReader>,
    pub environment_resolver: Option<EnvResolver>,
    pub notifier: Option<Arc<dyn JobNotifier>>,
    pub on_terminal: Option<TerminalCallback>,
    pub on_started: Option<StartedCallback>,
    pub workspaces: Option<Arc<dyn WorkspaceProvider>>,
    pub handoffs: Option<Arc<dyn HandoffWriter>>,
}

/// What the job execution needs: admission, the target executor, and the job runner. The scheduler of a later
/// phase owns one context.
pub struct RunnerContext {
    pub database: Arc<Database>,
    pub executor: Arc<TargetExecutor>,
    pub admission: Admission,
    pub runner: JobRunner,
    pub is_closing: Arc<AtomicBool>,
}

impl RunnerContext {
    pub fn new(
        config: Config,
        database: Arc<Database>,
        drivers: Arc<dyn Drivers>,
        options: RunnerOptions,
    ) -> Self {
        let config = Arc::new(config);
        let is_closing = Arc::new(AtomicBool::new(false));
        let executor = TargetExecutor::new(
            config.clone(),
            database.clone(),
            drivers,
            options.ask_registry,
            options.quota_reader,
            options.environment_resolver,
        );
        let catalogs = Arc::new(std::sync::Mutex::new(Catalog::new(
            (*config).clone(),
            |_| {},
        )));
        let admission = Admission::new(
            database.clone(),
            catalogs,
            Arc::new(tokio::sync::Mutex::new(())),
            is_closing.clone(),
        );
        let mut runner = JobRunner::new(database.clone(), executor.clone(), is_closing.clone());
        if let Some(notifier) = options.notifier {
            runner.notifier = notifier;
        }
        runner.on_terminal = options.on_terminal;
        runner.on_started = options.on_started;
        runner.workspaces = options.workspaces;
        runner.handoffs = options.handoffs;
        Self {
            database,
            executor,
            admission,
            runner,
            is_closing,
        }
    }
}

/// Run one queued job to its terminal state, without a cancel signal.
pub async fn run_job(ctx: &RunnerContext, job_id: &str) -> JobOutcome {
    ctx.runner.run(job_id, &CancelToken::new()).await
}

/// Run one queued job with a cancel signal.
pub async fn run_job_with(ctx: &RunnerContext, job_id: &str, cancel: &CancelToken) -> JobOutcome {
    ctx.runner.run(job_id, cancel).await
}

/// The API error of a store error. An `OrchestrationError` keeps its code. Any other error is an internal error.
pub fn api_error(error: StoreError) -> ApiError {
    match error.api_error() {
        Some(api) => api.clone(),
        None => ApiError::internal(error.to_string()),
    }
}

/// The days from 1970-01-01 to a civil date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let shifted_month = (month + 9) % 12;
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The microseconds since the Unix epoch of an ISO 8601 text, like Python `datetime.fromisoformat`. A time without
/// an offset counts as UTC. `None` when the text does not parse.
pub(crate) fn parse_iso_micros(text: &str) -> Option<i128> {
    let text = text.trim();
    let bytes = text.as_bytes();
    let number = |start: usize, len: usize| -> Option<i64> {
        let part = text.get(start..start + len)?;
        part.bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| part.parse().ok())?
    };
    if bytes.len() < 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let (year, month, day) = (number(0, 4)?, number(5, 2)?, number(8, 2)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || year < 1 {
        return None;
    }
    let mut seconds_of_day = 0i64;
    let mut micros = 0i64;
    let mut offset_seconds = 0i64;
    if bytes.len() > 10 {
        if !matches!(bytes[10], b'T' | b't' | b' ') {
            return None;
        }
        let hour = number(11, 2)?;
        if bytes.get(13) != Some(&b':') {
            return None;
        }
        let minute = number(14, 2)?;
        let mut index = 16;
        let mut second = 0;
        if bytes.get(index) == Some(&b':') {
            second = number(index + 1, 2)?;
            index += 3;
            if matches!(bytes.get(index), Some(b'.' | b',')) {
                let digits = text[index + 1..]
                    .bytes()
                    .take_while(u8::is_ascii_digit)
                    .count();
                if digits == 0 {
                    return None;
                }
                let fraction: String = text[index + 1..index + 1 + digits]
                    .chars()
                    .chain(std::iter::repeat('0'))
                    .take(6)
                    .collect();
                micros = fraction.parse().ok()?;
                index += 1 + digits;
            }
        }
        if hour > 23 || minute > 59 || second > 59 {
            return None;
        }
        seconds_of_day = hour * 3600 + minute * 60 + second;
        match &text[index..] {
            "" => {}
            "Z" | "z" => {}
            zone if zone.starts_with('+') || zone.starts_with('-') => {
                let sign = if zone.starts_with('-') { -1 } else { 1 };
                let digits: String = zone[1..].chars().filter(|c| *c != ':').collect();
                if !digits.bytes().all(|byte| byte.is_ascii_digit())
                    || ![2, 4, 6].contains(&digits.len())
                {
                    return None;
                }
                let part = |from: usize| {
                    digits
                        .get(from..from + 2)
                        .and_then(|value| value.parse::<i64>().ok())
                        .unwrap_or(0)
                };
                offset_seconds = sign * (part(0) * 3600 + part(2) * 60 + part(4));
            }
            _ => return None,
        }
    }
    let seconds = days_from_civil(year, month, day) * 86_400 + seconds_of_day - offset_seconds;
    Some(i128::from(seconds) * 1_000_000 + i128::from(micros))
}

/// The current time in microseconds since the Unix epoch.
pub(crate) fn now_micros() -> i128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_micros() as i128)
}

/// Helpers that the runner tests share.
#[cfg(test)]
pub(crate) mod test_support {
    use std::path::{Path, PathBuf};
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};

    use serde_json::{Value, json};

    /// One event that `capture_logs` saw: its level and its fields. The message is the field `message`.
    #[derive(Clone, Debug)]
    pub(crate) struct Captured {
        pub level: tracing::Level,
        pub fields: std::collections::BTreeMap<String, String>,
    }

    impl Captured {
        pub(crate) fn field(&self, name: &str) -> &str {
            self.fields.get(name).map_or("", String::as_str)
        }
    }

    struct Collect(std::sync::Arc<std::sync::Mutex<Vec<Captured>>>);

    struct FieldMap<'a>(&'a mut std::collections::BTreeMap<String, String>);

    impl tracing::field::Visit for FieldMap<'_> {
        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            self.0.insert(field.name().to_owned(), value.to_owned());
        }

        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0.insert(field.name().to_owned(), format!("{value:?}"));
        }
    }

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Collect {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _context: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let mut fields = std::collections::BTreeMap::new();
            event.record(&mut FieldMap(&mut fields));
            self.0.lock().unwrap().push(Captured {
                level: *event.metadata().level(),
                fields,
            });
        }
    }

    /// Record every tracing event of the calling thread until the guard drops. Use it in a test on the
    /// current-thread runtime, so that spawned tasks log on the same thread.
    pub(crate) fn capture_logs() -> (
        CaptureGuard,
        std::sync::Arc<std::sync::Mutex<Vec<Captured>>>,
    ) {
        use tracing_subscriber::layer::SubscriberExt;
        static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
        // With one registered dispatcher only, tracing computes the interest of a new callsite from the
        // dispatcher of the calling thread. A test thread without a subscriber would then switch the callsite
        // off for the capturing thread. Two process-wide dispatchers keep the full list in use.
        static ANCHORS: std::sync::OnceLock<[tracing::Dispatch; 2]> = std::sync::OnceLock::new();
        ANCHORS.get_or_init(|| {
            [
                tracing::Dispatch::new(tracing_subscriber::registry()),
                tracing::Dispatch::new(tracing_subscriber::registry()),
            ]
        });
        let serial = ONE_AT_A_TIME
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::registry().with(Collect(events.clone()));
        let guard = tracing::subscriber::set_default(subscriber);
        // Another test thread may have hit a callsite before this subscriber existed. Its cached interest
        // would hide the event from this subscriber.
        tracing::callsite::rebuild_interest_cache();
        (
            CaptureGuard {
                _guard: guard,
                _serial: serial,
            },
            events,
        )
    }

    /// Keeps the capture subscriber and the lock that orders the capture tests.
    pub(crate) struct CaptureGuard {
        _guard: tracing::subscriber::DefaultGuard,
        _serial: std::sync::MutexGuard<'static, ()>,
    }

    /// The captured events with the field `event` equal to `name`.
    pub(crate) fn events_named(
        events: &std::sync::Arc<std::sync::Mutex<Vec<Captured>>>,
        name: &str,
    ) -> Vec<Captured> {
        events
            .lock()
            .unwrap()
            .iter()
            .filter(|captured| captured.field("event") == name)
            .cloned()
            .collect()
    }

    /// The Python interpreter for the fake CLIs, or `None` when none works.
    ///
    /// The order is `REFRACT_TEST_PYTHON`, `python3` and `python` on `PATH`, and then the interpreter of
    /// `server/.venv`. Each candidate must run and report its own path. On Windows a Store alias or a
    /// launcher stub starts the real interpreter as a child, so the reported path replaces the candidate.
    pub(crate) fn python() -> Option<&'static str> {
        static PYTHON: OnceLock<Option<String>> = OnceLock::new();
        PYTHON
            .get_or_init(|| {
                let mut candidates = Vec::new();
                if let Ok(configured) = std::env::var("REFRACT_TEST_PYTHON") {
                    candidates.push(configured);
                }
                let path = refract_agent_cli::platform::process_path();
                for name in ["python3", "python"] {
                    if let Some(found) = refract_agent_cli::platform::which(name, &path) {
                        candidates.push(found.to_string_lossy().into_owned());
                    }
                }
                let venv = repository_root().join("server").join(".venv");
                for relative in ["Scripts/python.exe", "bin/python"] {
                    let candidate = venv.join(relative);
                    if candidate.is_file() {
                        candidates.push(candidate.to_string_lossy().into_owned());
                    }
                }
                candidates.into_iter().find_map(|candidate| {
                    let output = std::process::Command::new(&candidate)
                        .args(["-c", "import sys; print(sys.executable)"])
                        .output()
                        .ok()
                        .filter(|output| output.status.success())?;
                    let reported = String::from_utf8_lossy(&output.stdout).trim().to_string();
                    Some(if Path::new(&reported).is_file() {
                        reported
                    } else {
                        candidate
                    })
                })
            })
            .as_deref()
    }

    /// The root of the repository.
    pub(crate) fn repository_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
    }

    /// The folder of the fake CLI scripts that the Python tests use.
    pub(crate) fn fake_cli_dir() -> PathBuf {
        repository_root().join("server/tests/fixtures/fake_cli")
    }

    /// The path of one fake CLI script, for example `fake_cli` or `grandchild`.
    pub(crate) fn fake_cli(name: &str) -> PathBuf {
        fake_cli_dir().join(format!("{name}.py"))
    }

    /// Install a launcher that runs `python script args...` plus the caller arguments and sets
    /// `FAKE_CLI_NAME`. On Windows it is an npm-style `.cmd` and `.ps1` pair, so the tests run
    /// through `prepare_command`. It ports `server/tests/launchers.py`.
    pub(crate) fn install_launcher(
        bin_dir: &Path,
        name: &str,
        script: &Path,
        args: &[String],
    ) -> PathBuf {
        let python = python().expect("a Python interpreter");
        let mut tokens = vec![python.to_string(), script.to_string_lossy().into_owned()];
        tokens.extend(args.iter().cloned());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let fixed: Vec<String> = tokens
                .iter()
                .map(|token| format!("'{}'", token.replace('\'', "'\\''")))
                .collect();
            let launcher = bin_dir.join(name);
            std::fs::write(
                &launcher,
                format!(
                    "#!/bin/sh\nFAKE_CLI_NAME='{name}' exec {} \"$@\"\n",
                    fixed.join(" ")
                ),
            )
            .unwrap();
            std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755)).unwrap();
            launcher
        }
        #[cfg(not(unix))]
        {
            fn ps_literal(token: &str) -> String {
                format!("'{}'", token.replace('\'', "''"))
            }
            let fixed: Vec<String> = tokens.iter().map(|token| ps_literal(token)).collect();
            std::fs::write(
                bin_dir.join(format!("{name}.ps1")),
                format!(
                    "$env:FAKE_CLI_NAME = {}\n& {} @args\nexit $LASTEXITCODE\n",
                    ps_literal(name),
                    fixed.join(" ")
                ),
            )
            .unwrap();
            let batch: Vec<String> = tokens.iter().map(|token| format!("\"{token}\"")).collect();
            let launcher = bin_dir.join(format!("{name}.cmd"));
            std::fs::write(
                &launcher,
                format!(
                    "@set \"FAKE_CLI_NAME={name}\"\r\n@{} %*\r\n",
                    batch.join(" ")
                ),
            )
            .unwrap();
            launcher
        }
    }

    /// Install the fake backend CLI `name` in a new folder under `dir`, and return that folder.
    ///
    /// `settings` holds the keys of `fake_cli.py` (for example `lines`, `exit_code`, `sleep_s`, `record`, and
    /// `log_text`). It ports `stub_cli` of `server/tests/cli_stub.py`. A request that sets `PATH` to the
    /// returned folder resolves `name` to the fake.
    pub(crate) fn stub_cli(dir: &Path, name: &str, settings: Value) -> PathBuf {
        let bin_dir = dir.join(format!("fake-{name}-bin"));
        std::fs::create_dir_all(&bin_dir).unwrap();
        let mut payload =
            json!({"name": name, "lines": [], "raw_hex": [], "exit_code": 0, "sleep_s": 0.0});
        if let (Some(base), Value::Object(extra)) = (payload.as_object_mut(), settings) {
            base.extend(extra);
        }
        let config = dir.join(format!("fake-{name}.json"));
        std::fs::write(&config, payload.to_string()).unwrap();
        install_launcher(
            &bin_dir,
            name,
            &fake_cli("fake_cli"),
            &[config.to_string_lossy().into_owned()],
        );
        bin_dir
    }

    /// True while the process exists. A zombie counts as gone.
    pub(crate) fn process_alive(pid: u32) -> bool {
        #[cfg(unix)]
        {
            let output = std::process::Command::new("ps")
                .args(["-o", "stat=", "-p", &pid.to_string()])
                .output()
                .unwrap();
            let state = String::from_utf8_lossy(&output.stdout).trim().to_string();
            !state.is_empty() && !state.starts_with('Z')
        }
        #[cfg(windows)]
        {
            let output = std::process::Command::new("tasklist")
                .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
                .output()
                .unwrap();
            String::from_utf8_lossy(&output.stdout).contains(&format!("\",\"{pid}\","))
        }
    }

    /// Poll until `check` is true or `limit` passes. Return the last value of `check`.
    pub(crate) fn wait_until(limit: Duration, mut check: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + limit;
        loop {
            if check() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}
