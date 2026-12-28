//! Every memory of one Refract home for a person to read: the global tier, then each repository. It only reads, and
//! it hides each text that the privacy filter refuses.

use std::cmp::Reverse;
use std::collections::HashSet;
use std::io;
use std::path::Path;

use super::entry::{heading, parse, split};
use super::store::{ACTIVE, HISTORY, load, records, shown};
use super::{Entry, Status, Tier};

/// The memory of the user or of one repository.
#[derive(Debug)]
pub struct Scope {
    pub tier: Tier,
    /// The directory name of a repository, or empty for the global tier.
    pub key: String,
    /// The repository that the file header names, or empty.
    pub root: String,
    /// Pinned entries first, then the newest first.
    pub active: Vec<Entry>,
    /// The newest first.
    pub superseded: Vec<Entry>,
    /// The headings of the sections that cannot be read.
    pub unreadable: Vec<String>,
    /// Why a file of this scope gave nothing.
    pub error: Option<String>,
}

/// The global tier, also when it is empty, and each repository that has something to show.
pub fn list(home: &Path) -> io::Result<Vec<Scope>> {
    let memory = home.join("memory");
    let mut scopes = vec![read(&memory.join("global"), Tier::Global, String::new())];
    let directories = match std::fs::read_dir(memory.join("projects")) {
        Ok(entries) => entries.collect::<io::Result<Vec<_>>>()?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error),
    };
    let mut projects: Vec<Scope> = directories
        .into_iter()
        .filter(|entry| entry.path().is_dir())
        .map(|entry| {
            let key = entry.file_name().to_string_lossy().into_owned();
            read(&entry.path(), Tier::Project, key)
        })
        .filter(|scope| {
            !(scope.active.is_empty()
                && scope.superseded.is_empty()
                && scope.unreadable.is_empty()
                && scope.error.is_none())
        })
        .collect();
    projects.sort_by(|a, b| (&a.root, &a.key).cmp(&(&b.root, &b.key)));
    scopes.extend(projects);
    Ok(scopes)
}

fn read(directory: &Path, tier: Tier, key: String) -> Scope {
    let mut scope = Scope {
        tier,
        key,
        root: String::new(),
        active: Vec::new(),
        superseded: Vec::new(),
        unreadable: Vec::new(),
        error: None,
    };
    for (name, status) in [(ACTIVE, Status::Active), (HISTORY, Status::Superseded)] {
        let file = match load(&directory.join(name)) {
            Ok(file) => file,
            Err(error) => {
                scope.error = Some(format!("cannot read {name}: {error}"));
                continue;
            }
        };
        let (header, sections) = split(&file);
        if scope.root.is_empty() {
            scope.root = root(header);
        }
        for section in sections {
            if parse(section, tier, status).is_none() {
                scope.unreadable.push(shown(&heading(section)).to_owned());
            }
        }
        for record in records(&file, tier, status) {
            match record.entry.status {
                Status::Active => scope.active.push(record.entry),
                Status::Superseded => scope.superseded.push(record.entry),
            }
        }
    }
    // The store reads the first active entry of an ID. A crash between its two writes leaves an entry in both files.
    let mut seen = HashSet::new();
    scope.active.retain(|entry| seen.insert(entry.id.clone()));
    scope.superseded.retain(|entry| !seen.contains(&entry.id));
    // A file grows at its end, so entries of one day keep the last one first.
    scope.active.reverse();
    scope
        .active
        .sort_by_key(|entry| (!entry.pinned, Reverse(entry.date.clone())));
    scope.superseded.reverse();
    // A user can write the files by hand, past the filter of the write commands. The sort above needs the date.
    for entry in scope.active.iter_mut().chain(&mut scope.superseded) {
        for text in [&mut entry.title, &mut entry.date, &mut entry.reason] {
            *text = shown(text).to_owned();
        }
    }
    scope
}

fn root(header: &[u8]) -> String {
    String::from_utf8_lossy(header)
        .lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix("<!-- root: ")?
                .strip_suffix(" -->")
        })
        .unwrap_or_default()
        .to_owned()
}
