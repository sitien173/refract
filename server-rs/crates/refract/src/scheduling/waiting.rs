//! Port of `server/src/refract/scheduling/waiting.py`: wait for jobs. Subscribe to the hub before the first database
//! read, then read again on every signal.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use tokio::time::Instant;

use crate::models::{ApiError, ErrorCode, JobView, LIST_JOB_ID_ACTION, UNKNOWN_JOB_MESSAGE};
use crate::runner::api_error;
use crate::scheduling::hub::Hub;
use crate::store::Database;

pub const MAX_WAIT_JOBS: usize = 16;

/// The IDs as a list. It fails with `invalid_request` unless there are 1 to `MAX_WAIT_JOBS` distinct ones.
pub fn validate_job_ids(job_ids: &[String]) -> Result<Vec<String>, ApiError> {
    let distinct: HashSet<&String> = job_ids.iter().collect();
    if job_ids.is_empty() || job_ids.len() > MAX_WAIT_JOBS || distinct.len() != job_ids.len() {
        return Err(ApiError::new(
            ErrorCode::InvalidRequest,
            format!("wait takes between 1 and {MAX_WAIT_JOBS} distinct job IDs."),
        )
        .with_next_action(format!("Pass 1 to {MAX_WAIT_JOBS} distinct job IDs.")));
    }
    Ok(job_ids.to_vec())
}

/// `ready` is true when `job` is terminal or has an open question. It is false when the wait timed out.
#[derive(Clone, Debug, PartialEq)]
pub struct WaitResult {
    pub job: JobView,
    pub ready: bool,
}

/// Return the first listed job that is terminal or has an open question, else the first job on timeout.
///
/// A job that finished earlier, or that a restart interrupted, is reported at once. A `timeout` of zero waits
/// without a limit.
pub async fn wait_jobs(
    database: &Database,
    hub: &Arc<Hub>,
    is_closing: &(dyn Fn() -> bool + Send + Sync),
    job_ids: &[String],
    timeout: Duration,
) -> Result<WaitResult, ApiError> {
    let ids = validate_job_ids(job_ids)?;
    let deadline = (!timeout.is_zero()).then(|| Instant::now() + timeout);
    let subscription = hub.subscribe(ids.clone());
    loop {
        subscription.clear();
        let snapshot = database.wait_snapshot(&ids).await.map_err(api_error)?;
        if snapshot.iter().any(|(job, _)| job.is_none()) {
            return Err(ApiError::new(ErrorCode::UnknownJob, UNKNOWN_JOB_MESSAGE)
                .with_next_action(LIST_JOB_ID_ACTION));
        }
        let resolved: Vec<(JobView, bool)> = snapshot
            .into_iter()
            .filter_map(|(job, has_question)| job.map(|job| (job, has_question)))
            .collect();
        if let Some((job, _)) = resolved
            .iter()
            .find(|(job, has_question)| job.state.is_terminal() || *has_question)
        {
            return Ok(WaitResult {
                job: job.clone(),
                ready: true,
            });
        }
        let remaining = deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
        if is_closing() || remaining.is_some_and(|left| left.is_zero()) {
            return Ok(WaitResult {
                job: resolved[0].0.clone(),
                ready: false,
            });
        }
        subscription.wait(remaining).await;
    }
}
