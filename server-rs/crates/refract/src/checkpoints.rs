//! Port of `server/src/refract/checkpoints.py`: content-addressed project checkpoints. It captures a tree, diffs two
//! captures, restores paths with a safety check, builds a workspace from a manifest, and pulls paths of a manifest.
//!
//! The functions block on the file system, so an async caller runs them on a blocking thread. Each function has the
//! parameters of its Python twin. A manifest is the JSON object that Python writes, byte for byte, so a store that one
//! server wrote works for the other.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::models::ApiError;
use crate::runner::projects::{git_toplevel, resolve_path};
use crate::store::board_claims::claim_key;

/// The directory names that a capture outside Git skips.
pub const DEFAULT_EXCLUDES: [&str; 17] = [
    ".git",
    ".hg",
    ".svn",
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".tox",
    "dist",
    "build",
    "target",
    ".next",
    ".turbo",
    ".refract",
];
/// The file name patterns that no capture ever stores.
pub const SECRET_PATTERNS: [&str; 11] = [
    ".env",
    ".env.*",
    "*.pem",
    "*.key",
    "id_rsa*",
    "id_ed25519*",
    "*.p12",
    "*.pfx",
    ".npmrc",
    ".pypirc",
    ".netrc",
];
/// File systems that ignore case by default. Claims and pulls compare paths in lower case there.
pub const CASEFOLD_PATHS: bool = cfg!(any(windows, target_os = "macos"));
/// The mode that a manifest gives a symbolic link.
pub const LINK_MODE: u32 = 0o120000;
const CHUNK: usize = 1024 * 1024;
/// The version number inside a manifest.
pub const MANIFEST_VERSION: u32 = 1;
const GIT_LIST_LIMIT: Duration = Duration::from_secs(120);
const UNSTORED_REASON: &str = "Files above max_file_bytes have no stored content";

/// The limits and the exclude globs of a capture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointPolicy {
    pub max_bytes: u64,
    pub max_file_bytes: u64,
    pub exclude: Vec<String>,
    pub patch_exclude: Vec<String>,
}

impl CheckpointPolicy {
    /// A policy without patch excludes.
    pub fn new(max_bytes: u64, max_file_bytes: u64, exclude: Vec<String>) -> Self {
        Self {
            max_bytes,
            max_file_bytes,
            exclude,
            patch_exclude: Vec::new(),
        }
    }
}

/// The result of a capture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Capture {
    pub manifest_sha: String,
    pub files: usize,
    pub bytes: u64,
    pub excluded: usize,
}

/// How a path changed between two manifests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeStatus {
    Added,
    Modified,
    Deleted,
}

impl ChangeStatus {
    /// The word that the API shows.
    pub fn as_str(self) -> &'static str {
        match self {
            ChangeStatus::Added => "added",
            ChangeStatus::Modified => "modified",
            ChangeStatus::Deleted => "deleted",
        }
    }
}

/// One path that differs between two manifests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangedPath {
    pub path: String,
    pub status: ChangeStatus,
    pub binary: bool,
    pub patch_excluded: bool,
}

/// The changed paths and the unified patch of a diff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffResult {
    pub changed: Vec<ChangedPath>,
    pub patch: String,
}

/// A failure of a checkpoint function. The first three variants are the Python `CheckpointError` family.
#[derive(Debug)]
pub enum CheckpointError {
    /// The capture needs more than `max_bytes`. `largest` holds the biggest top-level paths.
    TooLarge {
        total: u64,
        limit: u64,
        largest: Vec<(String, u64)>,
    },
    /// A path is in the way, or changed, or has no stored content.
    Conflict { paths: Vec<String>, reason: String },
    /// A manifest or an object is not in the store.
    Missing(String),
    /// The Python `ValueError`: an unsafe path, an unsafe cache name, or a manifest that does not parse.
    Value(String),
    /// The Python `OSError`.
    Io(io::Error),
    /// An `OrchestrationError` of a called function, such as the Git probe.
    Api(ApiError),
}

impl CheckpointError {
    /// True for the Python `CheckpointError` family.
    pub fn is_checkpoint_error(&self) -> bool {
        matches!(
            self,
            CheckpointError::TooLarge { .. }
                | CheckpointError::Conflict { .. }
                | CheckpointError::Missing(_)
        )
    }

    fn conflict(paths: Vec<String>, reason: &str) -> Self {
        CheckpointError::Conflict {
            paths,
            reason: reason.to_owned(),
        }
    }
}

impl fmt::Display for CheckpointError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CheckpointError::TooLarge { total, limit, .. } => {
                write!(
                    formatter,
                    "Capture needs {total} bytes, above max_bytes {limit}."
                )
            }
            CheckpointError::Conflict { paths, reason } => {
                write!(formatter, "{reason}: {}", paths.join(", "))
            }
            CheckpointError::Missing(message) | CheckpointError::Value(message) => {
                formatter.write_str(message)
            }
            CheckpointError::Io(error) => write!(formatter, "{error}"),
            CheckpointError::Api(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for CheckpointError {}

impl From<io::Error> for CheckpointError {
    fn from(error: io::Error) -> Self {
        CheckpointError::Io(error)
    }
}

impl From<ApiError> for CheckpointError {
    fn from(error: ApiError) -> Self {
        CheckpointError::Api(error)
    }
}

type Result<T> = std::result::Result<T, CheckpointError>;

/// One entry of a manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub path: String,
    pub mode: u32,
    pub size: u64,
    pub sha256: Option<String>,
    pub link: Option<String>,
    /// `Some(false)` marks a file above `max_file_bytes`, which the store does not hold.
    pub stored: Option<bool>,
}

impl Entry {
    fn is_unstored(&self) -> bool {
        self.stored == Some(false)
    }
}

/// The entries of a manifest by path.
pub type Manifest = BTreeMap<String, Entry>;

// Paths and patterns

/// Return a POSIX relative path inside the root, or an error.
pub fn safe_relative(path: &str) -> Result<String> {
    let unsafe_path =
        || CheckpointError::Value(format!("unsafe checkpoint path {}", py_repr(path)));
    let text = path.replace('\\', "/");
    if path.is_empty() || text.starts_with('/') {
        return Err(unsafe_path());
    }
    let parts: Vec<&str> = text
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    if parts.is_empty() || parts.contains(&"..") || parts[0].contains(':') {
        return Err(unsafe_path());
    }
    Ok(parts.join("/"))
}

/// Python `repr` of a string for the messages that name a value.
fn py_repr(text: &str) -> String {
    crate::store::repr_str(text)
}

fn segments(path: &str) -> Vec<&str> {
    path.split('/').collect()
}

/// One token of a compiled `fnmatch` pattern.
enum Token {
    Star,
    Any,
    Char(char),
    Set {
        negate: bool,
        ranges: Vec<(char, char)>,
    },
}

/// Compile a pattern the way `fnmatch.translate` of Python 3.12 reads it.
fn compile_pattern(pattern: &str) -> Vec<Token> {
    let pat: Vec<char> = pattern.chars().collect();
    let n = pat.len();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < n {
        let c = pat[i];
        i += 1;
        match c {
            '*' => {
                if !matches!(tokens.last(), Some(Token::Star)) {
                    tokens.push(Token::Star);
                }
            }
            '?' => tokens.push(Token::Any),
            '[' => {
                let mut j = i;
                if j < n && pat[j] == '!' {
                    j += 1;
                }
                if j < n && pat[j] == ']' {
                    j += 1;
                }
                while j < n && pat[j] != ']' {
                    j += 1;
                }
                if j >= n {
                    tokens.push(Token::Char('['));
                    continue;
                }
                let stuff = set_text(&pat, i, j);
                i = j + 1;
                if stuff.is_empty() {
                    tokens.push(Token::Set {
                        negate: false,
                        ranges: Vec::new(),
                    });
                } else if stuff == ['!'] {
                    tokens.push(Token::Any);
                } else {
                    let (negate, body) = match stuff.split_first() {
                        Some(('!', rest)) => (true, rest.to_vec()),
                        _ => (false, stuff),
                    };
                    tokens.push(Token::Set {
                        negate,
                        ranges: set_ranges(&body),
                    });
                }
            }
            other => tokens.push(Token::Char(other)),
        }
    }
    tokens
}

/// The text of a set between `[` and `]` after Python merges reversed ranges.
fn set_text(pat: &[char], start: usize, end: usize) -> Vec<char> {
    let slice = &pat[start..end];
    if !slice.contains(&'-') {
        return slice.to_vec();
    }
    let mut chunks: Vec<Vec<char>> = Vec::new();
    let mut i = start;
    let mut k = if pat[i] == '!' { i + 2 } else { i + 1 };
    loop {
        let found = (k..end).find(|index| pat[*index] == '-');
        let Some(found) = found.filter(|_| k < end) else {
            break;
        };
        chunks.push(pat[i..found].to_vec());
        i = found + 1;
        k = found + 3;
    }
    let tail = pat[i.min(end)..end].to_vec();
    if tail.is_empty() {
        if let Some(last) = chunks.last_mut() {
            last.push('-');
        }
    } else {
        chunks.push(tail);
    }
    let mut index = chunks.len();
    while index > 1 {
        index -= 1;
        let (before, after) = (
            chunks[index - 1].last().copied(),
            chunks[index].first().copied(),
        );
        if let (Some(before), Some(after)) = (before, after)
            && before > after
        {
            let mut merged = chunks[index - 1].clone();
            merged.pop();
            merged.extend_from_slice(&chunks[index][1..]);
            chunks[index - 1] = merged;
            chunks.remove(index);
        }
    }
    let mut joined = Vec::new();
    for (position, chunk) in chunks.iter().enumerate() {
        if position > 0 {
            joined.push('-');
        }
        joined.extend_from_slice(chunk);
    }
    joined
}

fn set_ranges(body: &[char]) -> Vec<(char, char)> {
    let mut ranges = Vec::new();
    let mut index = 0;
    while index < body.len() {
        if index + 2 < body.len() && body[index + 1] == '-' {
            ranges.push((body[index], body[index + 2]));
            index += 3;
        } else {
            ranges.push((body[index], body[index]));
            index += 1;
        }
    }
    ranges
}

fn match_tokens(tokens: &[Token], text: &[char]) -> bool {
    let Some((first, rest)) = tokens.split_first() else {
        return text.is_empty();
    };
    match first {
        Token::Star => (0..=text.len()).any(|skip| match_tokens(rest, &text[skip..])),
        Token::Any => !text.is_empty() && match_tokens(rest, &text[1..]),
        Token::Char(expected) => text.first() == Some(expected) && match_tokens(rest, &text[1..]),
        Token::Set { negate, ranges } => match text.first() {
            Some(character) => {
                let inside = ranges
                    .iter()
                    .any(|(low, high)| low <= character && character <= high);
                inside != *negate && match_tokens(rest, &text[1..])
            }
            None => false,
        },
    }
}

/// Python `fnmatch.fnmatchcase`.
pub fn fnmatch(name: &str, pattern: &str) -> bool {
    let text: Vec<char> = name.chars().collect();
    match_tokens(&compile_pattern(pattern), &text)
}

fn is_secret(path: &str) -> bool {
    let name = claim_key(segments(path).last().copied().unwrap_or(""), true);
    SECRET_PATTERNS
        .iter()
        .any(|pattern| fnmatch(&name, pattern))
}

fn matches_exclude(path: &str, patterns: &[String]) -> bool {
    let parts = segments(path);
    for raw in patterns {
        let stripped = crate::store::py_strip(raw).replace('\\', "/");
        let pattern = stripped.strip_prefix("./").unwrap_or(&stripped);
        if pattern.ends_with('/') {
            let directory = pattern.trim_end_matches('/');
            let parents = &parts[..parts.len() - 1];
            if directory.contains('/') {
                if path.starts_with(&format!("{directory}/")) {
                    return true;
                }
            } else if parents.contains(&directory)
                || parents.iter().any(|part| fnmatch(part, directory))
            {
                return true;
            }
        } else if fnmatch(path, pattern)
            || (!pattern.contains('/') && parts.iter().any(|part| fnmatch(part, pattern)))
        {
            return true;
        }
    }
    false
}

/// `str.casefold` when `casefold` is on, else the identity.
#[derive(Clone, Copy)]
pub struct Fold(pub bool);

impl Fold {
    pub fn apply(self, text: &str) -> String {
        if self.0 {
            claim_key(text, true)
        } else {
            text.to_owned()
        }
    }
}

/// The folded keys of the path filters of a diff, a restore, or a pull. `None` selects every path.
fn cover_keys(filters: Option<&[String]>, fold: Fold) -> Result<Option<Vec<String>>> {
    filters
        .map(|items| {
            items
                .iter()
                .map(|item| Ok(fold.apply(safe_relative(item)?.trim_end_matches('/'))))
                .collect()
        })
        .transpose()
}

fn covered(path: &str, keys: &Option<Vec<String>>, fold: Fold) -> bool {
    let Some(keys) = keys else {
        return true;
    };
    let path = fold.apply(path);
    keys.iter()
        .any(|key| path == *key || path.starts_with(&format!("{key}/")))
}

// Store

fn objects_dir(store: &Path) -> PathBuf {
    store.join("objects")
}

fn object_path(store: &Path, sha: &str) -> PathBuf {
    let prefix: String = sha.chars().take(2).collect();
    objects_dir(store).join(prefix).join(sha)
}

fn ensure_store(store: &Path) -> io::Result<()> {
    fs::create_dir_all(store)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(store, fs::Permissions::from_mode(0o700))?;
    }
    match fs::create_dir(objects_dir(store)) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => Err(error),
        _ => Ok(()),
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

/// Store bytes under their SHA-256 and return the hash. Python `_write_object_bytes`.
pub fn write_object_bytes(store: &Path, data: &[u8]) -> Result<String> {
    let sha = hex(&Sha256::digest(data));
    let target = object_path(store, &sha);
    if !target.exists() {
        let parent = target.parent().unwrap_or(store);
        fs::create_dir_all(parent)?;
        let mut temp = tempfile::Builder::new()
            .prefix(".tmp-")
            .tempfile_in(parent)?;
        temp.write_all(data)?;
        temp.persist(&target).map_err(|error| error.error)?;
    }
    Ok(sha)
}

/// Hash a file in chunks. With a store, also copy it into the store under its hash.
fn hash_file(path: &Path, store: Option<&Path>) -> Result<String> {
    let mut digest = Sha256::new();
    let mut handle = fs::File::open(path)?;
    let mut buffer = vec![0u8; CHUNK];
    let Some(store) = store else {
        loop {
            let read = handle.read(&mut buffer)?;
            if read == 0 {
                return Ok(hex(&digest.finalize()));
            }
            digest.update(&buffer[..read]);
        }
    };
    let staging = objects_dir(store).join(".staging");
    fs::create_dir_all(&staging)?;
    let mut temp = tempfile::Builder::new()
        .prefix(".tmp-")
        .tempfile_in(&staging)?;
    loop {
        let read = handle.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
        temp.write_all(&buffer[..read])?;
    }
    let sha = hex(&digest.finalize());
    let target = object_path(store, &sha);
    if target.exists() {
        drop(temp);
    } else {
        fs::create_dir_all(target.parent().unwrap_or(store))?;
        temp.persist(&target).map_err(|error| error.error)?;
    }
    Ok(sha)
}

/// The bytes of a stored object. A missing object gives `Missing`.
pub fn read_object(store: &Path, sha: &str) -> Result<Vec<u8>> {
    match fs::read(object_path(store, sha)) {
        Ok(data) => Ok(data),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Err(CheckpointError::Missing(
            format!("object {sha} is not in the store"),
        )),
        Err(error) => Err(error.into()),
    }
}

fn entry_of(value: &Value) -> Result<Entry> {
    let malformed = || CheckpointError::Value("The checkpoint manifest is malformed.".to_owned());
    let object = value.as_object().ok_or_else(malformed)?;
    Ok(Entry {
        path: object
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(malformed)?
            .to_owned(),
        mode: object
            .get("mode")
            .and_then(Value::as_u64)
            .ok_or_else(malformed)? as u32,
        size: object.get("size").and_then(Value::as_u64).unwrap_or(0),
        sha256: object
            .get("sha256")
            .and_then(Value::as_str)
            .map(str::to_owned),
        link: object
            .get("link")
            .and_then(Value::as_str)
            .map(str::to_owned),
        stored: object.get("stored").and_then(Value::as_bool),
    })
}

/// The entries of a manifest by path.
pub fn load_manifest(store: &Path, sha: &str) -> Result<Manifest> {
    let data = read_object(store, sha)?;
    let parsed: Value =
        serde_json::from_slice(&data).map_err(|error| CheckpointError::Value(error.to_string()))?;
    let items = parsed
        .get("entries")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            CheckpointError::Value("The checkpoint manifest is malformed.".to_owned())
        })?;
    let mut entries = Manifest::new();
    for item in items {
        let entry = entry_of(item)?;
        entries.insert(safe_relative(&entry.path)?, entry);
    }
    Ok(entries)
}

/// Python `json.dumps` of a string with `ensure_ascii`.
fn json_string(out: &mut String, text: &str) {
    use std::fmt::Write as _;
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
            ' '..='~' => out.push(character),
            other => {
                let mut units = [0u16; 2];
                for unit in other.encode_utf16(&mut units) {
                    let _ = write!(out, "\\u{unit:04x}");
                }
            }
        }
    }
    out.push('"');
}

/// The text of a manifest, as `json.dumps(..., sort_keys=True, separators=(",", ":"))` writes it.
pub fn manifest_json(entries: &[&Entry]) -> String {
    let mut out = String::from("{\"entries\":[");
    for (index, entry) in entries.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push('{');
        let mut first = true;
        let mut field = |out: &mut String, name: &str, write: &dyn Fn(&mut String)| {
            if !first {
                out.push(',');
            }
            first = false;
            json_string(out, name);
            out.push(':');
            write(out);
        };
        if let Some(link) = &entry.link {
            field(&mut out, "link", &|out| json_string(out, link));
        }
        field(&mut out, "mode", &|out| {
            out.push_str(&entry.mode.to_string())
        });
        field(&mut out, "path", &|out| json_string(out, &entry.path));
        if let Some(sha) = &entry.sha256 {
            field(&mut out, "sha256", &|out| json_string(out, sha));
        }
        field(&mut out, "size", &|out| {
            out.push_str(&entry.size.to_string())
        });
        if let Some(stored) = entry.stored {
            field(&mut out, "stored", &|out| {
                out.push_str(if stored { "true" } else { "false" });
            });
        }
        out.push('}');
    }
    out.push_str(&format!("],\"version\":{MANIFEST_VERSION}}}"));
    out
}

// File system helpers

fn is_junction(path: &Path) -> bool {
    #[cfg(windows)]
    {
        junction::exists(path).unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

/// Python `Path.is_symlink`: a symbolic link, not a junction.
fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) && !is_junction(path)
}

/// A symbolic link or a junction.
fn is_link(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) || is_junction(path)
}

fn lexists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    File,
    Symlink,
    Dir,
    Other,
}

struct Stat {
    kind: Kind,
    size: u64,
    mtime_ns: i128,
    executable: bool,
}

fn lstat(path: &Path) -> io::Result<Stat> {
    let meta = fs::symlink_metadata(path)?;
    let file_type = meta.file_type();
    let kind = if file_type.is_symlink() {
        if is_junction(path) {
            Kind::Dir
        } else {
            Kind::Symlink
        }
    } else if file_type.is_file() {
        Kind::File
    } else if file_type.is_dir() {
        Kind::Dir
    } else {
        Kind::Other
    };
    let mtime_ns = meta
        .modified()
        .ok()
        .map(|time| match time.duration_since(UNIX_EPOCH) {
            Ok(after) => after.as_nanos() as i128,
            Err(before) => -(before.duration().as_nanos() as i128),
        })
        .unwrap_or(0);
    #[cfg(unix)]
    let executable = {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    };
    #[cfg(not(unix))]
    let executable = false;
    Ok(Stat {
        kind,
        size: meta.len(),
        mtime_ns,
        executable,
    })
}

fn file_mode(stat: &Stat) -> u32 {
    if stat.executable { 0o755 } else { 0o644 }
}

/// Python `os.readlink` as text. Windows drops the verbatim prefix.
fn read_link_text(path: &Path) -> io::Result<String> {
    let target = fs::read_link(path)?;
    let text = target.to_string_lossy().into_owned();
    #[cfg(windows)]
    {
        if let Some(rest) = text.strip_prefix(r"\\?\")
            && !rest.starts_with("UNC\\")
        {
            return Ok(rest.to_owned());
        }
    }
    Ok(text)
}

fn unlink(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if is_link(path) => fs::remove_dir(path).map_err(|_| error),
        other => other,
    }
}

/// Make a file system path from a project-relative POSIX path.
fn join(root: &Path, relative: &str) -> PathBuf {
    root.join(relative)
}

fn relative_posix(root: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    let parts: Vec<String> = relative
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    Some(parts.join("/"))
}

// Capture

/// The files that Git lists below a Git root, or `None` when `root` is not the root of a checkout.
fn git_files(root: &Path) -> Result<Option<Vec<String>>> {
    match git_toplevel(root)? {
        Some(top) if top == resolve_path(root) => {}
        _ => return Ok(None),
    }
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(root)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(crate::runner::processes::CREATE_NO_WINDOW);
    }
    let mut child = command.spawn()?;
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let deadline = Instant::now() + GIT_LIST_LIMIT;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(io::ErrorKind::TimedOut, "git ls-files timed out").into());
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let output = stdout.join().unwrap_or_default();
    let errors = stderr.join().unwrap_or_default();
    if !status.success() {
        return Err(io::Error::other(format!(
            "git ls-files failed: {}",
            String::from_utf8_lossy(&errors).trim()
        ))
        .into());
    }
    let listed: BTreeSet<String> = output
        .split(|byte| *byte == 0)
        .filter(|item| !item.is_empty())
        .filter_map(|item| String::from_utf8(item.to_vec()).ok())
        .collect();
    Ok(Some(listed.into_iter().collect()))
}

fn drain<R: Read + Send + 'static>(stream: Option<R>) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buffer = Vec::new();
        if let Some(mut stream) = stream {
            let _ = stream.read_to_end(&mut buffer);
        }
        buffer
    })
}

/// The default-excluded directories that hold a base path: every prefix of a path whose last name is excluded.
fn kept_excluded_dirs<S: AsRef<str>>(base_paths: &[S]) -> HashSet<String> {
    let mut kept = HashSet::new();
    for path in base_paths {
        let parts = segments(path.as_ref());
        let parents = &parts[..parts.len() - 1];
        for (index, name) in parents.iter().enumerate() {
            if DEFAULT_EXCLUDES.contains(name) {
                kept.insert(parents[..=index].join("/"));
            }
        }
    }
    kept
}

/// Collect the files under `root`, relative to it. `prefix` is the path of `root` below the project root, for
/// `kept_dirs`. A symbolic link counts as a file. A directory that `DEFAULT_EXCLUDES` names stays out, and `excluded`
/// counts it. A junction is never entered.
fn walk_files(
    root: &Path,
    excluded: &mut usize,
    kept_dirs: &HashSet<String>,
    prefix: &str,
    fold: Fold,
) -> Vec<String> {
    let mut found = Vec::new();
    walk_directory(root, "", excluded, kept_dirs, prefix, fold, &mut found);
    found
}

fn walk_directory(
    directory: &Path,
    relative_dir: &str,
    excluded: &mut usize,
    kept_dirs: &HashSet<String>,
    prefix: &str,
    fold: Fold,
    found: &mut Vec<String>,
) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let mut subdirectories = Vec::new();
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let full = entry.path();
        let below = if relative_dir.is_empty() {
            name.clone()
        } else {
            format!("{relative_dir}/{name}")
        };
        let is_directory = if file_type.is_symlink() {
            is_junction(&full)
        } else {
            file_type.is_dir()
        };
        if !is_directory {
            found.push(below);
            continue;
        }
        let folded = if prefix.is_empty() {
            fold.apply(&below)
        } else {
            fold.apply(&format!("{prefix}/{below}"))
        };
        if DEFAULT_EXCLUDES.contains(&name.as_str()) && !kept_dirs.contains(&folded) {
            *excluded += 1;
        } else if !file_type.is_symlink() {
            subdirectories.push((full, below));
        }
    }
    for (full, below) in subdirectories {
        walk_directory(&full, &below, excluded, kept_dirs, prefix, fold, found);
    }
}

fn candidates(
    root: &Path,
    store: &Path,
    kept_dirs: &HashSet<String>,
) -> Result<(Vec<String>, usize)> {
    let mut excluded = 0;
    let paths = match git_files(root)? {
        Some(files) => files,
        None => walk_files(root, &mut excluded, kept_dirs, "", Fold(false)),
    };
    let store_prefix = relative_posix(&resolve_path(root), &resolve_path(store));
    let result = paths
        .into_iter()
        .filter(|path| match &store_prefix {
            Some(prefix) if !prefix.is_empty() => {
                !(path == prefix || path.starts_with(&format!("{prefix}/")))
            }
            _ => true,
        })
        .collect();
    Ok((result, excluded))
}

fn cache_file(store: &Path, cache_name: &str) -> Result<PathBuf> {
    if matches!(cache_name, "" | "." | "..")
        || cache_name.contains('/')
        || cache_name.contains('\\')
    {
        return Err(CheckpointError::Value(format!(
            "unsafe stat cache name {}",
            py_repr(cache_name)
        )));
    }
    Ok(store.join(cache_name))
}

fn load_stat_cache(cache_file: &Path) -> serde_json::Map<String, Value> {
    fs::read(cache_file)
        .ok()
        .and_then(|data| serde_json::from_slice::<Value>(&data).ok())
        .and_then(|value| match value {
            Value::Object(map) => Some(map),
            _ => None,
        })
        .unwrap_or_default()
}

fn save_stat_cache(cache_file: &Path, cache: serde_json::Map<String, Value>) -> Result<()> {
    let parent = cache_file.parent().unwrap_or(Path::new("."));
    let mut temp = tempfile::Builder::new()
        .prefix(".stat-")
        .tempfile_in(parent)?;
    temp.write_all(Value::Object(cache).to_string().as_bytes())?;
    temp.persist(cache_file).map_err(|error| error.error)?;
    Ok(())
}

fn largest(sizes: &BTreeMap<String, u64>) -> Vec<(String, u64)> {
    let mut totals: BTreeMap<String, u64> = BTreeMap::new();
    for (path, size) in sizes {
        let parts = segments(path);
        let key = if parts.len() > 1 {
            format!("{}/", parts[0])
        } else {
            parts[0].to_owned()
        };
        *totals.entry(key).or_default() += size;
    }
    let mut ordered: Vec<(String, u64)> = totals.into_iter().collect();
    ordered.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
    ordered.truncate(5);
    ordered
}

/// The first parent directory of `path` that is a symlink or a junction. `memo` remembers each parent that it checked.
fn link_parent(
    root: &Path,
    path: &str,
    mut memo: Option<&mut HashMap<String, bool>>,
) -> Option<String> {
    let parts = segments(path);
    let parents = &parts[..parts.len() - 1];
    for index in 1..=parents.len() {
        let parent = parents[..index].join("/");
        let known = memo.as_ref().and_then(|map| map.get(&parent).copied());
        let linked = match known {
            Some(value) => value,
            None => {
                let value = is_link(&join(root, &parent));
                if let Some(map) = memo.as_mut() {
                    map.insert(parent.clone(), value);
                }
                value
            }
        };
        if linked {
            return Some(parent);
        }
    }
    None
}

/// How `capture` runs. The default uses the stat cache `stat-cache.json` and has no base paths.
#[derive(Clone, Debug)]
pub struct CaptureOptions {
    pub use_cache: bool,
    pub cache_name: String,
    /// The paths of the base of a workspace. They keep each default-excluded directory that holds one.
    pub base_paths: Vec<String>,
}

impl Default for CaptureOptions {
    fn default() -> Self {
        Self {
            use_cache: true,
            cache_name: "stat-cache.json".to_owned(),
            base_paths: Vec::new(),
        }
    }
}

/// Store every included file of `root` and a manifest, and return the manifest hash.
///
/// A path under a symlinked or junction parent is skipped, so a capture never reads outside `root`. Without
/// `use_cache`, every file is hashed again. The stat cache is keyed by path only, so each root that shares one store
/// needs its own `cache_name`. A root outside Git skips the default-excluded directories. A tracked file of a Git
/// checkout can sit in one, so `base_paths` keeps each such directory in the walk. Secrets and the exclude globs
/// still apply there.
pub fn capture(
    root: &Path,
    store: &Path,
    policy: &CheckpointPolicy,
    options: &CaptureOptions,
) -> Result<Capture> {
    let cache_path = cache_file(store, &options.cache_name)?;
    let root = resolve_path(root);
    ensure_store(store)?;
    let kept_dirs = kept_excluded_dirs(&options.base_paths);
    let (paths, mut excluded) = candidates(&root, store, &kept_dirs)?;
    let mut selected: Vec<(String, Stat)> = Vec::new();
    let mut linked: HashMap<String, bool> = HashMap::new();
    for path in paths {
        let relative = safe_relative(&path)?;
        if is_secret(&relative) || matches_exclude(&relative, &policy.exclude) {
            excluded += 1;
            continue;
        }
        if link_parent(&root, &relative, Some(&mut linked)).is_some() {
            continue;
        }
        let info = match lstat(&join(&root, &relative)) {
            Ok(info) => info,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        if matches!(info.kind, Kind::File | Kind::Symlink) {
            selected.push((relative, info));
        }
    }
    let sizes: BTreeMap<String, u64> = selected
        .iter()
        .filter(|(_, info)| info.kind == Kind::File)
        .map(|(path, info)| (path.clone(), info.size))
        .collect();
    let total: u64 = sizes.values().sum();
    if total > policy.max_bytes {
        return Err(CheckpointError::TooLarge {
            total,
            limit: policy.max_bytes,
            largest: largest(&sizes),
        });
    }
    let cache = if options.use_cache {
        load_stat_cache(&cache_path)
    } else {
        serde_json::Map::new()
    };
    let mut fresh_cache = serde_json::Map::new();
    let mut entries: Vec<Entry> = Vec::new();
    for (path, info) in &selected {
        if info.kind == Kind::Symlink {
            entries.push(Entry {
                path: path.clone(),
                mode: LINK_MODE,
                size: 0,
                sha256: None,
                link: Some(read_link_text(&join(&root, path))?),
                stored: None,
            });
            continue;
        }
        let stored = info.size <= policy.max_file_bytes;
        let cached_sha = cache
            .get(path)
            .and_then(Value::as_array)
            .filter(|cached| {
                cached.len() == 4
                    && cached[0].as_u64() == Some(info.size)
                    && i64::try_from(info.mtime_ns)
                        .ok()
                        .is_some_and(|ns| cached[1].as_i64() == Some(ns))
                    && cached[3].as_bool() == Some(stored)
            })
            .and_then(|cached| cached[2].as_str())
            .filter(|sha| !stored || object_path(store, sha).exists());
        let sha = match cached_sha {
            Some(sha) => sha.to_owned(),
            None => hash_file(&join(&root, path), stored.then_some(store))?,
        };
        fresh_cache.insert(
            path.clone(),
            serde_json::json!([
                info.size,
                i64::try_from(info.mtime_ns).unwrap_or(0),
                sha,
                stored
            ]),
        );
        entries.push(Entry {
            path: path.clone(),
            mode: file_mode(info),
            size: info.size,
            sha256: Some(sha),
            link: None,
            stored: (!stored).then_some(false),
        });
    }
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    let listed: Vec<&Entry> = entries.iter().collect();
    let manifest = manifest_json(&listed);
    let manifest_sha = write_object_bytes(store, manifest.as_bytes())?;
    save_stat_cache(&cache_path, fresh_cache)?;
    Ok(Capture {
        manifest_sha,
        files: entries.len(),
        bytes: total,
        excluded,
    })
}

// Diff

/// A port of the parts of `difflib.SequenceMatcher` that `unified_diff` uses, without a junk function and with the
/// default `autojunk`.
struct SequenceMatcher<'a> {
    a: &'a [&'a str],
    b: &'a [&'a str],
    b2j: HashMap<&'a str, Vec<usize>>,
}

type Opcode = (&'static str, usize, usize, usize, usize);

impl<'a> SequenceMatcher<'a> {
    fn new(a: &'a [&'a str], b: &'a [&'a str]) -> Self {
        let mut b2j: HashMap<&str, Vec<usize>> = HashMap::new();
        for (index, line) in b.iter().enumerate() {
            b2j.entry(line).or_default().push(index);
        }
        if b.len() >= 200 {
            let limit = b.len() / 100 + 1;
            b2j.retain(|_, indices| indices.len() <= limit);
        }
        Self { a, b, b2j }
    }

    fn find_longest_match(
        &self,
        alo: usize,
        ahi: usize,
        blo: usize,
        bhi: usize,
    ) -> (usize, usize, usize) {
        let (mut besti, mut bestj, mut bestsize) = (alo, blo, 0usize);
        let mut j2len: HashMap<usize, usize> = HashMap::new();
        for i in alo..ahi {
            let mut new_j2len: HashMap<usize, usize> = HashMap::new();
            if let Some(indices) = self.b2j.get(self.a[i]) {
                for &j in indices {
                    if j < blo {
                        continue;
                    }
                    if j >= bhi {
                        break;
                    }
                    let previous = if j > 0 {
                        j2len.get(&(j - 1)).copied().unwrap_or(0)
                    } else {
                        0
                    };
                    let size = previous + 1;
                    new_j2len.insert(j, size);
                    if size > bestsize {
                        besti = i + 1 - size;
                        bestj = j + 1 - size;
                        bestsize = size;
                    }
                }
            }
            j2len = new_j2len;
        }
        while besti > alo && bestj > blo && self.a[besti - 1] == self.b[bestj - 1] {
            besti -= 1;
            bestj -= 1;
            bestsize += 1;
        }
        while besti + bestsize < ahi
            && bestj + bestsize < bhi
            && self.a[besti + bestsize] == self.b[bestj + bestsize]
        {
            bestsize += 1;
        }
        (besti, bestj, bestsize)
    }

    fn matching_blocks(&self) -> Vec<(usize, usize, usize)> {
        let (la, lb) = (self.a.len(), self.b.len());
        let mut queue = vec![(0, la, 0, lb)];
        let mut blocks = Vec::new();
        while let Some((alo, ahi, blo, bhi)) = queue.pop() {
            let (i, j, k) = self.find_longest_match(alo, ahi, blo, bhi);
            if k > 0 {
                blocks.push((i, j, k));
                if alo < i && blo < j {
                    queue.push((alo, i, blo, j));
                }
                if i + k < ahi && j + k < bhi {
                    queue.push((i + k, ahi, j + k, bhi));
                }
            }
        }
        blocks.sort_unstable();
        let (mut i1, mut j1, mut k1) = (0, 0, 0);
        let mut merged = Vec::new();
        for (i2, j2, k2) in blocks {
            if i1 + k1 == i2 && j1 + k1 == j2 {
                k1 += k2;
            } else {
                if k1 > 0 {
                    merged.push((i1, j1, k1));
                }
                (i1, j1, k1) = (i2, j2, k2);
            }
        }
        if k1 > 0 {
            merged.push((i1, j1, k1));
        }
        merged.push((la, lb, 0));
        merged
    }

    fn opcodes(&self) -> Vec<Opcode> {
        let (mut i, mut j) = (0, 0);
        let mut codes = Vec::new();
        for (ai, bj, size) in self.matching_blocks() {
            let tag = if i < ai && j < bj {
                "replace"
            } else if i < ai {
                "delete"
            } else if j < bj {
                "insert"
            } else {
                ""
            };
            if !tag.is_empty() {
                codes.push((tag, i, ai, j, bj));
            }
            (i, j) = (ai + size, bj + size);
            if size > 0 {
                codes.push(("equal", ai, i, bj, j));
            }
        }
        codes
    }

    fn grouped_opcodes(&self, n: usize) -> Vec<Vec<Opcode>> {
        let mut codes = self.opcodes();
        if codes.is_empty() {
            codes.push(("equal", 0, 1, 0, 1));
        }
        if codes[0].0 == "equal" {
            let (tag, i1, i2, j1, j2) = codes[0];
            codes[0] = (
                tag,
                i1.max(i2.saturating_sub(n)),
                i2,
                j1.max(j2.saturating_sub(n)),
                j2,
            );
        }
        let last = codes.len() - 1;
        if codes[last].0 == "equal" {
            let (tag, i1, i2, j1, j2) = codes[last];
            codes[last] = (tag, i1, i2.min(i1 + n), j1, j2.min(j1 + n));
        }
        let nn = n + n;
        let mut groups = Vec::new();
        let mut group: Vec<Opcode> = Vec::new();
        for (tag, mut i1, i2, mut j1, j2) in codes {
            if tag == "equal" && i2 - i1 > nn {
                group.push((tag, i1, i2.min(i1 + n), j1, j2.min(j1 + n)));
                groups.push(std::mem::take(&mut group));
                i1 = i1.max(i2.saturating_sub(n));
                j1 = j1.max(j2.saturating_sub(n));
            }
            group.push((tag, i1, i2, j1, j2));
        }
        if !group.is_empty() && !(group.len() == 1 && group[0].0 == "equal") {
            groups.push(group);
        }
        groups
    }
}

fn format_range_unified(start: usize, stop: usize) -> String {
    let mut beginning = start + 1;
    let length = stop - start;
    if length == 1 {
        return beginning.to_string();
    }
    if length == 0 {
        beginning -= 1;
    }
    format!("{beginning},{length}")
}

/// Python `difflib.unified_diff` with the defaults `n=3` and `lineterm="\n"`, without file dates.
fn unified_diff(a: &[String], b: &[String], from_file: &str, to_file: &str) -> Vec<String> {
    let a_lines: Vec<&str> = a.iter().map(String::as_str).collect();
    let b_lines: Vec<&str> = b.iter().map(String::as_str).collect();
    let matcher = SequenceMatcher::new(&a_lines, &b_lines);
    let mut lines = Vec::new();
    for (index, group) in matcher.grouped_opcodes(3).iter().enumerate() {
        if index == 0 {
            lines.push(format!("--- {from_file}\n"));
            lines.push(format!("+++ {to_file}\n"));
        }
        let (first, last) = (group[0], group[group.len() - 1]);
        lines.push(format!(
            "@@ -{} +{} @@\n",
            format_range_unified(first.1, last.2),
            format_range_unified(first.3, last.4)
        ));
        for &(tag, i1, i2, j1, j2) in group {
            if tag == "equal" {
                lines.extend(a_lines[i1..i2].iter().map(|line| format!(" {line}")));
                continue;
            }
            if tag == "replace" || tag == "delete" {
                lines.extend(a_lines[i1..i2].iter().map(|line| format!("-{line}")));
            }
            if tag == "replace" || tag == "insert" {
                lines.extend(b_lines[j1..j2].iter().map(|line| format!("+{line}")));
            }
        }
    }
    lines
}

/// Python `str.splitlines(keepends=True)`.
fn split_lines_keepends(text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut characters = text.char_indices().peekable();
    while let Some((index, character)) = characters.next() {
        let breaks = matches!(
            character,
            '\n' | '\r'
                | '\u{b}'
                | '\u{c}'
                | '\u{1c}'
                | '\u{1d}'
                | '\u{1e}'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        );
        if !breaks {
            continue;
        }
        let mut end = index + character.len_utf8();
        if character == '\r' && matches!(characters.peek(), Some((_, '\n'))) {
            characters.next();
            end += 1;
        }
        lines.push(text[start..end].to_owned());
        start = end;
    }
    if start < text.len() {
        lines.push(text[start..].to_owned());
    }
    lines
}

fn same(left: Option<&Entry>, right: Option<&Entry>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => {
            left.sha256 == right.sha256 && left.link == right.link && left.mode == right.mode
        }
        (None, None) => true,
        _ => false,
    }
}

/// The lines of a stored UTF-8 text entry. A missing side gives no lines. Binary or unstored content gives `None`.
fn entry_text(store: &Path, entry: Option<&Entry>) -> Result<Option<Vec<String>>> {
    let Some(entry) = entry else {
        return Ok(Some(Vec::new()));
    };
    if let Some(link) = &entry.link {
        return Ok(Some(vec![format!("link -> {link}\n")]));
    }
    if entry.is_unstored() {
        return Ok(None);
    }
    let sha = entry.sha256.as_deref().ok_or_else(|| {
        CheckpointError::Value("The checkpoint manifest is malformed.".to_owned())
    })?;
    let data = read_object(store, sha)?;
    if data.contains(&0) {
        return Ok(None);
    }
    Ok(String::from_utf8(data)
        .ok()
        .map(|text| split_lines_keepends(&text)))
}

/// Compare two manifests. A path that matches `patch_exclude` stays in `changed` and has one marker line in the patch.
///
/// With `casefold`, `paths` match in lower case, as claims do on a file system that ignores case.
pub fn diff(
    store: &Path,
    base_sha: &str,
    target_sha: &str,
    paths: Option<&[String]>,
    patch_exclude: &[String],
    casefold: bool,
) -> Result<DiffResult> {
    let base = load_manifest(store, base_sha)?;
    let target = load_manifest(store, target_sha)?;
    let fold = Fold(casefold);
    let keys = cover_keys(paths, fold)?;
    let mut changed = Vec::new();
    let mut patch = String::new();
    let names: BTreeSet<&String> = base.keys().chain(target.keys()).collect();
    for path in names {
        if !covered(path, &keys, fold) {
            continue;
        }
        let (old, new) = (base.get(path), target.get(path));
        if same(old, new) {
            continue;
        }
        let status = match (old, new) {
            (None, _) => ChangeStatus::Added,
            (_, None) => ChangeStatus::Deleted,
            _ => ChangeStatus::Modified,
        };
        let before = entry_text(store, old)?;
        let after = entry_text(store, new)?;
        let binary = before.is_none() || after.is_none();
        let excluded = matches_exclude(path, patch_exclude);
        changed.push(ChangedPath {
            path: path.clone(),
            status,
            binary,
            patch_excluded: excluded,
        });
        if excluded {
            patch.push_str(&format!("Generated file a/{path} and b/{path} differ\n"));
            continue;
        }
        let (Some(before), Some(after)) = (before, after) else {
            patch.push_str(&format!("Binary files a/{path} and b/{path} differ\n"));
            continue;
        };
        let from_file = if old.is_none() {
            "/dev/null".to_owned()
        } else {
            format!("a/{path}")
        };
        let to_file = if new.is_none() {
            "/dev/null".to_owned()
        } else {
            format!("b/{path}")
        };
        let mut lines = unified_diff(&before, &after, &from_file, &to_file);
        if let (true, Some(old), Some(new)) = (lines.is_empty(), old, new)
            && old.mode != new.mode
        {
            lines = vec![format!(
                "mode change {:o} => {:o} {path}\n",
                old.mode, new.mode
            )];
        }
        for line in lines {
            if line.ends_with('\n') {
                patch.push_str(&line);
            } else {
                patch.push_str(&line);
                patch.push_str("\n\\ No newline at end of file\n");
            }
        }
    }
    Ok(DiffResult { changed, patch })
}

// Restore

/// True when an entry outside the current capture and the deletions sits at `path` or at a parent. `in_current` and
/// `deletes` hold paths as `fold` gives them.
fn blocked(
    root: &Path,
    path: &str,
    in_current: &dyn Fn(&str) -> bool,
    deletes: &HashSet<String>,
    fold: Fold,
) -> bool {
    let parts = segments(path);
    for index in 1..parts.len() {
        let parent = parts[..index].join("/");
        let full = join(root, &parent);
        if !deletes.contains(&fold.apply(&parent)) && lexists(&full) && !full.is_dir() {
            return true;
        }
    }
    let full = join(root, path);
    if in_current(&fold.apply(path)) || !lexists(&full) {
        return false;
    }
    if is_link(&full) || !full.is_dir() {
        return true;
    }
    holds_kept_entry(root, &full, deletes, fold)
}

/// True when a file or a link below `directory` is not in `deletes`.
fn holds_kept_entry(root: &Path, directory: &Path, deletes: &HashSet<String>, fold: Fold) -> bool {
    let Ok(entries) = fs::read_dir(directory) else {
        return false;
    };
    for entry in entries.flatten() {
        let full = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let is_real_directory = file_type.is_dir() && !is_link(&full);
        if is_real_directory {
            if holds_kept_entry(root, &full, deletes, fold) {
                return true;
            }
        } else if let Some(relative) = relative_posix(root, &full)
            && !deletes.contains(&fold.apply(&relative))
        {
            return true;
        }
    }
    false
}

/// Remove a directory tree that holds only directories.
fn remove_empty_tree(path: &Path) -> io::Result<()> {
    for entry in fs::read_dir(path)?.flatten() {
        let full = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) && !is_link(&full) {
            remove_empty_tree(&full)?;
        }
    }
    fs::remove_dir(path)
}

#[cfg(unix)]
fn make_link(target: &str, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn make_link(target: &str, link: &Path) -> io::Result<()> {
    let resolved = link.parent().unwrap_or(Path::new(".")).join(target);
    if resolved.is_dir() {
        std::os::windows::fs::symlink_dir(target, link)
    } else {
        std::os::windows::fs::symlink_file(target, link)
    }
}

/// Write one manifest entry below `root` through a temporary file, so a failed write leaves no partial file.
fn write_entry(store: &Path, root: &Path, path: &str, entry: &Entry) -> Result<()> {
    let target = join(root, path);
    let parent = target.parent().unwrap_or(root);
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::Builder::new()
        .prefix(".refract-restore-")
        .tempfile_in(parent)?;
    if let Some(link) = &entry.link {
        let temp_path = temp.into_temp_path();
        fs::remove_file(&temp_path)?;
        make_link(link, &temp_path)?;
        let renamed = fs::rename(&temp_path, &target);
        if renamed.is_err() {
            let _ = unlink(&temp_path);
        }
        renamed?;
        let _ = temp_path.keep();
        return Ok(());
    }
    let sha = entry.sha256.as_deref().ok_or_else(|| {
        CheckpointError::Value("The checkpoint manifest is malformed.".to_owned())
    })?;
    temp.write_all(&read_object(store, sha)?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(entry.mode & 0o7777))?;
    }
    temp.persist(&target).map_err(|error| error.error)?;
    Ok(())
}

/// Make the selected paths match `target_sha`. Refuse unless they match `expected_sha` now.
///
/// Return the capture of the current files and the paths that changed.
pub fn restore(
    root: &Path,
    store: &Path,
    policy: &CheckpointPolicy,
    target_sha: &str,
    expected_sha: &str,
    paths: Option<&[String]>,
) -> Result<(Capture, Vec<String>)> {
    let root = resolve_path(root);
    let target = load_manifest(store, target_sha)?;
    let expected = load_manifest(store, expected_sha)?;
    let options = CaptureOptions {
        use_cache: false,
        ..CaptureOptions::default()
    };
    let before = capture(&root, store, policy, &options)?;
    let current = load_manifest(store, &before.manifest_sha)?;
    let keys = cover_keys(paths, Fold(false))?;
    let universe: BTreeSet<&String> = target
        .keys()
        .chain(expected.keys())
        .chain(current.keys())
        .collect();
    let selected: Vec<String> = universe
        .into_iter()
        .filter(|path| covered(path, &keys, Fold(false)))
        .cloned()
        .collect();
    let conflicts: Vec<String> = selected
        .iter()
        .filter(|path| !same(current.get(*path), expected.get(*path)))
        .cloned()
        .collect();
    if !conflicts.is_empty() {
        return Err(CheckpointError::conflict(
            conflicts,
            "Paths changed since the expected checkpoint",
        ));
    }
    let work: Vec<String> = selected
        .iter()
        .filter(|path| !same(current.get(*path), target.get(*path)))
        .cloned()
        .collect();
    let unavailable: Vec<String> = work
        .iter()
        .filter(|path| target.get(*path).is_some_and(Entry::is_unstored))
        .cloned()
        .collect();
    if !unavailable.is_empty() {
        return Err(CheckpointError::conflict(unavailable, UNSTORED_REASON));
    }
    let deletes: HashSet<String> = work
        .iter()
        .filter(|path| !target.contains_key(*path))
        .cloned()
        .collect();
    let unsafe_paths: Vec<String> = work
        .iter()
        .filter(|path| {
            link_parent(&root, path, None).is_some_and(|parent| !deletes.contains(&parent))
        })
        .cloned()
        .collect();
    if !unsafe_paths.is_empty() {
        return Err(CheckpointError::conflict(
            unsafe_paths,
            "A parent directory is a symlink or a junction",
        ));
    }
    let in_current = |key: &str| current.contains_key(key);
    let in_the_way: Vec<String> = work
        .iter()
        .filter(|path| {
            target.contains_key(*path) && blocked(&root, path, &in_current, &deletes, Fold(false))
        })
        .cloned()
        .collect();
    if !in_the_way.is_empty() {
        return Err(CheckpointError::conflict(
            in_the_way,
            "Files outside the current capture are in the way",
        ));
    }
    let mut ordered: Vec<&String> = deletes.iter().collect();
    ordered.sort();
    for path in ordered.into_iter().rev() {
        unlink(&join(&root, path))?;
    }
    for path in &work {
        if let Some(entry) = target.get(path) {
            let full = join(&root, path);
            if full.is_dir() && !is_link(&full) {
                remove_empty_tree(&full)?;
            }
            write_entry(store, &root, path, entry)?;
        }
    }
    Ok((before, work))
}

// Materialize and pull

fn refuse_unstored(entries: &Manifest, paths: &[String]) -> Result<()> {
    let unavailable: Vec<String> = paths
        .iter()
        .filter(|path| entries.get(*path).is_some_and(Entry::is_unstored))
        .cloned()
        .collect();
    if unavailable.is_empty() {
        Ok(())
    } else {
        Err(CheckpointError::conflict(unavailable, UNSTORED_REASON))
    }
}

/// The entries that sit under another entry. A capture never lists such a pair.
fn nested(entries: &Manifest) -> Vec<String> {
    entries
        .keys()
        .filter(|path| {
            let parts = segments(path);
            (1..parts.len()).any(|count| entries.contains_key(&parts[..count].join("/")))
        })
        .cloned()
        .collect()
}

/// Write every entry of a manifest into `dest`, which must be missing or an empty directory. Return the count.
pub fn materialize(store: &Path, manifest_sha: &str, dest: &Path) -> Result<usize> {
    let entries = load_manifest(store, manifest_sha)?;
    let shown = || vec![dest.to_string_lossy().into_owned()];
    if is_symlink(dest) || (dest.exists() && !dest.is_dir()) {
        return Err(CheckpointError::conflict(
            shown(),
            "Destination is not a directory",
        ));
    }
    if dest.exists() && fs::read_dir(dest)?.next().is_some() {
        return Err(CheckpointError::conflict(
            shown(),
            "Destination directory is not empty",
        ));
    }
    let names: Vec<String> = entries.keys().cloned().collect();
    refuse_unstored(&entries, &names)?;
    let inside = nested(&entries);
    if !inside.is_empty() {
        return Err(CheckpointError::conflict(
            inside,
            "A manifest entry sits under another entry",
        ));
    }
    fs::create_dir_all(dest)?;
    for (path, entry) in &entries {
        write_entry(store, dest, path, entry)?;
    }
    Ok(entries.len())
}

/// True when a capture of a root outside Git lists this file path. `kept_dirs` are the default-excluded directories that
/// it walks.
fn is_captured(path: &str, exclude: &[String], kept_dirs: &HashSet<String>, fold: Fold) -> bool {
    let parts = segments(path);
    let parents = &parts[..parts.len() - 1];
    let skipped = parents.iter().enumerate().any(|(index, name)| {
        DEFAULT_EXCLUDES.contains(name)
            && !kept_dirs.contains(&fold.apply(&parents[..=index].join("/")))
    });
    !(is_secret(path) || matches_exclude(path, exclude) || skipped)
}

/// The files and symlinks under the keys that a capture of `root` would list.
///
/// A junction and everything below a junction or a symlinked directory stay out, so a pull never deletes outside root.
fn present(
    root: &Path,
    keys: &[String],
    exclude: &[String],
    kept_dirs: &HashSet<String>,
    fold: Fold,
) -> HashSet<String> {
    let mut found: HashSet<String> = HashSet::new();
    for key in keys {
        let start = join(root, key);
        if !lexists(&start) || is_junction(&start) {
            continue;
        }
        if is_link(&start) || !start.is_dir() {
            found.insert(key.clone());
            continue;
        }
        let mut ignored = 0;
        for name in walk_files(&start, &mut ignored, kept_dirs, key, fold) {
            found.insert(format!("{key}/{name}"));
        }
    }
    let mut linked: HashMap<String, bool> = HashMap::new();
    found
        .into_iter()
        .filter(|path| {
            is_captured(path, exclude, kept_dirs, fold)
                && link_parent(root, path, Some(&mut linked)).is_none()
        })
        .collect()
}

/// The comparable entry of a file or link at `path`. A missing path, a directory, or a linked parent gives `None`.
///
/// A file where `path` has a parent directory also gives `None`, so a pull can replace that file with the directory.
fn current_entry(root: &Path, path: &str) -> Result<Option<Entry>> {
    if link_parent(root, path, None).is_some() {
        return Ok(None);
    }
    let full = join(root, path);
    let info = match lstat(&full) {
        Ok(info) => info,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error.into()),
    };
    let blank = |mode: u32, sha256: Option<String>, link: Option<String>| Entry {
        path: String::new(),
        mode,
        size: 0,
        sha256,
        link,
        stored: None,
    };
    match info.kind {
        Kind::Symlink => Ok(Some(blank(LINK_MODE, None, Some(read_link_text(&full)?)))),
        Kind::File => Ok(Some(blank(
            file_mode(&info),
            Some(hash_file(&full, None)?),
            None,
        ))),
        _ => Ok(None),
    }
}

/// How `pull_paths` runs.
#[derive(Clone, Debug)]
pub struct PullOptions {
    pub exclude: Vec<String>,
    pub casefold: bool,
    pub base_paths: Vec<String>,
}

impl Default for PullOptions {
    fn default() -> Self {
        Self {
            exclude: Vec::new(),
            casefold: CASEFOLD_PATHS,
            base_paths: Vec::new(),
        }
    }
}

/// Make the given paths of `root` match a manifest, deletes included. Return the paths that changed.
///
/// A file under the paths that a capture skips stays: secrets, default excludes, and the exclude globs. The pull
/// writes only under `root` and refuses a symlinked or junction parent. `base_paths`, the paths of the base of a
/// workspace, keeps each default-excluded directory that holds one of them, as capture does, so a pull deletes a base
/// file that the producer removed there and replaces one that it changed. With `casefold`, the paths, the files
/// present, and the manifest paths compare in lower case, as the claims do on a file system that ignores case. A
/// present file whose folded path is in the manifest is never deleted, and the pull writes each file with the spelling
/// of the manifest.
pub fn pull_paths(
    store: &Path,
    root: &Path,
    manifest_sha: &str,
    paths: &[String],
    options: &PullOptions,
) -> Result<Vec<String>> {
    let root = resolve_path(root);
    let target = load_manifest(store, manifest_sha)?;
    let fold = Fold(options.casefold);
    let mut sorted_paths: Vec<&String> = paths.iter().collect();
    sorted_paths.sort();
    let mut spelled: BTreeMap<String, String> = BTreeMap::new();
    for item in sorted_paths {
        let key = safe_relative(item)?.trim_end_matches('/').to_owned();
        spelled.entry(fold.apply(&key)).or_insert(key);
    }
    let mut keys: Vec<String> = spelled.into_values().collect();
    keys.sort();
    let linked: Vec<String> = keys
        .iter()
        .filter(|key| link_parent(&root, key, None).is_some())
        .cloned()
        .collect();
    if !linked.is_empty() {
        return Err(CheckpointError::conflict(
            linked,
            "A parent directory is a symlink or a junction",
        ));
    }
    let kept_dirs: HashSet<String> = kept_excluded_dirs(&options.base_paths)
        .iter()
        .map(|path| fold.apply(path))
        .collect();
    let present_files = present(&root, &keys, &options.exclude, &kept_dirs, fold);
    let manifest_keys: HashSet<String> = target.keys().map(|path| fold.apply(path)).collect();
    let deletes: BTreeSet<String> = present_files
        .iter()
        .filter(|path| !manifest_keys.contains(&fold.apply(path)))
        .cloned()
        .collect();
    let deleted: HashSet<String> = deletes.iter().map(|path| fold.apply(path)).collect();
    let cover = cover_keys(Some(&keys), fold)?;
    let mut work: Vec<String> = Vec::new();
    for (path, entry) in &target {
        if covered(path, &cover, fold) && !same(current_entry(&root, path)?.as_ref(), Some(entry)) {
            work.push(path.clone());
        }
    }
    refuse_unstored(&target, &work)?;
    let unsafe_paths: Vec<String> = work
        .iter()
        .filter(|path| {
            link_parent(&root, path, None)
                .is_some_and(|parent| !deleted.contains(&fold.apply(&parent)))
        })
        .cloned()
        .collect();
    if !unsafe_paths.is_empty() {
        return Err(CheckpointError::conflict(
            unsafe_paths,
            "A parent directory is a symlink or a junction",
        ));
    }
    let current: HashSet<String> = present_files.iter().map(|path| fold.apply(path)).collect();
    let in_current = |key: &str| current.contains(key);
    // A path below a link that the pull deletes does not exist after the delete, so only the other paths can be blocked.
    let in_the_way: Vec<String> = work
        .iter()
        .filter(|path| {
            link_parent(&root, path, None).is_none()
                && blocked(&root, path, &in_current, &deleted, fold)
        })
        .cloned()
        .collect();
    if !in_the_way.is_empty() {
        return Err(CheckpointError::conflict(
            in_the_way,
            "Files outside the current capture are in the way",
        ));
    }
    for path in deletes.iter().rev() {
        unlink(&join(&root, path))?;
    }
    for path in &work {
        let full = join(&root, path);
        if full.is_dir() && !is_link(&full) {
            remove_empty_tree(&full)?;
        }
        write_entry(store, &root, path, &target[path])?;
    }
    let mut changed: BTreeSet<String> = deletes;
    changed.extend(work);
    Ok(changed.into_iter().collect())
}

/// Helpers that the tests of this module, of `runner::workspaces`, and of `board_handoffs` share.
#[cfg(test)]
pub(crate) mod fixtures {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use super::{Capture, CaptureOptions, CheckpointPolicy, capture};

    /// Skip the calling test, with a message, when Git is not on the PATH.
    macro_rules! require_git {
        () => {
            if !$crate::checkpoints::fixtures::git_available() {
                eprintln!("skipped: git is not on the PATH");
                return;
            }
        };
    }
    pub(crate) use require_git;

    pub(crate) fn git_available() -> bool {
        Command::new("git")
            .arg("--version")
            .output()
            .is_ok_and(|output| output.status.success())
    }

    /// Write the files below `root` and return it.
    pub(crate) fn tree(root: &Path, files: &[(&str, &[u8])]) -> PathBuf {
        std::fs::create_dir_all(root).unwrap();
        for (name, data) in files {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, data).unwrap();
        }
        root.to_path_buf()
    }

    pub(crate) fn policy() -> CheckpointPolicy {
        CheckpointPolicy::new(10_000_000, 1_000_000, Vec::new())
    }

    pub(crate) fn git(path: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(path)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    /// A Git repository `project` below `dir` with one committed `README.md`.
    pub(crate) fn repository(dir: &Path) -> PathBuf {
        let root = dir.join("project");
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-q"]);
        git(&root, &["config", "user.name", "Refract Tests"]);
        git(&root, &["config", "user.email", "refract@example.invalid"]);
        git(&root, &["config", "core.autocrlf", "false"]);
        std::fs::write(root.join("README.md"), "baseline\n").unwrap();
        git(&root, &["add", "README.md"]);
        git(&root, &["commit", "-q", "-m", "baseline"]);
        root
    }

    pub(crate) fn snap(root: &Path, store: &Path, policy: &CheckpointPolicy) -> Capture {
        capture(root, store, policy, &CaptureOptions::default()).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::{git, policy, repository, require_git, snap, tree};
    use super::*;

    fn paths(manifest: &Manifest) -> Vec<&str> {
        manifest.keys().map(String::as_str).collect()
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    fn conflict_paths(error: CheckpointError) -> Vec<String> {
        match error {
            CheckpointError::Conflict { paths, .. } => paths,
            other => panic!("expected a conflict, got {other}"),
        }
    }

    fn plain(dir: &Path) -> PathBuf {
        tree(
            &dir.join("plain"),
            &[
                ("src/app.py", b"print('a')\n"),
                ("README.md", b"line\r\nwith crlf\r\n"),
                (".env", b"SECRET=1\n"),
                ("keys/id_rsa", b"key\n"),
                ("node_modules/pkg/index.js", b"x\n"),
                ("build/out.bin", b"\x00\x01"),
                ("docs/skip.log", b"log\n"),
            ],
        )
    }

    // The file set of Python

    const FIXTURE: &[(&str, &str)] = &[
        ("README.md", "readme\n"),
        ("src/app.py", "print('a')\n"),
        ("src/util/helpers.py", "x = 1\n"),
        ("docs/guide.md", "guide\n"),
        ("docs/na\u{ef}ve.txt", "unicode name\n"),
        ("docs/generated/api.md", "gen\n"),
        ("tmp/cache/blob", "c\n"),
        ("debug.log", "log\n"),
        ("src/trace.log", "trace\n"),
        ("x.tmp", "tmp\n"),
        ("keys.txt", "kept\n"),
        ("keyring.md", "kept\n"),
        ("my.key.txt", "kept\n"),
        (".env", "S=1\n"),
        (".env.local", "S=2\n"),
        ("sub/.env", "S=3\n"),
        ("a.pem", "pem\n"),
        ("KEY.PEM", "PEM\n"),
        ("server.key", "key\n"),
        ("id_rsa", "rsa\n"),
        ("id_rsa.pub", "rsa pub\n"),
        ("Id_Rsa.bak", "bak\n"),
        ("id_ed25519", "ed\n"),
        ("id_ed25519.pub", "ed pub\n"),
        ("c.p12", "p12\n"),
        ("d.pfx", "pfx\n"),
        (".npmrc", "npm\n"),
        (".pypirc", "pypi\n"),
        (".netrc", "net\n"),
        ("deploy/.npmrc", "npm2\n"),
        (".hg/store", "hg\n"),
        (".svn/entries", "svn\n"),
        ("node_modules/pkg/index.js", "js\n"),
        ("src/node_modules/x.js", "x\n"),
        (".venv/bin/python", "py\n"),
        ("venv/bin/python", "py\n"),
        ("__pycache__/m.pyc", "pyc\n"),
        ("src/__pycache__/a.pyc", "pyc\n"),
        (".pytest_cache/v", "v\n"),
        (".mypy_cache/m", "m\n"),
        (".ruff_cache/r", "r\n"),
        (".tox/t", "t\n"),
        ("dist/out.js", "out\n"),
        ("build/out.bin", "bin\n"),
        ("src/build/gen.py", "gen\n"),
        ("target/debug/x", "x\n"),
        (".next/n", "n\n"),
        (".turbo/t", "t\n"),
        (".refract/state.json", "{}\n"),
        (".gitignore", "ignored/\n*.pyc\n"),
        ("ignored/x.txt", "ignored\n"),
        ("mod.pyc", "pyc\n"),
    ];
    const GIT_TRACKED: &[&str] = &[
        "README.md",
        "src/app.py",
        ".gitignore",
        ".env",
        "build/out.bin",
        "src/node_modules/x.js",
        "id_rsa",
        "debug.log",
    ];

    fn python_fixture(root: &Path, plain_only: bool) {
        for (name, data) in FIXTURE {
            tree(root, &[(name, data.as_bytes())]);
        }
        if plain_only {
            tree(root, &[(".git/HEAD", b"not a repository\n")]);
        }
    }

    fn fixture_policy() -> CheckpointPolicy {
        CheckpointPolicy::new(
            10_000_000,
            1_000_000,
            strings(&["*.log", "docs/generated/", "tmp/cache/", "*.tmp"]),
        )
    }

    // Expected values: the Python server captured the same layout (git add -f of GIT_TRACKED for the Git case) with
    // the same policy, run once with "cd server && uv run python -I -c ...".
    const PLAIN_PATHS: &[&str] = &[
        ".gitignore",
        "README.md",
        "docs/guide.md",
        "docs/na\u{ef}ve.txt",
        "ignored/x.txt",
        "keyring.md",
        "keys.txt",
        "mod.pyc",
        "my.key.txt",
        "src/app.py",
        "src/util/helpers.py",
    ];
    const GIT_PATHS: &[&str] = &[
        ".gitignore",
        ".hg/store",
        ".mypy_cache/m",
        ".next/n",
        ".pytest_cache/v",
        ".refract/state.json",
        ".ruff_cache/r",
        ".svn/entries",
        ".tox/t",
        ".turbo/t",
        ".venv/bin/python",
        "README.md",
        "build/out.bin",
        "dist/out.js",
        "docs/guide.md",
        "docs/na\u{ef}ve.txt",
        "keyring.md",
        "keys.txt",
        "my.key.txt",
        "node_modules/pkg/index.js",
        "src/app.py",
        "src/build/gen.py",
        "src/node_modules/x.js",
        "src/util/helpers.py",
        "target/debug/x",
        "venv/bin/python",
    ];

    #[test]
    fn a_capture_outside_git_lists_the_file_set_of_python() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("plain");
        python_fixture(&root, true);
        let store = dir.path().join("store");
        let result = snap(&root, &store, &fixture_policy());
        let manifest = load_manifest(&store, &result.manifest_sha).unwrap();
        assert_eq!(paths(&manifest), PLAIN_PATHS);
        assert_eq!((result.files, result.bytes, result.excluded), (11, 85, 42));
        assert_eq!(
            result.manifest_sha,
            "9e579707cae534cd6312596c06e6b1ea048728d2fedc2fca05e3989f120f9303"
        );
    }

    #[test]
    fn a_capture_in_git_lists_the_file_set_of_python() {
        require_git!();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("git");
        python_fixture(&root, false);
        git(&root, &["init", "-q"]);
        let mut add = vec!["add", "-f"];
        add.extend(GIT_TRACKED);
        git(&root, &add);
        let store = dir.path().join("store");
        let result = snap(&root, &store, &fixture_policy());
        let manifest = load_manifest(&store, &result.manifest_sha).unwrap();
        assert_eq!(paths(&manifest), GIT_PATHS);
        assert_eq!((result.files, result.bytes, result.excluded), (26, 120, 22));
        assert_eq!(
            result.manifest_sha,
            "c35f5d4a863cf1b75701f07118b38ac1ed19d4ca2dac4ac7ae936aeec5d99cea"
        );
    }

    // Patterns and the patch text, against the output of Python

    #[test]
    fn fnmatch_agrees_with_python() {
        let cases: &[(&str, &str, bool)] = &[
            ("abc", "a*c", true),
            ("abc", "a?c", true),
            ("a/b", "a*b", true),
            ("a/b", "a?b", true),
            ("abc", "[a-c]bc", true),
            ("dbc", "[a-c]bc", false),
            ("dbc", "[!a-c]bc", true),
            ("^bc", "[^a]bc", true),
            ("abc", "[^a]bc", true),
            ("]", "[]]", true),
            ("a", "[]a]", true),
            ("[", "[", true),
            ("[a", "[a", true),
            ("a-", "[a-]", false),
            ("-", "[-a]", true),
            ("b", "[a-]", false),
            ("-b", "[!-]b", false),
            ("zb", "[!-]b", true),
            ("z", "[z-a]", false),
            ("", "[]", false),
            ("x", "[!]", false),
            ("!", "[!]", false),
            ("A", "[a-z]", false),
            ("a\nb", "a*b", true),
            (".env.local", ".env.*", true),
            (".env", ".env.*", false),
            ("id_rsa.pub", "id_rsa*", true),
            ("x.y", "*.[yz]", true),
            ("a-b", "a[-]b", true),
            ("a", "[a-a]", true),
            ("b", "[a-ac-c]", false),
            ("c", "[a-ac-c]", true),
            ("d", "[a-ac-c]", false),
            ("~", "[&~|]", true),
            ("\\", "[\\]", true),
            ("a\\", "a[\\]", true),
            ("ab", "a*?b", false),
            ("ab", "a**b", true),
            ("abc", "*b*", true),
            ("", "*", true),
            ("", "?", false),
            ("b", "[b-b-z]", true),
            ("m", "[a-c-z]", false),
            ("-", "[a-c-z]", true),
            ("z", "[a-c-z]", true),
            ("q", "[!a-c-z]", true),
            ("\u{e9}", "?", true),
            ("keyring.md", "*.key", false),
            ("my.key", "*.key", true),
        ];
        for (name, pattern, expected) in cases {
            assert_eq!(
                fnmatch(name, pattern),
                *expected,
                "{name:?} against {pattern:?}"
            );
        }
    }

    #[test]
    fn safe_relative_normalizes_and_refuses_unsafe_paths() {
        assert_eq!(safe_relative("a\\b//./c/").unwrap(), "a/b/c");
        for unsafe_path in [
            "",
            ".",
            "../x",
            "/abs",
            "a/../b",
            "C:/x",
            "src/../../outside",
            "\\abs",
        ] {
            let error = safe_relative(unsafe_path).unwrap_err();
            assert!(
                matches!(error, CheckpointError::Value(_)),
                "{unsafe_path:?}"
            );
            assert!(error.to_string().starts_with("unsafe checkpoint path "));
        }
        assert_eq!(safe_relative("a/b:c").unwrap(), "a/b:c");
    }

    #[test]
    fn exclude_globs_follow_the_python_rules() {
        let globs = |items: &[&str]| strings(items);
        assert!(matches_exclude("docs/x.log", &globs(&["*.log"])));
        assert!(matches_exclude("a/gen/b.js", &globs(&["gen/"])));
        assert!(!matches_exclude("gen", &globs(&["gen/"])));
        assert!(matches_exclude("a/b/c.js", &globs(&["a/b/"])));
        assert!(!matches_exclude("x/a/b/c.js", &globs(&["a/b/"])));
        assert!(matches_exclude("pkg/min.js", &globs(&["min.js"])));
        assert!(!matches_exclude("pkg/min.js", &globs(&["pkg/min"])));
        assert!(matches_exclude("a/old.py", &globs(&[" ./a/old* "])));
        assert!(is_secret("sub/.ENV.local"));
        assert!(!is_secret("keyring.md"));
    }

    fn lines_of(count: usize, format: impl Fn(usize) -> String) -> Vec<String> {
        (0..count).map(format).collect()
    }

    fn patch_of(before: &[String], after: &[String]) -> String {
        unified_diff(before, after, "a/x", "b/x")
            .into_iter()
            .map(|line| {
                if line.ends_with('\n') {
                    line
                } else {
                    line + "\n\\ No newline at end of file\n"
                }
            })
            .collect()
    }

    #[test]
    fn the_unified_diff_matches_python_difflib() {
        let numbered = |index: usize| format!("line {index}\n");
        let mut after = lines_of(20, numbered);
        after[3] = "changed 3\n".to_owned();
        after.splice(4..4, ["new a\n".to_owned(), "new b\n".to_owned()]);
        after.remove(15);
        assert_eq!(
            patch_of(&lines_of(20, numbered), &after),
            r#"--- a/x
+++ b/x
@@ -1,7 +1,9 @@
 line 0
 line 1
 line 2
-line 3
+changed 3
+new a
+new b
 line 4
 line 5
 line 6
@@ -11,7 +13,6 @@
 line 10
 line 11
 line 12
-line 13
 line 14
 line 15
 line 16
"#
        );
        assert_eq!(
            patch_of(
                &strings(&["one\n", "two\n", "three"]),
                &strings(&["one\n", "two\n", "three\n", "four"])
            ),
            r#"--- a/x
+++ b/x
@@ -1,3 +1,4 @@
 one
 two
-three
\ No newline at end of file
+three
+four
\ No newline at end of file
"#
        );
        assert_eq!(
            patch_of(&strings(&["x\r\n", "y\r\n"]), &strings(&["x\r\n", "z\r\n"])),
            "--- a/x\n+++ b/x\n@@ -1,2 +1,2 @@\n x\r\n-y\r\n+z\r\n"
        );
        let rows = |index: usize| format!("row {}\n", index % 7);
        let mut edited = lines_of(260, rows);
        edited[100] = "edited\n".to_owned();
        edited.insert(101, "added\n".to_owned());
        edited.remove(200);
        edited.insert(0, "first\n".to_owned());
        assert_eq!(
            patch_of(&lines_of(260, rows), &edited),
            r#"--- a/x
+++ b/x
@@ -1,260 +1,261 @@
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
-row 1
-row 2
-row 3
-row 4
-row 5
-row 6
-row 0
+first
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+edited
+added
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
+row 1
+row 2
+row 3
+row 4
+row 5
+row 6
+row 0
"#
        );
        let mut same_before = vec!["same\n".to_owned(); 50];
        same_before.push("tail\n".to_owned());
        let mut same_after = vec!["same\n".to_owned(); 49];
        same_after.extend(strings(&["other\n", "tail\n"]));
        assert_eq!(
            patch_of(&same_before, &same_after),
            r#"--- a/x
+++ b/x
@@ -47,5 +47,5 @@
 same
 same
 same
-same
+other
 tail
"#
        );
        assert_eq!(
            patch_of(&[], &strings(&["only\n", "new\n"])),
            r#"--- a/x
+++ b/x
@@ -0,0 +1,2 @@
+only
+new
"#
        );
        assert_eq!(
            patch_of(&strings(&["gone\n"]), &[]),
            r#"--- a/x
+++ b/x
@@ -1 +0,0 @@
-gone
"#
        );
        let mut far = lines_of(40, numbered);
        let far_before = far.clone();
        far[2] = "A\n".to_owned();
        far[37] = "B\n".to_owned();
        assert_eq!(
            patch_of(&far_before, &far),
            r#"--- a/x
+++ b/x
@@ -1,6 +1,6 @@
 line 0
 line 1
-line 2
+A
 line 3
 line 4
 line 5
@@ -35,6 +35,6 @@
 line 34
 line 35
 line 36
-line 37
+B
 line 38
 line 39
"#
        );
        assert_eq!(patch_of(&far_before, &far_before), "");
    }

    #[test]
    fn splitlines_keeps_the_python_line_boundaries() {
        assert_eq!(
            split_lines_keepends("a\r\nb\rc\nd\u{c}e\u{2028}f"),
            strings(&["a\r\n", "b\r", "c\n", "d\u{c}", "e\u{2028}", "f"])
        );
        assert!(split_lines_keepends("").is_empty());
    }

    #[test]
    fn the_manifest_text_matches_json_dumps_with_ascii_escapes() {
        let entry = Entry {
            path: "docs/na\u{ef}ve \u{1f600}\"\\.txt".to_owned(),
            mode: 0o644,
            size: 3,
            sha256: Some("ab".repeat(32)),
            link: None,
            stored: Some(false),
        };
        let link = Entry {
            path: "l".to_owned(),
            mode: LINK_MODE,
            size: 0,
            sha256: None,
            link: Some("t\u{7f}\n".to_owned()),
            stored: None,
        };
        assert_eq!(
            manifest_json(&[&entry, &link]),
            r#"{"entries":[{"mode":420,"path":"docs/na\u00efve \ud83d\ude00\"\\.txt","sha256":"abababababababababababababababababababababababababababababababab","size":3,"stored":false},{"link":"t\u007f\n","mode":40960,"path":"l","size":0}],"version":1}"#
        );
    }

    // Capture

    #[test]
    fn a_capture_outside_git_applies_default_secret_and_user_excludes() {
        let dir = tempfile::tempdir().unwrap();
        let root = plain(dir.path());
        let store = dir.path().join("store");
        let limits = CheckpointPolicy::new(10_000, 1_000, strings(&["*.log"]));
        let result = snap(&root, &store, &limits);
        let entries = load_manifest(&store, &result.manifest_sha).unwrap();
        assert_eq!(paths(&entries), ["README.md", "src/app.py"]);
        assert_eq!(result.files, 2);
        assert_eq!(
            result.bytes,
            (b"print('a')\n".len() + b"line\r\nwith crlf\r\n".len()) as u64
        );
        assert_eq!(result.excluded, 5);
        let readme = entries["README.md"].sha256.as_deref().unwrap();
        let stored = store.join("objects").join(&readme[..2]).join(readme);
        assert_eq!(std::fs::read(stored).unwrap(), b"line\r\nwith crlf\r\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&store).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
    }

    #[test]
    fn a_capture_in_git_lists_tracked_and_untracked_files_and_still_drops_secrets() {
        require_git!();
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        tree(
            &root,
            &[
                (".gitignore", b"ignored/\n"),
                ("ignored/x.txt", b"x"),
                ("new.txt", b"n"),
                (".env", b"S=1"),
                ("build/kept.txt", b"k"),
            ],
        );
        git(&root, &["add", "-f", ".env"]);
        let store = dir.path().join("store");
        let result = snap(&root, &store, &policy());
        let entries = load_manifest(&store, &result.manifest_sha).unwrap();
        assert_eq!(
            paths(&entries),
            [".gitignore", "README.md", "build/kept.txt", "new.txt"]
        );
        assert_eq!(result.excluded, 1);
    }

    #[test]
    fn a_capture_is_stable_and_reuses_the_stat_cache() {
        let dir = tempfile::tempdir().unwrap();
        let root = plain(dir.path());
        let store = dir.path().join("store");
        let first = snap(&root, &store, &policy());
        assert_eq!(snap(&root, &store, &policy()), first);
        // Change the content, and keep the size and the modification time. Only a hash from the cache is stale.
        let app = root.join("src/app.py");
        let kept = std::fs::metadata(&app).unwrap().modified().unwrap();
        std::fs::write(&app, b"print('b')\n").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&app)
            .unwrap()
            .set_modified(kept)
            .unwrap();
        assert_eq!(
            snap(&root, &store, &policy()),
            first,
            "the stat cache decides"
        );
        let fresh = capture(
            &root,
            &store,
            &policy(),
            &CaptureOptions {
                use_cache: false,
                ..CaptureOptions::default()
            },
        )
        .unwrap();
        assert_ne!(
            fresh.manifest_sha, first.manifest_sha,
            "without the cache the file is hashed again"
        );
    }

    #[test]
    fn a_capture_above_max_bytes_names_the_largest_directories() {
        let dir = tempfile::tempdir().unwrap();
        let root = plain(dir.path());
        let limits = CheckpointPolicy::new(5, 1_000, Vec::new());
        let error = capture(
            &root,
            &dir.path().join("store"),
            &limits,
            &CaptureOptions::default(),
        )
        .unwrap_err();
        match error {
            CheckpointError::TooLarge {
                total,
                limit,
                largest,
            } => {
                assert_eq!((total, limit), (32, 5));
                assert_eq!(
                    largest[..2],
                    [("README.md".to_owned(), 17), ("src/".to_owned(), 11)]
                );
            }
            other => panic!("expected TooLarge, got {other}"),
        }
    }

    #[test]
    fn a_large_file_is_hashed_not_stored_and_cannot_be_restored() {
        let dir = tempfile::tempdir().unwrap();
        let root = plain(dir.path());
        let store = dir.path().join("store");
        let limits = CheckpointPolicy::new(10_000, 12, Vec::new());
        let base = snap(&root, &store, &limits);
        let entry = load_manifest(&store, &base.manifest_sha).unwrap()["README.md"].clone();
        assert_eq!(entry.stored, Some(false));
        let sha = entry.sha256.unwrap();
        assert!(!store.join("objects").join(&sha[..2]).join(&sha).exists());
        std::fs::write(root.join("README.md"), b"changed").unwrap();
        let changed = snap(&root, &store, &limits);
        let error = restore(
            &root,
            &store,
            &limits,
            &base.manifest_sha,
            &changed.manifest_sha,
            None,
        )
        .unwrap_err();
        assert_eq!(conflict_paths(error), ["README.md"]);
        assert_eq!(std::fs::read(root.join("README.md")).unwrap(), b"changed");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_is_stored_as_target_text_and_the_exec_bit_is_kept() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = plain(dir.path());
        std::os::unix::fs::symlink("src/app.py", root.join("link")).unwrap();
        std::fs::set_permissions(
            root.join("src/app.py"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let store = dir.path().join("store");
        let entries = load_manifest(&store, &snap(&root, &store, &policy()).manifest_sha).unwrap();
        assert_eq!(entries["link"].link.as_deref(), Some("src/app.py"));
        assert_eq!(entries["link"].mode, 0o120000);
        assert_eq!(entries["src/app.py"].mode, 0o755);
    }

    #[test]
    fn a_capture_refuses_a_cache_name_that_is_not_a_file_name() {
        let dir = tempfile::tempdir().unwrap();
        let root = tree(&dir.path().join("root"), &[("a.txt", b"a")]);
        for name in ["", "..", "../x.json", "sub/x.json", "sub\\x.json"] {
            let options = CaptureOptions {
                cache_name: name.to_owned(),
                ..CaptureOptions::default()
            };
            let error = capture(&root, &dir.path().join("store"), &policy(), &options).unwrap_err();
            assert!(
                matches!(&error, CheckpointError::Value(text) if text.contains("stat cache name")),
                "{name:?}"
            );
        }
        assert!(!dir.path().join("x.json").exists());
    }

    #[test]
    fn a_capture_skips_a_store_inside_the_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = plain(dir.path());
        let store = root.join("cache-store");
        let entries = load_manifest(&store, &snap(&root, &store, &policy()).manifest_sha).unwrap();
        assert!(!entries.keys().any(|path| path.starts_with("cache-store")));
    }

    const MTIME: std::time::Duration = std::time::Duration::from_secs(1_700_000_000);

    fn same_mtime(root: &Path) {
        fn visit(path: &Path) {
            for entry in std::fs::read_dir(path).unwrap().flatten() {
                let full = entry.path();
                if full.is_dir() {
                    visit(&full);
                } else {
                    let file = std::fs::File::options().write(true).open(&full).unwrap();
                    file.set_modified(UNIX_EPOCH + MTIME).unwrap();
                }
            }
        }
        visit(root);
    }

    fn sha_of(data: &[u8]) -> String {
        hex(&Sha256::digest(data))
    }

    #[test]
    fn roots_with_equal_path_size_and_mtime_keep_their_own_hashes() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let first = tree(&dir.path().join("first"), &[("data.txt", b"aaaa")]);
        let second = tree(&dir.path().join("second"), &[("data.txt", b"bbbb")]);
        same_mtime(&first);
        same_mtime(&second);
        let named = |name: &str| CaptureOptions {
            cache_name: name.to_owned(),
            ..CaptureOptions::default()
        };
        let one = capture(&first, &store, &policy(), &named("stat-cache-first.json")).unwrap();
        let two = capture(&second, &store, &policy(), &named("stat-cache-second.json")).unwrap();
        let sha = |capture: &Capture| {
            load_manifest(&store, &capture.manifest_sha).unwrap()["data.txt"]
                .sha256
                .clone()
        };
        assert_eq!(sha(&one), Some(sha_of(b"aaaa")));
        assert_eq!(sha(&two), Some(sha_of(b"bbbb")));
    }

    #[test]
    fn a_capture_writes_the_named_cache_and_leaves_the_default_cache_alone() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let root = tree(&dir.path().join("root"), &[("a.txt", b"a")]);
        let options = CaptureOptions {
            cache_name: "stat-cache-one.json".to_owned(),
            ..CaptureOptions::default()
        };
        capture(&root, &store, &policy(), &options).unwrap();
        assert!(store.join("stat-cache-one.json").is_file());
        assert!(!store.join("stat-cache.json").exists());
        snap(&root, &store, &policy());
        assert!(store.join("stat-cache.json").is_file());
    }

    #[test]
    fn concurrent_captures_of_two_roots_match_each_root() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let mut roots = Vec::new();
        for (name, fill) in [("one", b'1'), ("two", b'2')] {
            let root = dir.path().join(name);
            for index in 0..30 {
                tree(&root, &[(&format!("pkg/file{index}.txt"), &[fill; 8])]);
            }
            same_mtime(&root);
            roots.push((name, root));
        }
        let expected: Vec<String> = roots
            .iter()
            .map(|(name, root)| {
                let options = CaptureOptions {
                    use_cache: false,
                    ..CaptureOptions::default()
                };
                capture(
                    root,
                    &dir.path().join(format!("fresh-{name}")),
                    &policy(),
                    &options,
                )
                .unwrap()
                .manifest_sha
            })
            .collect();
        assert_ne!(expected[0], expected[1]);
        for _round in 0..3 {
            let barrier = std::sync::Barrier::new(2);
            let actual: Vec<String> = std::thread::scope(|scope| {
                let handles: Vec<_> = roots
                    .iter()
                    .map(|(name, root)| {
                        let (barrier, store) = (&barrier, &store);
                        scope.spawn(move || {
                            barrier.wait();
                            let options = CaptureOptions {
                                cache_name: format!("stat-cache-{name}.json"),
                                ..CaptureOptions::default()
                            };
                            capture(root, store, &policy(), &options)
                                .unwrap()
                                .manifest_sha
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|handle| handle.join().unwrap())
                    .collect()
            });
            assert_eq!(actual, expected);
        }
    }

    // Diff

    #[test]
    fn a_diff_reports_added_modified_deleted_binary_and_filters() {
        let dir = tempfile::tempdir().unwrap();
        let root = plain(dir.path());
        let store = dir.path().join("store");
        let base = snap(&root, &store, &policy());
        std::fs::write(root.join("src/app.py"), b"print('b')\n").unwrap();
        std::fs::write(root.join("src/new.py"), b"x = 1\n").unwrap();
        std::fs::remove_file(root.join("README.md")).unwrap();
        std::fs::write(root.join("data.bin"), b"\x00\x02").unwrap();
        let target = snap(&root, &store, &policy());
        let result = diff(
            &store,
            &base.manifest_sha,
            &target.manifest_sha,
            None,
            &[],
            false,
        )
        .unwrap();
        let summary: Vec<_> = result
            .changed
            .iter()
            .map(|item| (item.path.as_str(), item.status.as_str(), item.binary))
            .collect();
        assert_eq!(
            summary,
            [
                ("README.md", "deleted", false),
                ("data.bin", "added", true),
                ("src/app.py", "modified", false),
                ("src/new.py", "added", false),
            ]
        );
        assert!(
            result
                .patch
                .contains("--- a/src/app.py\n+++ b/src/app.py\n")
        );
        assert!(result.patch.contains("-print('a')\n+print('b')\n"));
        assert!(result.patch.contains("+++ /dev/null"));
        assert!(
            result
                .patch
                .contains("Binary files a/data.bin and b/data.bin differ\n")
        );
        let only_src = diff(
            &store,
            &base.manifest_sha,
            &target.manifest_sha,
            Some(&strings(&["src"])),
            &[],
            false,
        )
        .unwrap();
        let names: Vec<_> = only_src
            .changed
            .iter()
            .map(|item| item.path.as_str())
            .collect();
        assert_eq!(names, ["src/app.py", "src/new.py"]);
    }

    #[test]
    fn a_diff_with_casefold_selects_a_path_in_another_case_and_without_it_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let root = plain(dir.path());
        let store = dir.path().join("store");
        let base = snap(&root, &store, &policy());
        std::fs::write(root.join("src/app.py"), b"print('b')\n").unwrap();
        std::fs::write(root.join("README.md"), b"changed\n").unwrap();
        let target = snap(&root, &store, &policy());
        let run = |filter: &str, casefold: bool| {
            diff(
                &store,
                &base.manifest_sha,
                &target.manifest_sha,
                Some(&strings(&[filter])),
                &[],
                casefold,
            )
            .unwrap()
        };
        assert!(run("SRC", false).changed.is_empty());
        let folded = run("SRC", true);
        let named: Vec<_> = folded
            .changed
            .iter()
            .map(|item| (item.path.as_str(), item.status.as_str()))
            .collect();
        assert_eq!(named, [("src/app.py", "modified")]);
        assert!(folded.patch.contains("+print('b')") && !folded.patch.contains("changed"));
        let exact = run("src", true);
        assert_eq!(exact.changed.len(), 1);
    }

    #[test]
    fn patch_exclude_keeps_the_path_in_changed_and_writes_one_marker_line() {
        let dir = tempfile::tempdir().unwrap();
        let root = plain(dir.path());
        let store = dir.path().join("store");
        tree(
            &root,
            &[
                ("gen/old.js", b"old generated\n"),
                ("gen/gone.js", b"gone generated\n"),
                ("pkg/min.js", b"keep\n"),
            ],
        );
        let base = snap(&root, &store, &policy());
        std::fs::write(root.join("src/app.py"), b"print('b')\n").unwrap();
        std::fs::write(root.join("gen/old.js"), b"new generated\n").unwrap();
        std::fs::remove_file(root.join("gen/gone.js")).unwrap();
        tree(
            &root,
            &[
                ("gen/sub/new.js", b"added generated\n"),
                ("gen/blob.bin", b"\x00\x01"),
                ("pkg/min.js", b"changed\n"),
            ],
        );
        let target = snap(&root, &store, &policy());
        let plain_result = diff(
            &store,
            &base.manifest_sha,
            &target.manifest_sha,
            None,
            &[],
            false,
        )
        .unwrap();
        let result = diff(
            &store,
            &base.manifest_sha,
            &target.manifest_sha,
            None,
            &strings(&["gen/", "min.js"]),
            false,
        )
        .unwrap();
        let shape = |changed: &[ChangedPath]| -> Vec<(String, ChangeStatus, bool)> {
            changed
                .iter()
                .map(|item| (item.path.clone(), item.status, item.binary))
                .collect()
        };
        assert_eq!(shape(&result.changed), shape(&plain_result.changed));
        let flags: BTreeMap<&str, bool> = result
            .changed
            .iter()
            .map(|item| (item.path.as_str(), item.patch_excluded))
            .collect();
        assert_eq!(
            flags,
            BTreeMap::from([
                ("gen/blob.bin", true),
                ("gen/gone.js", true),
                ("gen/old.js", true),
                ("gen/sub/new.js", true),
                ("pkg/min.js", true),
                ("src/app.py", false),
            ])
        );
        assert!(plain_result.changed.iter().all(|item| !item.patch_excluded));
        for path in [
            "gen/blob.bin",
            "gen/gone.js",
            "gen/old.js",
            "gen/sub/new.js",
            "pkg/min.js",
        ] {
            assert!(
                result
                    .patch
                    .contains(&format!("Generated file a/{path} and b/{path} differ\n"))
            );
            assert!(
                !result.patch.contains(&format!("--- a/{path}"))
                    && !result.patch.contains(&format!("+++ b/{path}"))
            );
        }
        assert!(!result.patch.contains("Binary files"));
        for text in ["generated", "changed", "keep"] {
            assert!(!result.patch.contains(text), "{text}");
        }
        assert!(result.patch.contains("-print('a')\n+print('b')\n"));
        assert_eq!(result.patch.matches("Generated file ").count(), 5);
    }

    #[test]
    fn patch_exclude_applies_after_the_path_filter() {
        let dir = tempfile::tempdir().unwrap();
        let root = plain(dir.path());
        let store = dir.path().join("store");
        let base = snap(&root, &store, &policy());
        tree(&root, &[("gen/a.js", b"one\n"), ("src/new.py", b"x = 1\n")]);
        let target = snap(&root, &store, &policy());
        let result = diff(
            &store,
            &base.manifest_sha,
            &target.manifest_sha,
            Some(&strings(&["gen"])),
            &strings(&["gen/"]),
            false,
        )
        .unwrap();
        let named: Vec<_> = result
            .changed
            .iter()
            .map(|item| (item.path.as_str(), item.patch_excluded))
            .collect();
        assert_eq!(named, [("gen/a.js", true)]);
        assert_eq!(
            result.patch,
            "Generated file a/gen/a.js and b/gen/a.js differ\n"
        );
    }

    #[test]
    fn a_mode_change_is_one_line_and_a_missing_object_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let blob = write_object_bytes(&store, b"same\n").unwrap();
        let manifest = |mode: u32| {
            let entry = Entry {
                path: "run.sh".to_owned(),
                mode,
                size: 5,
                sha256: Some(blob.clone()),
                link: None,
                stored: None,
            };
            write_object_bytes(&store, manifest_json(&[&entry]).as_bytes()).unwrap()
        };
        let (plain_mode, exec_mode) = (manifest(0o644), manifest(0o755));
        let result = diff(&store, &plain_mode, &exec_mode, None, &[], false).unwrap();
        assert_eq!(result.patch, "mode change 644 => 755 run.sh\n");
        let error = diff(&store, &"0".repeat(64), &exec_mode, None, &[], false).unwrap_err();
        assert!(matches!(error, CheckpointError::Missing(_)));
    }

    // Restore

    #[test]
    fn a_restore_rewrites_and_deletes_selected_paths_and_records_the_state_before() {
        let dir = tempfile::tempdir().unwrap();
        let root = plain(dir.path());
        let store = dir.path().join("store");
        let base = snap(&root, &store, &policy());
        std::fs::write(root.join("src/app.py"), b"changed\n").unwrap();
        std::fs::write(root.join("src/extra.py"), b"extra\n").unwrap();
        std::fs::write(root.join("README.md"), b"keep me\n").unwrap();
        let current = snap(&root, &store, &policy());
        let (before, written) = restore(
            &root,
            &store,
            &policy(),
            &base.manifest_sha,
            &current.manifest_sha,
            Some(&strings(&["src"])),
        )
        .unwrap();
        assert_eq!(written, ["src/app.py", "src/extra.py"]);
        assert_eq!(before.manifest_sha, current.manifest_sha);
        assert_eq!(
            std::fs::read(root.join("src/app.py")).unwrap(),
            b"print('a')\n"
        );
        assert!(!root.join("src/extra.py").exists());
        assert_eq!(std::fs::read(root.join("README.md")).unwrap(), b"keep me\n");
        let leftovers = std::fs::read_dir(root.join("src"))
            .unwrap()
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".refract-restore-")
            });
        assert_eq!(leftovers.count(), 0);
    }

    #[test]
    fn a_restore_refuses_when_a_path_changed_since_expected() {
        let dir = tempfile::tempdir().unwrap();
        let root = plain(dir.path());
        let store = dir.path().join("store");
        let base = snap(&root, &store, &policy());
        std::fs::write(root.join("src/app.py"), b"one\n").unwrap();
        let expected = snap(&root, &store, &policy());
        std::fs::write(root.join("src/app.py"), b"two\n").unwrap();
        let error = restore(
            &root,
            &store,
            &policy(),
            &base.manifest_sha,
            &expected.manifest_sha,
            None,
        )
        .unwrap_err();
        assert_eq!(conflict_paths(error), ["src/app.py"]);
        assert_eq!(std::fs::read(root.join("src/app.py")).unwrap(), b"two\n");
    }

    #[cfg(unix)]
    #[test]
    fn a_restore_refuses_to_write_through_a_symlinked_parent_unless_it_deletes_the_link() {
        let dir = tempfile::tempdir().unwrap();
        let root = plain(dir.path());
        let store = dir.path().join("store");
        let outside = dir.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        let base = snap(&root, &store, &policy());
        std::fs::remove_file(root.join("src/app.py")).unwrap();
        std::fs::remove_dir(root.join("src")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("src")).unwrap();
        let current = snap(&root, &store, &policy());
        let only = strings(&["src/app.py"]);
        let error = restore(
            &root,
            &store,
            &policy(),
            &base.manifest_sha,
            &current.manifest_sha,
            Some(&only),
        )
        .unwrap_err();
        assert_eq!(conflict_paths(error), ["src/app.py"]);
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
        let (_, written) = restore(
            &root,
            &store,
            &policy(),
            &base.manifest_sha,
            &current.manifest_sha,
            None,
        )
        .unwrap();
        assert_eq!(written, ["src", "src/app.py"]);
        assert!(!is_symlink(&root.join("src")));
        assert_eq!(
            std::fs::read(root.join("src/app.py")).unwrap(),
            b"print('a')\n"
        );
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
    }

    #[test]
    fn a_restore_refuses_to_overwrite_a_git_ignored_file() {
        require_git!();
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        let store = dir.path().join("store");
        std::fs::write(root.join("notes.txt"), b"checkpoint\n").unwrap();
        let base = snap(&root, &store, &policy());
        std::fs::remove_file(root.join("notes.txt")).unwrap();
        let expected = snap(&root, &store, &policy());
        std::fs::write(root.join(".git/info/exclude"), "notes.txt\n").unwrap();
        std::fs::write(root.join("notes.txt"), b"user data\n").unwrap();
        let error = restore(
            &root,
            &store,
            &policy(),
            &base.manifest_sha,
            &expected.manifest_sha,
            None,
        )
        .unwrap_err();
        assert_eq!(conflict_paths(error), ["notes.txt"]);
        assert_eq!(
            std::fs::read(root.join("notes.txt")).unwrap(),
            b"user data\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_capture_in_git_skips_tracked_files_under_a_symlinked_parent() {
        require_git!();
        let dir = tempfile::tempdir().unwrap();
        let root = repository(dir.path());
        tree(&root, &[("dir/file.txt", b"inside\n")]);
        git(&root, &["add", "dir/file.txt"]);
        let outside = tree(&dir.path().join("outside"), &[("file.txt", b"outside\n")]);
        std::fs::remove_file(root.join("dir/file.txt")).unwrap();
        std::fs::remove_dir(root.join("dir")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("dir")).unwrap();
        let store = dir.path().join("store");
        let entries = load_manifest(&store, &snap(&root, &store, &policy()).manifest_sha).unwrap();
        assert!(!entries.contains_key("dir/file.txt"));
        assert_eq!(
            entries["dir"].link.as_deref(),
            Some(outside.to_str().unwrap())
        );
        assert_eq!(object_files_holding(&store, b"outside\n"), 0);
    }

    #[cfg(unix)]
    fn object_files_holding(store: &Path, data: &[u8]) -> usize {
        fn visit(path: &Path, data: &[u8]) -> usize {
            std::fs::read_dir(path)
                .unwrap()
                .flatten()
                .map(|entry| {
                    let full = entry.path();
                    if full.is_dir() {
                        visit(&full, data)
                    } else {
                        usize::from(std::fs::read(&full).is_ok_and(|content| content == data))
                    }
                })
                .sum()
        }
        visit(&store.join("objects"), data)
    }

    #[test]
    fn a_restore_hashes_current_files_without_the_stat_cache() {
        let dir = tempfile::tempdir().unwrap();
        let root = plain(dir.path());
        let store = dir.path().join("store");
        let app = root.join("src/app.py");
        let base = snap(&root, &store, &policy());
        std::fs::write(&app, b"print('b')\n").unwrap();
        let expected = snap(&root, &store, &policy());
        let kept = std::fs::metadata(&app).unwrap().modified().unwrap();
        std::fs::write(&app, b"print('c')\n").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&app)
            .unwrap()
            .set_modified(kept)
            .unwrap();
        let error = restore(
            &root,
            &store,
            &policy(),
            &base.manifest_sha,
            &expected.manifest_sha,
            None,
        )
        .unwrap_err();
        assert_eq!(conflict_paths(error), ["src/app.py"]);
        assert_eq!(std::fs::read(&app).unwrap(), b"print('c')\n");
    }

    #[test]
    fn a_restore_replaces_a_directory_with_a_file_and_back() {
        let dir = tempfile::tempdir().unwrap();
        let root = plain(dir.path());
        let store = dir.path().join("store");
        let tree_sha = snap(&root, &store, &policy());
        std::fs::remove_file(root.join("src/app.py")).unwrap();
        std::fs::remove_dir(root.join("src")).unwrap();
        std::fs::write(root.join("src"), b"flat\n").unwrap();
        let flat = snap(&root, &store, &policy());
        let (_, written) = restore(
            &root,
            &store,
            &policy(),
            &tree_sha.manifest_sha,
            &flat.manifest_sha,
            None,
        )
        .unwrap();
        assert_eq!(written, ["src", "src/app.py"]);
        assert_eq!(
            std::fs::read(root.join("src/app.py")).unwrap(),
            b"print('a')\n"
        );
        let (_, written) = restore(
            &root,
            &store,
            &policy(),
            &flat.manifest_sha,
            &tree_sha.manifest_sha,
            None,
        )
        .unwrap();
        assert_eq!(written, ["src", "src/app.py"]);
        assert_eq!(std::fs::read(root.join("src")).unwrap(), b"flat\n");
    }

    #[test]
    fn a_restore_refuses_a_directory_swap_that_would_remove_an_excluded_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = plain(dir.path());
        let store = dir.path().join("store");
        let limits = CheckpointPolicy::new(10_000_000, 1_000_000, strings(&["*.log"]));
        std::fs::rename(root.join("src"), root.join("moved")).unwrap();
        std::fs::write(root.join("src"), b"flat\n").unwrap();
        let flat = snap(&root, &store, &limits);
        std::fs::remove_file(root.join("src")).unwrap();
        std::fs::rename(root.join("moved"), root.join("src")).unwrap();
        std::fs::write(root.join("src/debug.log"), b"user log\n").unwrap();
        let tree_sha = snap(&root, &store, &limits);
        let error = restore(
            &root,
            &store,
            &limits,
            &flat.manifest_sha,
            &tree_sha.manifest_sha,
            None,
        )
        .unwrap_err();
        assert_eq!(conflict_paths(error), ["src"]);
        assert_eq!(
            std::fs::read(root.join("src/app.py")).unwrap(),
            b"print('a')\n"
        );
        assert_eq!(
            std::fs::read(root.join("src/debug.log")).unwrap(),
            b"user log\n"
        );
    }

    // Materialize

    fn source_tree(dir: &Path) -> PathBuf {
        let root = tree(
            &dir.join("source"),
            &[
                ("src/app.py", b"print('a')\n"),
                ("src/deep/mod.py", b"x = 1\n"),
                ("README.md", b"line\r\nwith crlf\r\n"),
                ("bin/blob.dat", b"\x00\x01\x02\x03"),
                ("empty.txt", b""),
            ],
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                root.join("src/app.py"),
                std::fs::Permissions::from_mode(0o755),
            )
            .unwrap();
            std::os::unix::fs::symlink("src/app.py", root.join("link-to-app")).unwrap();
        }
        root
    }

    fn materialize_gives_an_equal_capture(existing: bool) {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let source = snap(&source_tree(dir.path()), &store, &policy());
        let dest = dir.path().join("workspace");
        if existing {
            std::fs::create_dir(&dest).unwrap();
        }
        let count = materialize(&store, &source.manifest_sha, &dest).unwrap();
        assert_eq!(count, source.files);
        assert_eq!(
            snap(&dest, &dir.path().join("other-store"), &policy()).manifest_sha,
            source.manifest_sha
        );
        assert_eq!(
            std::fs::read(dest.join("src/deep/mod.py")).unwrap(),
            b"x = 1\n"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::read_link(dest.join("link-to-app")).unwrap(),
                Path::new("src/app.py")
            );
            assert_eq!(
                std::fs::metadata(dest.join("src/app.py"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o111,
                0o111
            );
        }
    }

    #[test]
    fn materialize_gives_a_directory_whose_capture_equals_the_manifest() {
        materialize_gives_an_equal_capture(false);
        materialize_gives_an_equal_capture(true);
    }

    #[test]
    fn materialize_refuses_a_destination_that_is_not_empty() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let source = snap(&source_tree(dir.path()), &store, &policy());
        let dest = tree(&dir.path().join("workspace"), &[("keep.txt", b"mine")]);
        let error = materialize(&store, &source.manifest_sha, &dest).unwrap_err();
        assert!(error.to_string().contains("not empty"));
        let names: Vec<_> = std::fs::read_dir(&dest)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert_eq!(names, ["keep.txt"]);
    }

    #[test]
    fn materialize_refuses_a_destination_that_is_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let source = snap(&source_tree(dir.path()), &store, &policy());
        let dest = dir.path().join("workspace");
        std::fs::write(&dest, b"file").unwrap();
        let error = materialize(&store, &source.manifest_sha, &dest).unwrap_err();
        assert!(error.to_string().contains("not a directory"));
        assert_eq!(std::fs::read(&dest).unwrap(), b"file");
    }

    #[test]
    fn materialize_refuses_files_without_stored_content_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let limits = CheckpointPolicy::new(10_000, 12, Vec::new());
        let source = snap(&source_tree(dir.path()), &store, &limits);
        let dest = dir.path().join("workspace");
        let error = materialize(&store, &source.manifest_sha, &dest).unwrap_err();
        match error {
            CheckpointError::Conflict { paths, reason } => {
                assert!(paths.contains(&"README.md".to_owned()));
                assert!(reason.contains("max_file_bytes"));
            }
            other => panic!("expected a conflict, got {other}"),
        }
        assert!(!dest.exists());
    }

    #[test]
    fn materialize_refuses_an_entry_that_sits_under_another_entry() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let blob = write_object_bytes(&store, b"x").unwrap();
        let text = format!(
            r#"{{"version": 1, "entries": [{{"path": "a", "mode": 420, "size": 1, "sha256": "{blob}"}}, {{"path": "a/b", "mode": 420, "size": 1, "sha256": "{blob}"}}]}}"#
        );
        let manifest = write_object_bytes(&store, text.as_bytes()).unwrap();
        let dest = dir.path().join("workspace");
        let error = materialize(&store, &manifest, &dest).unwrap_err();
        assert_eq!(conflict_paths(error), ["a/b"]);
        assert!(!dest.exists());
    }

    #[test]
    fn materialize_names_a_manifest_that_is_not_in_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("workspace");
        let error = materialize(&dir.path().join("store"), &"0".repeat(64), &dest).unwrap_err();
        assert!(matches!(error, CheckpointError::Missing(_)));
        assert!(!dest.exists());
    }

    // Pull

    const PAIR: &[(&str, &[u8])] = &[
        ("src/a.py", b"a = 1\n"),
        ("src/old.py", b"old\n"),
        ("src/same.py", b"same\n"),
        ("docs/guide.md", b"guide\n"),
        ("other/x.txt", b"x\n"),
    ];

    /// A store, plus a consumer workspace and a producer workspace that start from the same tree.
    fn pair(dir: &Path) -> (PathBuf, PathBuf, PathBuf) {
        (
            dir.join("store"),
            tree(&dir.join("consumer"), PAIR),
            tree(&dir.join("producer"), PAIR),
        )
    }

    fn pull(store: &Path, consumer: &Path, sha: &str, paths: &[&str]) -> Result<Vec<String>> {
        pull_paths(
            store,
            consumer,
            sha,
            &strings(paths),
            &PullOptions {
                casefold: false,
                ..PullOptions::default()
            },
        )
    }

    #[test]
    fn pull_paths_writes_changes_and_deletes_removals_inside_the_paths_only() {
        let dir = tempfile::tempdir().unwrap();
        let (store, consumer, producer) = pair(dir.path());
        std::fs::write(producer.join("src/a.py"), b"a = 2\n").unwrap();
        std::fs::remove_file(producer.join("src/old.py")).unwrap();
        tree(
            &producer,
            &[
                ("src/new.py", b"new\n"),
                ("docs/guide.md", b"producer guide\n"),
                ("other/x.txt", b"producer x\n"),
            ],
        );
        let handoff = snap(&producer, &store, &policy());
        tree(
            &consumer,
            &[
                ("docs/mine.md", b"consumer file\n"),
                ("other/x.txt", b"consumer x\n"),
            ],
        );
        let changed = pull(&store, &consumer, &handoff.manifest_sha, &["src"]).unwrap();
        assert_eq!(changed, ["src/a.py", "src/new.py", "src/old.py"]);
        assert_eq!(
            std::fs::read(consumer.join("src/a.py")).unwrap(),
            b"a = 2\n"
        );
        assert_eq!(
            std::fs::read(consumer.join("src/new.py")).unwrap(),
            b"new\n"
        );
        assert!(!consumer.join("src/old.py").exists());
        assert_eq!(
            std::fs::read(consumer.join("src/same.py")).unwrap(),
            b"same\n"
        );
        assert_eq!(
            std::fs::read(consumer.join("docs/guide.md")).unwrap(),
            b"guide\n"
        );
        assert_eq!(
            std::fs::read(consumer.join("docs/mine.md")).unwrap(),
            b"consumer file\n"
        );
        assert_eq!(
            std::fs::read(consumer.join("other/x.txt")).unwrap(),
            b"consumer x\n"
        );
    }

    fn file_system_ignores_case(dir: &Path) -> bool {
        std::fs::create_dir(dir.join("CaseProbe")).unwrap();
        dir.join("caseprobe").exists()
    }

    #[test]
    fn pull_paths_with_a_claim_in_another_case_writes_the_manifest_spelling_and_deletes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        if !file_system_ignores_case(dir.path()) {
            eprintln!("skipped: the file system tells src and SRC apart");
            return;
        }
        let (store, consumer, producer) = pair(dir.path());
        std::fs::write(producer.join("src/a.py"), b"a = 2\n").unwrap();
        let handoff = snap(&producer, &store, &policy());
        let options = PullOptions {
            casefold: true,
            ..PullOptions::default()
        };
        let changed = pull_paths(
            &store,
            &consumer,
            &handoff.manifest_sha,
            &strings(&["SRC"]),
            &options,
        )
        .unwrap();
        assert_eq!(changed, ["src/a.py"]);
        assert_eq!(
            std::fs::read(consumer.join("src/a.py")).unwrap(),
            b"a = 2\n"
        );
        assert_eq!(
            std::fs::read(consumer.join("src/old.py")).unwrap(),
            b"old\n"
        );
        assert_eq!(
            std::fs::read(consumer.join("src/same.py")).unwrap(),
            b"same\n"
        );
    }

    #[test]
    fn pull_paths_with_a_claim_in_another_case_still_deletes_what_the_handoff_removed() {
        let dir = tempfile::tempdir().unwrap();
        if !file_system_ignores_case(dir.path()) {
            eprintln!("skipped: the file system tells src and SRC apart");
            return;
        }
        let (store, consumer, producer) = pair(dir.path());
        std::fs::write(producer.join("src/a.py"), b"a = 2\n").unwrap();
        std::fs::remove_file(producer.join("src/old.py")).unwrap();
        let handoff = snap(&producer, &store, &policy());
        let options = PullOptions {
            casefold: true,
            ..PullOptions::default()
        };
        let changed = pull_paths(
            &store,
            &consumer,
            &handoff.manifest_sha,
            &strings(&["SRC"]),
            &options,
        )
        .unwrap();
        let mut folded: Vec<String> = changed.iter().map(|item| item.to_lowercase()).collect();
        folded.sort();
        assert_eq!(folded, ["src/a.py", "src/old.py"]);
        assert_eq!(
            std::fs::read(consumer.join("src/a.py")).unwrap(),
            b"a = 2\n"
        );
        assert!(!consumer.join("src/old.py").exists());
        assert_eq!(
            std::fs::read(consumer.join("src/same.py")).unwrap(),
            b"same\n"
        );
    }

    #[test]
    fn pull_paths_accepts_a_single_file_and_ignores_the_rest_of_its_directory() {
        let dir = tempfile::tempdir().unwrap();
        let (store, consumer, producer) = pair(dir.path());
        std::fs::write(producer.join("src/a.py"), b"a = 2\n").unwrap();
        std::fs::remove_file(producer.join("src/old.py")).unwrap();
        let handoff = snap(&producer, &store, &policy());
        assert_eq!(
            pull(&store, &consumer, &handoff.manifest_sha, &["src/a.py"]).unwrap(),
            ["src/a.py"]
        );
        assert!(consumer.join("src/old.py").exists());
    }

    #[test]
    fn pull_paths_with_no_paths_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (store, consumer, producer) = pair(dir.path());
        std::fs::write(producer.join("src/a.py"), b"a = 2\n").unwrap();
        let handoff = snap(&producer, &store, &policy());
        assert!(
            pull(&store, &consumer, &handoff.manifest_sha, &[])
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            std::fs::read(consumer.join("src/a.py")).unwrap(),
            b"a = 1\n"
        );
    }

    #[test]
    fn pull_paths_keeps_secret_excluded_and_default_excluded_files() {
        let dir = tempfile::tempdir().unwrap();
        let (store, consumer, producer) = pair(dir.path());
        std::fs::remove_file(producer.join("src/old.py")).unwrap();
        let handoff = snap(&producer, &store, &policy());
        let local = ["src/.env", "src/node_modules/pkg/index.js", "src/debug.log"];
        for name in local {
            tree(&consumer, &[(name, b"local")]);
        }
        let options = PullOptions {
            exclude: strings(&["*.log"]),
            casefold: false,
            base_paths: Vec::new(),
        };
        let changed = pull_paths(
            &store,
            &consumer,
            &handoff.manifest_sha,
            &strings(&["src"]),
            &options,
        )
        .unwrap();
        assert_eq!(changed, ["src/old.py"]);
        for name in local {
            assert_eq!(std::fs::read(consumer.join(name)).unwrap(), b"local");
        }
    }

    const BUILD_BASE: &[(&str, &[u8])] = &[
        ("build/keep.py", b"keep\n"),
        ("build/old.py", b"old\n"),
        ("src/a.py", b"a\n"),
    ];

    fn base_paths() -> Vec<String> {
        BUILD_BASE
            .iter()
            .map(|(name, _)| (*name).to_owned())
            .collect()
    }

    fn build_pair(dir: &Path) -> (PathBuf, PathBuf, PathBuf) {
        let producer = tree(&dir.join("producer"), BUILD_BASE);
        std::fs::remove_file(producer.join("build/old.py")).unwrap();
        std::fs::write(producer.join("build/keep.py"), b"new keep\n").unwrap();
        (
            dir.join("store"),
            tree(&dir.join("consumer"), BUILD_BASE),
            producer,
        )
    }

    fn with_base(exclude: &[&str]) -> PullOptions {
        PullOptions {
            exclude: strings(exclude),
            casefold: false,
            base_paths: base_paths(),
        }
    }

    fn capture_with_base(root: &Path, store: &Path) -> Capture {
        let options = CaptureOptions {
            base_paths: base_paths(),
            ..CaptureOptions::default()
        };
        capture(root, store, &policy(), &options).unwrap()
    }

    #[test]
    fn pull_paths_with_base_paths_deletes_and_writes_files_under_a_default_excluded_directory() {
        let dir = tempfile::tempdir().unwrap();
        let (store, consumer, producer) = build_pair(dir.path());
        let handoff = capture_with_base(&producer, &store);
        tree(
            &consumer,
            &[
                ("node_modules/pkg/index.js", b"local"),
                ("build/node_modules/x.js", b"local"),
                ("build/.env", b"S=1"),
            ],
        );
        let changed = pull_paths(
            &store,
            &consumer,
            &handoff.manifest_sha,
            &strings(&["build"]),
            &with_base(&[]),
        )
        .unwrap();
        assert_eq!(changed, ["build/keep.py", "build/old.py"]);
        assert!(!consumer.join("build/old.py").exists());
        assert_eq!(
            std::fs::read(consumer.join("build/keep.py")).unwrap(),
            b"new keep\n"
        );
        for name in [
            "node_modules/pkg/index.js",
            "build/node_modules/x.js",
            "build/.env",
        ] {
            assert!(consumer.join(name).is_file(), "{name}");
        }
    }

    #[test]
    fn pull_paths_without_base_paths_leaves_a_default_excluded_directory_alone() {
        let dir = tempfile::tempdir().unwrap();
        let (store, consumer, producer) = build_pair(dir.path());
        std::fs::write(producer.join("build/keep.py"), b"keep\n").unwrap();
        let handoff = capture_with_base(&producer, &store);
        assert!(
            pull(&store, &consumer, &handoff.manifest_sha, &["build"])
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            std::fs::read(consumer.join("build/old.py")).unwrap(),
            b"old\n"
        );
    }

    #[test]
    fn pull_paths_with_base_paths_keeps_a_file_that_matches_an_exclude_glob() {
        let dir = tempfile::tempdir().unwrap();
        let (store, consumer, producer) = build_pair(dir.path());
        let handoff = capture_with_base(&producer, &store);
        let changed = pull_paths(
            &store,
            &consumer,
            &handoff.manifest_sha,
            &strings(&["build"]),
            &with_base(&["old*"]),
        )
        .unwrap();
        assert_eq!(changed, ["build/keep.py"]);
        assert_eq!(
            std::fs::read(consumer.join("build/old.py")).unwrap(),
            b"old\n"
        );
    }

    #[test]
    fn pull_paths_with_base_paths_reaches_a_default_excluded_directory_below_a_claimed_directory() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let base: &[(&str, &[u8])] = &[
            ("pkg/dist/old.py", b"old\n"),
            ("pkg/dist/keep.py", b"keep\n"),
            ("pkg/mod.py", b"mod\n"),
        ];
        let producer = tree(&dir.path().join("producer"), base);
        std::fs::remove_file(producer.join("pkg/dist/old.py")).unwrap();
        let listed: Vec<String> = base.iter().map(|(name, _)| (*name).to_owned()).collect();
        let options = CaptureOptions {
            base_paths: listed.clone(),
            ..CaptureOptions::default()
        };
        let handoff = capture(&producer, &store, &policy(), &options).unwrap();
        let consumer = tree(&dir.path().join("consumer"), base);
        tree(&consumer, &[("pkg/dist/node_modules/x.js", b"local")]);
        let pulled = PullOptions {
            casefold: false,
            base_paths: listed,
            ..PullOptions::default()
        };
        let changed = pull_paths(
            &store,
            &consumer,
            &handoff.manifest_sha,
            &strings(&["pkg"]),
            &pulled,
        )
        .unwrap();
        assert_eq!(changed, ["pkg/dist/old.py"]);
        assert_eq!(
            std::fs::read(consumer.join("pkg/dist/node_modules/x.js")).unwrap(),
            b"local"
        );
    }

    #[test]
    fn pull_paths_refuses_unsafe_paths_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (store, consumer, producer) = pair(dir.path());
        std::fs::write(producer.join("src/a.py"), b"a = 2\n").unwrap();
        let handoff = snap(&producer, &store, &policy());
        for unsafe_path in ["../outside", "/abs", "src/../../outside"] {
            let error = pull(
                &store,
                &consumer,
                &handoff.manifest_sha,
                &["src", unsafe_path],
            )
            .unwrap_err();
            assert!(
                matches!(&error, CheckpointError::Value(text) if text.contains("unsafe checkpoint path")),
                "{unsafe_path}"
            );
        }
        assert_eq!(
            std::fs::read(consumer.join("src/a.py")).unwrap(),
            b"a = 1\n"
        );
    }

    /// A directory link: a symlink on Unix, and a junction on Windows, which needs no privilege.
    fn link_dir(link: &Path, target: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
        #[cfg(windows)]
        junction::create(target, link).unwrap();
    }

    #[test]
    fn pull_paths_refuses_to_write_through_a_linked_parent() {
        let dir = tempfile::tempdir().unwrap();
        let (store, consumer, producer) = pair(dir.path());
        std::fs::write(producer.join("src/a.py"), b"a = 2\n").unwrap();
        let handoff = snap(&producer, &store, &policy());
        let outside = tree(&dir.path().join("outside"), &[("a.py", b"outside\n")]);
        std::fs::remove_dir_all(consumer.join("src")).unwrap();
        link_dir(&consumer.join("src"), &outside);
        let error = pull(&store, &consumer, &handoff.manifest_sha, &["src/a.py"]).unwrap_err();
        assert_eq!(conflict_paths(error), ["src/a.py"]);
        assert_eq!(std::fs::read(outside.join("a.py")).unwrap(), b"outside\n");
    }

    #[test]
    fn pull_paths_never_deletes_or_writes_outside_the_root_through_a_nested_link() {
        let dir = tempfile::tempdir().unwrap();
        let (store, consumer, producer) = pair(dir.path());
        std::fs::write(producer.join("src/a.py"), b"a = 2\n").unwrap();
        let handoff = snap(&producer, &store, &policy());
        let outside = tree(&dir.path().join("outside"), &[("keep.txt", b"outside\n")]);
        link_dir(&consumer.join("src/linked"), &outside);
        let changed = pull(&store, &consumer, &handoff.manifest_sha, &["src"]).unwrap();
        let expected: &[&str] = if cfg!(unix) {
            &["src/a.py", "src/linked"]
        } else {
            &["src/a.py"]
        };
        assert_eq!(changed, expected);
        assert_eq!(
            std::fs::read(consumer.join("src/a.py")).unwrap(),
            b"a = 2\n"
        );
        assert_eq!(
            std::fs::read(outside.join("keep.txt")).unwrap(),
            b"outside\n"
        );
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn pull_paths_replaces_a_symlink_at_the_path_and_leaves_its_target_alone() {
        let dir = tempfile::tempdir().unwrap();
        let (store, consumer, producer) = pair(dir.path());
        let handoff = snap(&producer, &store, &policy());
        let outside = tree(&dir.path().join("outside"), &[("a.py", b"outside\n")]);
        std::fs::remove_dir_all(consumer.join("src")).unwrap();
        link_dir(&consumer.join("src"), &outside);
        let changed = pull(&store, &consumer, &handoff.manifest_sha, &["src"]).unwrap();
        assert_eq!(changed, ["src", "src/a.py", "src/old.py", "src/same.py"]);
        assert!(!is_symlink(&consumer.join("src")));
        assert_eq!(
            std::fs::read(consumer.join("src/a.py")).unwrap(),
            b"a = 1\n"
        );
        assert_eq!(std::fs::read(outside.join("a.py")).unwrap(), b"outside\n");
    }

    #[test]
    fn pull_paths_replaces_a_file_with_a_directory_of_the_same_name() {
        let dir = tempfile::tempdir().unwrap();
        let (store, consumer, producer) = pair(dir.path());
        std::fs::write(consumer.join("pkg"), b"old file\n").unwrap();
        tree(&producer, &[("pkg/mod.py", b"mod = 1\n")]);
        let handoff = snap(&producer, &store, &policy());
        assert_eq!(
            pull(&store, &consumer, &handoff.manifest_sha, &["pkg"]).unwrap(),
            ["pkg", "pkg/mod.py"]
        );
        assert_eq!(
            std::fs::read(consumer.join("pkg/mod.py")).unwrap(),
            b"mod = 1\n"
        );
    }

    #[test]
    fn pull_paths_refuses_content_that_the_store_does_not_hold() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let limits = CheckpointPolicy::new(10_000, 6, Vec::new());
        let consumer = tree(&dir.path().join("consumer"), &[("src/a.py", b"1\n")]);
        let producer = tree(
            &dir.path().join("producer"),
            &[("src/a.py", b"larger than six bytes\n")],
        );
        let handoff = snap(&producer, &store, &limits);
        let error = pull(&store, &consumer, &handoff.manifest_sha, &["src"]).unwrap_err();
        assert_eq!(conflict_paths(error), ["src/a.py"]);
        assert_eq!(std::fs::read(consumer.join("src/a.py")).unwrap(), b"1\n");
    }

    #[test]
    fn pull_paths_replaces_a_directory_with_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let producer = tree(
            &dir.path().join("producer"),
            &[("src/pkg", b"now a file\n")],
        );
        let consumer = tree(
            &dir.path().join("consumer"),
            &[("src/pkg/mod.py", b"old\n")],
        );
        let handoff = snap(&producer, &store, &policy());
        assert_eq!(
            pull(&store, &consumer, &handoff.manifest_sha, &["src"]).unwrap(),
            ["src/pkg", "src/pkg/mod.py"]
        );
        assert_eq!(
            std::fs::read(consumer.join("src/pkg")).unwrap(),
            b"now a file\n"
        );
    }

    #[test]
    fn pull_paths_refuses_a_directory_swap_that_would_remove_a_secret_file() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let producer = tree(
            &dir.path().join("producer"),
            &[("src/pkg", b"now a file\n")],
        );
        let consumer = tree(
            &dir.path().join("consumer"),
            &[
                ("src/pkg/mod.py", b"old\n"),
                ("src/pkg/.env", b"SECRET=1\n"),
            ],
        );
        let handoff = snap(&producer, &store, &policy());
        let error = pull(&store, &consumer, &handoff.manifest_sha, &["src"]).unwrap_err();
        assert_eq!(conflict_paths(error), ["src/pkg"]);
        assert_eq!(
            std::fs::read(consumer.join("src/pkg/.env")).unwrap(),
            b"SECRET=1\n"
        );
        assert_eq!(
            std::fs::read(consumer.join("src/pkg/mod.py")).unwrap(),
            b"old\n"
        );
    }
}
