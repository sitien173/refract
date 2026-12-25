//! Port of `server/src/refract/store/board_views.py`: read-only views of a plan board: phases, posts, debt rows, and checkpoint rows.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{Map, Value};

/// One phase row of a board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PhaseView {
    pub number: i64,
    pub title: String,
    pub status: String,
    pub files: Vec<String>,
    pub depends_on: Vec<i64>,
    pub base_checkpoint: Option<String>,
    pub impl_checkpoint: Option<String>,
    pub impl_job: Option<String>,
    pub review_job: Option<String>,
    pub updated_at: String,
    pub summary: Option<String>,
    pub spec_status: Option<String>,
    pub quality_status: Option<String>,
}

/// A board with its phases and claims.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BoardView {
    pub id: String,
    pub project_id: String,
    pub slug: String,
    pub status: String,
    pub revision: i64,
    pub state: Map<String, Value>,
    pub phases: Vec<PhaseView>,
    /// The claimed paths of each phase, in path order.
    pub claims: BTreeMap<i64, Vec<String>>,
    pub created_at: String,
    pub updated_at: String,
}

/// One post of a board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PostView {
    pub id: i64,
    pub board_id: String,
    pub phase: Option<i64>,
    pub author_kind: String,
    pub author_job_id: Option<String>,
    pub kind: String,
    pub body: String,
    pub mentions: Vec<String>,
    pub created_at: String,
}

/// One debt row of a board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DebtView {
    pub id: i64,
    pub board_id: String,
    pub phase: i64,
    pub item: String,
    pub owner: String,
    pub created_at: String,
}

/// One checkpoint row of a board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckpointView {
    pub id: String,
    pub board_id: String,
    pub phase: Option<i64>,
    pub label: String,
    pub manifest_sha: String,
    pub files: i64,
    pub bytes: i64,
    pub created_at: String,
    /// `checkout` or `workspace`.
    pub source: String,
    /// The paths that a workspace checkpoint covers; None when no scope was recorded.
    pub paths: Option<Vec<String>>,
}
