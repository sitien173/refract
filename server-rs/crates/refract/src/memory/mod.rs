//! The user memory layer: Markdown files under the Refract home, one directory for the user and one for each
//! repository. The files are the store, so a user can read and edit them by hand.

mod entry;
mod listing;
mod privacy;
mod store;
mod summary;

use std::fmt;
use std::io;
use std::path::Path;

use clap::ValueEnum;
pub use listing::{Scope, list};
use store::Store;

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Tier {
    Global,
    Project,
}

impl Tier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Project => "project",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Kind {
    Preference,
    Decision,
    Constraint,
    Style,
}

impl Kind {
    const ALL: [Self; 4] = [
        Self::Preference,
        Self::Decision,
        Self::Constraint,
        Self::Style,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Preference => "preference",
            Self::Decision => "decision",
            Self::Constraint => "constraint",
            Self::Style => "style",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Confidence {
    /// The user said it.
    Stated,
    /// The user selected it from presented options.
    Chosen,
    /// Claude deduced it. The summary never includes it.
    Inferred,
}

impl Confidence {
    const ALL: [Self; 3] = [Self::Stated, Self::Chosen, Self::Inferred];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stated => "stated",
            Self::Chosen => "chosen",
            Self::Inferred => "inferred",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Active,
    Superseded,
}

impl Status {
    const ALL: [Self; 2] = [Self::Active, Self::Superseded];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Superseded => "superseded",
        }
    }
}

#[derive(Clone, Debug)]
pub struct AddRequest {
    pub tier: Tier,
    pub kind: Kind,
    pub confidence: Confidence,
    pub title: String,
    pub reason: String,
    pub supersedes: Option<String>,
    pub pinned: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub tier: Tier,
    pub id: String,
    pub kind: Kind,
    pub status: Status,
    /// `YYYY-MM-DD`, or empty for a hand-written entry.
    pub date: String,
    pub confidence: Confidence,
    pub title: String,
    pub reason: String,
    pub pinned: bool,
}

#[derive(Debug)]
pub enum MemoryError {
    /// The name of the rule that matched. It never holds the matched text.
    Privacy(&'static str),
    InvalidTitle,
    InvalidReason,
    Locked,
    /// The directory is in a Git repository, and git did not name it.
    ProjectUnknown,
    UnknownId,
    NoFreeId,
    Io(io::Error),
}

impl fmt::Display for MemoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Privacy(rule) => write!(f, "refused by the privacy rule: {rule}"),
            Self::InvalidTitle => {
                f.write_str("the title must be one non-blank line with no control character")
            }
            Self::InvalidReason => {
                f.write_str(
                "a line of the reason cannot start with \"## \" or \"<!--\", or be a \
                 \"- Confidence: inferred\" or \"- Status: superseded\" field",
            )
            }
            Self::Locked => f.write_str("memory is locked, try again"),
            Self::ProjectUnknown => f.write_str(
                "cannot identify the project: it is in a Git repository, but git failed, timed out, \
                 or is not installed",
            ),
            Self::UnknownId => f.write_str("no active entry has this ID in this tier"),
            Self::NoFreeId => f.write_str("no free entry ID was found"),
            Self::Io(error) => write!(f, "cannot use the memory files: {error}"),
        }
    }
}

impl std::error::Error for MemoryError {}

impl From<io::Error> for MemoryError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Run `action` and print on standard error what the store warns about, also when the action fails.
fn with_store<T>(action: impl FnOnce(&Store) -> T) -> T {
    let store = Store::from_env();
    let result = action(&store);
    for warning in store.warnings.take() {
        eprintln!("{warning}");
    }
    result
}

/// Add an entry and return its ID. Print a warning to standard error when the tier holds too many entries.
pub fn add(project: &Path, req: &AddRequest) -> Result<String, MemoryError> {
    let (id, warning) = with_store(|store| store.add(project, req))?;
    if let Some(warning) = warning {
        eprintln!("{warning}");
    }
    Ok(id)
}

/// Move the active entry `id` to the history of its tier.
pub fn supersede(project: &Path, tier: Tier, id: &str) -> Result<(), MemoryError> {
    with_store(|store| store.supersede(project, tier, id))
}

/// The tiers that hold an active entry with `id`, the project tier first.
pub fn active_tiers(project: &Path, id: &str) -> Result<Vec<Tier>, MemoryError> {
    with_store(|store| store.active_tiers(project, id))
}

/// Active entries that hold every word of `query`, project entries first.
pub fn search(
    project: &Path,
    tier: Option<Tier>,
    query: &str,
    limit: usize,
) -> Result<Vec<Entry>, MemoryError> {
    with_store(|store| store.search(project, tier, query, limit))
}

/// The entry with `id`, of one tier or of both. An active entry wins over a superseded one.
pub fn show(project: &Path, tier: Option<Tier>, id: &str) -> Result<Option<Entry>, MemoryError> {
    with_store(|store| store.show(project, tier, id))
}

/// The block for the start of a session, of at most `max_bytes`. Empty when there is nothing to say.
pub fn summary(project: &Path, max_bytes: usize) -> Result<String, MemoryError> {
    with_store(|store| summary::build(store, project, max_bytes))
}
