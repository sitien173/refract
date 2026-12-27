//! The daemon entry: `serve` starts the runtime, mounts the MCP router, publishes `daemon.json`, and stops on a
//! signal. The second half is the per-user service installer.

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;

use crate::api::http::common::{DashboardOptions, DashboardState, MAX_CSRF_DRAIN_BYTES};
use crate::api::http::routes::dashboard_router;
use crate::api::mcp::app::{
    McpAuth, RefractServer, connect_host, is_loopback_bind, is_loopback_request, new_token,
    remove_daemon_file, router_for, write_daemon_file,
};
use crate::config::{Config, refract_home};
use crate::daemon_control::poll_until;
use crate::host_tokens::FileHostTokens;
use crate::models::{ApiError, ErrorCode};
use crate::notifications::Desktop;
use crate::quotas::QuotaMonitor;
use crate::runtime::{Runtime, RuntimeOptions};
use crate::telegram::relay::relay_factory;
use crate::updater::ReleaseUpdates;

fn startup_error(message: impl Into<String>) -> ApiError {
    ApiError::new(ErrorCode::InternalError, message)
}

/// The routes of the daemon: the dashboard routes and the MCP mount. The dashboard state has no stop token, so the
/// shutdown route answers 401. `serve_until` builds the state with the tokens.
pub fn daemon_router(runtime: Arc<Runtime>, auth: McpAuth, loopback_bind: bool) -> Router {
    let state = DashboardState::new(DashboardOptions {
        runtime: Some(runtime.clone()),
        remote_access: auth.remote_access,
        login_token: if auth.remote_access {
            auth.token.clone()
        } else {
            String::new()
        },
        ..DashboardOptions::default()
    });
    daemon_router_with(runtime, auth, loopback_bind, state)
}

/// The routes of the daemon with the given dashboard state.
pub fn daemon_router_with(
    runtime: Arc<Runtime>,
    auth: McpAuth,
    loopback_bind: bool,
    dashboard: DashboardState,
) -> Router {
    let remote_access = auth.remote_access;
    dashboard_router(dashboard)
        .merge(router_for(RefractServer::new(runtime), auth, loopback_bind))
        .layer(axum::middleware::from_fn_with_state(
            remote_access,
            forwarded_client,
        ))
        // The last layer runs first, so the body is read before a refusal.
        .layer(axum::middleware::from_fn(read_body_first))
}

/// The largest declared body that is read before the route runs. It is above the limit of each route.
const BUFFERED_BODY: usize = 1024 * 1024;

/// How long a body may pause, after the bytes that a refusing route drains, before the route runs without the rest.
const BODY_PAUSE: Duration = Duration::from_millis(500);

/// Read a body of a declared size before the route runs, so a route that refuses the request does not close the
/// connection while the client still sends. uvicorn drains such a body; hyper resets the connection instead.
async fn read_body_first(request: Request, next: Next) -> Response {
    let declared = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok()?.parse::<usize>().ok());
    if !declared.is_some_and(|length| length <= BUFFERED_BODY) {
        return next.run(request).await;
    }
    let (parts, body) = request.into_parts();
    let mut rest = body.into_data_stream();
    let mut read = Vec::new();
    loop {
        let chunk = if read.len() < MAX_CSRF_DRAIN_BYTES {
            rest.next().await
        } else {
            match tokio::time::timeout(BODY_PAUSE, rest.next()).await {
                Ok(chunk) => chunk,
                // The client waits for the reply, so the route decides what else it reads.
                Err(_) => {
                    let start = futures_util::stream::iter([Ok(axum::body::Bytes::from(read))]);
                    let body = Body::from_stream(start.chain(rest));
                    return next.run(Request::from_parts(parts, body)).await;
                }
            }
        };
        match chunk {
            Some(Ok(chunk)) => read.extend_from_slice(&chunk),
            Some(Err(_)) => return StatusCode::BAD_REQUEST.into_response(),
            None => break,
        }
    }
    next.run(Request::from_parts(parts, Body::from(read))).await
}

/// A reverse proxy on this host connects from loopback, so a proxied client looks local. A request that looks local but
/// carries `X-Forwarded-For` loses that trust: it needs what a client that is not loopback needs. The value is never
/// read, because any client can send it, so the header can only take access away.
async fn forwarded_client(
    State(remote_access): State<bool>,
    mut request: Request,
    next: Next,
) -> Response {
    if is_loopback_request(&request) && request.headers().contains_key("x-forwarded-for") {
        if !remote_access {
            return StatusCode::FORBIDDEN.into_response();
        }
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([0, 0, 0, 0], 0))));
    }
    next.run(request).await
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = terminate.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

/// The refusal text when `host` is not loopback and the config does not set `remote_access`.
pub fn bind_refusal(remote_access: bool, host: &str) -> Option<String> {
    (!remote_access && !is_loopback_bind(host)).then(|| {
        format!(
            "Refusing to bind host {}: a host that is not loopback needs [daemon].remote_access = true in config.toml.",
            refract_agent_cli::args::py_repr(host)
        )
    })
}

/// The line that the Python daemon (uvicorn) logs when it cannot bind, for example while another daemon runs.
fn bind_error(address: SocketAddr, error: &std::io::Error) -> String {
    let code = error.raw_os_error().unwrap_or_default();
    let shown = error.to_string();
    let text = shown
        .strip_suffix(&format!(" (os error {code})"))
        .unwrap_or(&shown)
        .trim_end()
        .trim_end_matches('.')
        .to_lowercase();
    let winerror = if cfg!(windows) {
        format!("[winerror {code}] ")
    } else {
        String::new()
    };
    let tail = if address.is_ipv6() { ", 0, 0" } else { "" };
    format!(
        "[Errno {code}] error while attempting to bind on address ('{}', {}{tail}): {winerror}{text}",
        address.ip(),
        address.port()
    )
}

/// Run the daemon on `host` and `port` until a signal arrives. Only the Telegram client keeps `telegram_token`.
pub async fn serve(
    config: Config,
    host: IpAddr,
    port: u16,
    telegram_token: Option<String>,
) -> Result<(), ApiError> {
    serve_until(config, host, port, telegram_token, shutdown_signal()).await
}

/// Run the daemon on `host` and `port` until `shutdown` completes.
pub async fn serve_until(
    config: Config,
    host: IpAddr,
    port: u16,
    telegram_token: Option<String>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), ApiError> {
    let home = config.home.clone();
    let mcp_auth = config.mcp_auth;
    let remote_access = config.remote_access;
    if let Some(message) = bind_refusal(remote_access, &host.to_string()) {
        return Err(startup_error(message));
    }
    let auth = McpAuth::load(mcp_auth, remote_access, &home)
        .map_err(|error| startup_error(format!("The MCP token file is not usable: {error}")))?;
    let listener = tokio::net::TcpListener::bind(SocketAddr::new(host, port))
        .await
        .map_err(|error| startup_error(bind_error(SocketAddr::new(host, port), &error)))?;
    let quotas = Arc::new(QuotaMonitor::new(config.quota_poll_interval_s as f64));
    let user_id = config
        .telegram_user_id
        .and_then(|user_id| i64::try_from(user_id).ok());
    let relay = relay_factory(telegram_token.as_deref(), user_id).map_err(startup_error)?;
    drop(telegram_token);
    let (reader, reloaded) = (quotas.clone(), quotas.clone());
    let options = RuntimeOptions {
        host_tokens: Some(Arc::new(FileHostTokens)),
        desktop: Some(Arc::new(Desktop)),
        session_ask_notifier: Some(Arc::new(Desktop)),
        quota_reader: Some(Arc::new(move |provider| reader.read_entry(provider, false))),
        relay,
        update_source: Some(Arc::new(ReleaseUpdates)),
        on_reload: Some(Arc::new(move |config| {
            reloaded.set_ttl_s(config.quota_poll_interval_s as f64);
        })),
        ..RuntimeOptions::default()
    };
    let runtime = Runtime::start_with(config, home.clone(), options).await?;
    let loopback_bind = is_loopback_bind(&host.to_string());
    let bound_port = listener.local_addr().map_or(port, |address| address.port());
    let ask_token = new_token();
    let daemon_file = home.join("daemon.json");
    let token = write_daemon_file(
        &daemon_file,
        &connect_host(&host.to_string()),
        bound_port,
        mcp_auth.then_some(auth.token.as_str()),
        Some(&ask_token),
    );
    // The stop command and the shutdown signal both end the server. Either one first closes the runtime to new work,
    // which ends the event streams that would otherwise hold the graceful shutdown open.
    let exit = Arc::new(tokio::sync::Notify::new());
    let request_exit: Arc<dyn Fn() + Send + Sync> = {
        let exit = exit.clone();
        Arc::new(move || exit.notify_one())
    };
    let dashboard = DashboardState::new(DashboardOptions {
        runtime: Some(runtime.clone()),
        remote_access,
        login_token: if remote_access {
            auth.token.clone()
        } else {
            String::new()
        },
        shutdown_token: token.clone(),
        ask_token: if token.is_empty() {
            String::new()
        } else {
            ask_token
        },
        request_exit: Some(request_exit),
        quotas: Some(quotas),
        updates: Some(Arc::new(ReleaseUpdates)),
    });
    dashboard.start_repo_refresher();
    let router = daemon_router_with(runtime.clone(), auth, loopback_bind, dashboard.clone());
    tracing::info!(event = "daemon.listening", host = %host, port = bound_port, "Refract daemon listening");
    let stop = {
        let runtime = runtime.clone();
        async move {
            tokio::select! {
                () = shutdown => {}
                () = exit.notified() => {}
            }
            let _ = runtime.shutdown_if_idle(true).await;
        }
    };
    let served = axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(stop)
    .await;
    dashboard.stop_repo_refresher();
    if !token.is_empty() {
        remove_daemon_file(&daemon_file, &token);
    }
    runtime.shutdown().await;
    served.map_err(|error| startup_error(format!("The daemon stopped: {error}")))
}

// The per-user service installer: a systemd user unit on Linux, a launchd agent on macOS, and a value under the
// HKCU Run registry key on Windows. Each runs `refract serve` as the current user. A service manager does not read
// the shell profile that puts worker CLIs on PATH, so the unit and the agent keep PATH and REFRACT_HOME of the
// install shell.

pub const UNIT_NAME: &str = "refract.service";
pub const LAUNCHD_LABEL: &str = "dev.refract.daemon";
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "Refract";
pub const SERVICE_LOG: &str = "service.log";
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const PASSED_ENV: [&str; 2] = ["PATH", "REFRACT_HOME"];
const ERROR_TAIL: usize = 400;

/// The platform has no supported service manager, or a manager command failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceError(pub String);

impl std::fmt::Display for ServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ServiceError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Command {
    pub argv: Vec<String>,
    pub check: bool,
}

fn command(argv: &[&str], check: bool) -> Command {
    Command {
        argv: argv.iter().map(|part| (*part).to_owned()).collect(),
        check,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Manager {
    Systemd,
    Launchd,
    Registry,
}

impl Manager {
    pub fn name(self) -> &'static str {
        match self {
            Manager::Systemd => "systemd",
            Manager::Launchd => "launchd",
            Manager::Registry => "registry",
        }
    }
}

/// Where the service definition goes, what it holds, and the manager commands around it. `register` runs after the
/// definition is written, `unregister` before it is removed, and `cleanup` after it is removed. For the registry,
/// `content` is the Run command line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceSpec {
    pub manager: Manager,
    pub location: String,
    pub content: String,
    pub register: Vec<Command>,
    pub unregister: Vec<Command>,
    pub cleanup: Vec<Command>,
}

/// The parts of a service definition that come from this machine.
#[derive(Clone, Debug)]
pub struct SpecInput {
    /// `win32`, `darwin`, or `linux`, as Python `sys.platform` names them.
    pub system: String,
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
    pub user_home: PathBuf,
    pub state_home: PathBuf,
    pub config_home: Option<PathBuf>,
    pub uid: u32,
}

pub fn platform_name() -> &'static str {
    match std::env::consts::OS {
        "windows" => "win32",
        "macos" => "darwin",
        other => other,
    }
}

fn current_uid() -> u32 {
    #[cfg(unix)]
    {
        rustix::process::getuid().as_raw()
    }
    #[cfg(not(unix))]
    {
        0
    }
}

/// The service command. On Windows, `--background` starts the daemon under a hidden console.
pub fn serve_argv(executable: &str, system: &str) -> Vec<String> {
    let mut argv = vec![executable.to_owned(), "serve".to_owned()];
    if system == "win32" {
        argv.push("--background".to_owned());
    }
    argv
}

pub fn service_env(env: impl Fn(&str) -> Option<String>) -> Vec<(String, String)> {
    PASSED_ENV
        .iter()
        .filter_map(|name| {
            let value = env(name).filter(|value| !value.is_empty())?;
            Some(((*name).to_owned(), value))
        })
        .collect()
}

impl SpecInput {
    /// The values of this process.
    pub fn current() -> Result<SpecInput, ServiceError> {
        let system = platform_name();
        let executable = std::env::current_exe()
            .map_err(|error| ServiceError(format!("Cannot find the refract binary: {error}")))?;
        let user_home = std::env::home_dir().unwrap_or_default();
        let config_home = std::env::var("XDG_CONFIG_HOME")
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        Ok(SpecInput {
            system: system.to_owned(),
            argv: serve_argv(&executable.to_string_lossy(), system),
            env: service_env(|name| std::env::var(name).ok()),
            user_home,
            state_home: refract_home(),
            config_home,
            uid: current_uid(),
        })
    }
}

/// Quote arguments as the Microsoft C runtime reads them, like Python `subprocess.list2cmdline`.
pub fn list2cmdline(argv: &[String]) -> String {
    let mut line = String::new();
    for argument in argv {
        if !line.is_empty() {
            line.push(' ');
        }
        let quote = argument.is_empty() || argument.contains([' ', '\t']);
        if quote {
            line.push('"');
        }
        let mut backslashes = 0;
        for character in argument.chars() {
            match character {
                '\\' => backslashes += 1,
                '"' => {
                    line.push_str(&"\\".repeat(backslashes * 2 + 1));
                    line.push('"');
                    backslashes = 0;
                }
                other => {
                    line.push_str(&"\\".repeat(backslashes));
                    line.push(other);
                    backslashes = 0;
                }
            }
        }
        line.push_str(&"\\".repeat(if quote { backslashes * 2 } else { backslashes }));
        if quote {
            line.push('"');
        }
    }
    line
}

/// The service definition for this platform, or an error when none is supported.
pub fn build_spec(input: &SpecInput) -> Result<ServiceSpec, ServiceError> {
    match input.system.as_str() {
        "win32" => Ok(ServiceSpec {
            manager: Manager::Registry,
            location: format!("HKCU\\{RUN_KEY}\\{RUN_VALUE}"),
            content: list2cmdline(&input.argv),
            register: Vec::new(),
            unregister: Vec::new(),
            cleanup: Vec::new(),
        }),
        "darwin" => Ok(launchd_spec(input)),
        system if system.starts_with("linux") => {
            let config_home = input
                .config_home
                .clone()
                .unwrap_or_else(|| input.user_home.join(".config"));
            Ok(systemd_spec(&input.argv, &input.env, &config_home))
        }
        system => Err(ServiceError(format!(
            "Refract has no service support for platform {}.",
            refract_agent_cli::args::py_repr(system)
        ))),
    }
}

fn systemd_quote(value: &str, exec_line: bool) -> String {
    let mut escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    if exec_line {
        escaped = escaped.replace('$', "$$");
    }
    format!("\"{escaped}\"")
}

fn systemd_spec(argv: &[String], env: &[(String, String)], config_home: &Path) -> ServiceSpec {
    let exec: Vec<String> = argv.iter().map(|part| systemd_quote(part, true)).collect();
    let mut lines = vec![
        "[Unit]".to_owned(),
        "Description=Refract daemon".to_owned(),
        "StartLimitIntervalSec=60".to_owned(),
        "StartLimitBurst=3".to_owned(),
        String::new(),
        "[Service]".to_owned(),
        "Type=simple".to_owned(),
        format!("ExecStart={}", exec.join(" ")),
    ];
    lines.extend(env.iter().map(|(name, value)| {
        format!(
            "Environment={}",
            systemd_quote(&format!("{name}={value}"), false)
        )
    }));
    lines.extend(
        [
            "Restart=on-failure",
            "RestartSec=5",
            "",
            "[Install]",
            "WantedBy=default.target",
            "",
        ]
        .map(str::to_owned),
    );
    let location = config_home.join("systemd").join("user").join(UNIT_NAME);
    let reload = command(&["systemctl", "--user", "daemon-reload"], true);
    ServiceSpec {
        manager: Manager::Systemd,
        location: location.to_string_lossy().into_owned(),
        content: lines.join("\n"),
        register: vec![
            reload.clone(),
            command(&["systemctl", "--user", "enable", UNIT_NAME], true),
        ],
        unregister: vec![command(
            &["systemctl", "--user", "disable", UNIT_NAME],
            true,
        )],
        cleanup: vec![reload],
    }
}

fn xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// The launchd agent, in the XML form that Python `plistlib` writes.
fn launchd_spec(input: &SpecInput) -> ServiceSpec {
    let log = input.state_home.join(SERVICE_LOG);
    let log = xml(&log.to_string_lossy());
    let mut body = String::new();
    if !input.env.is_empty() {
        let mut env = input.env.clone();
        env.sort();
        body.push_str("\t<key>EnvironmentVariables</key>\n\t<dict>\n");
        for (name, value) in env {
            body.push_str(&format!(
                "\t\t<key>{}</key>\n\t\t<string>{}</string>\n",
                xml(&name),
                xml(&value)
            ));
        }
        body.push_str("\t</dict>\n");
    }
    // Restart after a crash, but not after `refract stop`, which exits 0.
    body.push_str("\t<key>KeepAlive</key>\n\t<dict>\n\t\t<key>SuccessfulExit</key>\n\t\t<false/>\n\t</dict>\n");
    body.push_str(&format!(
        "\t<key>Label</key>\n\t<string>{LAUNCHD_LABEL}</string>\n"
    ));
    body.push_str("\t<key>ProgramArguments</key>\n\t<array>\n");
    for part in &input.argv {
        body.push_str(&format!("\t\t<string>{}</string>\n", xml(part)));
    }
    body.push_str("\t</array>\n\t<key>RunAtLoad</key>\n\t<true/>\n");
    for key in ["StandardErrorPath", "StandardOutPath"] {
        body.push_str(&format!("\t<key>{key}</key>\n\t<string>{log}</string>\n"));
    }
    body.push_str("\t<key>ThrottleInterval</key>\n\t<integer>30</integer>\n");
    let content = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n{body}</dict>\n</plist>\n"
    );
    let location = input
        .user_home
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{LAUNCHD_LABEL}.plist"));
    let domain = format!("gui/{}/{LAUNCHD_LABEL}", input.uid);
    // launchd loads every agent in ~/Library/LaunchAgents at login, so register needs no command.
    ServiceSpec {
        manager: Manager::Launchd,
        location: location.to_string_lossy().into_owned(),
        content,
        register: Vec::new(),
        unregister: vec![command(&["launchctl", "bootout", &domain], false)],
        cleanup: Vec::new(),
    }
}

/// The parts of the machine that the installer changes: manager commands and the Run registry value.
pub trait ServiceHost {
    /// Run one manager command: its exit code and its error or output text.
    fn run(&self, argv: &[String]) -> Result<(i32, String), ServiceError>;
    fn registry_read(&self) -> Option<String>;
    fn registry_write(&self, command_line: &str) -> Result<(), ServiceError>;
    fn registry_delete(&self) -> Result<(), ServiceError>;
}

/// The real machine.
pub struct SystemHost;

impl ServiceHost for SystemHost {
    fn run(&self, argv: &[String]) -> Result<(i32, String), ServiceError> {
        let Some((name, args)) = argv.split_first() else {
            return Err(ServiceError("No command to run.".to_owned()));
        };
        let executable =
            refract_agent_cli::platform::which(name, &refract_agent_cli::platform::process_path())
                .ok_or_else(|| ServiceError(format!("{name} is not on PATH.")))?;
        let failed = |error: String| ServiceError(format!("{} failed: {error}", argv.join(" ")));
        let mut child = std::process::Command::new(executable)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| failed(error.to_string()))?;
        let finished = poll_until(COMMAND_TIMEOUT, Duration::from_millis(20), || {
            !matches!(child.try_wait(), Ok(None))
        });
        if !finished {
            let _ = child.kill();
            let _ = child.wait();
            return Err(failed("timed out".to_owned()));
        }
        // A manager command prints a few lines, which the pipes hold until it exits.
        let output = child
            .wait_with_output()
            .map_err(|error| failed(error.to_string()))?;
        let text = if output.stderr.is_empty() {
            output.stdout
        } else {
            output.stderr
        };
        Ok((
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&text).trim().to_owned(),
        ))
    }

    #[cfg(windows)]
    fn registry_read(&self) -> Option<String> {
        winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
            .open_subkey(RUN_KEY)
            .and_then(|key| key.get_value(RUN_VALUE))
            .ok()
    }

    #[cfg(windows)]
    fn registry_write(&self, command_line: &str) -> Result<(), ServiceError> {
        winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
            .create_subkey(RUN_KEY)
            .and_then(|(key, _)| key.set_value(RUN_VALUE, &command_line))
            .map_err(|error| ServiceError(format!("Cannot write the Run registry value: {error}")))
    }

    #[cfg(windows)]
    fn registry_delete(&self) -> Result<(), ServiceError> {
        let removed = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
            .open_subkey_with_flags(RUN_KEY, winreg::enums::KEY_SET_VALUE)
            .and_then(|key| key.delete_value(RUN_VALUE));
        match removed {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(ServiceError(
                format!("Cannot remove the Run registry value: {error}"),
            )),
            _ => Ok(()),
        }
    }

    #[cfg(not(windows))]
    fn registry_read(&self) -> Option<String> {
        None
    }

    #[cfg(not(windows))]
    fn registry_write(&self, _command_line: &str) -> Result<(), ServiceError> {
        Err(ServiceError(
            "The Run registry key exists only on Windows.".to_owned(),
        ))
    }

    #[cfg(not(windows))]
    fn registry_delete(&self) -> Result<(), ServiceError> {
        Ok(())
    }
}

fn run_all(commands: &[Command], host: &dyn ServiceHost) -> Result<(), ServiceError> {
    for command in commands {
        let (code, text) = host.run(&command.argv)?;
        if code != 0 && command.check {
            let skip = text.chars().count().saturating_sub(ERROR_TAIL);
            let tail: String = text.chars().skip(skip).collect();
            let detail = if tail.is_empty() {
                tail
            } else {
                format!(": {tail}")
            };
            return Err(ServiceError(format!(
                "{} exited with {code}{detail}",
                command.argv.join(" ")
            )));
        }
    }
    Ok(())
}

/// The definition that is installed now, or None.
pub fn installed_content(spec: &ServiceSpec, host: &dyn ServiceHost) -> Option<String> {
    if spec.manager == Manager::Registry {
        return host.registry_read();
    }
    std::fs::read_to_string(&spec.location).ok()
}

/// Write the definition and register it for login. It removes the definition again when registration fails.
pub fn install(spec: &ServiceSpec, host: &dyn ServiceHost) -> Result<(), ServiceError> {
    if spec.manager == Manager::Registry {
        return host.registry_write(&spec.content);
    }
    let path = Path::new(&spec.location);
    let write = || {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, &spec.content)
    };
    write().map_err(|error| ServiceError(format!("Cannot write {}: {error}", spec.location)))?;
    run_all(&spec.register, host).inspect_err(|_| {
        let _ = std::fs::remove_file(path);
    })
}

pub fn uninstall(spec: &ServiceSpec, host: &dyn ServiceHost) -> Result<(), ServiceError> {
    if spec.manager == Manager::Registry {
        return host.registry_delete();
    }
    run_all(&spec.unregister, host)?;
    match std::fs::remove_file(&spec.location) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(ServiceError(format!(
                "Cannot remove {}: {error}",
                spec.location
            )));
        }
        _ => {}
    }
    run_all(&spec.cleanup, host)
}

/// Start the daemon through its service manager. False when no manager owns the daemon. Call it only while the daemon
/// is stopped. On macOS it reloads the agent first, so a changed definition takes effect.
pub fn start_spec(
    spec: &ServiceSpec,
    host: &dyn ServiceHost,
    uid: u32,
) -> Result<bool, ServiceError> {
    if spec.manager == Manager::Registry || installed_content(spec, host).is_none() {
        return Ok(false);
    }
    if spec.manager == Manager::Systemd {
        run_all(
            &[command(&["systemctl", "--user", "start", UNIT_NAME], true)],
            host,
        )?;
        return Ok(true);
    }
    let domain = format!("gui/{uid}");
    run_all(
        &[
            command(
                &["launchctl", "bootout", &format!("{domain}/{LAUNCHD_LABEL}")],
                false,
            ),
            command(&["launchctl", "bootstrap", &domain, &spec.location], true),
        ],
        host,
    )?;
    Ok(true)
}

/// `start_spec` for the service of this machine.
pub fn start_installed() -> Result<bool, ServiceError> {
    let Ok(input) = SpecInput::current() else {
        return Ok(false);
    };
    match build_spec(&input) {
        Ok(spec) => start_spec(&spec, &SystemHost, input.uid),
        Err(_) => Ok(false),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Install,
    Uninstall,
    Status,
}

/// What the service command needs from the CLI.
pub struct Control<'a> {
    pub out: &'a mut dyn FnMut(&str),
    pub daemon_running: &'a dyn Fn() -> bool,
    pub start: Start<'a>,
    pub stop: Stop<'a>,
}

/// Start the daemon, and write progress to the given output.
pub type Start<'a> = &'a mut dyn FnMut(&mut dyn FnMut(&str)) -> bool;
/// Stop the daemon, forced or not, and write progress to the given output.
pub type Stop<'a> = &'a mut dyn FnMut(bool, &mut dyn FnMut(&str)) -> bool;

/// Run `refract service install|uninstall|status` and return the exit code.
pub fn run_service(
    action: Action,
    dry_run: bool,
    force: bool,
    spec: &ServiceSpec,
    host: &dyn ServiceHost,
    control: Control<'_>,
) -> u8 {
    let Control {
        out,
        daemon_running,
        start,
        stop,
    } = control;
    let installed = installed_content(spec, host);
    if action == Action::Status {
        out(&format!("Manager: {}", spec.manager.name()));
        out(&format!("Location: {}", spec.location));
        let Some(content) = installed else {
            out("Installed: no");
            return 1;
        };
        // The text read drops no line ends, so a definition that matches is equal.
        out(if content == spec.content {
            "Installed: yes"
        } else {
            "Installed: yes, with a different definition"
        });
        return 0;
    }
    if dry_run {
        let installing = action == Action::Install;
        let verb = if installing { "install" } else { "uninstall" };
        out(&format!(
            "Would {verb} the {} service at {}.",
            spec.manager.name(),
            spec.location
        ));
        if installing {
            out(spec.content.trim_end_matches('\n'));
        }
        let commands: Vec<&Command> = if installing {
            spec.register.iter().collect()
        } else {
            spec.unregister.iter().chain(&spec.cleanup).collect()
        };
        for command in commands {
            out(&format!("$ {}", list2cmdline(&command.argv)));
        }
        return 0;
    }
    if action == Action::Install {
        if let Err(error) = install(spec, host) {
            out(&format!("Failed: {error}"));
            return 1;
        }
        tracing::info!(
            event = "service.installed",
            manager = spec.manager.name(),
            "Installed service"
        );
        out(&format!(
            "Installed the Refract service at {}. It starts the daemon at login.",
            spec.location
        ));
        if spec.manager == Manager::Registry
            && std::env::var_os("REFRACT_HOME").is_some_and(|value| !value.is_empty())
        {
            out(
                "The Windows service reads the user environment. Set REFRACT_HOME there with setx.",
            );
        }
        if daemon_running() {
            out(
                "The daemon already runs outside the service. Run `refract restart` to run it under the service.",
            );
            return 0;
        }
        return u8::from(!start(out));
    }
    if installed.is_none() {
        out("The Refract service is not installed.");
        return 0;
    }
    // Stop through the daemon first, so running jobs get the same protection as `refract stop`.
    if !stop(force, out) {
        out("Failed: the service stays installed because the daemon did not stop.");
        return 1;
    }
    if let Err(error) = uninstall(spec, host) {
        out(&format!("Failed: {error}"));
        return 1;
    }
    out(&format!(
        "Removed the Refract service from {}.",
        spec.location
    ));
    0
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;
    use crate::api::mcp::app::test_http::request;
    use crate::runtime::test_support::{ClosureDrivers, Harness};

    async fn serve_router(router: Router) -> SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        address
    }

    #[tokio::test]
    async fn the_daemon_router_answers_the_dashboard_jobs_route() {
        let harness = Harness::start(ClosureDrivers::succeeding()).await;
        let router = daemon_router(
            harness.runtime.clone(),
            McpAuth::load(false, false, harness.home.as_path()).unwrap(),
            true,
        );
        let address = serve_router(router).await;
        let reply = request(address, "GET", "/dashboard/api/jobs", &[], b"").await;
        assert_eq!(reply.status, 200);
        let body: Value = serde_json::from_str(&reply.body).unwrap();
        assert_eq!(body["jobs"], serde_json::json!([]));
        assert_eq!(body["next_cursor"], Value::Null);
        assert_eq!(body["options"]["repos"], serde_json::json!([]));
        let reply = request(address, "GET", "/dashboard/api/nowhere", &[], b"").await;
        assert_eq!(reply.status, 404);
    }

    /// A route that answers before it reads the body must not close the connection under a client that still sends it.
    /// uvicorn drains the body and keeps the connection.
    #[tokio::test]
    async fn a_refused_request_whose_body_arrives_late_keeps_the_connection() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let harness = Harness::start(ClosureDrivers::succeeding()).await;
        let router = daemon_router(
            harness.runtime.clone(),
            McpAuth::load(false, false, harness.home.as_path()).unwrap(),
            true,
        );
        let address = serve_router(router).await;
        let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
        let head = format!(
            "POST /session-ask HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n"
        );
        for _ in 0..2 {
            stream.write_all(head.as_bytes()).await.unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
            stream.write_all(b"{}").await.unwrap();
            let mut seen = Vec::new();
            let mut chunk = [0; 1024];
            while !String::from_utf8_lossy(&seen).contains("unauthorized") {
                let read = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut chunk))
                    .await
                    .unwrap()
                    .unwrap();
                assert_ne!(read, 0, "the daemon closed the connection");
                seen.extend_from_slice(&chunk[..read]);
            }
            assert!(seen.starts_with(b"HTTP/1.1 401"));
        }
    }

    /// The client declares more than it sends, and waits for the reply.
    #[tokio::test]
    async fn a_refused_request_that_pauses_after_the_drain_bound_gets_its_reply() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let harness = Harness::start(ClosureDrivers::succeeding()).await;
        let router = daemon_router(
            harness.runtime.clone(),
            McpAuth::load(false, false, harness.home.as_path()).unwrap(),
            true,
        );
        let address = serve_router(router).await;
        let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
        let head = format!(
            "POST /dashboard/api/jobs/job-1/cancel HTTP/1.1\r\nHost: {address}\r\nOrigin: http://127.0.0.1:1\r\nX-Refract-Dashboard: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            4 * MAX_CSRF_DRAIN_BYTES
        );
        stream.write_all(head.as_bytes()).await.unwrap();
        stream
            .write_all(&vec![b'x'; MAX_CSRF_DRAIN_BYTES])
            .await
            .unwrap();
        let mut reply = [0; 12];
        tokio::time::timeout(Duration::from_secs(10), stream.read_exact(&mut reply))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&reply, b"HTTP/1.1 403");
    }

    #[test]
    fn a_non_loopback_host_is_refused_without_remote_access() {
        let message = bind_refusal(false, "0.0.0.0").unwrap();
        assert!(message.contains("remote_access = true"), "{message}");
        assert!(bind_refusal(false, "192.168.1.5").is_some());
        assert!(bind_refusal(true, "0.0.0.0").is_none());
        for host in ["127.0.0.1", "localhost", "::1"] {
            assert!(bind_refusal(false, host).is_none(), "{host}");
        }
    }

    #[tokio::test]
    async fn a_forwarded_request_is_not_treated_as_loopback() {
        let harness = Harness::start(ClosureDrivers::succeeding()).await;
        let remote_access_off = daemon_router(
            harness.runtime.clone(),
            McpAuth::load(false, false, harness.home.as_path()).unwrap(),
            true,
        );
        let address = serve_router(remote_access_off).await;
        // The value is never read: a client can send any text.
        for forwarded in ["203.0.113.5", "127.0.0.1", "unknown", ""] {
            let headers = [("X-Forwarded-For", forwarded)];
            for path in ["/dashboard/api/jobs", "/mcp"] {
                let reply = request(address, "GET", path, &headers, b"").await;
                assert_eq!(reply.status, 403, "{path} {forwarded:?}");
            }
        }
        let reply = request(address, "GET", "/dashboard/api/jobs", &[], b"").await;
        assert_eq!(reply.status, 200);

        let remote_access_on = daemon_router(
            harness.runtime.clone(),
            McpAuth::load(false, true, harness.home.as_path()).unwrap(),
            true,
        );
        let address = serve_router(remote_access_on).await;
        let forwarded = [("X-Forwarded-For", "127.0.0.1")];
        for (method, path, status) in [
            ("GET", "/dashboard/api/jobs", 401),
            ("GET", "/mcp", 401),
            ("POST", "/ask", 403),
        ] {
            let reply = request(address, method, path, &forwarded, b"").await;
            assert_eq!(reply.status, status, "{path}");
        }
        // The header opens nothing: a foreign Host and a foreign Origin are still refused.
        let foreign_host = [("X-Forwarded-For", "x"), ("Host", "rebind.example")];
        let reply = request(address, "GET", "/dashboard", &foreign_host, b"").await;
        assert_eq!(reply.status, 403);
        let foreign_origin = [
            ("X-Forwarded-For", "x"),
            ("Origin", "http://rebind.example"),
            ("X-Refract-Dashboard", "1"),
            ("Content-Type", "application/json"),
        ];
        let reply = request(
            address,
            "POST",
            "/dashboard/api/login",
            &foreign_origin,
            b"{}",
        )
        .await;
        assert_eq!(reply.status, 403);
        assert!(reply.body.contains("csrf_rejected"), "{}", reply.body);
    }

    #[tokio::test]
    async fn serve_until_refuses_a_non_loopback_bind_without_remote_access() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::new(dir.path().join("home"));
        let served = serve_until(config, IpAddr::from([0, 0, 0, 0]), 0, None, async {}).await;
        let error = served.expect_err("a bind outside loopback needs remote_access");
        assert!(
            error.to_string().contains("remote_access = true"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn serve_publishes_daemon_json_answers_and_removes_it_on_shutdown() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let config = Config::new(&home);
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let daemon = tokio::spawn(serve_until(
            config,
            IpAddr::from([127, 0, 0, 1]),
            0,
            None,
            async {
                let _ = stopped.await;
            },
        ));
        let daemon_file = home.join("daemon.json");
        let mut info = None;
        for _ in 0..200 {
            if let Ok(text) = std::fs::read_to_string(&daemon_file)
                && let Ok(value) = serde_json::from_str::<Value>(&text)
            {
                info = Some(value);
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let info = info.expect("daemon.json was not written");
        let port = info["port"].as_u64().unwrap() as u16;
        assert_ne!(port, 0);
        assert_eq!(info["version"], serde_json::json!(crate::VERSION));
        let address = SocketAddr::from(([127, 0, 0, 1], port));
        let reply = request(address, "GET", "/dashboard/api/jobs", &[], b"").await;
        assert_eq!(reply.status, 200);
        stop.send(()).unwrap();
        daemon.await.unwrap().unwrap();
        assert!(!daemon_file.exists(), "daemon.json must be removed on exit");
    }

    struct FakeHost {
        calls: std::cell::RefCell<Vec<String>>,
        registry: std::cell::RefCell<Option<String>>,
        failing: &'static str,
    }

    impl FakeHost {
        fn new(failing: &'static str) -> FakeHost {
            FakeHost {
                calls: Default::default(),
                registry: Default::default(),
                failing,
            }
        }
    }

    impl ServiceHost for FakeHost {
        fn run(&self, argv: &[String]) -> Result<(i32, String), ServiceError> {
            let joined = argv.join(" ");
            let failed = !self.failing.is_empty() && joined.contains(self.failing);
            self.calls.borrow_mut().push(joined);
            Ok(if failed {
                (1, "Failed to connect to bus".to_owned())
            } else {
                (0, String::new())
            })
        }
        fn registry_read(&self) -> Option<String> {
            self.registry.borrow().clone()
        }
        fn registry_write(&self, command_line: &str) -> Result<(), ServiceError> {
            *self.registry.borrow_mut() = Some(command_line.to_owned());
            Ok(())
        }
        fn registry_delete(&self) -> Result<(), ServiceError> {
            *self.registry.borrow_mut() = None;
            Ok(())
        }
    }

    fn input(system: &str, root: &Path) -> SpecInput {
        SpecInput {
            system: system.to_owned(),
            argv: vec!["/opt/refract venv/refract".into(), "serve".into()],
            env: vec![
                ("PATH".into(), "/home/me/.local/bin:/usr/bin".into()),
                ("REFRACT_HOME".into(), "/home/me/.refract".into()),
            ],
            user_home: root.to_path_buf(),
            state_home: root.join(".refract"),
            config_home: Some(root.join("config")),
            uid: 501,
        }
    }

    fn spec(system: &str, root: &Path) -> ServiceSpec {
        build_spec(&input(system, root)).unwrap()
    }

    fn write_definition(spec: &ServiceSpec, content: &str) {
        let path = Path::new(&spec.location);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    struct Ran {
        code: u8,
        lines: Vec<String>,
        starts: usize,
        stops: Vec<bool>,
    }

    fn service(
        action: Action,
        spec: &ServiceSpec,
        host: &FakeHost,
        flags: (bool, bool),
        running: bool,
        stops_cleanly: bool,
    ) -> Ran {
        let mut lines = Vec::new();
        let mut starts = 0;
        let mut stops = Vec::new();
        let code = run_service(
            action,
            flags.0,
            flags.1,
            spec,
            host,
            Control {
                out: &mut |line| lines.push(line.to_owned()),
                daemon_running: &|| running,
                start: &mut |_| {
                    starts += 1;
                    true
                },
                stop: &mut |force, _| {
                    stops.push(force);
                    stops_cleanly
                },
            },
        );
        Ran {
            code,
            lines,
            starts,
            stops,
        }
    }

    #[test]
    fn the_systemd_unit_runs_serve_and_restarts_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let spec = spec("linux", dir.path());
        let location = dir.path().join("config").join("systemd").join("user");
        assert_eq!(Path::new(&spec.location), location.join(UNIT_NAME));
        for line in [
            r#"ExecStart="/opt/refract venv/refract" "serve""#,
            r#"Environment="PATH=/home/me/.local/bin:/usr/bin""#,
            r#"Environment="REFRACT_HOME=/home/me/.refract""#,
            "Restart=on-failure",
            "WantedBy=default.target",
        ] {
            assert!(spec.content.lines().any(|found| found == line), "{line}");
        }
        let register: Vec<String> = spec.register.iter().map(|c| c.argv.join(" ")).collect();
        assert_eq!(
            register,
            [
                "systemctl --user daemon-reload",
                "systemctl --user enable refract.service"
            ]
        );
    }

    #[test]
    fn the_systemd_unit_escapes_and_defaults_its_directory() {
        let dir = tempfile::tempdir().unwrap();
        let mut values = input("linux", dir.path());
        values.argv = vec![r#"/p/50%/"q"/$x"#.into(), "serve".into()];
        values.env = vec![("PATH".into(), "/a%b".into())];
        values.config_home = None;
        let spec = build_spec(&values).unwrap();
        assert!(
            spec.content
                .contains(r#"ExecStart="/p/50%%/\"q\"/$$x" "serve""#)
        );
        assert!(spec.content.contains(r#"Environment="PATH=/a%%b""#));
        assert!(Path::new(&spec.location).starts_with(dir.path().join(".config")));
    }

    #[test]
    fn the_launchd_agent_is_the_plist_that_python_writes() {
        let mut values = input("darwin", Path::new("/u"));
        values.argv = vec!["/a/refract".into(), "serve".into()];
        values.env = vec![
            ("PATH".into(), "/b&c".into()),
            ("REFRACT_HOME".into(), "/h".into()),
        ];
        let spec = build_spec(&values).unwrap();
        let log = xml(&values.state_home.join(SERVICE_LOG).to_string_lossy());
        let expected = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n\t<key>EnvironmentVariables</key>\n\t<dict>\n\t\t<key>PATH</key>\n\t\t<string>/b&amp;c</string>\n\t\t<key>REFRACT_HOME</key>\n\t\t<string>/h</string>\n\t</dict>\n\t<key>KeepAlive</key>\n\t<dict>\n\t\t<key>SuccessfulExit</key>\n\t\t<false/>\n\t</dict>\n\t<key>Label</key>\n\t<string>dev.refract.daemon</string>\n\t<key>ProgramArguments</key>\n\t<array>\n\t\t<string>/a/refract</string>\n\t\t<string>serve</string>\n\t</array>\n\t<key>RunAtLoad</key>\n\t<true/>\n\t<key>StandardErrorPath</key>\n\t<string>LOG</string>\n\t<key>StandardOutPath</key>\n\t<string>LOG</string>\n\t<key>ThrottleInterval</key>\n\t<integer>30</integer>\n</dict>\n</plist>\n";
        assert_eq!(spec.content, expected.replace("LOG", &log));
        assert!(spec.register.is_empty());
        assert_eq!(
            spec.unregister,
            [command(
                &["launchctl", "bootout", "gui/501/dev.refract.daemon"],
                false
            )]
        );
    }

    #[test]
    fn windows_uses_a_quoted_run_value_and_the_background_flag() {
        let mut values = input("win32", Path::new("/u"));
        values.argv = serve_argv(r"C:\Program Files\refract\refract.exe", "win32");
        let spec = build_spec(&values).unwrap();
        assert_eq!(spec.manager, Manager::Registry);
        assert_eq!(
            spec.location,
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Refract"
        );
        assert_eq!(
            spec.content,
            r#""C:\Program Files\refract\refract.exe" serve --background"#
        );
        assert_eq!(serve_argv("/r", "linux"), ["/r", "serve"]);
    }

    #[test]
    fn list2cmdline_matches_python() {
        let argv: Vec<String> = ["a b", r#"q"t"#, r"end\ x\", "", r"c:\d"]
            .map(str::to_owned)
            .to_vec();
        assert_eq!(list2cmdline(&argv), r#""a b" q\"t "end\ x\\" "" c:\d"#);
    }

    #[test]
    fn the_service_keeps_only_path_and_refract_home() {
        let env = service_env(|name| match name {
            "PATH" => Some("/bin".into()),
            "REFRACT_HOME" => Some(String::new()),
            _ => Some("secret".into()),
        });
        assert_eq!(env, [("PATH".to_owned(), "/bin".to_owned())]);
    }

    #[test]
    fn an_unsupported_platform_has_no_service() {
        let error = build_spec(&input("aix", Path::new("/u"))).unwrap_err();
        assert!(error.0.contains("no service support"), "{error}");
    }

    #[test]
    fn install_writes_the_unit_registers_it_and_starts_the_daemon() {
        let dir = tempfile::tempdir().unwrap();
        let spec = spec("linux", dir.path());
        let host = FakeHost::new("");
        let ran = service(Action::Install, &spec, &host, (false, false), false, true);
        assert_eq!((ran.code, ran.starts), (0, 1));
        assert_eq!(
            std::fs::read_to_string(&spec.location).unwrap(),
            spec.content
        );
        assert_eq!(host.calls.borrow().len(), 2);
        assert!(ran.lines[0].starts_with("Installed the Refract service at "));
        let ran = service(Action::Install, &spec, &host, (false, false), true, true);
        assert_eq!((ran.code, ran.starts), (0, 0));
        assert_eq!(
            ran.lines.last().map(String::as_str),
            Some(
                "The daemon already runs outside the service. Run `refract restart` to run it under the service."
            )
        );
    }

    #[test]
    fn a_failed_registration_removes_the_unit() {
        let dir = tempfile::tempdir().unwrap();
        let spec = spec("linux", dir.path());
        let host = FakeHost::new("daemon-reload");
        let ran = service(Action::Install, &spec, &host, (false, false), false, true);
        assert_eq!((ran.code, ran.starts), (1, 0));
        assert!(!Path::new(&spec.location).exists());
        assert_eq!(
            ran.lines,
            ["Failed: systemctl --user daemon-reload exited with 1: Failed to connect to bus"]
        );
    }

    #[test]
    fn a_dry_run_prints_the_plan_and_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let spec = spec("linux", dir.path());
        let host = FakeHost::new("");
        let ran = service(Action::Install, &spec, &host, (true, false), false, true);
        assert_eq!(ran.code, 0);
        assert!(!Path::new(&spec.location).exists());
        assert!(host.calls.borrow().is_empty());
        assert_eq!(ran.starts, 0);
        assert_eq!(
            ran.lines[0],
            format!("Would install the systemd service at {}.", spec.location)
        );
        assert!(
            ran.lines
                .contains(&"$ systemctl --user enable refract.service".to_owned())
        );
        assert_eq!(ran.lines[1], spec.content.trim_end_matches('\n'));
        assert!(
            ran.lines[1]
                .lines()
                .any(|line| line == r#"ExecStart="/opt/refract venv/refract" "serve""#)
        );
    }

    const CURRENT_SPEC_PROBE: &str = "current-spec-probe";

    /// The child of the XDG test. It writes the unit path of this process environment to the file it names.
    #[test]
    fn current_spec_probe() {
        if !std::env::args().any(|argument| argument == CURRENT_SPEC_PROBE) {
            return;
        }
        let mut input = SpecInput::current().unwrap();
        input.system = "linux".to_owned();
        input.env = Vec::new();
        let spec = build_spec(&input).unwrap();
        let report = serde_json::json!([spec.location, spec.content]).to_string();
        std::fs::write(std::env::var("PROBE_REPORT").unwrap(), report).unwrap();
    }

    #[test]
    fn the_systemd_unit_path_follows_xdg_config_home() {
        let dir = tempfile::tempdir().unwrap();
        let report = dir.path().join("report.json");
        let xdg = dir.path().join("xdg");
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "service::tests::current_spec_probe",
                CURRENT_SPEC_PROBE,
            ])
            .env("XDG_CONFIG_HOME", &xdg)
            .env("PROBE_REPORT", &report)
            .output()
            .unwrap()
            .status;
        assert!(status.success());
        let text = std::fs::read_to_string(&report).unwrap();
        let (location, content): (String, String) = serde_json::from_str(&text).unwrap();
        assert_eq!(
            Path::new(&location),
            xdg.join("systemd").join("user").join(UNIT_NAME)
        );
        assert!(!content.contains("Environment="), "{content}");
    }

    #[test]
    fn uninstall_stops_the_daemon_then_removes_the_unit() {
        let dir = tempfile::tempdir().unwrap();
        let spec = spec("linux", dir.path());
        let host = FakeHost::new("");
        let ran = service(Action::Uninstall, &spec, &host, (false, false), false, true);
        assert_eq!(ran.lines, ["The Refract service is not installed."]);
        assert_eq!((ran.code, ran.stops.len()), (0, 0));

        write_definition(&spec, &spec.content);
        let ran = service(
            Action::Uninstall,
            &spec,
            &host,
            (false, false),
            false,
            false,
        );
        assert_eq!(ran.code, 1);
        assert_eq!(
            ran.lines,
            ["Failed: the service stays installed because the daemon did not stop."]
        );
        assert!(Path::new(&spec.location).exists());
        assert!(host.calls.borrow().is_empty());

        let ran = service(Action::Uninstall, &spec, &host, (false, true), false, true);
        assert_eq!((ran.code, ran.stops), (0, vec![true]));
        assert!(!Path::new(&spec.location).exists());
        assert_eq!(
            *host.calls.borrow(),
            [
                "systemctl --user disable refract.service",
                "systemctl --user daemon-reload"
            ]
        );
        assert_eq!(
            ran.lines,
            [format!(
                "Removed the Refract service from {}.",
                spec.location
            )]
        );
    }

    #[test]
    fn status_reports_the_installed_definition() {
        let dir = tempfile::tempdir().unwrap();
        let spec = spec("linux", dir.path());
        let host = FakeHost::new("");
        let status = || service(Action::Status, &spec, &host, (false, false), false, true);
        let ran = status();
        assert_eq!(
            (ran.code, ran.lines),
            (
                1,
                vec![
                    "Manager: systemd".to_owned(),
                    format!("Location: {}", spec.location),
                    "Installed: no".to_owned()
                ]
            )
        );
        write_definition(&spec, &spec.content);
        assert_eq!(status().lines[2], "Installed: yes");
        write_definition(&spec, "old");
        assert_eq!(
            status().lines[2],
            "Installed: yes, with a different definition"
        );
    }

    #[test]
    fn the_registry_service_is_installed_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let spec = spec("win32", dir.path());
        let host = FakeHost::new("");
        let ran = service(Action::Install, &spec, &host, (false, false), false, true);
        assert_eq!((ran.code, ran.starts), (0, 1));
        assert_eq!(host.registry_read(), Some(spec.content.clone()));
        assert_eq!(start_spec(&spec, &host, 0), Ok(false));
        let ran = service(Action::Uninstall, &spec, &host, (false, false), false, true);
        assert_eq!((ran.code, ran.stops), (0, vec![false]));
        assert_eq!(host.registry_read(), None);
    }

    #[test]
    fn start_spec_starts_the_unit_and_reloads_the_agent() {
        let dir = tempfile::tempdir().unwrap();
        let unit = spec("linux", dir.path());
        let host = FakeHost::new("");
        assert_eq!(start_spec(&unit, &host, 501), Ok(false));
        write_definition(&unit, &unit.content);
        assert_eq!(start_spec(&unit, &host, 501), Ok(true));
        assert_eq!(
            *host.calls.borrow(),
            ["systemctl --user start refract.service"]
        );

        let agent = spec("darwin", dir.path());
        write_definition(&agent, &agent.content);
        let host = FakeHost::new("bootout");
        assert_eq!(start_spec(&agent, &host, 501), Ok(true));
        assert_eq!(
            *host.calls.borrow(),
            [
                "launchctl bootout gui/501/dev.refract.daemon".to_owned(),
                format!("launchctl bootstrap gui/501 {}", agent.location)
            ]
        );
    }
}
