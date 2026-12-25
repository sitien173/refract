//! Port of `server/src/refract/store/board_claims.py`: the claim overlap error, path normalization, and comparison keys.

use serde_json::Value;

use super::{StoreError, repr_str};
use crate::models::{ApiError, ErrorCode};

/// A claimed path overlaps a path that another phase already claims.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimConflict {
    pub path: String,
    pub phase: i64,
    pub other_path: String,
    /// The `invalid_request` API error with the message and the next action of the conflict.
    pub error: ApiError,
}

impl ClaimConflict {
    pub fn new(path: &str, phase: i64, other_path: &str) -> Self {
        let error = ApiError::new(
            ErrorCode::InvalidRequest,
            format!(
                "Claim {} overlaps {}, which phase {phase} claims.",
                repr_str(path),
                repr_str(other_path)
            ),
        )
        .with_next_action(
            "Run the overlapping phases one after the other, or claim disjoint paths.",
        );
        ClaimConflict {
            path: path.to_owned(),
            phase,
            other_path: other_path.to_owned(),
            error,
        }
    }
}

fn invalid(message: String, next_action: &str) -> StoreError {
    StoreError::invalid(message, next_action)
}

const PROJECT_RELATIVE: &str = "Pass project-relative file or directory paths.";

/// Python `posixpath.normpath` of a relative path.
fn normpath(raw: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for component in raw.split('/') {
        if component.is_empty() || component == "." {
            continue;
        }
        if component == ".." {
            if parts.last().is_some_and(|last| *last != "..") {
                parts.pop();
            } else {
                parts.push("..");
            }
        } else {
            parts.push(component);
        }
    }
    if parts.is_empty() {
        ".".to_owned()
    } else {
        parts.join("/")
    }
}

/// Return the POSIX relative form of a claimed path, or fail with `invalid_request`.
pub fn normalize_claim(path: &str) -> Result<String, StoreError> {
    let stripped = super::py_strip(path);
    if stripped.is_empty() || path.contains('\0') {
        return Err(invalid(
            "A claimed path must be a non-empty string.".to_owned(),
            PROJECT_RELATIVE,
        ));
    }
    let raw = stripped.replace('\\', "/");
    let drive = {
        let mut characters = raw.chars();
        matches!((characters.next(), characters.next()), (Some(letter), Some(':')) if letter.is_ascii_alphabetic())
    };
    if raw.starts_with('/') || drive {
        return Err(invalid(
            format!("Claimed path {} is absolute.", repr_str(path)),
            PROJECT_RELATIVE,
        ));
    }
    let normalized = normpath(&raw);
    if normalized == "." || normalized == ".." || normalized.starts_with("../") {
        return Err(invalid(
            format!("Claimed path {} leaves the project.", repr_str(path)),
            PROJECT_RELATIVE,
        ));
    }
    Ok(normalized)
}

/// `normalize_claim` of a JSON value; a value that is not a string is not a claimed path.
pub fn normalize_claim_value(path: &Value) -> Result<String, StoreError> {
    match path {
        Value::String(text) => normalize_claim(text),
        _ => Err(invalid(
            "A claimed path must be a non-empty string.".to_owned(),
            PROJECT_RELATIVE,
        )),
    }
}

/// The comparison key of a normalized path. `casefold` folds case like Python `str.casefold`.
pub fn claim_key(path: &str, casefold: bool) -> String {
    if !casefold {
        return path.to_owned();
    }
    path.chars()
        .flat_map(|character| match character {
            '\u{df}' | '\u{1e9e}' => vec!['s', 's'],
            '\u{3c2}' => vec!['\u{3c3}'],
            '\u{17f}' => vec!['s'],
            other => other.to_lowercase().collect(),
        })
        .collect()
}

/// True when two keys are equal or one is a directory prefix of the other.
pub fn keys_overlap(left: &str, right: &str) -> bool {
    left == right
        || left.starts_with(&format!("{right}/"))
        || right.starts_with(&format!("{left}/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_normalize_to_the_posix_relative_form() {
        assert_eq!(normalize_claim("./src//tools/").unwrap(), "src/tools");
        assert_eq!(normalize_claim(" src\\a.py ").unwrap(), "src/a.py");
        assert_eq!(normalize_claim("a/b/../c").unwrap(), "a/c");
        assert_eq!(normalize_claim("a\u{e9}").unwrap(), "a\u{e9}");
    }

    #[test]
    fn invalid_paths_fail_with_invalid_request() {
        for path in [
            "", "  ", "/abs", "C:\\x", "c:x", "..", "../x", "a/../..", ".", "a\0b",
        ] {
            let error = normalize_claim(path).unwrap_err();
            assert_eq!(
                error.api_error().unwrap().code,
                ErrorCode::InvalidRequest,
                "{path:?}"
            );
        }
        let error = normalize_claim("/abs").unwrap_err();
        assert_eq!(error.to_string(), "Claimed path '/abs' is absolute.");
        let error = normalize_claim_value(&Value::from(5)).unwrap_err();
        assert_eq!(error.api_error().unwrap().code, ErrorCode::InvalidRequest);
    }

    #[test]
    fn keys_overlap_by_whole_segments_only() {
        assert!(keys_overlap("src", "src"));
        assert!(keys_overlap("src", "src/a.py"));
        assert!(keys_overlap("src/a.py", "src"));
        assert!(!keys_overlap("src/a", "src/ab.py"));
        assert!(!keys_overlap("src", "srcs"));
    }

    #[test]
    fn casefold_changes_the_key_only_when_asked() {
        assert_eq!(claim_key("Src/A", false), "Src/A");
        assert_eq!(claim_key("Src/A", true), "src/a");
        assert_eq!(claim_key("Stra\u{df}e", true), "strasse");
    }

    #[test]
    fn a_conflict_names_both_paths_and_the_other_phase() {
        let conflict = ClaimConflict::new("src/a", 2, "src");
        assert_eq!(
            conflict.error.message,
            "Claim 'src/a' overlaps 'src', which phase 2 claims."
        );
        assert_eq!(conflict.error.code, ErrorCode::InvalidRequest);
        assert_eq!(
            conflict.error.next_action,
            "Run the overlapping phases one after the other, or claim disjoint paths."
        );
        assert_eq!(
            (
                conflict.phase,
                conflict.path.as_str(),
                conflict.other_path.as_str()
            ),
            (2, "src/a", "src")
        );
    }
}
