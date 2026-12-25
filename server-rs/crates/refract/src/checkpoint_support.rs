//! The checkpoint settings, store path, and error mapping that the MCP tools and the dashboard share.

use std::path::{Path, PathBuf};

use crate::checkpoints::{CASEFOLD_PATHS, CheckpointError, CheckpointPolicy};
use crate::config::Config;
use crate::models::{ApiError, ErrorCode};
use crate::store::Database;

/// Claims compare case-insensitive paths on the platforms whose default file systems ignore case.
pub const CASEFOLD_CLAIMS: bool = CASEFOLD_PATHS;
pub const MAX_LISTED_PATHS: usize = 20;

pub fn checkpoint_policy(config: &Config) -> CheckpointPolicy {
    let settings = &config.checkpoint;
    CheckpointPolicy {
        max_bytes: settings.max_bytes,
        max_file_bytes: settings.max_file_bytes,
        exclude: settings.exclude.clone(),
        patch_exclude: settings.patch_exclude.clone(),
    }
}

pub fn checkpoint_store(database: &Database, project_id: &str) -> PathBuf {
    database
        .results_dir()
        .parent()
        .unwrap_or_else(|| Path::new(""))
        .join("checkpoints")
        .join(project_id)
}

/// The paths of a message: the first `MAX_LISTED_PATHS` and a count of the rest.
pub fn listed(paths: &[String]) -> String {
    let shown = paths[..paths.len().min(MAX_LISTED_PATHS)].join(", ");
    if paths.len() <= MAX_LISTED_PATHS {
        shown
    } else {
        format!("{shown}, and {} more", paths.len() - MAX_LISTED_PATHS)
    }
}

/// Map a checkpoint failure of capture, diff, or restore to the error that the caller returns.
pub fn checkpoint_failure(error: CheckpointError) -> ApiError {
    match error {
        CheckpointError::Api(error) => error,
        CheckpointError::TooLarge {
            total,
            limit,
            largest,
        } => {
            let largest: Vec<String> = largest
                .iter()
                .map(|(path, size)| format!("{path} ({size} bytes)"))
                .collect();
            ApiError::new(
                ErrorCode::CheckpointTooLarge,
                format!(
                    "Capture needs {total} bytes, above max_bytes {limit}. Largest: {}.",
                    largest.join(", ")
                ),
            )
            .with_next_action(
                "Add the large paths to [checkpoint] exclude in <repo>/.refract/config.toml, then capture again.",
            )
        }
        CheckpointError::Conflict { paths, reason } => ApiError::new(
            ErrorCode::InvalidState,
            format!("{reason}: {}.", listed(&paths)),
        )
        .with_next_action(
            "Capture a new checkpoint and pass it as expected, or limit paths to the files to restore.",
        ),
        CheckpointError::Missing(message) => ApiError::new(ErrorCode::InvalidState, message)
            .with_next_action("Capture a new checkpoint."),
        CheckpointError::Value(message) => ApiError::new(ErrorCode::InvalidRequest, message)
            .with_next_action("Pass project-relative paths inside the project."),
        CheckpointError::Io(error) => ApiError::internal(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::*;

    #[test]
    fn a_checkpoint_failure_maps_to_the_error_that_the_caller_returns() {
        let large = checkpoint_failure(CheckpointError::TooLarge {
            total: 90,
            limit: 50,
            largest: vec![("big.bin".to_owned(), 80), ("a.txt".to_owned(), 10)],
        });
        assert_eq!(large.code, ErrorCode::CheckpointTooLarge);
        assert_eq!(
            large.message,
            "Capture needs 90 bytes, above max_bytes 50. Largest: big.bin (80 bytes), a.txt (10 bytes)."
        );
        assert_eq!(
            large.next_action,
            "Add the large paths to [checkpoint] exclude in <repo>/.refract/config.toml, then capture again."
        );
        let conflict = || CheckpointError::Conflict {
            paths: vec!["a".to_owned(), "b".to_owned()],
            reason: "A path is in the way".to_owned(),
        };
        let blocked = checkpoint_failure(conflict());
        assert_eq!(
            (blocked.code, blocked.message.as_str()),
            (ErrorCode::InvalidState, "A path is in the way: a, b.")
        );
        assert_eq!(
            checkpoint_failure(conflict()).next_action,
            "Capture a new checkpoint and pass it as expected, or limit paths to the files to restore."
        );
        let missing = checkpoint_failure(CheckpointError::Missing("gone".to_owned()));
        assert_eq!(
            (missing.code, missing.next_action.as_str()),
            (ErrorCode::InvalidState, "Capture a new checkpoint.")
        );
        let value = checkpoint_failure(CheckpointError::Value("unsafe".to_owned()));
        assert_eq!(
            (value.code, value.next_action.as_str()),
            (
                ErrorCode::InvalidRequest,
                "Pass project-relative paths inside the project."
            )
        );
        let passed = ApiError::new(ErrorCode::InvalidPath, "git failed");
        assert_eq!(
            checkpoint_failure(CheckpointError::Api(passed.clone())),
            passed
        );
        let io = checkpoint_failure(CheckpointError::Io(io::Error::other("disk")));
        assert_eq!(io.code, ErrorCode::InternalError);
    }

    #[test]
    fn a_list_of_paths_shows_the_first_twenty_and_counts_the_rest() {
        let paths: Vec<String> = (0..22).map(|index| format!("p{index}")).collect();
        let expected: Vec<String> = (0..20).map(|index| format!("p{index}")).collect();
        assert_eq!(
            listed(&paths),
            format!("{}, and 2 more", expected.join(", "))
        );
        assert_eq!(listed(&paths[..20]), expected.join(", "));
        assert_eq!(listed(&[]), "");
    }

    #[test]
    fn the_policy_and_the_store_follow_the_configuration_and_the_database() {
        let mut config = Config::new("/home");
        config.checkpoint.max_bytes = 5;
        config.checkpoint.max_file_bytes = 3;
        config.checkpoint.exclude = vec!["*.log".to_owned()];
        config.checkpoint.patch_exclude = vec!["*.lock".to_owned()];
        assert_eq!(
            checkpoint_policy(&config),
            CheckpointPolicy {
                max_bytes: 5,
                max_file_bytes: 3,
                exclude: vec!["*.log".to_owned()],
                patch_exclude: vec!["*.lock".to_owned()],
            }
        );
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("refract.db")).unwrap();
        assert_eq!(
            checkpoint_store(&db, "proj"),
            dir.path().join("checkpoints").join("proj")
        );
    }
}
