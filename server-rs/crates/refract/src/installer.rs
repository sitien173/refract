//! Install and remove the Refract plugin through the Claude Code CLI.
//! It also holds the file lock and the atomic file replace that the updater shares.
//!
//! The Python module also reads the Git root, the commit, and the version of each install that it finds. No code uses
//! them, so this module does not read them.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;
use std::time::Duration;

use refract_agent_cli::platform::{process_path, which};
use regex::Regex;
use serde_json::{Map, Value};

use crate::config::load::expand_user;
use crate::config::refract_home;
use crate::runner::processes::{
    CommandError, prepare_command, process_group_command, run_captured,
};
use crate::runner::projects::resolve_path;

pub const DEFAULT_SOURCE: &str = "https://github.com/sitien173/refract";
const MARKETPLACE_REPO: &str = "sitien173/refract";
const MARKETPLACE: &str = "refract";
const PLUGIN_ID: &str = "refract@refract";
const HOSTS: [&str; 1] = ["claude"];
const MARKETPLACE_KEYS: [&str; 3] = ["path", "url", "source"];
const SOURCE_KEYS: [&str; 4] = ["repo", "path", "url", "source"];
const LIST_TIMEOUT: Duration = Duration::from_secs(15);
const APPLY_TIMEOUT: Duration = Duration::from_secs(300);
const REPLACE_ATTEMPTS: u32 = 10;
const REPLACE_RETRY_DELAY: Duration = Duration::from_millis(50);

/// The user information of a URL, which can hold a password or a token.
static USERINFO_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"://[^/\s"'?#]*@"#).expect("a valid pattern"));

/// `text` without the user information of its URLs, for output.
fn redact(text: &str) -> std::borrow::Cow<'_, str> {
    USERINFO_RE.replace_all(text, "://")
}

static GITHUB_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:(?:git\+)?https://(?:www\.)?|git:|ssh://git@|git@)?github\.com[/:]sitien173/refract(?:\.git)?/?\z",
    )
    .expect("a valid pattern")
});

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Install,
    Uninstall,
}

struct Step {
    argv: Vec<String>,
    undo: Option<Vec<String>>,
}

enum Plan {
    Failed(String),
    Noop(&'static str),
    Run {
        steps: Vec<Step>,
        done: &'static str,
        notes: Vec<String>,
    },
}

/// A marketplace source that the installer trusts.
#[derive(Debug, PartialEq, Eq)]
enum Source {
    Github,
    Clone(PathBuf),
}

fn is_remote(source: &str) -> bool {
    source.contains("://") || source.starts_with("git@")
}

/// The default URL, a URL or git address as given, or a local path made absolute.
fn resolve_source(value: Option<&str>) -> String {
    match value {
        None => DEFAULT_SOURCE.to_owned(),
        Some(value) if is_remote(value) => value.to_owned(),
        Some(value) => {
            let path = expand_user(Path::new(value));
            resolve_path(&std::path::absolute(&path).unwrap_or(path))
                .to_string_lossy()
                .into_owned()
        }
    }
}

/// The Claude marketplace argument: the short repo name for the default source.
fn marketplace_arg(source: &str) -> &str {
    if source == DEFAULT_SOURCE {
        MARKETPLACE_REPO
    } else {
        source
    }
}

/// Split comma lists, expand `all` to the hosts on the search path, and dedupe in first-seen order. None means an
/// unknown host.
fn expand_hosts(values: &[String], present: &dyn Fn(&str) -> bool) -> Option<Vec<&'static str>> {
    let mut hosts: Vec<&'static str> = Vec::new();
    for token in values.iter().flat_map(|value| value.split(',')) {
        let token = token.trim();
        let names: Vec<&'static str> = if token == "all" {
            HOSTS.into_iter().filter(|host| present(host)).collect()
        } else {
            vec![HOSTS.into_iter().find(|host| *host == token)?]
        };
        for name in names {
            if !hosts.contains(&name) {
                hosts.push(name);
            }
        }
    }
    Some(hosts)
}

// --- subprocess and source helpers ------------------------------------------------

/// The command for `argv`, with Git prompts off. npm-style `.cmd` shims run through their `.ps1` shim.
fn command_for(argv: &[String], path: &str, keep_ssh_command: bool) -> io::Result<Command> {
    let executable = which(&argv[0], path)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "not on the search path"))?;
    let mut resolved = vec![executable.into_os_string()];
    resolved.extend(argv[1..].iter().map(Into::into));
    let prepared = prepare_command(&resolved)?;
    let mut command = Command::new(&prepared[0]);
    command.args(&prepared[1..]).env("GIT_TERMINAL_PROMPT", "0");
    if !keep_ssh_command {
        command.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
    }
    if prepared != resolved {
        process_group_command(&mut command);
    }
    Ok(command)
}

fn run_command(argv: &[String], timeout: Duration) -> Result<(i32, String, String), CommandError> {
    let keep_ssh_command = std::env::var_os("GIT_SSH_COMMAND").is_some();
    let mut command =
        command_for(argv, &process_path(), keep_ssh_command).map_err(CommandError::Io)?;
    run_captured(&mut command, timeout)
}

/// Quote `argv` like Python `shlex.join`.
fn shell_join(argv: &[String]) -> String {
    let quote = |word: &String| {
        let safe = |c: char| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c);
        if !word.is_empty() && word.chars().all(safe) {
            word.clone()
        } else {
            format!("'{}'", word.replace('\'', "'\"'\"'"))
        }
    };
    argv.iter().map(quote).collect::<Vec<_>>().join(" ")
}

/// The path of a `file` URL without a host.
fn file_url_path(text: &str) -> Option<PathBuf> {
    let url = reqwest::Url::parse(text).ok()?;
    url.host_str().is_none().then(|| url.to_file_path().ok())?
}

/// The trusted source that `text` names: the Refract repository or an absolute local path.
fn parse_source(text: &str) -> Option<Source> {
    let text = text.trim();
    if text.is_empty() || text.starts_with('-') {
        return None;
    }
    if GITHUB_RE.is_match(text) {
        return Some(Source::Github);
    }
    let path = if text.starts_with("file://") {
        file_url_path(text)?
    } else {
        expand_user(Path::new(text))
    };
    path.is_absolute().then_some(Source::Clone(path))
}

fn text_of<'a>(item: &'a Map<String, Value>, key: &str) -> &'a str {
    item.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn plugin_items(data: &Value) -> Vec<&Map<String, Value>> {
    let list = ["plugins", "installed", "marketplaces"]
        .iter()
        .find_map(|key| data.get(key).and_then(Value::as_array))
        .or_else(|| data.as_array());
    list.map(|items| items.iter().filter_map(Value::as_object).collect())
        .unwrap_or_default()
}

fn plugin_id(item: &Map<String, Value>) -> &str {
    match text_of(item, "id") {
        "" => text_of(item, "name"),
        id => id,
    }
}

fn item_name(item: &Map<String, Value>) -> &str {
    plugin_id(item).split('@').next().unwrap_or_default()
}

fn item_marketplace(item: &Map<String, Value>) -> &str {
    match text_of(item, "marketplace") {
        "" => plugin_id(item)
            .split_once('@')
            .map_or("", |(_, market)| market),
        market => market,
    }
}

/// True when the item has no scope or the scope `scope`.
fn in_scope(item: &Map<String, Value>, scope: &str) -> bool {
    item.get("scope")
        .and_then(Value::as_str)
        .is_none_or(|have| have == scope)
}

fn marketplace_source(entry: &Map<String, Value>) -> Option<Source> {
    let repo = text_of(entry, "repo").trim();
    if !repo.is_empty() && !repo.starts_with('-') {
        return parse_source(&format!("github.com/{repo}"));
    }
    let value = MARKETPLACE_KEYS.iter().find_map(|key| entry.get(*key))?;
    parse_source(value.as_str()?)
}

fn source_text(entry: &Map<String, Value>) -> String {
    match SOURCE_KEYS.iter().find_map(|key| entry.get(*key)) {
        None => "unknown".to_owned(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    }
}

fn same_source(entry: &Map<String, Value>, source: &str) -> bool {
    match (marketplace_source(entry), parse_source(source)) {
        (Some(Source::Github), Some(Source::Github)) => true,
        (Some(Source::Clone(have)), Some(Source::Clone(want))) => {
            resolve_path(&have) == resolve_path(&want)
        }
        (Some(_), Some(_)) => false,
        _ => SOURCE_KEYS.iter().any(|key| {
            let have = entry.get(*key).and_then(Value::as_str);
            have == Some(source) || have == Some(marketplace_arg(source))
        }),
    }
}

fn is_refract_package(path: &Path) -> bool {
    [path.join("package.json"), path.join("plugin/package.json")]
        .iter()
        .filter_map(|file| std::fs::read(file).ok())
        .filter_map(|data| serde_json::from_slice::<Value>(&data).ok())
        .any(|package| package.get("name").and_then(Value::as_str) == Some("refract"))
}

fn is_refract_source(entry: &Map<String, Value>) -> bool {
    match marketplace_source(entry) {
        Some(Source::Github) => true,
        Some(Source::Clone(path)) => is_refract_package(&path),
        None => false,
    }
}

/// An exclusive lock on a file. The drop releases it.
#[derive(Debug)]
pub struct FileLock(File);

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// Take an exclusive lock on `path` without waiting. None means that another process holds it. A lock file that
/// cannot be opened is an error. So is a link, because the lock must not create or lock the target of the link.
pub fn file_lock(path: &Path) -> io::Result<Option<FileLock>> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err(io::Error::other(format!("{} is a symlink", path.display())));
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    let file = options.open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(FileLock(file))),
        Err(TryLockError::WouldBlock | TryLockError::Error(_)) => Ok(None),
    }
}

fn link_error(path: &Path) -> io::Error {
    io::Error::other(format!("{} is a link", path.display()))
}

/// True for a symlink, and on Windows also for a junction.
pub(crate) fn is_link(path: &Path) -> bool {
    #[cfg(windows)]
    if junction::exists(path).unwrap_or(false) {
        return true;
    }
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

/// Replace `path` with `bytes`. Refuse a link. Try again while a reader on Windows holds the file open.
pub fn atomic_replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if is_link(path) {
        return Err(link_error(path));
    }
    let parent = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let mut temporary = tempfile::Builder::new()
        .prefix(&format!(".{name}-"))
        .suffix(".tmp")
        .tempfile_in(parent)?;
    temporary.write_all(bytes)?;
    temporary.flush()?;
    // Without this, a power loss after the rename can leave an empty file.
    temporary.as_file().sync_all()?;
    if is_link(path) {
        return Err(link_error(path));
    }
    let mut attempt = 1;
    loop {
        match temporary.persist(path) {
            Ok(_) => return Ok(()),
            Err(failed)
                if failed.error.kind() == io::ErrorKind::PermissionDenied
                    && attempt < REPLACE_ATTEMPTS =>
            {
                temporary = failed.file;
                attempt += 1;
                std::thread::sleep(REPLACE_RETRY_DELAY);
            }
            Err(failed) => return Err(failed.error),
        }
    }
}

// --- plans and execution ------------------------------------------------------------

/// `<host> plugin <words> <flag> <scope>`.
fn plugin_command(host: &str, words: &[&str], flag: &str, scope: &str) -> Vec<String> {
    let mut argv = vec![host, "plugin"];
    argv.extend(words);
    argv.extend([flag, scope]);
    argv.into_iter().map(str::to_owned).collect()
}

fn find_marketplace(markets: &Value) -> Option<&Map<String, Value>> {
    plugin_items(markets)
        .into_iter()
        .find(|market| text_of(market, "name") == MARKETPLACE)
}

type RunHostCommand<'a> =
    &'a dyn Fn(&[String], Duration) -> Result<(i32, String, String), CommandError>;

/// What one install or uninstall uses. Tests replace the host commands.
struct Installer<'a> {
    lock_path: PathBuf,
    present: &'a dyn Fn(&str) -> bool,
    run: RunHostCommand<'a>,
    out: &'a mut dyn FnMut(&str),
}

impl Installer<'_> {
    fn host_json(&self, host: &str, words: &[&str]) -> Result<Value, String> {
        let mut argv = vec![host.to_owned(), "plugin".to_owned()];
        argv.extend(words.iter().map(|word| (*word).to_owned()));
        match (self.run)(&argv, LIST_TIMEOUT) {
            Err(CommandError::TimedOut) => Err("timeout".to_owned()),
            Err(CommandError::Io(_)) => Err("cannot run".to_owned()),
            Ok((0, stdout, _)) => {
                serde_json::from_str(&stdout).map_err(|_| "malformed output".to_owned())
            }
            Ok((code, _, _)) => Err(format!("exit {code}")),
        }
    }

    fn marketplaces(&self, host: &str) -> Result<Value, String> {
        self.host_json(host, &["marketplace", "list", "--json"])
            .map_err(|_| "cannot list marketplaces".to_owned())
    }

    /// Whether the plugin is installed in `scope`, or the reason why the installer cannot tell.
    fn installed(&self, host: &str, scope: &str) -> Result<bool, String> {
        let plugins = self
            .host_json(host, &["list", "--json"])
            .map_err(|detail| match detail.as_str() {
                "cannot run" => format!("cannot run {host}"),
                _ => format!("cannot list plugins: {detail}"),
            })?;
        let items = plugin_items(&plugins);
        // `refract@other` is a different plugin.
        Ok(items
            .iter()
            .any(|item| plugin_id(item) == PLUGIN_ID && in_scope(item, scope)))
    }

    fn plan_install(&self, host: &str, source: &str, scope: &str) -> Result<Plan, String> {
        if self.installed(host, scope)? {
            return Ok(Plan::Noop("already installed"));
        }
        let command = |words: &[&str], flag: &str| plugin_command(host, words, flag, scope);
        let markets = self.marketplaces(host)?;
        let mut steps = Vec::new();
        match find_marketplace(&markets) {
            None => steps.push(Step {
                argv: command(&["marketplace", "add", marketplace_arg(source)], "--scope"),
                undo: Some(command(&["marketplace", "remove", MARKETPLACE], "--scope")),
            }),
            Some(entry) if !same_source(entry, source) => {
                return Err(format!(
                    "marketplace {MARKETPLACE} has source {}, wanted {}",
                    source_text(entry),
                    marketplace_arg(source)
                ));
            }
            Some(_) => {}
        }
        steps.push(Step {
            argv: command(&["install", PLUGIN_ID], "-s"),
            undo: Some(command(&["uninstall", PLUGIN_ID], "-s")),
        });
        Ok(Plan::Run {
            steps,
            done: "installed",
            notes: Vec::new(),
        })
    }

    /// The step that removes the marketplace, None when there is no marketplace, or why the marketplace stays.
    fn marketplace_removal(&self, host: &str, scope: &str) -> Result<Option<Step>, String> {
        let markets = self.marketplaces(host);
        let plugins = self.host_json(host, &["list", "--json"]);
        let (Ok(markets), Ok(plugins)) = (markets, plugins) else {
            return Err("cannot confirm it is unused".to_owned());
        };
        let Some(entry) = find_marketplace(&markets) else {
            return Ok(None);
        };
        if !is_refract_source(entry) {
            return Err(format!(
                "source {} is not a Refract source",
                source_text(entry)
            ));
        }
        let is_target =
            |item: &Map<String, Value>| item_name(item) == "refract" && in_scope(item, scope);
        if plugin_items(&plugins)
            .iter()
            .any(|item| item_marketplace(item) == MARKETPLACE && !is_target(item))
        {
            return Err("another plugin from it is still installed".to_owned());
        }
        Ok(Some(Step {
            argv: plugin_command(
                host,
                &["marketplace", "remove", MARKETPLACE],
                "--scope",
                scope,
            ),
            undo: None,
        }))
    }

    fn plan_uninstall(&self, host: &str, scope: &str) -> Result<Plan, String> {
        if !self.installed(host, scope)? {
            return Ok(Plan::Noop("not installed"));
        }
        let mut steps = vec![Step {
            argv: plugin_command(host, &["uninstall", PLUGIN_ID], "-s", scope),
            undo: Some(plugin_command(host, &["install", PLUGIN_ID], "-s", scope)),
        }];
        let mut notes = Vec::new();
        match self.marketplace_removal(host, scope) {
            Ok(step) => steps.extend(step),
            Err(reason) => notes.push(format!("marketplace {MARKETPLACE} kept: {reason}")),
        }
        Ok(Plan::Run {
            steps,
            done: "removed",
            notes,
        })
    }

    /// Run one command that changes the host. The error is the reason of the failure.
    fn apply(&self, argv: &[String]) -> Result<(), String> {
        match (self.run)(argv, APPLY_TIMEOUT) {
            Err(CommandError::TimedOut) => Err(format!("{} timed out", argv[0])),
            Err(CommandError::Io(_)) => Err(format!("cannot run {}", argv[0])),
            Ok((0, _, _)) => Ok(()),
            Ok((code, _, stderr)) => {
                // Redact before the cut, so that the cut cannot leave half of a credential.
                let detail: String = redact(&stderr)
                    .trim()
                    .lines()
                    .next_back()
                    .unwrap_or_default()
                    .chars()
                    .take(200)
                    .collect();
                let suffix = if detail.is_empty() {
                    String::new()
                } else {
                    format!(": {detail}")
                };
                Err(format!("{} exited {code}{suffix}", shell_join(argv)))
            }
        }
    }

    fn say(&mut self, host: &str, text: &str) {
        (self.out)(&format!("{host}: {}", redact(text)));
    }

    fn execute(&mut self, host: &str, plan: Plan, dry_run: bool) -> bool {
        let (steps, done, notes) = match plan {
            Plan::Failed(reason) => {
                self.say(host, &format!("failed: {reason}"));
                return false;
            }
            Plan::Noop(text) => {
                self.say(host, text);
                return true;
            }
            Plan::Run { steps, done, notes } => (steps, done, notes),
        };
        for note in notes {
            self.say(host, &format!("note: {note}"));
        }
        if dry_run {
            for step in &steps {
                self.say(host, &format!("would run: {}", shell_join(&step.argv)));
            }
            self.say(host, "skipped (dry run)");
            return true;
        }
        for (index, step) in steps.iter().enumerate() {
            if let Err(reason) = self.apply(&step.argv) {
                self.say(host, &format!("failed: {reason}"));
                let applied = &steps[..index];
                for step in applied {
                    self.say(host, &format!("applied: {}", shell_join(&step.argv)));
                }
                for undo in applied.iter().rev().filter_map(|step| step.undo.as_ref()) {
                    self.say(host, &format!("undo: {}", shell_join(undo)));
                }
                return false;
            }
        }
        self.say(host, done);
        true
    }

    fn run_hosts(
        &mut self,
        action: Action,
        hosts: &[&'static str],
        source: &str,
        scope: &str,
        dry_run: bool,
    ) -> u8 {
        (self.out)(&format!("hosts: {}", hosts.join(", ")));
        if scope != "user" {
            let directory = std::env::current_dir().unwrap_or_default();
            (self.out)(&format!("directory: {}", directory.display()));
        }
        let mut failed = false;
        for host in hosts {
            let plan = if !(self.present)(host) {
                Err("not on PATH".to_owned())
            } else if action == Action::Install {
                self.plan_install(host, source, scope)
            } else {
                self.plan_uninstall(host, scope)
            };
            failed |= !self.execute(host, plan.unwrap_or_else(Plan::Failed), dry_run);
        }
        u8::from(failed)
    }

    /// Install or uninstall the plugin on each requested host. Returns the exit code 0, 1, or 2.
    fn run(
        &mut self,
        action: Action,
        hosts: &[String],
        scope: &str,
        source: Option<&str>,
        dry_run: bool,
    ) -> u8 {
        let Some(hosts) = expand_hosts(hosts, self.present) else {
            eprintln!("-p takes {}, or all", HOSTS.join(", "));
            return 2;
        };
        if hosts.is_empty() {
            (self.out)("No host CLI found on PATH.");
            return 1;
        }
        match file_lock(&self.lock_path) {
            Err(_) => {
                let path = self.lock_path.display().to_string();
                (self.out)(&format!("Failed: cannot open {path}. Nothing was changed."));
                1
            }
            Ok(None) => {
                (self.out)("Another refract update or install is running.");
                1
            }
            Ok(Some(_lock)) => {
                self.run_hosts(action, &hosts, &resolve_source(source), scope, dry_run)
            }
        }
    }
}

/// The lock that an install, an uninstall, and an update share.
pub fn update_lock_path(home: &Path) -> PathBuf {
    home.join("update.lock")
}

/// Run `refract install` or `refract uninstall` and return the exit code.
pub fn run(
    action: Action,
    hosts: &[String],
    scope: &str,
    source: Option<&str>,
    dry_run: bool,
    out: &mut dyn FnMut(&str),
) -> u8 {
    Installer {
        lock_path: update_lock_path(&refract_home()),
        present: &|host| which(host, &process_path()).is_some(),
        run: &run_command,
        out,
    }
    .run(action, hosts, scope, source, dry_run)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use serde_json::json;

    use super::*;

    const ADD: &str = "claude plugin marketplace add sitien173/refract --scope user";
    const INSTALL: &str = "claude plugin install refract@refract -s user";

    /// A host CLI that answers the list commands from its data and records every command.
    struct Host {
        present: bool,
        plugins: Value,
        markets: Option<Value>,
        fail: &'static str,
        launches: bool,
        calls: RefCell<Vec<String>>,
        dir: tempfile::TempDir,
    }

    impl Host {
        fn new(plugins: Value, markets: Value) -> Self {
            Self {
                present: true,
                plugins,
                markets: Some(markets),
                fail: "",
                launches: true,
                calls: RefCell::default(),
                dir: tempfile::tempdir().unwrap(),
            }
        }

        fn lock_path(&self) -> PathBuf {
            update_lock_path(&self.dir.path().join("refract-home"))
        }

        fn answer(&self, argv: &[String]) -> Result<(i32, String, String), CommandError> {
            if !self.launches {
                return Err(CommandError::Io(io::Error::other("no launcher")));
            }
            let joined = argv.join(" ");
            self.calls.borrow_mut().push(joined.clone());
            let ok = |text: String| Ok((0, text, String::new()));
            if joined.ends_with("marketplace list --json") {
                return match &self.markets {
                    Some(markets) => ok(markets.to_string()),
                    None => Ok((1, String::new(), String::new())),
                };
            }
            if joined.ends_with("list --json") {
                return ok(self.plugins.to_string());
            }
            if !self.fail.is_empty() && joined.contains(self.fail) {
                return Ok((1, String::new(), "first\nlast line\n".to_owned()));
            }
            ok(String::new())
        }

        fn run_with(
            &self,
            action: Action,
            hosts: &[&str],
            scope: &str,
            source: Option<&str>,
            dry_run: bool,
        ) -> (u8, Vec<String>) {
            let mut lines = Vec::new();
            let hosts: Vec<String> = hosts.iter().map(|host| (*host).to_owned()).collect();
            let code = Installer {
                lock_path: self.lock_path(),
                present: &|_| self.present,
                run: &|argv, _| self.answer(argv),
                out: &mut |text| lines.push(text.to_owned()),
            }
            .run(action, &hosts, scope, source, dry_run);
            (code, lines)
        }

        fn run(&self, action: Action) -> (u8, Vec<String>) {
            self.run_with(action, &["claude"], "user", None, false)
        }

        /// The commands that change the host.
        fn mutating(&self) -> Vec<String> {
            let calls = self.calls.borrow();
            let changes = calls.iter().filter(|call| !call.ends_with("list --json"));
            changes.cloned().collect()
        }
    }

    fn plugin(scope: &str) -> Value {
        json!({"id": "refract@refract", "scope": scope})
    }

    fn github() -> Value {
        json!([{"name": "refract", "repo": "sitien173/refract"}])
    }

    fn installed() -> Host {
        Host::new(json!([plugin("user")]), github())
    }

    fn has(lines: &[String], text: &str) -> bool {
        lines.iter().any(|line| line == text)
    }

    #[test]
    fn atomic_replace_creates_a_missing_file_and_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("note.md");
        atomic_replace(&path, b"new").unwrap();
        assert_eq!(std::fs::read(&path).ok(), Some(b"new".to_vec()));
    }

    #[test]
    fn atomic_replace_overwrites_a_file_and_leaves_no_temporary() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("note.md");
        std::fs::write(&path, b"old and longer").unwrap();
        atomic_replace(&path, b"new").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn atomic_replace_refuses_a_linked_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.md");
        let link = dir.path().join("note.md");
        std::fs::write(&target, b"old").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &link).unwrap();
        #[cfg(windows)]
        if std::os::windows::fs::symlink_file(&target, &link).is_err() {
            return;
        }
        assert!(atomic_replace(&link, b"new").is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"old");
        assert!(is_link(&link));
    }

    #[test]
    fn atomic_replace_keeps_the_content_when_the_temporary_cannot_be_written() {
        let dir = tempfile::tempdir().unwrap();
        // The name fits the 255 limit of a file name, but the longer temporary name does not.
        let path = dir.path().join("n".repeat(250));
        std::fs::write(&path, b"old").unwrap();
        assert!(atomic_replace(&path, b"new").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
    }

    #[test]
    fn install_and_uninstall_pass_the_scope() {
        for scope in ["user", "project", "local"] {
            let host = Host::new(json!([]), json!([]));
            let (code, lines) = host.run_with(Action::Install, &["claude"], scope, None, false);
            assert_eq!(code, 0);
            assert_eq!(
                host.mutating(),
                [
                    format!("claude plugin marketplace add sitien173/refract --scope {scope}"),
                    format!("claude plugin install refract@refract -s {scope}"),
                ]
            );
            assert_eq!(
                lines.iter().any(|line| line.starts_with("directory: ")),
                scope != "user"
            );

            let host = Host::new(json!([plugin(scope)]), github());
            let (code, lines) = host.run_with(Action::Uninstall, &["claude"], scope, None, false);
            assert_eq!(code, 0);
            assert_eq!(
                host.mutating(),
                [
                    format!("claude plugin uninstall refract@refract -s {scope}"),
                    format!("claude plugin marketplace remove refract --scope {scope}"),
                ]
            );
            assert!(has(&lines, "claude: removed"));
        }
    }

    #[test]
    fn a_local_source_becomes_an_absolute_path() {
        let host = Host::new(json!([]), json!([]));
        let clone = host.dir.path().join("clone");
        std::fs::create_dir(&clone).unwrap();
        let source = clone.join("..").join("clone");
        let (code, _) = host.run_with(
            Action::Install,
            &["claude"],
            "user",
            Some(source.to_str().unwrap()),
            false,
        );
        assert_eq!(code, 0);
        assert_eq!(
            host.mutating()[0],
            format!(
                "claude plugin marketplace add {} --scope user",
                resolve_path(&clone).display()
            )
        );
        let missing = PathBuf::from(resolve_source(Some("no-such-folder")));
        assert!(missing.is_absolute(), "{missing:?}");
    }

    #[test]
    fn the_host_list_takes_commas_repeats_and_all() {
        for hosts in [&["claude,claude", "claude", "all,claude"][..], &["all"]] {
            let host = Host::new(json!([]), json!([]));
            let (code, lines) = host.run_with(Action::Install, hosts, "user", None, true);
            assert_eq!((code, lines[0].as_str()), (0, "hosts: claude"));
        }
    }

    #[test]
    fn a_missing_or_unknown_host_fails_without_a_call() {
        let mut host = Host::new(json!([]), json!([]));
        let unknown = host.run_with(Action::Install, &["claude,bogus"], "user", None, false);
        assert_eq!(unknown, (2, vec![]));
        host.present = false;
        let (code, lines) = host.run_with(Action::Install, &["all"], "user", None, false);
        assert_eq!((code, lines.len()), (1, 1));
        let (code, lines) = host.run(Action::Install);
        assert_eq!(code, 1);
        assert!(has(&lines, "claude: failed: not on PATH"));
        assert!(host.calls.borrow().is_empty());
    }

    #[test]
    fn a_dry_run_prints_the_commands_only() {
        let host = Host::new(json!([]), json!([]));
        let (code, lines) = host.run_with(Action::Install, &["claude"], "user", None, true);
        assert_eq!(code, 0);
        assert!(has(&lines, &format!("claude: would run: {ADD}")));
        assert!(has(&lines, &format!("claude: would run: {INSTALL}")));
        assert!(host.mutating().is_empty());

        let host = installed();
        let (code, lines) = host.run_with(Action::Uninstall, &["claude"], "user", None, true);
        assert_eq!(code, 0);
        assert!(has(
            &lines,
            "claude: would run: claude plugin uninstall refract@refract -s user"
        ));
        assert!(host.mutating().is_empty());
    }

    #[test]
    fn nothing_changes_in_the_requested_state() {
        let host = installed();
        let (code, lines) = host.run(Action::Install);
        assert_eq!(code, 0);
        assert!(has(&lines, "claude: already installed"));
        assert!(host.mutating().is_empty());

        let host = Host::new(json!([]), json!([]));
        let (code, lines) = host.run(Action::Uninstall);
        assert_eq!(code, 0);
        assert!(has(&lines, "claude: not installed"));
        assert!(host.mutating().is_empty());
    }

    #[test]
    fn a_marketplace_with_another_source_blocks_the_install() {
        let host = Host::new(
            json!([]),
            json!([{"name": "refract", "path": "/srv/other"}]),
        );
        let (code, lines) = host.run(Action::Install);
        assert_eq!(code, 1);
        assert!(has(
            &lines,
            "claude: failed: marketplace refract has source /srv/other, wanted sitien173/refract"
        ));
        assert!(host.mutating().is_empty());

        let host = Host::new(json!([]), github());
        assert_eq!(host.run(Action::Install).0, 0);
        assert_eq!(host.mutating(), [INSTALL]);
    }

    #[test]
    fn a_failure_prints_the_applied_commands_and_the_undo_commands() {
        let mut host = Host::new(json!([]), json!([]));
        host.fail = "plugin install";
        let (code, lines) = host.run(Action::Install);
        assert_eq!(code, 1);
        assert_eq!(
            lines[1..],
            [
                format!("claude: failed: {INSTALL} exited 1: last line"),
                format!("claude: applied: {ADD}"),
                "claude: undo: claude plugin marketplace remove refract --scope user".to_owned(),
            ]
        );

        let mut host = Host::new(json!([{"id": "refract@refract"}]), github());
        host.fail = "marketplace remove";
        let (code, lines) = host.run(Action::Uninstall);
        assert_eq!(code, 1);
        assert!(has(
            &lines,
            "claude: applied: claude plugin uninstall refract@refract -s user"
        ));
        assert!(has(&lines, &format!("claude: undo: {INSTALL}")));
    }

    #[test]
    fn uninstall_keeps_a_marketplace_that_is_in_use_or_foreign() {
        let other = json!({"id": "other@refract", "marketplace": "refract", "scope": "user"});
        let folder = tempfile::tempdir().unwrap();
        for (plugins, markets, reason) in [
            (
                json!([plugin("user"), other]),
                github(),
                "another plugin from it is still installed",
            ),
            (
                json!([plugin("user")]),
                json!([{"name": "refract", "repo": "someone/else"}]),
                "source someone/else is not a Refract source",
            ),
            (
                json!([plugin("user")]),
                json!([{"name": "refract", "path": folder.path()}]),
                "is not a Refract source",
            ),
        ] {
            let host = Host::new(plugins, markets);
            let (code, lines) = host.run(Action::Uninstall);
            assert_eq!(code, 0);
            assert_eq!(
                host.mutating(),
                ["claude plugin uninstall refract@refract -s user"]
            );
            assert!(
                lines.iter().any(|line| line
                    .starts_with("claude: note: marketplace refract kept: ")
                    && line.ends_with(reason)),
                "{lines:?}"
            );
        }
        std::fs::create_dir(folder.path().join("plugin")).unwrap();
        std::fs::write(
            folder.path().join("plugin/package.json"),
            r#"{"name": "refract"}"#,
        )
        .unwrap();
        assert!(is_refract_package(folder.path()));
    }

    #[test]
    fn a_plugin_of_another_marketplace_does_not_count() {
        let host = Host::new(
            json!([{"id": "refract@other", "marketplace": "other", "scope": "user"}]),
            github(),
        );
        assert_eq!(host.run(Action::Install).0, 0);
        assert_eq!(host.mutating(), [INSTALL]);
        host.calls.borrow_mut().clear();
        let (code, lines) = host.run(Action::Uninstall);
        assert_eq!(code, 0);
        assert!(has(&lines, "claude: not installed"));
        assert!(host.mutating().is_empty());
    }

    #[test]
    fn a_busy_lock_stops_the_run() {
        let host = Host::new(json!([]), json!([]));
        let held = file_lock(&host.lock_path()).unwrap();
        assert!(held.is_some());
        let (code, lines) = host.run(Action::Install);
        assert_eq!(
            (code, lines),
            (
                1,
                vec!["Another refract update or install is running.".to_owned()]
            )
        );
        assert!(host.calls.borrow().is_empty());
        drop(held);
        assert_eq!(host.run(Action::Install).0, 0);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_lock_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (target, link) = (dir.path().join("target"), dir.path().join("link"));
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(file_lock(&link).is_err());
        assert!(!target.exists());
    }

    #[test]
    fn a_host_that_does_not_run_or_answer_is_reported() {
        let mut host = Host::new(json!([]), json!([]));
        host.launches = false;
        let (code, lines) = host.run(Action::Install);
        assert_eq!(code, 1);
        assert!(has(&lines, "claude: failed: cannot run claude"));

        host.launches = true;
        host.markets = None;
        let (code, lines) = host.run(Action::Install);
        assert_eq!(code, 1);
        assert!(has(&lines, "claude: failed: cannot list marketplaces"));
        assert!(host.mutating().is_empty());
    }

    #[test]
    fn the_sources_that_the_installer_writes_are_trusted() {
        assert_eq!(parse_source(&resolve_source(None)), Some(Source::Github));
        let market = json!({"repo": marketplace_arg(DEFAULT_SOURCE)});
        assert_eq!(
            marketplace_source(market.as_object().unwrap()),
            Some(Source::Github)
        );
        let dir = tempfile::tempdir().unwrap();
        let local = resolve_source(dir.path().to_str());
        assert_eq!(
            parse_source(&local),
            Some(Source::Clone(resolve_path(dir.path())))
        );
        assert_eq!(marketplace_arg(&local), local);
        for text in [
            "git@github.com:sitien173/refract.git",
            "ssh://git@github.com/sitien173/refract",
            "https://www.github.com/sitien173/refract/",
        ] {
            assert_eq!(parse_source(text), Some(Source::Github), "{text}");
        }
        for text in [
            "",
            "-x",
            "https://github.com/someone/refract",
            "https://github.com.evil.example/sitien173/refract",
            "relative/path",
            "file://host/share",
        ] {
            assert_eq!(parse_source(text), None, "{text}");
        }
    }

    #[test]
    fn a_file_url_is_percent_decoded() {
        let target = std::env::temp_dir().join("my dir").join("repo");
        let url = reqwest::Url::from_file_path(&target).unwrap();
        assert!(url.as_str().contains("my%20dir"));
        assert_eq!(parse_source(url.as_str()), Some(Source::Clone(target)));
    }

    #[test]
    fn commands_are_quoted_like_shlex() {
        let argv = ["claude", "", "a b", "it's", "x@y/z:1"].map(str::to_owned);
        assert_eq!(shell_join(&argv), r#"claude '' 'a b' 'it'"'"'s' x@y/z:1"#);
    }

    #[test]
    fn a_host_command_runs_without_input_or_prompts() {
        if crate::runner::test_support::python().is_none() {
            eprintln!("skipped: no Python interpreter for the fake CLIs");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("record.json");
        let bin = crate::runner::test_support::stub_cli(
            dir.path(),
            "claude",
            json!({"lines": ["[]"], "record": record}),
        );
        let argv = ["claude", "plugin", "list", "--json"].map(str::to_owned);
        let path = std::env::join_paths([bin.as_path()]).unwrap();
        let path = path.to_str().unwrap();
        let envs = |command: &Command| -> Vec<(String, String)> {
            command
                .get_envs()
                .filter_map(|(name, value)| Some((name.to_str()?.into(), value?.to_str()?.into())))
                .collect()
        };
        let prompt = ("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned());
        let ssh = (
            "GIT_SSH_COMMAND".to_owned(),
            "ssh -o BatchMode=yes".to_owned(),
        );
        let mut command = command_for(&argv, path, false).unwrap();
        let mut expected = vec![ssh, prompt.clone()];
        expected.sort();
        let mut found = envs(&command);
        found.sort();
        assert_eq!(found, expected);
        assert_eq!(envs(&command_for(&argv, path, true).unwrap()), [prompt]);

        let (code, stdout, _) = run_captured(&mut command, Duration::from_secs(60)).unwrap();
        assert_eq!((code, stdout.trim()), (0, "[]"));
        let recorded: Value = serde_json::from_slice(&std::fs::read(record).unwrap()).unwrap();
        assert_eq!(recorded["stdin"], "");
        let recorded = recorded["argv"].as_array().unwrap();
        assert_eq!(recorded[recorded.len() - 3..], ["plugin", "list", "--json"]);

        let missing = command_for(&["no-such-host".to_owned()], path, false);
        assert_eq!(missing.unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn a_credential_in_a_source_url_is_not_printed() {
        let source = "https://user:example-secret@example.com/fork";
        let markets = json!([{"name": "refract", "url": source}]);
        let (code, lines) = Host::new(json!([]), markets).run(Action::Install);
        assert_eq!(code, 1);
        assert!(!lines.join("\n").contains("example-secret"), "{lines:?}");
        assert!(lines[1].contains("https://example.com/fork"), "{lines:?}");

        let host = Host::new(json!([]), json!([]));
        let (_, lines) = host.run_with(Action::Install, &["claude"], "user", Some(source), true);
        assert!(!lines.join("\n").contains("example-secret"), "{lines:?}");
    }
}
