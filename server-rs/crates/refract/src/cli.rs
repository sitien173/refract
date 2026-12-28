//! The `refract` command line. It also relaunches itself with a hidden console for the Windows service.

use std::ffi::OsString;
use std::io::{Read, Write};
use std::net::IpAddr;
use std::path::PathBuf;
use std::process::{ExitCode, Stdio};
use std::time::Duration;

use clap::builder::PossibleValuesParser;
use clap::{Args, Parser, Subcommand};
use serde_json::{Map, Value, json};

use crate::api::mcp::app::{connect_host, is_loopback_bind};
use crate::api::mcp::tasks::ascii_escape;
use crate::config::inspection::{ConfigError, as_posix, loc_text};
use crate::config::{Config, DEFAULT_ASK_TIMEOUT_S, load_config, refract_home};
use crate::daemon_control::{self, Shutdown, ShutdownFailure, TransportError, netloc};
use crate::installer::Action as InstallAction;
use crate::logging_setup::{init_logging, resolve_config};
use crate::memory::{self, AddRequest, Confidence, Entry, Kind, Tier};
use crate::service::{self, Action, Control, SERVICE_LOG, ServiceHost, SystemHost};

const MAX_REPLY: u64 = 64 * 1024 * 1024;
const STEPS_TIMEOUT: Duration = Duration::from_secs(10);
const BOARD_TIMEOUT: Duration = Duration::from_secs(10);
const MORE_POSTS: &str = "more posts remain: run refract board context again\n";

#[derive(Parser, Debug)]
#[command(
    name = "refract",
    infer_long_args = true,
    args_override_self = true,
    disable_help_subcommand = true
)]
struct Cli {
    /// Print the version
    #[arg(long)]
    version: bool,
    #[command(subcommand)]
    command: Option<CliCommand>,
}

#[derive(Args, Debug, Default)]
struct ServeArgs {
    #[arg(long)]
    host: Option<String>,
    #[arg(long, allow_negative_numbers = true)]
    port: Option<u16>,
    /// Override the configured application log level
    #[arg(long, value_parser = PossibleValuesParser::new(["DEBUG", "INFO", "WARNING", "ERROR", "CRITICAL"]))]
    log_level: Option<String>,
    /// Override the log path; use '-' to disable file logging
    #[arg(long, allow_hyphen_values = true)]
    log_file: Option<String>,
    /// Start the daemon under a hidden console and exit (the Windows service)
    #[arg(long, hide = true)]
    background: bool,
    /// Read the Telegram bot token from stdin until its end
    #[arg(long, hide = true)]
    telegram_token_stdin: bool,
}

#[derive(Args, Debug)]
struct JobOption {
    /// Host job ID: read the daemon endpoint and the job token file instead of the environment
    #[arg(long, value_name = "ID")]
    job: Option<String>,
}

#[derive(Args, Debug)]
struct ForceOption {
    /// Stop even when jobs are running
    #[arg(long)]
    force: bool,
}

#[derive(Args, Debug)]
struct ProjectOption {
    /// Path inside the project
    #[arg(long, value_name = "DIR", default_value = ".")]
    path: PathBuf,
}

#[derive(Args, Debug)]
struct InstallArgs {
    /// claude or all; comma-separated or repeated
    #[arg(short = 'p', long = "host", value_name = "HOST", required = true)]
    hosts: Vec<String>,
    #[arg(long, default_value = "user", value_parser = PossibleValuesParser::new(["user", "project", "local"]))]
    scope: String,
    /// Print the host commands without running them
    #[arg(long)]
    dry_run: bool,
}

#[derive(Subcommand, Debug)]
enum CliCommand {
    /// Run the local MCP daemon
    Serve(ServeArgs),
    /// Run the session channel
    Channel,
    /// Monitor job events for the current project
    Watch {
        /// Path inside the project
        #[arg(long)]
        path: Option<String>,
    },
    /// Inspect daemon prerequisites
    Doctor,
    /// Report whether the daemon is running
    Status,
    /// Stop the local daemon
    Stop(ForceOption),
    /// Restart the local daemon
    Restart(ForceOption),
    /// Run the daemon as a per-user service that starts at login
    Service {
        #[command(subcommand)]
        command: ServiceCommand,
    },
    /// Ask the coordinator during a worker job
    Ask {
        #[arg(allow_hyphen_values = true, value_parser = question_value)]
        question: String,
        #[command(flatten)]
        job: JobOption,
    },
    /// Update progress steps for the current worker job
    UpdateSteps(JobOption),
    /// Read and post on the plan board during a worker job
    Board {
        #[command(subcommand)]
        command: BoardCommand,
    },
    /// Install the latest Refract release and print the plugin update command
    Update {
        /// Check for updates and update the cache quietly
        #[arg(long)]
        check: bool,
    },
    /// Install the Refract plugin for coding-agent hosts
    Install {
        #[command(flatten)]
        args: InstallArgs,
        /// Plugin path or URL; default is the GitHub repository
        #[arg(long)]
        source: Option<String>,
    },
    /// Remove the Refract plugin for coding-agent hosts
    Uninstall(InstallArgs),
    /// Show local usage analytics
    Stats {
        #[arg(long, default_value = "7", value_parser = days_value, allow_negative_numbers = true)]
        days: u32,
        /// Print the API response as JSON
        #[arg(long)]
        json: bool,
    },
    /// Keep user and project memory for later sessions
    Memory {
        #[command(subcommand)]
        command: MemoryCommand,
    },
}

#[derive(Subcommand, Debug)]
enum ServiceCommand {
    /// Install the service and start the daemon
    Install {
        /// Print the service definition and commands
        #[arg(long)]
        dry_run: bool,
    },
    /// Stop the daemon and remove the service
    Uninstall {
        #[command(flatten)]
        force: ForceOption,
        /// Print the commands without running them
        #[arg(long)]
        dry_run: bool,
    },
    /// Report whether the service is installed
    Status,
}

#[derive(Subcommand, Debug)]
enum BoardCommand {
    /// Print the prompt post of this job's phase
    Prompt(JobOption),
    /// Print the new decision, result, and mention posts for this job
    Context(JobOption),
    /// Post standard input to the board
    Post {
        #[arg(long, value_parser = PossibleValuesParser::new(["note", "message"]))]
        kind: String,
        /// Comma-separated mentions, such as phase:2,role:review
        #[arg(long, default_value = "")]
        to: String,
        #[command(flatten)]
        job: JobOption,
    },
}

#[derive(Subcommand, Debug)]
enum MemoryCommand {
    /// Add an entry, with its reason on standard input
    Add {
        #[arg(long, value_parser = PossibleValuesParser::new(["global", "project"]))]
        tier: String,
        #[arg(long, value_parser = PossibleValuesParser::new(["preference", "decision", "constraint", "style"]))]
        kind: String,
        /// Who the entry comes from: the user said it, the user chose it, or it was deduced
        #[arg(long, value_parser = PossibleValuesParser::new(["stated", "chosen", "inferred"]))]
        confidence: String,
        #[arg(long, allow_hyphen_values = true)]
        title: String,
        /// ID of the entry that this one replaces
        #[arg(long, value_name = "ID")]
        supersedes: Option<String>,
        /// Show the entry first in the summary
        #[arg(long)]
        pin: bool,
        #[command(flatten)]
        project: ProjectOption,
    },
    /// Move an entry to the history
    Supersede {
        id: String,
        /// Which entry to move, when both tiers have the ID
        #[arg(long, value_parser = PossibleValuesParser::new(["global", "project"]))]
        tier: Option<String>,
        #[command(flatten)]
        project: ProjectOption,
    },
    /// List the entries that hold every word of the query
    Search {
        /// Words that an entry must all hold
        #[arg(required = true)]
        query: Vec<String>,
        #[arg(long, value_parser = PossibleValuesParser::new(["global", "project"]))]
        tier: Option<String>,
        #[arg(long, default_value_t = 20)]
        limit: usize,
        #[command(flatten)]
        project: ProjectOption,
    },
    /// Print one entry
    Show {
        id: String,
        #[command(flatten)]
        project: ProjectOption,
    },
    /// Print the block that a session reads at its start
    Summary {
        #[arg(long, default_value_t = 3000)]
        max_bytes: usize,
        #[command(flatten)]
        project: ProjectOption,
    },
}

/// A value that starts with a dash is a question only when it holds a space, as Python argparse reads it.
fn question_value(value: &str) -> Result<String, String> {
    if value.len() > 1 && value.starts_with('-') && !value.contains(' ') {
        return Err(format!("unrecognized arguments: {value}"));
    }
    Ok(value.to_owned())
}

fn days_value(value: &str) -> Result<u32, String> {
    match value.trim().parse() {
        Ok(days @ (1 | 7 | 30 | 365)) => Ok(days),
        _ => Err(format!(
            "invalid choice: {value} (choose from 1, 7, 30, 365)"
        )),
    }
}

fn out(text: &str) {
    // A closed pipe must not turn a finished command into a panic.
    let _ = std::io::stdout().write_all(text.as_bytes());
    let _ = std::io::stdout().flush();
}

fn line(text: &str) {
    out(&format!("{text}\n"));
}

fn fail(message: &str) -> u8 {
    let _ = writeln!(std::io::stderr(), "{message}");
    1
}

fn env_value(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// The ask URL and the token of this worker, or an error message that holds no token.
///
/// With a job ID, the host and port come from daemon.json and the token from the job's token file. Without one, both
/// come from the injected environment.
fn worker_endpoint(
    command: &str,
    job: Option<&str>,
    env: impl Fn(&str) -> Option<String>,
) -> Result<(String, String), String> {
    let Some(job) = job else {
        return match (env("REFRACT_ASK_URL"), env("REFRACT_ASK_TOKEN")) {
            (Some(url), Some(token)) => Ok((url, token)),
            _ => Err(format!(
                "refract {command} requires REFRACT_ASK_URL and REFRACT_ASK_TOKEN."
            )),
        };
    };
    let Some((host, port)) = daemon_control::read_daemon_endpoint() else {
        return Err("The Refract daemon endpoint is unavailable.".to_owned());
    };
    let host = connect_host(&host).trim_matches(['[', ']']).to_owned();
    if !is_loopback_bind(&host) {
        return Err("The Refract daemon host is not loopback.".to_owned());
    }
    let token =
        crate::host_tokens::read_token(&refract_home(), job).map_err(|error| {
            match error.kind() {
                std::io::ErrorKind::InvalidInput => "The job ID is invalid.",
                _ => "The job token file is missing or unreadable.",
            }
        })?;
    if token.is_empty() {
        return Err("The job token file is empty.".to_owned());
    }
    Ok((format!("http://{}/ask", netloc(&host, port)), token))
}

/// The URL of `route` next to the ask URL, or None when the ask URL is not an HTTP URL.
fn worker_url(ask_url: &str, route: &str) -> Option<String> {
    let (scheme, rest) = ask_url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    if !matches!(scheme.as_str(), "http" | "https") || authority.is_empty() {
        return None;
    }
    let path = tail.split(['?', '#']).next().unwrap_or_default();
    let path = path.trim_end_matches('/');
    let prefix = path.strip_suffix("/ask").unwrap_or_default();
    Some(format!("{scheme}://{authority}{prefix}{route}"))
}

fn post_worker(
    url: &str,
    payload: &Value,
    timeout: Duration,
) -> Result<daemon_control::Reply, TransportError> {
    let body = payload.to_string();
    daemon_control::request(
        url,
        &[("Content-Type", "application/json")],
        Some(body.as_bytes()),
        timeout,
        MAX_REPLY,
    )
}

/// The `error` text of a JSON error reply.
fn error_detail(body: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(body).ok()?;
    let detail = value.get("error")?.as_str()?;
    (!detail.is_empty()).then(|| detail.to_owned())
}

/// How long `ask` waits for the reply: the ask timeout of the daemon plus ten seconds, or None for a bad value.
fn ask_client_timeout(configured: Option<&str>) -> Option<Duration> {
    let seconds = match configured {
        Some(text) => text.trim().parse::<u64>().ok()?,
        None => DEFAULT_ASK_TIMEOUT_S,
    };
    Some(Duration::from_secs(seconds.saturating_add(10)))
}

fn ask(question: &str, job: Option<&str>) -> u8 {
    let (url, token) = match worker_endpoint("ask", job, env_value) {
        Ok(found) => found,
        Err(message) => return fail(&message),
    };
    if question.trim().is_empty() {
        return fail("Question must not be empty.");
    }
    let invalid = "Coordinator response or ask environment is invalid.";
    let timeout = ask_client_timeout(std::env::var("REFRACT_ASK_TIMEOUT_S").ok().as_deref());
    let Some(timeout) = timeout.filter(|_| url.contains("://")) else {
        return fail(invalid);
    };
    let payload = json!({"token": token, "question": question});
    match post_worker(&url, &payload, timeout) {
        Err(_) => fail("Coordinator connection failed."),
        Ok(reply) if !reply.is_success() => fail(&format!(
            "Coordinator rejected the question: HTTP {}.",
            reply.status
        )),
        Ok(reply) => {
            let answer = serde_json::from_slice::<Value>(&reply.body).ok();
            match answer
                .as_ref()
                .and_then(|value| value.get("answer")?.as_str())
            {
                Some(answer) => {
                    line(answer);
                    0
                }
                None => fail(invalid),
            }
        }
    }
}

fn read_stdin() -> Option<String> {
    let mut raw = Vec::new();
    std::io::stdin().read_to_end(&mut raw).ok()?;
    String::from_utf8(raw).ok()
}

fn update_steps(job: Option<&str>) -> u8 {
    let (ask_url, token) = match worker_endpoint("update-steps", job, env_value) {
        Ok(found) => found,
        Err(message) => return fail(&message),
    };
    let Some(url) = worker_url(&ask_url, "/steps") else {
        return fail("REFRACT_ASK_URL is invalid.");
    };
    let Some(payload) = read_stdin().and_then(|text| serde_json::from_str::<Value>(&text).ok())
    else {
        return fail("Standard input must be valid UTF-8 JSON.");
    };
    let Some(steps) = payload.get("steps") else {
        return fail("Standard input must be a JSON object with a 'steps' key.");
    };
    match post_worker(
        &url,
        &json!({"token": token, "steps": steps}),
        STEPS_TIMEOUT,
    ) {
        Err(_) => fail("Coordinator connection failed."),
        Ok(reply) if reply.is_success() => 0,
        Ok(reply) => {
            let status = format!("HTTP {}", reply.status);
            let message = error_detail(&reply.body)
                .filter(|detail| !detail.contains(&token))
                .unwrap_or(status);
            fail(&format!("Failed to update steps: {message}"))
        }
    }
}

/// A JSON value as Python `str()` prints the scalar that it holds.
fn shown(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "None".to_owned(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        other => other.to_string(),
    }
}

fn field(value: &Value, key: &str) -> Option<String> {
    value.get(key).map(shown)
}

fn list<'a>(value: &'a Value, key: &str) -> Option<&'a Vec<Value>> {
    value.get(key)?.as_array()
}

fn joined(items: &[Value]) -> String {
    items.iter().map(shown).collect::<Vec<_>>().join(", ")
}

fn format_post(post: &Value) -> Option<String> {
    let author = match post.get("author_job_id") {
        None | Some(Value::Null) => field(post, "author_kind")?,
        Some(job) => format!("job:{}", shown(job)),
    };
    let target = match list(post, "mentions") {
        Some(mentions) if !mentions.is_empty() => format!(" to {}", joined(mentions)),
        _ => String::new(),
    };
    let phase = match post.get("phase") {
        None | Some(Value::Null) => "-".to_owned(),
        Some(phase) => shown(phase),
    };
    Some(format!(
        "--- post {} phase {phase} {} from {author}{target} at {}\n{}\n",
        field(post, "id")?,
        field(post, "kind")?,
        field(post, "created_at")?,
        field(post, "body")?.trim_end()
    ))
}

/// The output of one board command for its reply, or None when the reply has another shape.
fn format_board(command: &str, reply: &Value) -> Option<String> {
    match command {
        "prompt" => Some(format!(
            "{}\n",
            field(reply.get("post")?, "body")?.trim_end()
        )),
        "context" => {
            let mut output = String::new();
            for post in list(reply, "posts")? {
                output.push_str(&format_post(post)?);
            }
            if reply.get("more") == Some(&Value::Bool(true)) {
                output.push_str(MORE_POSTS);
            }
            Some(output)
        }
        _ => Some(format!("post {}\n", field(reply.get("post")?, "id")?)),
    }
}

/// A worker never talks to the user, so an entry that it writes would be its own conclusion.
fn write_refused(command: &MemoryCommand, job_id: Option<&str>) -> bool {
    job_id.is_some()
        && matches!(
            command,
            MemoryCommand::Add { .. } | MemoryCommand::Supersede { .. }
        )
}

// The parser accepts only the names that these functions know.
fn tier_of(name: &str) -> Tier {
    match name {
        "global" => Tier::Global,
        _ => Tier::Project,
    }
}

fn kind_of(name: &str) -> Kind {
    match name {
        "decision" => Kind::Decision,
        "constraint" => Kind::Constraint,
        "style" => Kind::Style,
        _ => Kind::Preference,
    }
}

fn confidence_of(name: &str) -> Confidence {
    match name {
        "stated" => Confidence::Stated,
        "chosen" => Confidence::Chosen,
        _ => Confidence::Inferred,
    }
}

fn tier_name(tier: Tier) -> &'static str {
    match tier {
        Tier::Global => "global",
        Tier::Project => "project",
    }
}

fn entry_text(entry: &Entry) -> String {
    let mut text = format!(
        "{}: {}\nTier: {}\nKind: {}\nStatus: {}\n",
        entry.id,
        entry.title,
        tier_name(entry.tier),
        entry.kind.as_str(),
        entry.status.as_str(),
    );
    if !entry.date.is_empty() {
        text.push_str(&format!("Date: {}\n", entry.date));
    }
    let pinned = if entry.pinned { "yes" } else { "no" };
    text.push_str(&format!(
        "Confidence: {}\nPinned: {pinned}\n",
        entry.confidence.as_str()
    ));
    if !entry.reason.is_empty() {
        text.push_str(&format!("\n{}\n", entry.reason));
    }
    text
}

fn memory(command: MemoryCommand) -> u8 {
    memory_with(command, env_value("REFRACT_JOB_ID").as_deref(), read_stdin)
}

/// `memory` with the job ID of this process and the reader of standard input.
fn memory_with(
    command: MemoryCommand,
    job_id: Option<&str>,
    body: impl FnOnce() -> Option<String>,
) -> u8 {
    if write_refused(&command, job_id) {
        return fail("memory writes are for the Coordinator session");
    }
    match command {
        MemoryCommand::Add {
            tier,
            kind,
            confidence,
            title,
            supersedes,
            pin,
            project,
        } => {
            if !project.path.is_dir() {
                return fail("Project path is not an existing directory.");
            }
            let Some(reason) = body() else {
                return fail("Standard input must be UTF-8 text.");
            };
            let request = AddRequest {
                tier: tier_of(&tier),
                kind: kind_of(&kind),
                confidence: confidence_of(&confidence),
                title,
                reason,
                supersedes,
                pinned: pin,
            };
            match memory::add(&project.path, &request) {
                Ok(id) => {
                    line(&format!("Remembered {id}: {}", request.title.trim()));
                    0
                }
                Err(error) => fail(&error.to_string()),
            }
        }
        MemoryCommand::Supersede { id, tier, project } => {
            let tier = match tier {
                Some(name) => tier_of(&name),
                None => match memory::active_tiers(&project.path, &id).as_deref() {
                    Ok(&[tier]) => tier,
                    Ok([]) => return fail("No active entry has this ID."),
                    Ok(_) => {
                        return fail(
                            "This ID is active in both tiers. Add --tier global or --tier project.",
                        );
                    }
                    Err(error) => return fail(&error.to_string()),
                },
            };
            match memory::supersede(&project.path, tier, &id) {
                Ok(()) => 0,
                Err(error) => fail(&error.to_string()),
            }
        }
        MemoryCommand::Search {
            query,
            tier,
            limit,
            project,
        } => {
            let query = query.join(" ");
            match memory::search(&project.path, tier.as_deref().map(tier_of), &query, limit) {
                Ok(entries) => {
                    for entry in entries {
                        let tier = tier_name(entry.tier);
                        let confidence = entry.confidence.as_str();
                        line(&format!("{} {tier} {confidence} {}", entry.id, entry.title));
                    }
                    0
                }
                Err(error) => fail(&error.to_string()),
            }
        }
        MemoryCommand::Show { id, project } => match memory::show(&project.path, &id) {
            Ok(Some(entry)) => {
                out(&entry_text(&entry));
                0
            }
            Ok(None) => fail("No entry has this ID."),
            Err(error) => fail(&error.to_string()),
        },
        MemoryCommand::Summary { max_bytes, project } => {
            match memory::summary(&project.path, max_bytes) {
                Ok(text) => {
                    out(&text);
                    0
                }
                Err(error) => fail(&error.to_string()),
            }
        }
    }
}

fn board(command: BoardCommand) -> u8 {
    let (name, job) = match &command {
        BoardCommand::Prompt(job) => ("prompt", job),
        BoardCommand::Context(job) => ("context", job),
        BoardCommand::Post { job, .. } => ("post", job),
    };
    let (ask_url, token) = match worker_endpoint("board", job.job.as_deref(), env_value) {
        Ok(found) => found,
        Err(message) => return fail(&message),
    };
    let Some(url) = worker_url(&ask_url, &format!("/board/{name}")) else {
        return fail("REFRACT_ASK_URL is invalid.");
    };
    let mut payload = Map::new();
    payload.insert("token".to_owned(), json!(token));
    if let BoardCommand::Post { kind, to, .. } = &command {
        let Some(body) = read_stdin() else {
            return fail("Standard input must be UTF-8 text.");
        };
        let mentions: Vec<&str> = to
            .split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .collect();
        payload.insert("kind".to_owned(), json!(kind));
        payload.insert("body".to_owned(), json!(body));
        payload.insert("mentions".to_owned(), json!(mentions));
    }
    let reply = match post_worker(&url, &Value::Object(payload), BOARD_TIMEOUT) {
        Ok(reply) => reply,
        Err(_) => return fail("Coordinator connection failed."),
    };
    if !reply.is_success() {
        let message = error_detail(&reply.body)
            .filter(|detail| !detail.contains(&token))
            .unwrap_or_else(|| format!("HTTP {}", reply.status));
        return fail(&format!("Board request failed: {message}"));
    }
    let output = serde_json::from_slice::<Value>(&reply.body)
        .ok()
        .and_then(|value| format_board(name, &value));
    match output {
        Some(output) => {
            out(&output);
            0
        }
        None => fail("Board response is invalid."),
    }
}

/// Write the error text, then its `config_invalid` JSON as the last stderr line.
fn report_config_error(error: &ConfigError) {
    eprintln!("Configuration error: {error}");
    eprintln!("{}", json!({"error": error.payload()}));
}

fn load() -> Result<Config, u8> {
    load_config(&refract_home()).map_err(|error| {
        report_config_error(&error);
        1
    })
}

/// The arguments of the hidden daemon that `serve --background` starts, or None when this process serves itself.
fn relaunch_args(args: &[OsString], windows: bool) -> Option<Vec<OsString>> {
    let background = args.iter().any(|argument| argument == "--background");
    (windows && background).then(|| {
        args.iter()
            .filter(|argument| *argument != "--background")
            .cloned()
            .collect()
    })
}

/// Start `serve` again with a hidden console, with its output in the service log. The daemon and the console programs
/// that it starts then open no window.
fn relaunch(args: &[OsString]) -> std::io::Result<()> {
    let home = refract_home();
    std::fs::create_dir_all(&home)?;
    let log = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(home.join(SERVICE_LOG))?;
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    crate::runner::processes::detached_command(&mut command);
    crate::runner::processes::keep_std_handles_private();
    command.spawn().map(drop)
}

/// The variables that no worker may inherit.
const DAEMON_SECRETS: [&str; 2] = ["REFRACT_TOKEN", "REFRACT_TELEGRAM_BOT_TOKEN"];

/// Python removes both secret variables from its environment at daemon start, so that no worker inherits them. A
/// process cannot do that here without `unsafe`, so the daemon starts again without the variables. A pipe on stdin
/// carries the Telegram bot token to it. On Unix the new image keeps the process ID. On Windows this process waits for
/// the daemon and returns its exit code. The daemon ends when this process ends.
fn serve_without_secrets() -> u8 {
    let mut command = match std::env::current_exe() {
        Ok(executable) => std::process::Command::new(executable),
        Err(error) => return fail(&format!("Cannot find the refract binary: {error}")),
    };
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let bare = args.is_empty();
    command.args(args);
    for name in DAEMON_SECRETS {
        command.env_remove(name);
    }
    let token = std::env::var("REFRACT_TELEGRAM_BOT_TOKEN").unwrap_or_default();
    if !token.trim().is_empty() {
        match token_pipe(token.trim()) {
            Ok(reader) => command.stdin(reader),
            Err(error) => return fail(&format!("Cannot pass the Telegram token: {error}")),
        };
        if bare {
            command.arg("serve");
        }
        command.arg("--telegram-token-stdin");
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let error = command.exec();
        fail(&format!("Cannot start the daemon: {error}"))
    }
    #[cfg(windows)]
    match crate::runner::processes::status_bound_to_this_process(&mut command) {
        Ok(status) => u8::try_from(status.code().unwrap_or(1)).unwrap_or(1),
        Err(error) => fail(&format!("Cannot start the daemon: {error}")),
    }
}

/// A closed pipe that holds `token`. The write ends before a reader exists, so the token must fit the pipe buffer.
fn token_pipe(token: &str) -> std::io::Result<std::io::PipeReader> {
    if token.len() > 4096 {
        return Err(std::io::Error::other("it is longer than 4096 bytes"));
    }
    let (reader, mut writer) = std::io::pipe()?;
    writer.write_all(token.as_bytes())?;
    Ok(reader)
}

fn serve(args: ServeArgs) -> u8 {
    if args.background {
        let raw: Vec<OsString> = std::env::args_os().skip(1).collect();
        if let Some(rest) = relaunch_args(&raw, cfg!(windows)) {
            return match relaunch(&rest) {
                Ok(()) => 0,
                Err(error) => fail(&format!("Failed: cannot start the daemon: {error}")),
            };
        }
    }
    if DAEMON_SECRETS
        .iter()
        .any(|name| std::env::var_os(name).is_some())
    {
        return serve_without_secrets();
    }
    let mut telegram_token = None;
    if args.telegram_token_stdin {
        let mut token = String::new();
        if let Err(error) = std::io::stdin().read_to_string(&mut token) {
            return fail(&format!("Cannot read the Telegram token: {error}"));
        }
        telegram_token = Some(token);
    }
    let config = match load() {
        Ok(config) => config,
        Err(code) => return code,
    };
    let host = args.host.unwrap_or_else(|| config.host.clone());
    let port = args.port.unwrap_or(config.port);
    if let Some(message) = service::bind_refusal(config.remote_access, &host) {
        eprintln!("{message}");
        return 2;
    }
    let address: IpAddr = match host.trim_matches(['[', ']']).parse() {
        Ok(address) => address,
        Err(_) if host.eq_ignore_ascii_case("localhost") => IpAddr::from([127, 0, 0, 1]),
        Err(_) => {
            eprintln!("Cannot bind host {host:?}: it is not an IP address.");
            return 2;
        }
    };
    let log_file = args.log_file.map(PathBuf::from);
    let _guard = match init_logging(
        &config.logging,
        log_file.as_deref(),
        args.log_level.as_deref(),
    ) {
        Ok(guard) => guard,
        Err(error) => return fail(&format!("Logging error: {error}")),
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => return fail(&format!("Cannot start the async runtime: {error}")),
    };
    match runtime.block_on(service::serve(config, address, port, telegram_token)) {
        Ok(()) => 0,
        Err(error) => {
            let message = error.to_string();
            tracing::error!(event = "cli.failed", error = %message, "Daemon terminated unexpectedly");
            // uvicorn exits 1 when it cannot bind and 3 when the startup fails.
            if message.starts_with("[Errno") {
                eprintln!("ERROR:    {message}");
                1
            } else {
                eprintln!("{message}");
                3
            }
        }
    }
}

/// The doctor payload and its exit code. It writes nothing and does not configure logging.
fn doctor_report(config: &Config) -> (Value, u8) {
    let logging = resolve_config(Some(&config.logging), None).ok();
    let mut writable_path = config.home.clone();
    while !writable_path.exists() {
        match writable_path.parent() {
            Some(parent) if parent != writable_path => writable_path = parent.to_path_buf(),
            _ => break,
        }
    }
    let home_writable = writable_path.is_dir()
        && std::fs::metadata(&writable_path)
            .is_ok_and(|metadata| !metadata.permissions().readonly());
    let path = std::env::var("PATH").unwrap_or_default();
    let mut targets = Map::new();
    let mut all_found = true;
    for target in &config.targets {
        let executable = refract_agent_cli::platform::which(&target.backend, &path)
            .map(|found| found.to_string_lossy().into_owned())
            .unwrap_or_default();
        all_found &= !executable.is_empty();
        targets.insert(
            target.id.clone(),
            json!({"backend": target.backend, "executable": executable}),
        );
    }
    let issues: Vec<Value> = config
        .profile_issues
        .iter()
        .map(|((profile, agent), issue)| {
            json!({
                "profile": profile,
                "agent": agent.clone().unwrap_or_default(),
                "loc": loc_text(&issue.loc),
                "message": issue.msg,
            })
        })
        .collect();
    let ok = home_writable && all_found && issues.is_empty();
    let payload = json!({
        "home": as_posix(&config.home),
        "home_writable": home_writable,
        "logging": {
            "level": logging.as_ref().map_or("", |settings| settings.level.as_str()),
            "file": logging
                .as_ref()
                .and_then(|settings| settings.file.as_ref())
                .map_or_else(String::new, |file| as_posix(file)),
        },
        "targets": targets,
        "profile_issues": issues,
    });
    (payload, u8::from(!ok))
}

fn doctor() -> u8 {
    let config = match load() {
        Ok(config) => config,
        Err(code) => return code,
    };
    let _guard = init_logging(&config.logging, None, None).ok();
    let (payload, code) = doctor_report(&config);
    let text = serde_json::to_string_pretty(&payload).unwrap_or_default();
    line(&ascii_escape(&text));
    tracing::info!(
        event = "doctor.completed",
        target_count = config.targets.len(),
        "Prerequisite check completed"
    );
    code
}

/// Probe the configured endpoint. It returns the status line and the exit code.
fn status_report(host: &str, port: u16) -> (String, u8) {
    let url = format!("http://{}", netloc(&connect_host(host), port));
    // Any HTTP reply means the port is served. Only a failed connection means stopped.
    let running = daemon_control::daemon_answers(host, port);
    let pid = running
        .then(daemon_control::read_daemon_file)
        .flatten()
        .filter(|info| info.host == connect_host(host) && info.port == port)
        .and_then(|info| info.pid);
    let text = format!(
        "{{\"running\": {running}, \"url\": {}, \"pid\": {}}}",
        ascii_escape(&json!(url).to_string()),
        pid.map_or_else(|| "null".to_owned(), |pid| pid.to_string())
    );
    (text, u8::from(!running))
}

fn status() -> u8 {
    match load_config(&refract_home()) {
        Ok(config) => {
            let (text, code) = status_report(&config.host, config.port);
            line(&text);
            code
        }
        Err(error) => fail(&format!("Configuration error: {error}")),
    }
}

fn stop_daemon(force: bool, out: &mut dyn FnMut(&str), quiet_missing: bool) -> bool {
    let Some(info) = daemon_control::read_daemon_file() else {
        let (host, port) = daemon_control::configured_endpoint();
        if daemon_control::port_open(&host, port) {
            out("Cannot stop the Refract daemon automatically. Stop it manually.");
            return false;
        }
        if !quiet_missing {
            out("Refract daemon is not running.");
        }
        return true;
    };
    let raw = match daemon_control::post_shutdown(
        &info.token,
        &info.host,
        info.port,
        daemon_control::SHUTDOWN_POST_TIMEOUT,
        force,
    ) {
        Shutdown::Gone => {
            if !quiet_missing {
                out("Refract daemon is not running.");
            }
            return true;
        }
        Shutdown::Failed(failure) => {
            match failure {
                ShutdownFailure::Http(code) => out(&format!(
                    "Failed: the daemon rejected shutdown (HTTP {code})."
                )),
                ShutdownFailure::Timeout => out("Failed: the shutdown request timed out."),
                ShutdownFailure::Unreachable => out("Failed: cannot reach the daemon."),
            }
            return false;
        }
        Shutdown::Reply(raw) => raw,
    };
    let Some((stopping, running, queued)) = daemon_control::shutdown_reply(&raw) else {
        out("Failed: the daemon sent an unreadable shutdown reply.");
        return false;
    };
    if !stopping {
        out(&format!(
            "Refused: {running} running, {queued} queued job(s)."
        ));
        return false;
    }
    let wait = if force {
        daemon_control::FORCED_STOP_WAIT
    } else {
        daemon_control::STOP_WAIT
    };
    if !daemon_control::wait_for_stop(&info.host, info.port, wait) {
        out("Failed: the daemon may still be stopping.");
        return false;
    }
    if force {
        out(&format!(
            "Stopped the Refract daemon. Forced stop: {running} running, {queued} queued job(s)."
        ));
    } else {
        out("Stopped the Refract daemon.");
    }
    true
}

/// Start the daemon through `service`, or else with `spawn`, and wait until it answers.
fn start_daemon_with(
    out: &mut dyn FnMut(&str),
    service: impl FnOnce() -> Result<bool, service::ServiceError>,
    spawn: impl FnOnce() -> std::io::Result<()>,
    answers: impl FnOnce() -> bool,
) -> bool {
    let by_service = service().unwrap_or_else(|error| {
        tracing::warn!(
            event = "cli.service_start_failed",
            "Service start failed; starting the daemon directly: {error}"
        );
        false
    });
    if !by_service && spawn().is_err() {
        out("Failed: could not start the Refract daemon.");
        return false;
    }
    if !answers() {
        out("Failed: the Refract daemon did not start in time.");
        return false;
    }
    out("Started the Refract daemon.");
    true
}

fn start_daemon(out: &mut dyn FnMut(&str)) -> bool {
    start_daemon_with(
        out,
        service::start_installed,
        daemon_control::spawn_serve,
        || {
            let (host, port) = daemon_control::configured_endpoint();
            daemon_control::wait_until_answers(&host, port, daemon_control::START_WAIT)
        },
    )
}

fn service_command(command: ServiceCommand) -> u8 {
    let (action, dry_run, force) = match command {
        ServiceCommand::Install { dry_run } => (Action::Install, dry_run, false),
        ServiceCommand::Uninstall { force, dry_run } => (Action::Uninstall, dry_run, force.force),
        ServiceCommand::Status => (Action::Status, false, false),
    };
    let input = match service::SpecInput::current() {
        Ok(input) => input,
        Err(error) => {
            line(&format!("Failed: {error}"));
            return 1;
        }
    };
    let spec = match service::build_spec(&input) {
        Ok(spec) => spec,
        Err(error) => {
            line(&format!("Failed: {error}"));
            return 1;
        }
    };
    let host: &dyn ServiceHost = &SystemHost;
    service::run_service(
        action,
        dry_run,
        force,
        &spec,
        host,
        Control {
            out: &mut |text| line(text),
            daemon_running: &|| {
                let (host, port) = daemon_control::configured_endpoint();
                daemon_control::daemon_answers(&host, port)
            },
            start: &mut |out| start_daemon(out),
            stop: &mut |force, out| stop_daemon(force, out, true),
        },
    )
}

fn stats(days: u32, raw_json: bool) -> u8 {
    let config = match load_config(&refract_home()) {
        Ok(config) => config,
        Err(error) => return fail(&format!("Configuration error: {error}")),
    };
    let offset = chrono::Local::now()
        .offset()
        .local_minus_utc()
        .div_euclid(60);
    let url = format!(
        "http://{}/dashboard/api/stats?days={days}&tz_offset_minutes={offset}",
        netloc(&connect_host(&config.host), config.port)
    );
    let Ok(reply) = daemon_control::request(&url, &[], None, Duration::from_secs(2), MAX_REPLY)
    else {
        return fail("Refract daemon is not running.");
    };
    if !reply.is_success() {
        let api_error = serde_json::from_slice::<Value>(&reply.body)
            .ok()
            .and_then(|value| value.get("error").map(shown))
            .unwrap_or(reply.reason);
        return fail(&format!(
            "Refract stats request failed: HTTP {}: {api_error}",
            reply.status
        ));
    }
    if raw_json {
        let _ = std::io::stdout().write_all(&reply.body);
        let _ = std::io::stdout().flush();
        return 0;
    }
    let Ok(payload) = serde_json::from_slice::<Value>(&reply.body) else {
        return fail("Refract stats response contains invalid JSON.");
    };
    match format_stats(days, &payload) {
        Some(text) => {
            out(&text);
            0
        }
        None => fail("Refract stats response has an unexpected shape."),
    }
}

fn format_stats(days: u32, payload: &Value) -> Option<String> {
    let work = payload.get("work_delegated")?;
    let saves = payload.get("failover_saves")?;
    let by_model = payload.get("tokens")?.get("by_model")?;
    let models = by_model
        .as_array()
        .map(Vec::len)
        .or_else(|| by_model.as_object().map(Map::len))?;
    let new_sessions = payload.get("new_sessions")?.get("total")?;
    let mut jobs = 0;
    for count in work.get("by_state")?.as_object()?.values() {
        jobs += count.as_i64()?;
    }
    let skipped = saves.get("skipped_targets")?.as_i64()?;
    let retries = saves.get("retries")?.as_i64()?;
    Some(format!(
        "Work delegated ({days} days): {jobs} jobs; {:.2} worker hours; {:.1}% success rate\n\
         Failover saves: {}\nTokens by model: {models} models\nNew worker sessions: {}\n",
        work.get("worker_hours")?.as_f64()?,
        work.get("success_rate")?.as_f64()? * 100.0,
        skipped + retries,
        shown(new_sessions)
    ))
}

fn install_command(action: InstallAction, args: &InstallArgs, source: Option<&str>) -> u8 {
    crate::installer::run(
        action,
        &args.hosts,
        &args.scope,
        source,
        args.dry_run,
        &mut |text| line(text),
    )
}

fn run(command: CliCommand) -> u8 {
    match command {
        CliCommand::Serve(args) => serve(args),
        CliCommand::Channel => crate::channel::channel(),
        CliCommand::Watch { path } => crate::watch::watch(path.as_deref()),
        CliCommand::Doctor => doctor(),
        CliCommand::Status => status(),
        CliCommand::Stop(option) => {
            u8::from(!stop_daemon(option.force, &mut |text| line(text), false))
        }
        CliCommand::Restart(option) => {
            let mut print = |text: &str| line(text);
            let restarted = stop_daemon(option.force, &mut print, true) && start_daemon(&mut print);
            u8::from(!restarted)
        }
        CliCommand::Service { command } => service_command(command),
        CliCommand::Ask { question, job } => ask(&question, job.job.as_deref()),
        CliCommand::UpdateSteps(job) => update_steps(job.job.as_deref()),
        CliCommand::Board { command } => board(command),
        CliCommand::Update { check } => crate::updater::run(check, &mut |text| line(text)),
        CliCommand::Install { args, source } => {
            install_command(InstallAction::Install, &args, source.as_deref())
        }
        CliCommand::Uninstall(args) => install_command(InstallAction::Uninstall, &args, None),
        CliCommand::Stats { days, json } => stats(days, json),
        CliCommand::Memory { command } => memory(command),
    }
}

/// Run one `refract` command from the process arguments. With no subcommand it serves, as Python does.
pub fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => {
            let _ = error.print();
            return ExitCode::from(u8::try_from(error.exit_code()).unwrap_or(2));
        }
    };
    if cli.version {
        line(crate::VERSION);
        return ExitCode::SUCCESS;
    }
    let command = cli
        .command
        .unwrap_or_else(|| CliCommand::Serve(ServeArgs::default()));
    ExitCode::from(run(command))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::Status;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("refract").chain(args.iter().copied()))
    }

    #[test]
    fn serve_takes_the_python_options() {
        let cli = parse(&[
            "serve",
            "--host",
            "127.0.0.1",
            "--port=9000",
            "--log-file",
            "-",
            "--log-level",
            "DEBUG",
        ])
        .unwrap();
        let Some(CliCommand::Serve(args)) = cli.command else {
            panic!("not serve");
        };
        assert_eq!(args.host.as_deref(), Some("127.0.0.1"));
        assert_eq!(args.port, Some(9000));
        assert_eq!(args.log_file.as_deref(), Some("-"));
        assert_eq!(args.log_level.as_deref(), Some("DEBUG"));
    }

    #[test]
    fn usage_errors_exit_two() {
        for args in [
            &["serve", "--port", "x"][..],
            &["serve", "--log-level", "LOUD"],
            &["serve", "--nope"],
            &["ask", "--bogus"],
            &["board"],
            &["board", "read"],
            &["service"],
            &["install"],
            &["stats", "--days", "2"],
            &["workspace", "prune"],
            &["board", "pull", "--phase", "2"],
            &["board", "diff"],
        ] {
            assert_eq!(parse(args).unwrap_err().exit_code(), 2, "{args:?}");
        }
    }

    #[test]
    fn every_subcommand_and_alias_of_argparse_parses() {
        for args in [
            &[][..],
            &["channel"],
            &["watch", "--path", "."],
            &["stop", "--forc"],
            &["restart", "--force"],
            &["service", "uninstall", "--force", "--dry-run"],
            &["ask", "- a list item?"],
            &["update-steps", "--job", "j"],
            &["board", "context"],
            &["update", "--check"],
            &[
                "install", "-p", "claude", "--host", "all", "--scope", "local", "--source", "x",
            ],
            &["uninstall", "-p", "claude", "--dry-run"],
            &["stats", "--days", "365", "--json"],
        ] {
            assert!(parse(args).is_ok(), "{args:?}: {:?}", parse(args).err());
        }
    }

    #[test]
    fn a_worker_url_replaces_the_ask_route() {
        let url = |ask: &str| worker_url(ask, "/steps");
        assert_eq!(url("http://h:1/ask").as_deref(), Some("http://h:1/steps"));
        assert_eq!(
            url("HTTP://h:1/x/ask/?q").as_deref(),
            Some("http://h:1/x/steps")
        );
        assert_eq!(url("https://h/other").as_deref(), Some("https://h/steps"));
        assert_eq!(url("ftp://h/ask"), None);
        assert_eq!(url("nonsense"), None);
    }

    #[test]
    fn the_environment_must_hold_both_ask_values() {
        let env = |name: &str| (name == "REFRACT_ASK_URL").then(|| "http://h/ask".to_owned());
        let message = worker_endpoint("ask", None, env).unwrap_err();
        assert_eq!(
            message,
            "refract ask requires REFRACT_ASK_URL and REFRACT_ASK_TOKEN."
        );
    }

    fn start(
        service: Result<bool, service::ServiceError>,
        answers: bool,
    ) -> (bool, bool, Vec<String>) {
        let mut spawned = false;
        let mut lines = Vec::new();
        let started = start_daemon_with(
            &mut |text| lines.push(text.to_owned()),
            || service,
            || {
                spawned = true;
                Ok(())
            },
            || answers,
        );
        (started, spawned, lines)
    }

    #[test]
    fn start_daemon_uses_the_service_and_else_spawns() {
        assert_eq!(
            start(Ok(true), true),
            (true, false, vec!["Started the Refract daemon.".to_owned()])
        );
        assert!(start(Err(service::ServiceError("x".into())), true).1);
        assert_eq!(
            start(Ok(false), false),
            (
                false,
                true,
                vec!["Failed: the Refract daemon did not start in time.".to_owned()]
            )
        );
    }

    // The relaunch and entry cases.
    #[test]
    fn only_a_background_serve_on_windows_relaunches() {
        let args: Vec<OsString> = ["serve", "--background", "--port", "1"]
            .map(OsString::from)
            .to_vec();
        let rest: Vec<OsString> = ["serve", "--port", "1"].map(OsString::from).to_vec();
        assert_eq!(relaunch_args(&args, true), Some(rest.clone()));
        assert_eq!(relaunch_args(&args, false), None);
        assert_eq!(relaunch_args(&rest, true), None);
    }

    #[test]
    fn the_ask_client_timeout_is_the_ask_timeout_plus_ten() {
        let seconds = |value| ask_client_timeout(value).map(|timeout| timeout.as_secs());
        assert_eq!(seconds(Some("45")), Some(55));
        assert_eq!(seconds(None), Some(310));
        assert_eq!(seconds(Some("soon")), None);
    }

    const RELAUNCH_HOME_PROBE: &str = "relaunch-home-probe";
    const RELAUNCHED_PROBE: &str = "relaunched-probe";

    fn probe_requested(marker: &str) -> bool {
        std::env::args().any(|argument| argument == marker)
    }

    /// The child of the relaunch test. It calls `relaunch` under the REFRACT_HOME that the test set.
    #[test]
    fn relaunch_home_probe() {
        if !probe_requested(RELAUNCH_HOME_PROBE) {
            return;
        }
        let args = [
            "--exact",
            "cli::tests::relaunched_probe",
            RELAUNCHED_PROBE,
            "--nocapture",
        ]
        .map(OsString::from);
        relaunch(&args).unwrap();
    }

    /// The process that `relaunch` starts. It reports its standard input on both output streams.
    #[test]
    fn relaunched_probe() {
        if !probe_requested(RELAUNCHED_PROBE) {
            return;
        }
        let mut input = Vec::new();
        std::io::stdin().read_to_end(&mut input).unwrap();
        let _ = writeln!(std::io::stdout(), "relaunched stdin={}", input.len());
        let _ = writeln!(std::io::stderr(), "relaunched stderr");
    }

    #[test]
    fn a_relaunch_runs_with_an_empty_input_and_logs_to_the_service_log() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "cli::tests::relaunch_home_probe",
                RELAUNCH_HOME_PROBE,
            ])
            .env("REFRACT_HOME", &home)
            .stdin(Stdio::piped())
            .output()
            .unwrap()
            .status;
        assert!(status.success());
        let log = home.join(SERVICE_LOG);
        let logged = || std::fs::read_to_string(&log).unwrap_or_default();
        let complete = crate::runner::test_support::wait_until(Duration::from_secs(30), || {
            logged().contains("test result:")
        });
        assert!(complete, "{}", logged());
        assert!(logged().contains("relaunched stdin=0"), "{}", logged());
        assert!(logged().contains("relaunched stderr"), "{}", logged());
    }

    #[test]
    fn doctor_lists_profile_issues_and_fails() {
        let dir = tempfile::tempdir().unwrap();
        let config = crate::config::test_support::load_ok(
            dir.path(),
            "schema_version = 4\n\n[daemon]\ndefault_profile = \"b\"\n\n\
             [[targets]]\nid = \"t1\"\nbackend = \"codex\"\n\n[[targets]]\nid = \"t2\"\nbackend = \"pi\"\n\n\
             [profiles.b]\nworker = \"t1\"\nadvise = \"t2\"\n\n\
             [profiles.a]\nadvise = \"t1\"\nx = \"zzz\"\n\n[profiles.c]\nextends = \"nope\"\n",
        );
        let (payload, code) = doctor_report(&config);
        assert_eq!(code, 1);
        assert_eq!(
            payload["profile_issues"],
            json!([
                {"profile": "c", "agent": "", "loc": "profiles.c.extends",
                 "message": "Profile extends unknown parent"},
                {"profile": "a", "agent": "x", "loc": "profiles.a.x.targets.0",
                 "message": "Profile agent has invalid targets"},
            ])
        );
    }

    #[test]
    fn the_status_line_of_a_stopped_daemon_is_the_python_json() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        assert_eq!(
            status_report("0.0.0.0", port),
            (
                format!(
                    "{{\"running\": false, \"url\": \"http://127.0.0.1:{port}\", \"pid\": null}}"
                ),
                1
            )
        );
    }

    const MEMORY_ADD: [&str; 11] = [
        "memory",
        "add",
        "--tier",
        "global",
        "--kind",
        "style",
        "--confidence",
        "stated",
        "--title",
        "-t",
        "--pin",
    ];

    fn help(args: &[&str]) -> String {
        let error = parse(args).unwrap_err();
        assert_eq!(error.exit_code(), 0, "{args:?}");
        error.to_string()
    }

    #[test]
    fn memory_help_names_the_commands_and_the_add_flags() {
        assert!(help(&["--help"]).contains("\n  memory "));
        let text = help(&["memory", "--help"]);
        for name in ["add", "supersede", "search", "show", "summary"] {
            assert!(text.contains(&format!("\n  {name} ")), "{name}: {text}");
        }
        let text = help(&["memory", "add", "--help"]);
        for flag in [
            "--tier",
            "--kind",
            "--confidence",
            "--title",
            "--supersedes",
            "--pin",
            "--path",
        ] {
            assert!(text.contains(flag), "{flag}: {text}");
        }
    }

    #[test]
    fn memory_search_takes_several_words() {
        let args = ["memory", "search", "two", "words", "--tier", "global"];
        assert!(parse(&args).is_ok(), "{:?}", parse(&args).err());
        assert!(parse(&["memory", "search"]).is_err());
    }

    #[test]
    fn memory_commands_take_their_flags() {
        for args in [
            &MEMORY_ADD[..],
            &["memory", "supersede", "M-0001", "--path", "."],
            &[
                "memory",
                "search",
                "two words",
                "--tier",
                "project",
                "--limit",
                "3",
            ],
            &["memory", "show", "M-0001"],
            &["memory", "summary", "--max-bytes", "10", "--path", "."],
        ] {
            assert!(parse(args).is_ok(), "{args:?}: {:?}", parse(args).err());
        }
        for (at, value) in [(3, "team"), (5, "rule"), (7, "guessed")] {
            let mut args = MEMORY_ADD;
            args[at] = value;
            let error = parse(&args).unwrap_err();
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::InvalidValue,
                "{value}"
            );
        }
    }

    fn memory_command(args: &[&str]) -> MemoryCommand {
        let Some(CliCommand::Memory { command }) = parse(args).unwrap().command else {
            panic!("not memory");
        };
        command
    }

    #[test]
    fn a_worker_can_read_memory_but_not_write_it() {
        for args in [&MEMORY_ADD[..], &["memory", "supersede", "M-0001"]] {
            let command = memory_command(args);
            assert!(write_refused(&command, Some("job")), "{args:?}");
            assert!(!write_refused(&command, None), "{args:?}");
            // The refusal comes first: standard input is not read and the store is not touched.
            let code = memory_with(command, Some("job"), || panic!("read standard input"));
            assert_eq!(code, 1, "{args:?}");
        }
        for args in [
            &["memory", "search", "q"][..],
            &["memory", "show", "M-0001"],
            &["memory", "summary"],
        ] {
            assert!(
                !write_refused(&memory_command(args), Some("job")),
                "{args:?}"
            );
        }
    }

    #[test]
    fn a_shown_entry_has_its_heading_fields_and_reason() {
        let mut entry = Entry {
            tier: Tier::Project,
            id: "M-0001".to_owned(),
            kind: Kind::Style,
            status: Status::Active,
            date: "2026-12-28".to_owned(),
            confidence: Confidence::Chosen,
            title: "Tabs".to_owned(),
            reason: "Why.".to_owned(),
            pinned: true,
        };
        assert_eq!(
            entry_text(&entry),
            "M-0001: Tabs\nTier: project\nKind: style\nStatus: active\nDate: 2026-12-28\n\
             Confidence: chosen\nPinned: yes\n\nWhy.\n"
        );
        entry.date.clear();
        entry.reason.clear();
        entry.pinned = false;
        assert!(entry_text(&entry).ends_with("Confidence: chosen\nPinned: no\n"));
        assert!(!entry_text(&entry).contains("Date"));
    }
}
