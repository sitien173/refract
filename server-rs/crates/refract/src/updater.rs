//! Check GitHub for the latest Refract release and cache the result.
//!
//! Python prints the command that installs the server from Git. This module downloads the release binary of the
//! platform instead, checks its SHA-256, and replaces the running binary. All functions block.
//!
//! A release has one archive for each platform, `refract-<version>-<target>.tar.gz` or `.zip` on Windows, and a
//! `.sha256` file for each archive. The archive holds the binary at its root.

use std::cmp::Ordering;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

use regex::Regex;
use reqwest::Url;
use reqwest::redirect::{Attempt, Policy};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::config::refract_home;
use crate::installer::{file_lock, update_lock_path};
use crate::runner::processes::{CommandError, process_group_command, run_captured};
use crate::scheduling::updates::UpdateSource;

const RELEASE_URL: &str = "https://api.github.com/repos/sitien173/refract/releases/latest";
const DOWNLOAD_URL: &str = "https://github.com/sitien173/refract/releases/download";
const RELEASE_HOSTS: &[&str] = &["api.github.com"];
/// GitHub redirects a release asset to a host under `githubusercontent.com`.
const DOWNLOAD_HOSTS: &[&str] = &["github.com", ".githubusercontent.com"];
const MAX_REDIRECTS: usize = 10;
const MAX_RELEASE_BYTES: u64 = 256 * 1024;
const MAX_CHECKSUM_BYTES: u64 = 4 * 1024;
const MAX_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_BINARY_BYTES: u64 = 1024 * 1024 * 1024;
const RELEASE_TIMEOUT: Duration = Duration::from_secs(10);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);
const VERSION_TIMEOUT: Duration = Duration::from_secs(60);

const CHECK_TTL_S: f64 = 24.0 * 60.0 * 60.0;
const CACHE_MAX_BYTES: u64 = 64 * 1024;
const CACHE_NAME: &str = "update-check.json";
const NOTIFIED_NAME: &str = "update-notified.json";
const REPLACE_ATTEMPTS: u32 = 10;
const REPLACE_RETRY_DELAY: Duration = Duration::from_millis(50);

const PLUGIN_COMMAND: &str =
    "claude plugin marketplace update refract && claude plugin update refract@refract";

static VERSION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[0-9]{1,9}\.[0-9]{1,9}\.[0-9]{1,9}\z").expect("a valid pattern")
});

// --- release check ------------------------------------------------------------------

/// A stable release that is newer than the installed version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    /// The Git tag: the version with or without the prefix `v`.
    pub tag: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReleaseCheck {
    /// GitHub gave no usable answer.
    Failed,
    /// No newer release exists. The text says why, and the version is the latest one when it is known.
    Current(&'static str, Option<String>),
    Update(Release),
}

#[derive(Debug, PartialEq, Eq)]
enum FetchError {
    Status(u16),
    Timeout,
    Network,
    TooLarge,
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Status(code) => write!(f, "HTTP {code}"),
            Self::Timeout => f.write_str("timeout"),
            Self::Network => f.write_str("network error"),
            Self::TooLarge => f.write_str("the response is too large"),
        }
    }
}

/// True for an https URL on one of `hosts`. An entry with a leading dot covers its subdomains.
fn redirect_allowed(url: &Url, hosts: &[&str]) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let matches = |allowed: &&str| {
        if allowed.starts_with('.') {
            host.ends_with(*allowed)
        } else {
            host == *allowed
        }
    };
    url.scheme() == "https" && hosts.iter().any(matches)
}

fn redirect_policy(hosts: &'static [&'static str]) -> Policy {
    Policy::custom(move |attempt: Attempt<'_>| {
        if attempt.previous().len() > MAX_REDIRECTS || !redirect_allowed(attempt.url(), hosts) {
            attempt.error("redirect refused")
        } else {
            attempt.follow()
        }
    })
}

/// Read at most `limit` bytes from `url`. A redirect may go only to one of `hosts`.
fn fetch(
    url: &str,
    accept: &str,
    hosts: &'static [&'static str],
    limit: u64,
    timeout: Duration,
) -> Result<Vec<u8>, FetchError> {
    let failed = |error: reqwest::Error| {
        if error.is_timeout() {
            FetchError::Timeout
        } else {
            FetchError::Network
        }
    };
    let client = reqwest::blocking::Client::builder()
        .redirect(redirect_policy(hosts))
        .user_agent("refract-updater")
        .timeout(timeout)
        .build()
        .map_err(failed)?;
    let response = client
        .get(url)
        .header("Accept", accept)
        .send()
        .map_err(failed)?;
    if !response.status().is_success() {
        return Err(FetchError::Status(response.status().as_u16()));
    }
    let mut body = Vec::new();
    response
        .take(limit + 1)
        .read_to_end(&mut body)
        .map_err(|error| match error.kind() {
            io::ErrorKind::TimedOut => FetchError::Timeout,
            _ => FetchError::Network,
        })?;
    if body.len() as u64 > limit {
        return Err(FetchError::TooLarge);
    }
    Ok(body)
}

fn valid_version(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .filter(|text| VERSION_RE.is_match(text))
}

/// Compare two valid versions by their numbers.
fn compare_versions(left: &str, right: &str) -> Ordering {
    let parts = |version: &str| -> Vec<u64> {
        version
            .split('.')
            .map(|part| part.parse().unwrap_or(0))
            .collect()
    };
    parts(left).cmp(&parts(right))
}

fn is_newer(candidate: &str, current: &str) -> bool {
    compare_versions(candidate, current) == Ordering::Greater
}

/// Compare the release that GitHub answered with `installed`.
fn read_release(body: &[u8], installed: &str) -> ReleaseCheck {
    let Ok(Value::Object(release)) = serde_json::from_slice(body) else {
        return ReleaseCheck::Failed;
    };
    let Some(tag) = release.get("tag_name").and_then(Value::as_str) else {
        return ReleaseCheck::Failed;
    };
    let is_set = |key: &str| release.get(key) == Some(&Value::Bool(true));
    if is_set("draft") || is_set("prerelease") {
        return ReleaseCheck::Current("no stable release", None);
    }
    let latest = tag.strip_prefix('v').unwrap_or(tag);
    if !VERSION_RE.is_match(latest) {
        return ReleaseCheck::Failed;
    }
    if is_newer(latest, installed) {
        ReleaseCheck::Update(Release {
            version: latest.to_owned(),
            tag: tag.to_owned(),
        })
    } else {
        ReleaseCheck::Current("up to date", Some(latest.to_owned()))
    }
}

// --- cache files --------------------------------------------------------------------

fn is_link(path: &Path) -> bool {
    #[cfg(windows)]
    if junction::exists(path).unwrap_or(false) {
        return true;
    }
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

fn link_error(path: &Path) -> io::Error {
    io::Error::other(format!("{} is a link", path.display()))
}

/// Read a JSON object of schema 1 from a regular file of at most `CACHE_MAX_BYTES`. A link gives None.
fn read_cache(path: &Path) -> Option<Map<String, Value>> {
    if is_link(path) || !std::fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
        options.custom_flags(flags.bits() as i32);
    }
    let file = options.open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut data = Vec::new();
    file.take(CACHE_MAX_BYTES + 1).read_to_end(&mut data).ok()?;
    if data.len() as u64 > CACHE_MAX_BYTES {
        return None;
    }
    match serde_json::from_slice(&data).ok()? {
        Value::Object(map) if map.get("schema").and_then(Value::as_i64) == Some(1) => Some(map),
        _ => None,
    }
}

/// Replace `path` with `payload`. Refuse a link. Try again while a reader on Windows holds the file open.
fn write_cache(path: &Path, payload: &Value) -> io::Result<()> {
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
    temporary.write_all(payload.to_string().as_bytes())?;
    temporary.flush()?;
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

fn cache_payload(checked_at: f64, latest: Option<&str>, update_available: bool) -> Value {
    json!({
        "schema": 1,
        "checked_at": checked_at,
        "latest_version": latest,
        "update_available": update_available,
    })
}

fn is_fresh(cache: &Map<String, Value>, now: f64) -> bool {
    cache
        .get("checked_at")
        .and_then(Value::as_f64)
        .is_some_and(|checked_at| (0.0..CHECK_TTL_S).contains(&(now - checked_at)))
}

fn is_opt_out(value: &str) -> bool {
    matches!(value.to_lowercase().as_str(), "1" | "true" | "yes")
}

/// True when `REFRACT_NO_UPDATE_CHECK` opts out of update checks.
pub fn update_check_disabled() -> bool {
    is_opt_out(&std::env::var("REFRACT_NO_UPDATE_CHECK").unwrap_or_default())
}

// --- release binaries ---------------------------------------------------------------

/// The Rust target of this build when releases have a binary for it.
const fn release_target() -> Option<&'static str> {
    if cfg!(all(
        target_os = "linux",
        target_env = "gnu",
        target_arch = "x86_64"
    )) {
        Some("x86_64-unknown-linux-gnu")
    } else if cfg!(all(
        target_os = "linux",
        target_env = "gnu",
        target_arch = "aarch64"
    )) {
        Some("aarch64-unknown-linux-gnu")
    } else if cfg!(all(windows, target_env = "msvc", target_arch = "x86_64")) {
        Some("x86_64-pc-windows-msvc")
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        Some("x86_64-apple-darwin")
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("aarch64-apple-darwin")
    } else {
        None
    }
}

/// The archive name of a release for `target`, and the name of the binary in the archive.
fn asset_names(version: &str, target: &str) -> (String, &'static str) {
    if target.contains("windows") {
        (format!("refract-{version}-{target}.zip"), "refract.exe")
    } else {
        (format!("refract-{version}-{target}.tar.gz"), "refract")
    }
}

/// The digest in a `sha256sum` file for `asset`.
fn read_checksum(text: &[u8], asset: &str) -> Option<String> {
    let text = std::str::from_utf8(text).ok()?;
    let mut words = text.split_whitespace();
    let digest = words.next()?.to_ascii_lowercase();
    let named = words
        .next()
        .is_none_or(|name| name.trim_start_matches('*') == asset);
    let is_digest = digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit());
    (is_digest && named && words.next().is_none()).then_some(digest)
}

fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn write_binary(source: impl Read, target: &Path) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o755);
    }
    let mut file: File = options.open(target)?;
    if io::copy(&mut source.take(MAX_BINARY_BYTES + 1), &mut file)? > MAX_BINARY_BYTES {
        return Err(io::Error::other("the binary is too large"));
    }
    file.flush()
}

/// Write the regular file `binary` at the root of the archive to `target`. Nothing else leaves the archive, so an
/// entry name cannot choose a path.
fn extract_binary(archive: &[u8], asset: &str, binary: &str, target: &Path) -> io::Result<()> {
    if asset.ends_with(".zip") {
        let mut zip = zip::ZipArchive::new(io::Cursor::new(archive)).map_err(io::Error::other)?;
        let entry = zip.by_name(binary).map_err(io::Error::other)?;
        if entry.is_file() {
            return write_binary(entry, target);
        }
    } else {
        let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(archive));
        for entry in tar.entries()? {
            let entry = entry?;
            let is_binary = {
                let path = entry.path()?;
                path.strip_prefix(".").unwrap_or(&path) == Path::new(binary)
            };
            if is_binary && entry.header().entry_type().is_file() {
                return write_binary(entry, target);
            }
        }
    }
    Err(io::Error::other(format!("no file {binary}")))
}

/// Run the new binary once. It must print the version of the release.
fn verify_binary(binary: &Path, version: &str) -> Result<(), String> {
    let mut command = Command::new(binary);
    process_group_command(command.arg("--version"));
    match run_captured(&mut command, VERSION_TIMEOUT) {
        Ok((0, stdout, _)) if stdout.trim() == version => Ok(()),
        Ok((0, _, _)) => Err("the new binary reports another version".to_owned()),
        Ok((code, _, _)) => Err(format!("the new binary exited {code}")),
        Err(CommandError::TimedOut) => Err("the new binary timed out".to_owned()),
        Err(CommandError::Io(error)) => Err(format!("cannot run the new binary: {error}")),
    }
}

/// Replace the binary of this process with `candidate`. `self_replace` renames a complete copy over the running
/// binary, so the old binary stays until the new one is in place.
#[cfg(not(windows))]
fn replace_binary(candidate: &Path) -> io::Result<()> {
    self_replace::self_replace(candidate)
}

/// Replace the binary of this process with `candidate`. Windows cannot overwrite a running binary, so the old one
/// moves aside first and Windows deletes it after this process exits.
#[cfg(windows)]
fn replace_binary(candidate: &Path) -> io::Result<()> {
    let current = std::env::current_exe()?.canonicalize()?;
    let old = swap_binary(&current, candidate, &|from, to| std::fs::rename(from, to))?;
    // The new binary is in place. An old file that stays behind does no harm.
    let _ = self_replace::self_delete_at(&old);
    Ok(())
}

/// Part of the error text when the installed path holds no binary.
const MOVED_BINARY: &str = "the previous binary is now at";

/// Put a copy of `candidate` at `current` and return where the old file went. The copy is complete before anything
/// moves, and each move is a rename, so a failure leaves the old binary whole. It is never deleted here.
#[cfg(any(windows, test))]
fn swap_binary(
    current: &Path,
    candidate: &Path,
    rename: &dyn Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<PathBuf> {
    let folder = current
        .parent()
        .ok_or_else(|| io::Error::other("the binary has no parent folder"))?;
    let staged = tempfile::Builder::new()
        .prefix(".refract-new-")
        .tempfile_in(folder)?
        .into_temp_path();
    std::fs::copy(candidate, &staged)?;
    let mut old = current.as_os_str().to_owned();
    old.push(format!(".{}.previous", std::process::id()));
    let old = PathBuf::from(old);
    rename(current, &old)?;
    if let Err(error) = rename(&staged, current) {
        return Err(match rename(&old, current) {
            Ok(()) => error,
            Err(restore) => io::Error::other(format!(
                "{error}; cannot restore it ({restore}), {MOVED_BINARY} {}",
                old.display()
            )),
        });
    }
    Ok(old)
}

type Verify = Box<dyn Fn(&Path, &str) -> Result<(), String>>;
type Replace = Box<dyn Fn(&Path) -> io::Result<()>>;

/// The update commands over one Refract home. Tests replace the URLs, the clock, and the last two steps.
pub struct Updater {
    installed: String,
    home: PathBuf,
    release_url: String,
    download_url: String,
    now: fn() -> f64,
    verify: Verify,
    replace: Replace,
}

impl Updater {
    pub fn new(home: PathBuf) -> Self {
        Self {
            installed: crate::VERSION.to_owned(),
            home,
            release_url: RELEASE_URL.to_owned(),
            download_url: DOWNLOAD_URL.to_owned(),
            now: || {
                SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .map_or(0.0, |elapsed| elapsed.as_secs_f64())
            },
            verify: Box::new(verify_binary),
            replace: Box::new(replace_binary),
        }
    }

    /// The installed version when it is a release version.
    fn installed(&self) -> Option<&str> {
        VERSION_RE
            .is_match(&self.installed)
            .then_some(self.installed.as_str())
    }

    /// Compare the latest stable release with the installed version.
    pub fn check_release(&self) -> ReleaseCheck {
        let Some(installed) = self.installed() else {
            return ReleaseCheck::Failed;
        };
        let accept = "application/vnd.github+json";
        match fetch(
            &self.release_url,
            accept,
            RELEASE_HOSTS,
            MAX_RELEASE_BYTES,
            RELEASE_TIMEOUT,
        ) {
            Ok(body) => read_release(&body, installed),
            Err(FetchError::Status(404)) => ReleaseCheck::Current("no published release", None),
            Err(_) => ReleaseCheck::Failed,
        }
    }

    /// Download the binary of `release`, check it, and replace the binary of this process. An error leaves the
    /// installed binary as it is, unless the error names where the previous binary went.
    pub fn apply(&self, release: &Release) -> Result<(), String> {
        let target = release_target().ok_or("this platform has no release binary")?;
        let _lock = file_lock(&update_lock_path(&self.home))
            .map_err(|error| format!("cannot open the update lock: {error}"))?
            .ok_or("another refract update or install is running")?;
        let (asset, binary) = asset_names(&release.version, target);
        let download = |name: &str, limit: u64| {
            let url = format!("{}/{}/{name}", self.download_url, release.tag);
            let accept = "application/octet-stream";
            fetch(&url, accept, DOWNLOAD_HOSTS, limit, DOWNLOAD_TIMEOUT)
                .map_err(|error| format!("cannot download {name}: {error}"))
        };
        let checksum_name = format!("{asset}.sha256");
        let expected = read_checksum(&download(&checksum_name, MAX_CHECKSUM_BYTES)?, &asset)
            .ok_or_else(|| format!("{checksum_name} is not a valid checksum file"))?;
        let archive = download(&asset, MAX_ARCHIVE_BYTES)?;
        // Nothing of the archive is unpacked or run before this check.
        if sha256_hex(&archive) != expected {
            return Err(format!("the checksum of {asset} does not match"));
        }
        let mut builder = tempfile::Builder::new();
        builder.prefix(".update-");
        // Nobody else may change the binary between its check and its installation.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let folder = builder
            .tempdir_in(&self.home)
            .map_err(|error| format!("cannot create a temporary folder: {error}"))?;
        let candidate = folder.path().join(binary);
        extract_binary(&archive, &asset, binary, &candidate)
            .map_err(|error| format!("cannot unpack {asset}: {error}"))?;
        (self.verify)(&candidate, &release.version)?;
        (self.replace)(&candidate).map_err(|error| format!("cannot replace the binary: {error}"))
    }

    fn cache_path(&self) -> PathBuf {
        self.home.join(CACHE_NAME)
    }

    fn store_check(&self, checked_at: f64, check: &ReleaseCheck) -> io::Result<()> {
        let latest = match check {
            ReleaseCheck::Failed => None,
            ReleaseCheck::Current(_, version) => version.as_deref(),
            ReleaseCheck::Update(release) => Some(release.version.as_str()),
        };
        let update_available = matches!(check, ReleaseCheck::Update(_));
        write_cache(
            &self.cache_path(),
            &cache_payload(checked_at, latest, update_available),
        )
    }

    /// Run a quiet update check at most once in 24 hours and write the cache. Every problem ends the check.
    pub fn run_check(&self) {
        let _ = self.try_check();
    }

    fn try_check(&self) -> io::Result<()> {
        let Some(_lock) = file_lock(&self.home.join("update-check.lock"))? else {
            return Ok(());
        };
        let checked_at = (self.now)();
        let previous = read_cache(&self.cache_path());
        if previous
            .as_ref()
            .is_some_and(|cache| is_fresh(cache, checked_at))
        {
            return Ok(());
        }
        // A failed request keeps the version of the previous check and still counts as a check.
        let known = previous
            .as_ref()
            .and_then(|cache| valid_version(cache.get("latest_version")));
        let available = known
            .zip(self.installed())
            .is_some_and(|(known, installed)| is_newer(known, installed));
        write_cache(
            &self.cache_path(),
            &cache_payload(checked_at, known, available),
        )?;
        match self.check_release() {
            ReleaseCheck::Failed => Ok(()),
            check => self.store_check(checked_at, &check),
        }
    }

    /// The cached version when it is newer than the installed version.
    pub fn read_update_status(&self) -> Option<String> {
        let cache = read_cache(&self.cache_path())?;
        let latest = valid_version(cache.get("latest_version"))?;
        is_newer(latest, self.installed()?).then(|| latest.to_owned())
    }

    /// Claim the one desktop notification of `version` for all processes. False when it was claimed before.
    pub fn claim_update_notification(&self, version: &str) -> bool {
        VERSION_RE.is_match(version) && self.try_claim(version).unwrap_or(false)
    }

    fn try_claim(&self, version: &str) -> io::Result<bool> {
        let Some(_lock) = file_lock(&self.home.join("update-notified.lock"))? else {
            return Ok(false);
        };
        let path = self.home.join(NOTIFIED_NAME);
        let claimed = read_cache(&path).is_some_and(|stored| {
            valid_version(stored.get("notified_version"))
                .is_some_and(|notified| !is_newer(version, notified))
        });
        if claimed {
            return Ok(false);
        }
        let payload = json!({
            "schema": 1,
            "notified_version": version,
            "notified_at": (self.now)(),
        });
        write_cache(&path, &payload).map(|()| true)
    }

    /// Check for a release, install it, and print the plugin command. Returns the exit code. A failed check exits 0
    /// like Python. A failed install exits 1.
    pub fn run_update(&self, out: &mut dyn FnMut(&str)) -> u8 {
        let check = self.check_release();
        let _ = self.store_check((self.now)(), &check);
        let installed = &self.installed;
        let mut code = 0;
        match &check {
            ReleaseCheck::Failed => out("Update check failed."),
            ReleaseCheck::Current(detail, version) => out(&format!(
                "Up to date: {} (installed {installed}).",
                version.as_deref().unwrap_or(detail)
            )),
            ReleaseCheck::Update(release) => {
                let version = &release.version;
                out(&format!(
                    "Update available: {version} (installed {installed})."
                ));
                match self.apply(release) {
                    Ok(()) => out(&format!(
                        "server: installed {version}. If the daemon runs, run: refract restart"
                    )),
                    Err(reason) => {
                        code = 1;
                        let state = if reason.contains(MOVED_BINARY) {
                            "Move that file back to restore Refract."
                        } else {
                            "The installed binary is unchanged."
                        };
                        out(&format!("server: failed: {reason}. {state}"));
                    }
                }
            }
        }
        out(&format!("claude: {PLUGIN_COMMAND}"));
        code
    }
}

/// Run `refract update` or `refract update --check` and return the exit code.
pub fn run(check: bool, out: &mut dyn FnMut(&str)) -> u8 {
    let updater = Updater::new(refract_home());
    if !check {
        return updater.run_update(out);
    }
    if !update_check_disabled() {
        updater.run_check();
    }
    0
}

/// The update functions of this module and the desktop notifications, for the daemon.
pub struct ReleaseUpdates;

impl UpdateSource for ReleaseUpdates {
    fn update_check_disabled(&self) -> bool {
        update_check_disabled()
    }
    fn run_check(&self, home: &Path) {
        Updater::new(home.to_owned()).run_check();
    }
    fn read_update_status(&self, home: &Path) -> Option<String> {
        Updater::new(home.to_owned()).read_update_status()
    }
    fn claim_update_notification(&self, home: &Path, version: &str) -> bool {
        Updater::new(home.to_owned()).claim_update_notification(version)
    }
    fn send_update_notification(&self, version: &str) -> bool {
        crate::notifications::send_update_notification(version)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    use super::*;

    const NOW: f64 = 1_700_000_000.0;

    /// A local HTTP server. It answers each path with the given status line, extra header, and body, and records the
    /// requested paths. Other paths get 404.
    struct Server {
        url: String,
        requests: Arc<Mutex<Vec<String>>>,
    }

    type Routes = HashMap<String, (String, Vec<u8>)>;

    impl Server {
        fn new(routes: Routes) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let requests = Arc::new(Mutex::new(Vec::new()));
            let seen = requests.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let mut stream = stream.unwrap();
                    let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                    let Some(Ok(first)) = lines.next() else {
                        continue;
                    };
                    while lines.next().is_some_and(|line| !line.unwrap().is_empty()) {}
                    let path = first.split(' ').nth(1).unwrap().to_owned();
                    seen.lock().unwrap().push(path.clone());
                    let not_found = ("404 Not Found".to_owned(), Vec::new());
                    let (status, body) = routes.get(&path).unwrap_or(&not_found);
                    let head = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(body);
                }
            });
            Self { url, requests }
        }

        /// A server whose latest release answers `status` and `body`.
        fn release(status: &str, body: impl Into<Vec<u8>>) -> Self {
            Self::new(HashMap::from([(
                "/latest".to_owned(),
                (status.to_owned(), body.into()),
            )]))
        }

        fn latest(tag: &str) -> Self {
            Self::release("200 OK", json!({"tag_name": tag}).to_string())
        }

        fn requests(&self) -> Vec<String> {
            self.requests.lock().unwrap().clone()
        }
    }

    /// An updater of version 2.5.0 whose install steps fail the test.
    fn updater(server: &Server, home: &Path) -> Updater {
        Updater {
            installed: "2.5.0".to_owned(),
            home: home.to_owned(),
            release_url: format!("{}/latest", server.url),
            download_url: format!("{}/download", server.url),
            now: || NOW,
            verify: Box::new(|_, _| panic!("no binary may run")),
            replace: Box::new(|_| panic!("no binary may be replaced")),
        }
    }

    fn check(server: &Server, installed: &str) -> ReleaseCheck {
        let mut updater = updater(server, Path::new("unused"));
        updater.installed = installed.to_owned();
        updater.check_release()
    }

    fn update(version: &str, tag: &str) -> ReleaseCheck {
        ReleaseCheck::Update(Release {
            version: version.to_owned(),
            tag: tag.to_owned(),
        })
    }

    fn store(home: &Path, payload: &Value) {
        write_cache(&home.join(CACHE_NAME), payload).unwrap();
    }

    fn cached(home: &Path) -> Value {
        serde_json::from_slice(&std::fs::read(home.join(CACHE_NAME)).unwrap()).unwrap()
    }

    // --- release check --------------------------------------------------------------

    #[test]
    fn a_newer_release_is_found_with_and_without_the_prefix() {
        let server = Server::latest("v2.6.0");
        assert_eq!(check(&server, "2.5.0"), update("2.6.0", "v2.6.0"));
        assert_eq!(server.requests(), ["/latest"]);
        assert_eq!(
            check(&Server::latest("2.10.0"), "2.9.0"),
            update("2.10.0", "2.10.0")
        );
        for tag in ["v2.5.0", "v2.4.9"] {
            assert_eq!(
                check(&Server::latest(tag), "2.5.0"),
                ReleaseCheck::Current("up to date", Some(tag[1..].to_owned()))
            );
        }
        assert_eq!(
            check(&Server::latest("v9.9.9"), "invalid"),
            ReleaseCheck::Failed
        );
    }

    #[test]
    fn drafts_prereleases_and_bad_bodies_give_no_update() {
        for flag in ["draft", "prerelease"] {
            let body = json!({"tag_name": "v9.0.0", flag: true}).to_string();
            assert_eq!(
                read_release(body.as_bytes(), "2.5.0"),
                ReleaseCheck::Current("no stable release", None)
            );
        }
        let long = format!("v{}.0.0", "9".repeat(5000));
        for tag in [
            "v2.6",
            "v1.2.3-rc1",
            "latest",
            "v1.2.3\n",
            "v1.2.3; rm -rf /",
            "",
            "V1.2.3",
            "vv9.9.9",
            &long,
        ] {
            let body = json!({"tag_name": tag}).to_string();
            assert_eq!(
                read_release(body.as_bytes(), "1.0.0"),
                ReleaseCheck::Failed,
                "{tag}"
            );
        }
        for body in ["{not json", "[]", r#"{"tag_name": 5}"#, "null"] {
            assert_eq!(
                read_release(body.as_bytes(), "2.5.0"),
                ReleaseCheck::Failed,
                "{body}"
            );
        }
    }

    #[test]
    fn http_errors_fail_except_a_missing_release() {
        assert_eq!(
            check(&Server::release("404 Not Found", ""), "2.5.0"),
            ReleaseCheck::Current("no published release", None)
        );
        for status in ["403 Forbidden", "429 Slow", "500 Error"] {
            assert_eq!(
                check(&Server::release(status, ""), "2.5.0"),
                ReleaseCheck::Failed
            );
        }
        let closed = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", closed.local_addr().unwrap());
        drop(closed);
        let offline = Server {
            url,
            requests: Arc::default(),
        };
        assert_eq!(check(&offline, "2.5.0"), ReleaseCheck::Failed);
    }

    #[test]
    fn the_release_body_has_a_size_limit() {
        let release = json!({"tag_name": "v9.9.9"}).to_string();
        let padded = |size: usize| format!("{release}{}", " ".repeat(size - release.len()));
        let limit = MAX_RELEASE_BYTES as usize;
        assert_eq!(
            check(&Server::release("200 OK", padded(limit)), "2.5.0"),
            update("9.9.9", "v9.9.9")
        );
        assert_eq!(
            check(&Server::release("200 OK", padded(limit + 1)), "2.5.0"),
            ReleaseCheck::Failed
        );
    }

    #[test]
    fn redirects_go_only_to_the_expected_https_hosts() {
        let allowed = |url: &str, hosts| redirect_allowed(&Url::parse(url).unwrap(), hosts);
        assert!(allowed("https://api.github.com/repos/other", RELEASE_HOSTS));
        for url in [
            "https://evil.example/x",
            "http://api.github.com/x",
            "https://api.github.com.evil.example/x",
            "https://github.com/x",
        ] {
            assert!(!allowed(url, RELEASE_HOSTS), "{url}");
        }
        assert!(allowed(
            "https://release-assets.githubusercontent.com/x",
            DOWNLOAD_HOSTS
        ));
        for url in [
            "http://github.com/x",
            "https://evilgithubusercontent.com/x",
            "https://githubusercontent.com.evil.example/x",
        ] {
            assert!(!allowed(url, DOWNLOAD_HOSTS), "{url}");
        }

        let target = Server::latest("v9.9.9");
        let redirect =
            Server::release(&format!("302 Found\r\nLocation: {}/latest", target.url), "");
        assert_eq!(check(&redirect, "2.5.0"), ReleaseCheck::Failed);
        assert!(target.requests().is_empty());
    }

    // --- update check and cache -----------------------------------------------------

    #[test]
    fn the_opt_out_takes_three_values_in_any_case() {
        for value in ["1", "true", "TRUE", "True", "yes", "YES", "Yes"] {
            assert!(is_opt_out(value), "{value}");
        }
        for value in ["", "0", "false", "no", "off"] {
            assert!(!is_opt_out(value), "{value}");
        }
    }

    #[test]
    fn a_check_writes_the_cache_and_runs_once_a_day() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let server = Server::latest("v2.6.0");
        let updater = updater(&server, &home);
        updater.run_check();
        let expected = cache_payload(NOW, Some("2.6.0"), true);
        assert_eq!(cached(&home), expected);
        updater.run_check();
        assert_eq!(server.requests().len(), 1);
        store(
            &home,
            &cache_payload(NOW - CHECK_TTL_S - 1.0, Some("2.5.0"), false),
        );
        updater.run_check();
        assert_eq!(server.requests().len(), 2);
        assert_eq!(cached(&home), expected);

        let current = Server::latest("v2.5.0");
        let home = dir.path().join("current");
        super::tests::updater(&current, &home).run_check();
        assert_eq!(cached(&home), cache_payload(NOW, Some("2.5.0"), false));
    }

    #[test]
    fn a_held_check_lock_or_a_linked_cache_stops_the_check() {
        let dir = tempfile::tempdir().unwrap();
        let server = Server::latest("v9.9.9");
        let updater = updater(&server, dir.path());
        let held = file_lock(&dir.path().join("update-check.lock")).unwrap();
        assert!(held.is_some());
        updater.run_check();
        drop(held);

        let target = dir.path().join("target");
        std::fs::create_dir(&target).unwrap();
        let link = dir.path().join(CACHE_NAME);
        #[cfg(windows)]
        junction::create(&target, &link).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &link).unwrap();
        updater.run_check();
        assert_eq!(updater.read_update_status(), None);
        assert!(write_cache(&link, &json!({"schema": 1})).is_err());
        assert!(is_link(&link));
        assert!(server.requests().is_empty());
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
    }

    #[test]
    fn a_failed_check_keeps_the_known_version() {
        for (installed, available) in [("2.5.0", true), ("2.6.0", false)] {
            let dir = tempfile::tempdir().unwrap();
            store(
                dir.path(),
                &cache_payload(NOW - CHECK_TTL_S - 10.0, Some("2.6.0"), true),
            );
            let mut updater = updater(&Server::release("500 Error", ""), dir.path());
            updater.installed = installed.to_owned();
            updater.run_check();
            assert_eq!(
                cached(dir.path()),
                cache_payload(NOW, Some("2.6.0"), available)
            );
        }
        // A cache of another schema has no known version.
        let dir = tempfile::tempdir().unwrap();
        store(
            dir.path(),
            &json!({"schema": true, "checked_at": 1.0, "latest_version": "9.9.9"}),
        );
        updater(&Server::release("500 Error", ""), dir.path()).run_check();
        assert_eq!(cached(dir.path()), cache_payload(NOW, None, false));
    }

    #[test]
    fn a_malformed_cache_does_not_stop_the_check() {
        let nines = "9".repeat(400);
        for raw in [
            r#"{"schema": true, "checked_at": 1700000000.0, "latest_version": "2.9.0"}"#,
            r#"{"schema": 1, "checked_at": true, "latest_version": "2.6.0"}"#,
            &format!(r#"{{"schema": 1, "checked_at": {nines}, "latest_version": "2.6.0"}}"#),
            r#"{"schema": 1, "checked_at": NaN, "latest_version": "2.6.0"}"#,
        ] {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join(CACHE_NAME), raw).unwrap();
            let server = Server::latest("v2.7.0");
            updater(&server, dir.path()).run_check();
            assert_eq!(server.requests().len(), 1, "{raw}");
            assert_eq!(cached(dir.path()), cache_payload(NOW, Some("2.7.0"), true));
        }
    }

    #[test]
    fn the_status_reads_only_a_valid_newer_version() {
        let dir = tempfile::tempdir().unwrap();
        let mut updater = updater(&Server::latest("v0.0.1"), dir.path());
        assert_eq!(updater.read_update_status(), None);
        let path = dir.path().join(CACHE_NAME);
        let deep = format!("{}{}", "[".repeat(5000), "]".repeat(5000));
        for raw in [
            "{not json",
            "[]",
            "null",
            r#""2.6.0""#,
            r#"{"schema": true, "latest_version": "2.6.0"}"#,
            r#"{"schema": 2, "latest_version": "2.6.0"}"#,
            r#"{"schema": 1.0, "latest_version": "2.6.0"}"#,
            r#"{"schema": "1", "latest_version": "2.6.0"}"#,
            r#"{"latest_version": "2.6.0"}"#,
            r#"{"schema": 1, "latest_version": "v2.6.0"}"#,
            r#"{"schema": 1, "latest_version": "2.6.0-rc1"}"#,
            r#"{"schema": 1, "latest_version": "2.6"}"#,
            r#"{"schema": 1, "latest_version": "2.6.0\n"}"#,
            r#"{"schema": 1, "latest_version": 260}"#,
            r#"{"schema": 1, "latest_version": null}"#,
            r#"{"schema": 1, "latest_version": "2.5.0"}"#,
            r#"{"schema": 1, "latest_version": "2.4.9"}"#,
            &deep,
        ] {
            std::fs::write(&path, raw).unwrap();
            assert_eq!(updater.read_update_status(), None, "{raw}");
        }
        let valid = cache_payload(NOW, Some("2.10.0"), false).to_string();
        let padded = |size: usize| format!("{valid}{}", " ".repeat(size - valid.len()));
        let limit = CACHE_MAX_BYTES as usize;
        std::fs::write(&path, padded(limit + 1)).unwrap();
        assert_eq!(updater.read_update_status(), None);
        std::fs::write(&path, padded(limit)).unwrap();
        assert_eq!(updater.read_update_status().as_deref(), Some("2.10.0"));
        updater.installed = "invalid".to_owned();
        assert_eq!(updater.read_update_status(), None);
        updater.installed = "2.5.0".to_owned();
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert_eq!(updater.read_update_status(), None);
    }

    #[cfg(windows)]
    #[test]
    fn a_cache_write_waits_for_a_reader_and_cleans_up() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CACHE_NAME);
        std::fs::write(&path, "old").unwrap();
        let reader = || {
            let mut options = OpenOptions::new();
            options.read(true).share_mode(1).open(&path).unwrap()
        };
        let held = reader();
        assert!(write_cache(&path, &json!({"schema": 1})).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            drop(held);
        });
        write_cache(&path, &json!({"schema": 1})).unwrap();
        assert_eq!(cached(dir.path()), json!({"schema": 1}));
    }

    #[test]
    fn a_notification_is_claimed_once_for_each_version() {
        let dir = tempfile::tempdir().unwrap();
        let updater = updater(&Server::latest("v0.0.1"), dir.path());
        let path = dir.path().join(NOTIFIED_NAME);
        let notified =
            || -> Value { serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap() };
        assert!(updater.claim_update_notification("2.6.0"));
        assert_eq!(
            notified(),
            json!({"schema": 1, "notified_version": "2.6.0", "notified_at": NOW})
        );
        for version in ["2.6.0", "2.5.9", "v9.9.9"] {
            assert!(!updater.claim_update_notification(version), "{version}");
        }
        assert!(updater.claim_update_notification("2.10.0"));
        assert!(!updater.claim_update_notification("2.10.0"));
        let held = file_lock(&dir.path().join("update-notified.lock")).unwrap();
        assert!(!updater.claim_update_notification("3.0.0"));
        drop(held);
        assert_eq!(notified()["notified_version"], "2.10.0");
        std::fs::write(&path, r#"{"schema": true, "notified_version": "9.9.9"}"#).unwrap();
        assert!(updater.claim_update_notification("3.1.0"));
        assert_eq!(notified()["notified_version"], "3.1.0");
    }

    #[test]
    fn a_linked_notification_file_is_neither_read_nor_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let updater = updater(&Server::latest("v0.0.1"), dir.path());
        let path = dir.path().join(NOTIFIED_NAME);
        let target = dir.path().join("real-notified.json");
        std::fs::write(&target, r#"{"keep": true}"#).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &path).unwrap();
        // Windows needs a privilege for a file link. A junction to a folder stands in when it is refused.
        #[cfg(windows)]
        if std::os::windows::fs::symlink_file(&target, &path).is_err() {
            let folder = dir.path().join("real-folder");
            std::fs::create_dir(&folder).unwrap();
            junction::create(&folder, &path).unwrap();
        }
        assert!(!updater.claim_update_notification("4.0.0"));
        assert!(is_link(&path));
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            r#"{"keep": true}"#
        );
    }

    #[test]
    fn a_status_read_refuses_a_cache_that_is_a_file_link() {
        let dir = tempfile::tempdir().unwrap();
        let updater = updater(&Server::latest("v0.0.1"), dir.path());
        let target = dir.path().join("real-cache.json");
        let cache = cache_payload(NOW, Some("99999.0.0"), true);
        std::fs::write(&target, cache.to_string()).unwrap();
        let link = dir.path().join(CACHE_NAME);
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &link).unwrap();
        #[cfg(windows)]
        if let Err(error) = std::os::windows::fs::symlink_file(&target, &link) {
            eprintln!("skipped: file links are not available: {error}");
            return;
        }
        assert_eq!(updater.read_update_status(), None);
    }

    // --- release binaries -----------------------------------------------------------

    fn zip_with(name: &str, content: &[u8]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        writer
            .start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(content).unwrap();
        writer.finish().unwrap().into_inner()
    }

    fn tar_with(name: &str, content: &[u8]) -> Vec<u8> {
        let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut builder = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();
        header.set_size(content.len() as u64);
        header.set_mode(0o755);
        builder.append_data(&mut header, name, content).unwrap();
        builder.into_inner().unwrap().finish().unwrap()
    }

    /// A server with release v9.9.9 for this platform. `checksum` replaces the true digest.
    fn release_server(content: &[u8], checksum: Option<&str>) -> Server {
        let (asset, binary) = asset_names("9.9.9", release_target().unwrap());
        let archive = if asset.ends_with(".zip") {
            zip_with(binary, content)
        } else {
            tar_with(binary, content)
        };
        let digest = checksum.map_or_else(|| sha256_hex(&archive), str::to_owned);
        let ok = |body: Vec<u8>| ("200 OK".to_owned(), body);
        Server::new(HashMap::from([
            (
                "/latest".to_owned(),
                ok(json!({"tag_name": "v9.9.9"}).to_string().into()),
            ),
            (format!("/download/v9.9.9/{asset}"), ok(archive)),
            (
                format!("/download/v9.9.9/{asset}.sha256"),
                ok(format!("{digest}  {asset}\n").into()),
            ),
        ]))
    }

    fn run_update(updater: &Updater) -> (u8, Vec<String>) {
        let mut lines = Vec::new();
        let code = updater.run_update(&mut |text| lines.push(text.to_owned()));
        (code, lines)
    }

    #[test]
    fn an_update_checks_unpacks_verifies_and_replaces_the_binary() {
        if release_target().is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let server = release_server(b"new binary", None);
        let steps = Arc::new(Mutex::new(Vec::new()));
        let (verified, replaced) = (steps.clone(), steps.clone());
        let mut updater = updater(&server, dir.path());
        updater.verify = Box::new(move |binary, version| {
            assert_eq!(std::fs::read(binary).unwrap(), b"new binary");
            verified.lock().unwrap().push(format!("verify {version}"));
            Ok(())
        });
        updater.replace = Box::new(move |binary| {
            assert_eq!(std::fs::read(binary).unwrap(), b"new binary");
            replaced.lock().unwrap().push("replace".to_owned());
            Ok(())
        });
        let (code, lines) = run_update(&updater);
        assert_eq!(code, 0);
        assert_eq!(
            lines,
            [
                "Update available: 9.9.9 (installed 2.5.0).",
                "server: installed 9.9.9. If the daemon runs, run: refract restart",
                "claude: claude plugin marketplace update refract && claude plugin update refract@refract",
            ]
        );
        assert_eq!(*steps.lock().unwrap(), ["verify 9.9.9", "replace"]);
        assert_eq!(cached(dir.path()), cache_payload(NOW, Some("9.9.9"), true));
        // The temporary folder is gone.
        let mut left: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        left.sort();
        assert_eq!(left, [CACHE_NAME, "update.lock"]);

        updater.verify = Box::new(|_, _| Err("the new binary exited 1".to_owned()));
        updater.replace = Box::new(|_| panic!("a bad binary must not replace the old one"));
        let (code, lines) = run_update(&updater);
        assert_eq!(code, 1);
        assert_eq!(
            lines[1],
            "server: failed: the new binary exited 1. The installed binary is unchanged."
        );
    }

    #[test]
    fn a_checksum_problem_stops_before_the_binary_runs() {
        if release_target().is_none() {
            return;
        }
        let wrong = "0".repeat(64);
        for (checksum, reason) in [
            (wrong.as_str(), "does not match"),
            ("none", "is not a valid checksum file"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            // The install steps of this updater panic, so the run proves that neither step starts.
            let updater = updater(&release_server(b"bad", Some(checksum)), dir.path());
            let (code, lines) = run_update(&updater);
            assert_eq!(code, 1);
            assert!(lines[1].contains(reason), "{lines:?}");
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
        }
    }

    #[test]
    fn an_update_needs_the_lock_and_the_assets() {
        if release_target().is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let updater = updater(&Server::latest("v9.9.9"), dir.path());
        let (code, lines) = run_update(&updater);
        assert_eq!(code, 1);
        assert!(lines[1].contains(".sha256: HTTP 404"), "{lines:?}");
        let _held = file_lock(&update_lock_path(dir.path())).unwrap().unwrap();
        let (code, lines) = run_update(&updater);
        assert_eq!(code, 1);
        assert!(
            lines[1].contains("update or install is running"),
            "{lines:?}"
        );
    }

    #[test]
    fn an_update_without_a_newer_release_prints_the_plugin_command() {
        let dir = tempfile::tempdir().unwrap();
        for (server, status) in [
            (
                Server::latest("v2.5.0"),
                "Up to date: 2.5.0 (installed 2.5.0).",
            ),
            (
                Server::release("404 Not Found", ""),
                "Up to date: no published release (installed 2.5.0).",
            ),
            (Server::release("500 Error", ""), "Update check failed."),
        ] {
            let (code, lines) = run_update(&updater(&server, dir.path()));
            assert_eq!((code, lines.len()), (0, 2));
            assert_eq!(lines[0], status);
            assert_eq!(lines[1], format!("claude: {PLUGIN_COMMAND}"));
        }
    }

    #[test]
    fn both_archive_formats_give_only_the_binary() {
        let dir = tempfile::tempdir().unwrap();
        for (index, (target, archive)) in [
            ("x86_64-pc-windows-msvc", zip_with("refract.exe", b"exe")),
            ("aarch64-apple-darwin", tar_with("refract", b"exe")),
            ("aarch64-apple-darwin", tar_with("./refract", b"exe")),
        ]
        .into_iter()
        .enumerate()
        {
            let (asset, binary) = asset_names("1.2.3", target);
            let out = dir.path().join(index.to_string());
            extract_binary(&archive, &asset, binary, &out).unwrap();
            assert_eq!(std::fs::read(&out).unwrap(), b"exe");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(&out).unwrap().permissions().mode();
                assert_eq!(mode & 0o111, 0o111);
            }
        }
        let out = dir.path().join("none");
        for (asset, archive) in [
            ("a.zip", zip_with("sub/refract.exe", b"exe")),
            ("a.tar.gz", tar_with("sub/refract.exe", b"exe")),
            ("a.zip", b"not an archive".to_vec()),
            ("a.tar.gz", b"not an archive".to_vec()),
        ] {
            assert!(extract_binary(&archive, asset, "refract.exe", &out).is_err());
            assert!(!out.exists());
        }
    }

    #[test]
    fn asset_names_follow_the_release_contract() {
        assert_eq!(
            asset_names("5.1.0", "x86_64-pc-windows-msvc"),
            (
                "refract-5.1.0-x86_64-pc-windows-msvc.zip".to_owned(),
                "refract.exe"
            )
        );
        assert_eq!(
            asset_names("5.1.0", "aarch64-unknown-linux-gnu"),
            (
                "refract-5.1.0-aarch64-unknown-linux-gnu.tar.gz".to_owned(),
                "refract"
            )
        );
        let digest = "Ab".repeat(32);
        let lower = digest.to_lowercase();
        for text in [
            digest.clone(),
            format!("{digest}  a.zip\n"),
            format!("{digest} *a.zip\r\n"),
        ] {
            assert_eq!(read_checksum(text.as_bytes(), "a.zip"), Some(lower.clone()));
        }
        for text in [
            String::new(),
            format!("{digest}  b.zip"),
            digest[1..].to_owned(),
            format!("{digest}  a.zip extra"),
        ] {
            assert_eq!(read_checksum(text.as_bytes(), "a.zip"), None, "{text}");
        }
    }

    #[test]
    fn the_new_binary_must_print_its_version() {
        let dir = tempfile::tempdir().unwrap();
        let script = |name: &str, windows: &str, unix: &str| {
            let path = dir
                .path()
                .join(format!("{name}{}", if cfg!(windows) { ".cmd" } else { "" }));
            let text = if cfg!(windows) { windows } else { unix };
            write_binary(text.as_bytes(), &path).unwrap();
            path
        };
        let good = script(
            "good",
            "@if \"%~1\"==\"--version\" echo 9.9.9\r\n",
            "#!/bin/sh\n[ \"$1\" = --version ] && echo 9.9.9\n",
        );
        assert_eq!(verify_binary(&good, "9.9.9"), Ok(()));
        assert_eq!(
            verify_binary(&good, "9.9.8"),
            Err("the new binary reports another version".to_owned())
        );
        let bad = script("bad", "@exit /b 3\r\n", "#!/bin/sh\nexit 3\n");
        assert_eq!(
            verify_binary(&bad, "9.9.9"),
            Err("the new binary exited 3".to_owned())
        );
        let missing = verify_binary(&dir.path().join("missing"), "9.9.9");
        assert!(
            missing
                .unwrap_err()
                .starts_with("cannot run the new binary")
        );
    }

    const CHILD_URL: &str = "REFRACT_TEST_UPDATE_URL";
    const CHILD_HOME: &str = "REFRACT_TEST_UPDATE_HOME";

    /// The child half of the next test: it updates the binary that it runs from. Without the variables it is empty.
    #[test]
    fn child_updates_its_own_binary() {
        let (Ok(url), Ok(home)) = (std::env::var(CHILD_URL), std::env::var(CHILD_HOME)) else {
            return;
        };
        let server = Server {
            url,
            requests: Arc::default(),
        };
        let mut updater = updater(&server, Path::new(&home));
        updater.verify = Box::new(|_, _| Ok(()));
        updater.replace = Box::new(replace_binary);
        let (code, lines) = run_update(&updater);
        assert_eq!(code, 0, "{lines:?}");
    }

    #[test]
    fn a_running_binary_replaces_itself_only_when_the_checksum_matches() {
        if release_target().is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let running = dir
            .path()
            .join(format!("running{}", std::env::consts::EXE_SUFFIX));
        let original = std::env::current_exe().unwrap();
        std::fs::copy(&original, &running).unwrap();
        let original = sha256_hex(&std::fs::read(original).unwrap());
        let on_disk = || sha256_hex(&std::fs::read(&running).unwrap());
        let update_from = |server: &Server| {
            let status = Command::new(&running)
                .args(["--exact", "updater::tests::child_updates_its_own_binary"])
                .env(CHILD_URL, &server.url)
                .env(CHILD_HOME, dir.path().join("home"))
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap();
            status.success()
        };
        let new = b"the binary of release 9.9.9";
        assert!(!update_from(&release_server(new, Some(&"0".repeat(64)))));
        assert_eq!(on_disk(), original);
        assert!(update_from(&release_server(new, None)));
        assert_eq!(on_disk(), sha256_hex(new));
        let names = std::fs::read_dir(dir.path()).unwrap().count();
        assert_eq!(names, 2, "the binary and the home");
    }

    /// Run `swap_binary` with a move into place that fails. `block` also stops the restore. Returns the error text and
    /// the contents of the files that stay beside the binary after the temporary folder is gone.
    fn failed_swap(block: bool) -> (String, Vec<Vec<u8>>) {
        let bin = tempfile::tempdir().unwrap();
        let current = bin.path().join("refract");
        std::fs::write(&current, b"old").unwrap();
        let folder = tempfile::tempdir().unwrap();
        let candidate = folder.path().join("refract");
        std::fs::write(&candidate, b"new").unwrap();
        let error = swap_binary(&current, &candidate, &|from, to| {
            if to == current && std::fs::read(from).is_ok_and(|data| data == b"new") {
                if block {
                    std::fs::create_dir(&current)?;
                }
                return Err(io::Error::other("injected"));
            }
            std::fs::rename(from, to)
        })
        .unwrap_err();
        drop(folder);
        let left = std::fs::read_dir(bin.path())
            .unwrap()
            .filter_map(|entry| std::fs::read(entry.unwrap().path()).ok())
            .collect();
        (error.to_string(), left)
    }

    #[test]
    fn a_failed_move_into_place_restores_the_old_binary() {
        let (error, left) = failed_swap(false);
        assert_eq!(error, "injected");
        assert_eq!(left, [b"old".to_vec()]);
    }

    #[test]
    fn a_failed_restore_keeps_the_old_binary_and_names_it() {
        let (error, left) = failed_swap(true);
        assert_eq!(left, [b"old".to_vec()], "{error}");
        assert!(error.contains("the previous binary is now at"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn only_the_user_can_enter_the_update_folder() {
        use std::os::unix::fs::PermissionsExt;
        if release_target().is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let mut updater = updater(&release_server(b"new binary", None), dir.path());
        updater.verify = Box::new(|binary, _| {
            let folder = std::fs::metadata(binary.parent().unwrap()).unwrap();
            assert_eq!(folder.permissions().mode() & 0o777, 0o700);
            Ok(())
        });
        updater.replace = Box::new(|_| Ok(()));
        assert_eq!(run_update(&updater).0, 0);
    }
}
