//! The memory files of the user and of one repository. A writer holds the lock of its tier. A reader takes no lock.

use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use sha2::{Digest, Sha256};

use super::entry::{Record, heading, hides, parse, render, retire, split, unlinked};
use super::privacy;
use super::{AddRequest, Entry, MemoryError, Status, Tier};
use crate::config::refract_home;
use crate::installer::{atomic_replace, file_lock, is_link};
use crate::runner::processes::{process_group_command, run_captured};
use crate::runner::projects::resolve_path;

pub(super) const ACTIVE: &str = "memory.md";
pub(super) const HISTORY: &str = "history.md";
const ENTRY_LIMIT: usize = 40;
const ID_DRAWS: usize = 64;
const LABEL_CHARS: usize = 32;
/// The summary runs while a session starts, so a slow Git cannot hold it.
pub(crate) const SUMMARY_GIT_TIMEOUT: Duration = Duration::from_secs(1);
/// Every other command waits longer, because it fails when Git gives no answer.
const GIT_TIMEOUT: Duration = Duration::from_secs(10);

/// The common Git directory of a path, or None when Git gives none.
pub(crate) type Probe = fn(&Path, Duration) -> Option<PathBuf>;

/// Where the memory of one repository is.
#[derive(Default)]
pub(crate) struct Project {
    pub(crate) key: String,
    pub(crate) label: String,
    pub(crate) root: String,
}

impl Project {
    /// The key comes from the root of a repository, which every worktree shares, so a folder keeps its key after
    /// `git init`. A bare repository or a submodule keys on its common Git directory. Outside Git the key comes
    /// from the directory. Inside Git with no answer from git there is no key, because a key from the
    /// directory would hide the memory of the repository.
    fn find(path: &Path, probe: Probe, timeout: Duration) -> Result<Self, MemoryError> {
        let path = resolve_path(path);
        let identity = match probe(&path, timeout) {
            Some(directory) => directory,
            None if path
                .ancestors()
                .any(|above| above.join(".git").symlink_metadata().is_ok()) =>
            {
                return Err(MemoryError::ProjectUnknown);
            }
            None => path.clone(),
        };
        let root = match identity.parent() {
            Some(parent) if identity.file_name() == Some(OsStr::new(".git")) => parent,
            _ => &identity,
        };
        let label = label(root);
        let digest = Sha256::digest(slashed(root).as_bytes());
        let hash: String = digest[..4]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Ok(Self {
            key: format!("{label}-{hash}"),
            label,
            root: slashed(root),
        })
    }
}

fn common_directory(path: &Path, timeout: Duration) -> Option<PathBuf> {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(path)
        .args(["rev-parse", "--git-common-dir"]);
    // An inherited variable, such as inside a Git hook, would name another repository.
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR"] {
        command.env_remove(name);
    }
    let (code, stdout, _) = run_captured(process_group_command(&mut command), timeout).ok()?;
    let directory = stdout.trim_end_matches(['\r', '\n']);
    (code == 0 && !directory.is_empty()).then(|| resolve_path(&path.join(directory)))
}

fn slashed(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text.into_owned()
    }
}

/// The folder name for a person to read. The hash of the key carries the identity.
fn label(root: &Path) -> String {
    let name = root.file_name().unwrap_or_default().to_string_lossy();
    let label: String = name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .take(LABEL_CHARS)
        .collect();
    if label.is_empty() {
        "project".to_owned()
    } else {
        label
    }
}

/// The bytes of a memory file. A file that does not exist is empty.
pub(super) fn load(path: &Path) -> io::Result<Vec<u8>> {
    match std::fs::read(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        result => result,
    }
}

pub(super) fn records(file: &[u8], tier: Tier, status: Status) -> Vec<Record> {
    let (_, sections) = split(file);
    sections
        .into_iter()
        .filter_map(|section| parse(section, tier, status))
        .collect()
}

/// An ID that no entry has.
pub(crate) fn free_id(
    taken: &HashSet<String>,
    mut draw: impl FnMut() -> [u8; 2],
) -> Result<String, MemoryError> {
    (0..ID_DRAWS)
        .map(|_| {
            let [high, low] = draw();
            format!("M-{high:02x}{low:02x}")
        })
        .find(|id| !taken.contains(id))
        .ok_or(MemoryError::NoFreeId)
}

fn random() -> [u8; 2] {
    let mut bytes = [0; 2];
    getrandom::fill(&mut bytes).expect("the operating system provides random bytes");
    bytes
}

fn merge_warning(active: usize) -> Option<String> {
    (active > ENTRY_LIMIT).then(|| {
        format!(
            "warning: this memory tier has {active} active entries, more than {ENTRY_LIMIT}. \
             Propose a merge of related entries with --supersedes."
        )
    })
}

/// Append `section` with a blank line before it and the line ends of the file.
fn append(file: &mut Vec<u8>, section: &[u8]) {
    let crlf = file
        .iter()
        .position(|byte| *byte == b'\n')
        .is_some_and(|at| file[..at].ends_with(b"\r"));
    let end: &[u8] = if crlf { b"\r\n" } else { b"\n" };
    if !file.is_empty() {
        if !file.ends_with(b"\n") {
            file.extend_from_slice(end);
        }
        if !file.ends_with(b"\n\n") && !file.ends_with(b"\n\r\n") {
            file.extend_from_slice(end);
        }
    }
    for line in section.split_inclusive(|byte| *byte == b'\n') {
        match line.strip_suffix(b"\n") {
            Some(body) if crlf && !body.ends_with(b"\r") => {
                file.extend_from_slice(body);
                file.extend_from_slice(end);
            }
            _ => file.extend_from_slice(line),
        }
    }
}

/// An archive step before a refused write would leave a history entry that is still active.
fn refuse_link(path: &Path) -> io::Result<()> {
    if is_link(path) {
        return Err(io::Error::other(format!("{} is a link", path.display())));
    }
    Ok(())
}

/// Remove the active section `id` from `active` and return it in its history form.
fn take(
    active: &mut Vec<u8>,
    tier: Tier,
    id: &str,
    by: Option<&str>,
) -> Result<Vec<u8>, MemoryError> {
    let (header, sections) = split(active);
    let found = sections.iter().position(|section| {
        parse(section, tier, Status::Active)
            .is_some_and(|r| r.entry.id == id && r.entry.status == Status::Active)
    });
    let index = found.ok_or(MemoryError::UnknownId)?;
    let retired = retire(sections[index], by);
    let mut rest = header.to_vec();
    for (at, section) in sections.iter().enumerate() {
        if at != index {
            rest.extend_from_slice(section);
        }
    }
    *active = rest;
    Ok(retired)
}

fn check_text(title: &str, reason: &str) -> Result<(), MemoryError> {
    if title.is_empty() || title.chars().any(char::is_control) {
        return Err(MemoryError::InvalidTitle);
    }
    let forged = |line: &str| line.starts_with("## ") || line.starts_with("<!--");
    if reason
        .split(['\r', '\n'])
        .any(|line| forged(line) || hides(line.trim_end()))
    {
        return Err(MemoryError::InvalidReason);
    }
    privacy::check(title)?;
    privacy::check(reason)
}

/// A text of a memory file for a reader. A hand-written one can hold what the privacy filter refuses.
pub(super) fn shown(text: &str) -> &str {
    if privacy::check(text).is_ok() {
        text
    } else {
        "(hidden by the privacy filter)"
    }
}

/// The memory below one Refract home.
pub(crate) struct Store {
    pub(crate) home: PathBuf,
    /// The session that writes, when the host names it.
    pub(crate) session: Option<String>,
    pub(crate) probe: Probe,
    /// What the caller prints on standard error.
    pub(crate) warnings: RefCell<Vec<String>>,
}

impl Store {
    pub(crate) fn from_env() -> Self {
        Self {
            home: refract_home(),
            session: std::env::var("CLAUDE_CODE_SESSION_ID").ok(),
            probe: common_directory,
            warnings: RefCell::default(),
        }
    }

    pub(crate) fn project(&self, path: &Path, timeout: Duration) -> Result<Project, MemoryError> {
        Project::find(path, self.probe, timeout)
    }

    /// The global tier needs no project key, so it works when git gives no answer.
    fn project_of(&self, path: &Path, tier: Tier) -> Result<Project, MemoryError> {
        match tier {
            Tier::Global => Ok(Project::default()),
            Tier::Project => self.project(path, GIT_TIMEOUT),
        }
    }

    /// The bytes of the active file, with a warning for each section that cannot be read.
    fn read_active(&self, project: &Project, tier: Tier) -> io::Result<Vec<u8>> {
        let path = self.tier_dir(project, tier).join(ACTIVE);
        let file = load(&path)?;
        for section in split(&file).1 {
            if parse(section, tier, Status::Active).is_none() {
                self.warnings.borrow_mut().push(format!(
                    "warning: cannot read the section \"{}\" of {}",
                    shown(&heading(section)),
                    path.display()
                ));
            }
        }
        Ok(file)
    }

    pub(crate) fn tier_dir(&self, project: &Project, tier: Tier) -> PathBuf {
        let memory = self.home.join("memory");
        match tier {
            Tier::Global => memory.join("global"),
            Tier::Project => memory.join("projects").join(&project.key),
        }
    }

    fn source(&self) -> Option<String> {
        let session = self.session.as_deref()?;
        let valid =
            !session.is_empty() && session.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
        valid.then(|| format!("session {}", session.chars().take(8).collect::<String>()))
    }

    fn header(project: &Project, tier: Tier) -> String {
        match tier {
            Tier::Global => "# Global Memory\n\n<!-- refract-memory: 1 -->\n".to_owned(),
            Tier::Project => format!(
                "# Project Memory: {}\n\n<!-- refract-memory: 1 -->\n<!-- root: {} -->\n",
                project.label, project.root
            ),
        }
    }

    /// The active entries of a tier, in file order.
    pub(crate) fn active(&self, project: &Project, tier: Tier) -> Result<Vec<Entry>, MemoryError> {
        let file = self.read_active(project, tier)?;
        let mut seen = HashSet::new();
        Ok(records(&file, tier, Status::Active)
            .into_iter()
            .map(|record| record.entry)
            .filter(|entry| entry.status == Status::Active && seen.insert(entry.id.clone()))
            .collect())
    }

    /// Every ID of the global tier and of every project, active or superseded. An ID that two tiers hold would
    /// make `supersede` ambiguous.
    fn taken(&self) -> io::Result<HashSet<String>> {
        let memory = self.home.join("memory");
        let mut directories = vec![memory.join("global")];
        match std::fs::read_dir(memory.join("projects")) {
            Ok(entries) => {
                for entry in entries {
                    let path = entry?.path();
                    if path.is_dir() {
                        directories.push(path);
                    }
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let mut ids = HashSet::new();
        for directory in directories {
            for name in [ACTIVE, HISTORY] {
                let file = load(&directory.join(name))?;
                // The tier of a record does not change its ID.
                let found = records(&file, Tier::Global, Status::Active);
                ids.extend(found.into_iter().map(|record| record.entry.id));
            }
        }
        Ok(ids)
    }

    /// Add an entry. Returns its ID, and a warning when the tier holds too many entries.
    pub(crate) fn add(
        &self,
        path: &Path,
        req: &AddRequest,
    ) -> Result<(String, Option<String>), MemoryError> {
        let title = req.title.trim();
        let reason = req.reason.replace("\r\n", "\n");
        // The filter runs before the lock, which is the first thing that touches the disk.
        check_text(title, &reason)?;
        let project = self.project_of(path, req.tier)?;
        let directory = self.tier_dir(&project, req.tier);
        // A wrong ID must leave no new directory behind.
        if req.supersedes.is_some() && !directory.join(ACTIVE).exists() {
            return Err(MemoryError::UnknownId);
        }
        let _lock = file_lock(&directory.join(".lock"))?.ok_or(MemoryError::Locked)?;
        let id = free_id(&self.taken()?, random)?;
        let mut active = self.read_active(&project, req.tier)?;
        if active.is_empty() {
            active = Self::header(&project, req.tier).into_bytes();
        }
        let retired = match &req.supersedes {
            Some(old) => {
                refuse_link(&directory.join(ACTIVE))?;
                Some(take(&mut active, req.tier, old, Some(&id))?)
            }
            None => None,
        };
        // A replacement keeps the pin of the entry that it replaces.
        let pinned = req.pinned
            || retired.as_deref().is_some_and(|section| {
                parse(section, req.tier, Status::Superseded).is_some_and(|r| r.entry.pinned)
            });
        let record = Record {
            entry: Entry {
                tier: req.tier,
                id: id.clone(),
                kind: req.kind,
                status: Status::Active,
                date: chrono::Local::now().format("%Y-%m-%d").to_string(),
                confidence: req.confidence,
                title: title.to_owned(),
                reason: reason.trim().to_owned(),
                pinned,
            },
            source: self.source(),
            supersedes: req.supersedes.clone(),
        };
        append(&mut active, render(&record).as_bytes());
        // The history goes first, so that a crash between the writes leaves a duplicate and loses nothing.
        if let Some(retired) = retired {
            self.archive(&project, req.tier, &retired)?;
        }
        atomic_replace(&directory.join(ACTIVE), &active)?;
        // Count from the bytes in hand, so that a failed read cannot report an error after a good write.
        let count = records(&active, req.tier, Status::Active)
            .iter()
            .filter(|record| record.entry.status == Status::Active)
            .count();
        Ok((id, merge_warning(count)))
    }

    fn archive(&self, project: &Project, tier: Tier, section: &[u8]) -> io::Result<()> {
        let path = self.tier_dir(project, tier).join(HISTORY);
        let mut history = load(&path)?;
        if history.is_empty() {
            history = Self::header(project, tier).into_bytes();
        }
        let (header, sections) = split(&history);
        let wanted = unlinked(section);
        // A crash between the two writes of an earlier run leaves this entry here, so it is replaced.
        match sections.iter().rposition(|old| unlinked(old) == wanted) {
            Some(at) => {
                let mut rewritten = [header, &sections[..at].concat()].concat();
                append(&mut rewritten, section);
                let rest = sections[at + 1..].concat();
                if !rest.is_empty() {
                    append(&mut rewritten, b"");
                    rewritten.extend_from_slice(&rest);
                }
                history = rewritten;
            }
            None => append(&mut history, section),
        }
        atomic_replace(&path, &history)
    }

    pub(crate) fn supersede(&self, path: &Path, tier: Tier, id: &str) -> Result<(), MemoryError> {
        let project = self.project_of(path, tier)?;
        let directory = self.tier_dir(&project, tier);
        if !directory.join(ACTIVE).exists() {
            return Err(MemoryError::UnknownId);
        }
        let _lock = file_lock(&directory.join(".lock"))?.ok_or(MemoryError::Locked)?;
        refuse_link(&directory.join(ACTIVE))?;
        let mut active = load(&directory.join(ACTIVE))?;
        let retired = take(&mut active, tier, id, None)?;
        self.archive(&project, tier, &retired)?;
        atomic_replace(&directory.join(ACTIVE), &active)?;
        Ok(())
    }

    /// The tiers that hold an active entry with `id`. A hand-written heading can give both tiers one ID.
    pub(crate) fn active_tiers(&self, path: &Path, id: &str) -> Result<Vec<Tier>, MemoryError> {
        let project = self.project(path, GIT_TIMEOUT)?;
        let mut tiers = Vec::new();
        for tier in [Tier::Project, Tier::Global] {
            let entries = self.active(&project, tier)?;
            if entries.iter().any(|entry| entry.id == id) {
                tiers.push(tier);
            }
        }
        Ok(tiers)
    }

    /// Project entries first, and the newest first inside each tier.
    pub(crate) fn search(
        &self,
        path: &Path,
        tier: Option<Tier>,
        query: &str,
        limit: usize,
    ) -> Result<Vec<Entry>, MemoryError> {
        let project = self.project_of(path, tier.unwrap_or(Tier::Project))?;
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        let mut found = Vec::new();
        for each in [Tier::Project, Tier::Global] {
            if tier.is_some_and(|wanted| wanted != each) {
                continue;
            }
            let mut entries = self.active(&project, each)?;
            // Entries of one day keep the newest of the file first.
            entries.reverse();
            entries.sort_by(|a, b| b.date.cmp(&a.date));
            found.extend(entries.into_iter().filter(|entry| {
                let text = format!("{} {} {}", entry.id, entry.title, entry.reason).to_lowercase();
                words.iter().all(|word| text.contains(word))
            }));
        }
        found.truncate(limit);
        Ok(found)
    }

    pub(crate) fn show(
        &self,
        path: &Path,
        tier: Option<Tier>,
        id: &str,
    ) -> Result<Option<Entry>, MemoryError> {
        let project = self.project_of(path, tier.unwrap_or(Tier::Project))?;
        // Each tier is read first, so that each unreadable section gets its warning.
        let mut files = Vec::new();
        for each in [Tier::Project, Tier::Global] {
            if tier.is_none_or(|wanted| wanted == each) {
                files.push((each, self.read_active(&project, each)?));
            }
        }
        for wanted in [Status::Active, Status::Superseded] {
            for (tier, file) in &files {
                let found = records(file, *tier, Status::Active)
                    .into_iter()
                    .find(|record| record.entry.id == id && record.entry.status == wanted);
                if let Some(record) = found {
                    return Ok(Some(record.entry));
                }
            }
        }
        for (tier, _) in files {
            let file = load(&self.tier_dir(&project, tier).join(HISTORY))?;
            // The last one is the newest, because the history grows at its end.
            let found = records(&file, tier, Status::Superseded)
                .into_iter()
                .rfind(|record| record.entry.id == id);
            if let Some(record) = found {
                return Ok(Some(record.entry));
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::process::Command;

    use super::*;
    use crate::memory::entry::is_id;
    use crate::memory::{Confidence, Kind};

    pub(crate) struct Fixture {
        pub(crate) store: Store,
        pub(crate) project: tempfile::TempDir,
        pub(crate) home: tempfile::TempDir,
    }

    impl Fixture {
        pub(crate) fn new() -> Self {
            let home = tempfile::tempdir().unwrap();
            Self {
                store: Store {
                    home: home.path().to_owned(),
                    session: Some("c5b1df94-0000".to_owned()),
                    probe: common_directory,
                    warnings: RefCell::default(),
                },
                project: tempfile::tempdir().unwrap(),
                home,
            }
        }

        pub(crate) fn add(&self, req: &AddRequest) -> Result<String, MemoryError> {
            Ok(self.store.add(self.project.path(), req)?.0)
        }

        pub(crate) fn file(&self, tier: Tier, name: &str) -> PathBuf {
            let project = find(self.project.path());
            self.store.tier_dir(&project, tier).join(name)
        }

        fn text(&self, tier: Tier, name: &str) -> String {
            std::fs::read_to_string(self.file(tier, name)).unwrap_or_default()
        }
    }

    pub(crate) fn request(tier: Tier, title: &str) -> AddRequest {
        AddRequest {
            tier,
            kind: Kind::Decision,
            confidence: Confidence::Stated,
            title: title.to_owned(),
            reason: "Why.".to_owned(),
            supersedes: None,
            pinned: false,
        }
    }

    fn find(path: &Path) -> Project {
        Project::find(path, common_directory, GIT_TIMEOUT).unwrap()
    }

    fn git(directory: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(directory)
            .args(["-c", "user.name=t", "-c", "user.email=t@localhost"])
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_COMMON_DIR")
            .status()
            .unwrap();
        assert!(status.success(), "{args:?}");
    }

    #[test]
    fn worktrees_and_subfolders_of_a_repository_share_one_key() {
        let base = tempfile::tempdir().unwrap();
        let main = base.path().join("My Répo");
        std::fs::create_dir_all(main.join("sub")).unwrap();
        git(&main, &["init", "-q"]);
        git(&main, &["commit", "-q", "--allow-empty", "-m", "c"]);
        git(&main, &["worktree", "add", "-q", "../tree"]);
        let key = find(&main).key;
        assert!(key.starts_with("my-r-po-"), "{key}");
        assert_eq!(key.len(), "my-r-po-".len() + 8);
        assert_eq!(find(&base.path().join("tree")).key, key);
        assert_eq!(find(&main.join("sub")).key, key);
        #[cfg(windows)]
        {
            let slashed = main.to_string_lossy().replace('\\', "/");
            assert_eq!(find(Path::new(&slashed)).key, key);
        }
    }

    #[test]
    fn a_folder_outside_git_keys_on_itself() {
        let base = tempfile::tempdir().unwrap();
        let (a, b) = (base.path().join("a"), base.path().join("b"));
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        assert!(find(&a).key.starts_with("a-"));
        assert_ne!(find(&a).key, find(&b).key);
    }

    #[test]
    fn add_writes_the_header_and_the_entry() {
        let fixture = Fixture::new();
        let id = fixture
            .add(&request(Tier::Project, "Keep it flat"))
            .unwrap();
        assert!(is_id(&id), "{id}");
        let text = fixture.text(Tier::Project, "memory.md");
        let root = find(fixture.project.path()).root;
        assert!(text.starts_with("# Project Memory: "), "{text}");
        assert!(text.contains("\n<!-- refract-memory: 1 -->\n"), "{text}");
        assert!(
            text.contains(&format!("\n<!-- root: {root} -->\n")),
            "{text}"
        );
        assert!(text.contains(&format!("\n\n## {id}: Keep it flat\n\n- Kind: decision\n")));
        assert!(text.contains("\n- Source: session c5b1df94\n"), "{text}");
        let found = fixture
            .store
            .show(fixture.project.path(), None, &id)
            .unwrap()
            .unwrap();
        assert_eq!(
            (found.tier, found.title.as_str()),
            (Tier::Project, "Keep it flat")
        );
    }

    #[test]
    fn a_session_id_that_is_not_hex_is_left_out() {
        let mut fixture = Fixture::new();
        fixture.store.session = Some("x\n## forged".to_owned());
        fixture.add(&request(Tier::Project, "a")).unwrap();
        assert!(!fixture.text(Tier::Project, "memory.md").contains("Source"));
    }

    #[test]
    fn supersede_moves_the_old_entry_and_keeps_other_bytes() {
        let fixture = Fixture::new();
        let old = fixture.add(&request(Tier::Global, "Old")).unwrap();
        let path = fixture.file(Tier::Global, "memory.md");
        let odd = b"## M-zzzz\r\n- Confidence: ?\r\n\xff\r\n\r\n";
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.extend_from_slice(odd);
        std::fs::write(&path, &bytes).unwrap();
        let mut req = request(Tier::Global, "New");
        req.supersedes = Some(old.clone());
        let new = fixture.add(&req).unwrap();
        let active = std::fs::read(&path).unwrap();
        assert!(active.windows(odd.len()).any(|window| window == odd));
        let active = String::from_utf8_lossy(&active);
        assert!(!active.contains(&format!("## {old}:")), "{active}");
        assert!(active.contains(&format!("- Supersedes: {old}")), "{active}");
        let history = fixture.text(Tier::Global, "history.md");
        assert!(history.contains(&format!("## {old}: Old")), "{history}");
        assert!(history.contains(&format!("- Status: superseded\n- Superseded by: {new}\n")));
        let project = fixture.project.path();
        let shown = fixture.store.show(project, None, &old).unwrap().unwrap();
        assert_eq!(shown.status, Status::Superseded);

        fixture
            .store
            .supersede(project, Tier::Global, &new)
            .unwrap();
        assert!(
            fixture
                .store
                .search(project, None, "", 9)
                .unwrap()
                .is_empty()
        );
        assert!(
            fixture
                .text(Tier::Global, "history.md")
                .contains(&format!("## {new}: New"))
        );
    }

    #[test]
    fn an_unknown_id_changes_no_file() {
        let fixture = Fixture::new();
        fixture.add(&request(Tier::Project, "a")).unwrap();
        let before = fixture.text(Tier::Project, "memory.md");
        let mut req = request(Tier::Project, "b");
        req.supersedes = Some("M-nope".to_owned());
        assert!(matches!(fixture.add(&req), Err(MemoryError::UnknownId)));
        let error = fixture
            .store
            .supersede(fixture.project.path(), Tier::Project, "M-nope");
        assert!(matches!(error, Err(MemoryError::UnknownId)));
        assert_eq!(fixture.text(Tier::Project, "memory.md"), before);
        assert!(!fixture.file(Tier::Project, "history.md").exists());
    }

    #[test]
    fn memory_wins_over_a_duplicate_in_history() {
        let fixture = Fixture::new();
        let id = fixture.add(&request(Tier::Project, "live")).unwrap();
        let stale = format!("## {id}: stale\n\n- Status: superseded\n");
        std::fs::write(fixture.file(Tier::Project, "history.md"), stale).unwrap();
        let shown = fixture
            .store
            .show(fixture.project.path(), None, &id)
            .unwrap()
            .unwrap();
        assert_eq!(
            (shown.title.as_str(), shown.status),
            ("live", Status::Active)
        );
    }

    #[test]
    fn a_refused_request_writes_nothing() {
        let fixture = Fixture::new();
        let mut secret = request(Tier::Project, "ok");
        secret.reason = "mail a@example.org".to_owned();
        assert!(matches!(fixture.add(&secret), Err(MemoryError::Privacy(_))));
        for title in ["", "  ", "a\nb", "a\tb"] {
            let error = fixture.add(&request(Tier::Project, title));
            assert!(matches!(error, Err(MemoryError::InvalidTitle)), "{title:?}");
        }
        for reason in ["## x", "a\n<!-- y", "a\r## z"] {
            let mut req = request(Tier::Project, "ok");
            req.reason = reason.to_owned();
            assert!(
                matches!(fixture.add(&req), Err(MemoryError::InvalidReason)),
                "{reason:?}"
            );
        }
        assert_eq!(std::fs::read_dir(fixture.home.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_locked_tier_is_an_error() {
        let fixture = Fixture::new();
        let id = fixture.add(&request(Tier::Project, "a")).unwrap();
        let _held = file_lock(&fixture.file(Tier::Project, ".lock"))
            .unwrap()
            .unwrap();
        let error = fixture.add(&request(Tier::Project, "b"));
        assert!(matches!(error, Err(MemoryError::Locked)));
        let project = fixture.project.path();
        let error = fixture.store.supersede(project, Tier::Project, &id);
        assert!(matches!(error, Err(MemoryError::Locked)));
        assert!(fixture.store.show(project, None, &id).unwrap().is_some());
    }

    #[test]
    fn a_taken_id_is_drawn_again_a_bounded_number_of_times() {
        let taken = HashSet::from(["M-0000".to_owned()]);
        let mut draws = [[0, 0], [0x7f, 0x3a]].into_iter();
        assert_eq!(free_id(&taken, || draws.next().unwrap()).unwrap(), "M-7f3a");
        assert!(matches!(
            free_id(&taken, || [0, 0]),
            Err(MemoryError::NoFreeId)
        ));
    }

    #[test]
    fn the_entry_over_the_limit_succeeds_with_a_warning() {
        let fixture = Fixture::new();
        let add = |n: usize| {
            let req = request(Tier::Project, &format!("entry {n}"));
            fixture.store.add(fixture.project.path(), &req).unwrap().1
        };
        for n in 0..40 {
            assert_eq!(add(n), None);
        }
        let warning = add(40).expect("a warning");
        assert!(
            warning.contains("41") && warning.contains("merg"),
            "{warning}"
        );
    }

    fn no_git(_: &Path, _: Duration) -> Option<PathBuf> {
        None
    }

    #[test]
    fn a_repository_that_git_cannot_name_is_not_keyed_on_its_folder() {
        let mut fixture = Fixture::new();
        let old = fixture.add(&request(Tier::Global, "shared")).unwrap();
        std::fs::create_dir(fixture.project.path().join(".git")).unwrap();
        let sub = fixture.project.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        fixture.store.probe = no_git;
        let store = &fixture.store;
        for path in [fixture.project.path(), &sub] {
            let unknown = |result| assert!(matches!(result, Err(MemoryError::ProjectUnknown)));
            let project = request(Tier::Project, "a");
            unknown(store.add(path, &project).map(drop));
            unknown(store.supersede(path, Tier::Project, &old));
            unknown(store.search(path, None, "", 9).map(drop));
            unknown(store.search(path, Some(Tier::Project), "", 9).map(drop));
            unknown(store.show(path, None, &old).map(drop));
        }
        let new = store.add(&sub, &request(Tier::Global, "other")).unwrap().0;
        let found = store.search(&sub, Some(Tier::Global), "", 9).unwrap();
        assert_eq!(found.len(), 2);
        store.supersede(&sub, Tier::Global, &new).unwrap();
    }

    #[test]
    fn commands_give_git_ten_seconds() {
        fn probe(path: &Path, timeout: Duration) -> Option<PathBuf> {
            (timeout == Duration::from_secs(10)).then(|| path.join(".git"))
        }
        let mut fixture = Fixture::new();
        std::fs::create_dir(fixture.project.path().join(".git")).unwrap();
        fixture.store.probe = probe;
        let path = fixture.project.path();
        assert!(fixture.store.search(path, None, "", 9).is_ok());
    }

    #[test]
    fn every_tier_and_project_holds_its_ids() {
        let fixture = Fixture::new();
        let memory = fixture.home.path().join("memory");
        for (directory, name, id) in [
            ("global", ACTIVE, "M-0001"),
            ("global", HISTORY, "M-0002"),
            ("projects/other-1", ACTIVE, "M-0003"),
            ("projects/other-2", HISTORY, "M-0004"),
        ] {
            std::fs::create_dir_all(memory.join(directory)).unwrap();
            std::fs::write(memory.join(directory).join(name), format!("## {id}: a\n")).unwrap();
        }
        std::fs::write(memory.join("projects/stray"), "x").unwrap();
        let mut ids: Vec<_> = fixture.store.taken().unwrap().into_iter().collect();
        ids.sort();
        assert_eq!(ids, ["M-0001", "M-0002", "M-0003", "M-0004"]);
    }

    #[test]
    fn an_unreadable_section_warns_once_and_keeps_its_bytes() {
        let fixture = Fixture::new();
        fixture.add(&request(Tier::Project, "a")).unwrap();
        let path = fixture.file(Tier::Project, "memory.md");
        let odd = "## M-0009: od\u{7}d\n\n- Kind: rule\n\n";
        let text = std::fs::read_to_string(&path).unwrap() + odd;
        std::fs::write(&path, text).unwrap();
        let project = fixture.project.path();
        let expected = [format!(
            "warning: cannot read the section \"M-0009: odd\" of {}",
            path.display()
        )];
        let warned = || fixture.store.warnings.take();
        fixture.store.search(project, None, "", 9).unwrap();
        assert_eq!(warned(), expected);
        fixture.store.show(project, None, "M-0009").unwrap();
        assert_eq!(warned(), expected);
        fixture.add(&request(Tier::Project, "b")).unwrap();
        assert_eq!(warned(), expected);
        assert!(std::fs::read_to_string(&path).unwrap().contains(odd));
    }

    #[test]
    fn show_warns_about_both_tiers_when_the_first_one_has_the_entry() {
        let fixture = Fixture::new();
        let id = fixture.add(&request(Tier::Project, "a")).unwrap();
        let path = fixture.file(Tier::Global, "memory.md");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "## odd\n\n- Kind: rule\n").unwrap();
        fixture
            .store
            .show(fixture.project.path(), None, &id)
            .unwrap();
        assert_eq!(fixture.store.warnings.take().len(), 1);
    }

    #[test]
    fn a_folder_keeps_its_key_after_git_init() {
        let base = tempfile::tempdir().unwrap();
        let folder = base.path().join("app");
        std::fs::create_dir(&folder).unwrap();
        let before = find(&folder).key;
        git(&folder, &["init", "-q"]);
        assert_eq!(find(&folder).key, before);
    }

    #[test]
    fn a_reason_that_would_hide_its_entry_is_refused() {
        let fixture = Fixture::new();
        for reason in ["a\n- Confidence: inferred", "a\r- status: Superseded "] {
            let mut req = request(Tier::Project, "ok");
            req.reason = reason.to_owned();
            assert!(
                matches!(fixture.add(&req), Err(MemoryError::InvalidReason)),
                "{reason:?}"
            );
        }
        let mut req = request(Tier::Project, "ok");
        req.reason = "a\n- Confidence: chosen\n- Note: inferred".to_owned();
        fixture.add(&req).unwrap();
    }

    #[test]
    fn a_retried_supersede_keeps_one_history_section() {
        let fixture = Fixture::new();
        let old = fixture.add(&request(Tier::Project, "old")).unwrap();
        let other = fixture.add(&request(Tier::Project, "other")).unwrap();
        let active = fixture.file(Tier::Project, "memory.md");
        let before = std::fs::read(&active).unwrap();
        fixture
            .store
            .supersede(fixture.project.path(), Tier::Project, &old)
            .unwrap();
        fixture
            .store
            .supersede(fixture.project.path(), Tier::Project, &other)
            .unwrap();
        // The state after a crash between the two writes.
        std::fs::write(&active, before).unwrap();
        let mut req = request(Tier::Project, "new");
        req.supersedes = Some(old.clone());
        let new = fixture.add(&req).unwrap();
        let history = fixture.text(Tier::Project, "history.md");
        assert_eq!(
            history.matches(&format!("## {old}:")).count(),
            1,
            "{history}"
        );
        assert!(
            history.contains(&format!("- Superseded by: {new}\n")),
            "{history}"
        );
        assert!(
            history.contains(&format!("\n\n## {other}: other\n")),
            "{history}"
        );
    }

    #[test]
    fn a_linked_memory_file_leaves_the_history_alone() {
        let fixture = Fixture::new();
        let id = fixture.add(&request(Tier::Project, "a")).unwrap();
        let path = fixture.file(Tier::Project, "memory.md");
        let target = path.with_file_name("target.md");
        std::fs::rename(&path, &target).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &path).unwrap();
        #[cfg(windows)]
        if std::os::windows::fs::symlink_file(&target, &path).is_err() {
            return;
        }
        let mut req = request(Tier::Project, "b");
        req.supersedes = Some(id.clone());
        let errors = [
            fixture.add(&req).map(drop),
            fixture
                .store
                .supersede(fixture.project.path(), Tier::Project, &id),
        ];
        for error in errors {
            let text = error.expect_err("a link").to_string();
            assert!(text.ends_with("memory.md is a link"), "{text}");
        }
        assert!(!fixture.file(Tier::Project, "history.md").exists());
    }

    #[test]
    fn a_replacement_keeps_the_pin() {
        let fixture = Fixture::new();
        let mut req = request(Tier::Project, "old");
        req.pinned = true;
        let old = fixture.add(&req).unwrap();
        let mut req = request(Tier::Project, "new");
        req.supersedes = Some(old);
        let new = fixture.add(&req).unwrap();
        let shown = fixture
            .store
            .show(fixture.project.path(), None, &new)
            .unwrap()
            .unwrap();
        assert!(shown.pinned);
    }

    #[test]
    fn show_finds_a_superseded_entry_of_the_memory_file_before_the_history() {
        let fixture = Fixture::new();
        fixture.add(&request(Tier::Project, "a")).unwrap();
        let path = fixture.file(Tier::Project, "memory.md");
        let text = std::fs::read_to_string(&path).unwrap()
            + "## M-0009: by hand\n\n- Status: superseded\n";
        std::fs::write(&path, text).unwrap();
        let stale = "## M-0009: stale\n\n- Status: superseded\n";
        std::fs::write(fixture.file(Tier::Project, "history.md"), stale).unwrap();
        let shown = fixture
            .store
            .show(fixture.project.path(), None, "M-0009")
            .unwrap()
            .unwrap();
        assert_eq!(
            (shown.title.as_str(), shown.status),
            ("by hand", Status::Superseded)
        );
    }

    #[test]
    fn a_warning_hides_a_heading_that_the_privacy_filter_matches() {
        let fixture = Fixture::new();
        let secret = ["gh", "p_", &"a1".repeat(6)].concat();
        let path = fixture.file(Tier::Global, "memory.md");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, format!("## {secret}\n\n- Kind: rule\n")).unwrap();
        fixture
            .store
            .search(fixture.project.path(), None, "", 9)
            .unwrap();
        let warnings = fixture.store.warnings.take();
        assert!(
            warnings.len() == 1 && !warnings[0].contains(&secret),
            "{warnings:?}"
        );
    }

    #[test]
    fn a_rewrite_keeps_a_byte_order_mark() {
        let fixture = Fixture::new();
        let path = fixture.file(Tier::Global, "memory.md");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "\u{feff}## M-0001: first\n\n## M-0002: second\n").unwrap();
        fixture
            .store
            .supersede(fixture.project.path(), Tier::Global, "M-0001")
            .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text, "\u{feff}## M-0002: second\n");
    }

    #[test]
    fn search_matches_every_word_up_to_the_limit() {
        let fixture = Fixture::new();
        fixture.add(&request(Tier::Global, "Alpha beta")).unwrap();
        fixture.add(&request(Tier::Project, "alpha gamma")).unwrap();
        let project = fixture.project.path();
        let titles = |tier, query, limit| {
            let found = fixture.store.search(project, tier, query, limit).unwrap();
            found
                .into_iter()
                .map(|entry| entry.title)
                .collect::<Vec<_>>()
        };
        assert_eq!(titles(None, "ALPHA", 9), ["alpha gamma", "Alpha beta"]);
        assert_eq!(titles(None, "alpha beta", 9), ["Alpha beta"]);
        assert_eq!(titles(None, "alpha", 1), ["alpha gamma"]);
        assert_eq!(titles(Some(Tier::Global), "", 9), ["Alpha beta"]);
    }
}
