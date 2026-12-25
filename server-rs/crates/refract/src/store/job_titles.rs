//! Port of `server/src/refract/store/job_titles.py`: short dashboard labels for a job and the head of an error.

use serde_json::Value;

use super::{Row, py_is_space, py_splitlines, py_strip};
use crate::logging_setup::redact_text;

pub const MAX_TITLE_CHARS: usize = 80;
pub const MAX_ERROR_HEAD_CHARS: usize = 200;
/// Columns and joins that a query adds to read a title; `with_title` turns them into `title` and drops them.
pub const TITLE_COLUMNS: &str = "b.slug AS board_slug, ph.title AS phase_title, j.phase AS board_phase, substr(j.prompt, 1, 600) AS prompt_head";
pub const TITLE_JOINS: &str = " LEFT JOIN boards b ON b.id = j.board_id LEFT JOIN phases ph ON ph.board_id = j.board_id AND ph.number = j.phase";

fn cut(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let head: String = text.chars().take(limit - 1).collect();
    let trimmed = head.trim_end_matches(py_is_space);
    format!("{trimmed}\u{2026}")
}

/// Remove the leading Markdown marks (`#`, `>`, `*`, `-`) with the spaces between them.
fn strip_markup(line: &str) -> &str {
    let is_mark = |character: char| matches!(character, '#' | '>' | '*' | '-');
    if !line.starts_with(is_mark) {
        return line;
    }
    line.trim_start_matches(|character: char| is_mark(character) || py_is_space(character))
}

fn collapse_spaces(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut in_space = false;
    for character in line.chars() {
        if py_is_space(character) {
            if !in_space {
                out.push(' ');
            }
            in_space = true;
        } else {
            out.push(character);
            in_space = false;
        }
    }
    out
}

fn first_line(text: Option<&str>) -> Option<String> {
    for raw in py_splitlines(text.unwrap_or("")) {
        let line = py_strip(raw);
        if line.is_empty() || line.starts_with("```") {
            continue;
        }
        let line = collapse_spaces(strip_markup(line));
        let line = py_strip(&line);
        if !line.is_empty() {
            return Some(line.to_owned());
        }
    }
    None
}

/// `<slug> \u{b7} Phase <N>: <title>` for a board job, else the first prompt line without Markdown marks, or None.
pub fn job_title(
    board_slug: Option<&str>,
    phase: Option<i64>,
    phase_title: Option<&str>,
    prompt_head: Option<&str>,
) -> Option<String> {
    if let (Some(slug), Some(phase)) = (board_slug.filter(|slug| !slug.is_empty()), phase) {
        let label = match phase_title.filter(|title| !title.is_empty()) {
            Some(title) => format!("Phase {phase}: {title}"),
            None => format!("Phase {phase}"),
        };
        return Some(cut(&format!("{slug} \u{b7} {label}"), MAX_TITLE_CHARS));
    }
    first_line(prompt_head).map(|line| cut(&redact_text(&line), MAX_TITLE_CHARS))
}

/// The row with `title` set and the helper columns from `TITLE_COLUMNS` removed.
pub fn with_title(mut row: Row) -> Row {
    let mut take = |key: &str| row.shift_remove(key);
    let slug = take("board_slug");
    let phase_title = take("phase_title");
    let phase = take("board_phase");
    let head = take("prompt_head");
    let title = job_title(
        slug.as_ref().and_then(Value::as_str),
        phase.as_ref().and_then(Value::as_i64),
        phase_title.as_ref().and_then(Value::as_str),
        head.as_ref().and_then(Value::as_str),
    );
    row.insert("title".to_owned(), title.map_or(Value::Null, Value::String));
    row
}

/// The first non-empty line of a job error, redacted and cut, or None.
pub fn error_head(error: Option<&str>) -> Option<String> {
    first_line(error).map(|line| cut(&redact_text(&line), MAX_ERROR_HEAD_CHARS))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_board_job_title_names_the_slug_and_the_phase() {
        assert_eq!(
            job_title(Some("wave"), Some(2), Some("Tools"), Some("x")).as_deref(),
            Some("wave \u{b7} Phase 2: Tools")
        );
        assert_eq!(
            job_title(Some("wave"), Some(2), None, None).as_deref(),
            Some("wave \u{b7} Phase 2")
        );
        assert_eq!(
            job_title(Some("wave"), Some(2), Some(""), None).as_deref(),
            Some("wave \u{b7} Phase 2")
        );
    }

    #[test]
    fn a_plain_job_title_is_the_first_prompt_line_without_markdown() {
        assert_eq!(
            job_title(None, None, None, Some("```py\n\n## # Fix  the   bug\nmore")).as_deref(),
            Some("Fix the bug")
        );
        assert_eq!(job_title(None, None, None, Some("   \n\n")), None);
        assert_eq!(job_title(None, None, None, None), None);
        assert_eq!(job_title(None, None, None, Some("- > * ")), None);
        assert_eq!(
            job_title(None, None, None, Some("use api_key=abc123 now")).as_deref(),
            Some("use api_key=[REDACTED] now")
        );
    }

    #[test]
    fn long_titles_are_cut_with_an_ellipsis_at_the_limit() {
        let title = job_title(None, None, None, Some(&"a ".repeat(100))).unwrap();
        assert_eq!(title.chars().count(), MAX_TITLE_CHARS);
        assert!(title.ends_with('\u{2026}'));
        assert!(title.chars().count() <= MAX_TITLE_CHARS);
        let exact = "b".repeat(MAX_TITLE_CHARS);
        assert_eq!(job_title(None, None, None, Some(&exact)).unwrap(), exact);
    }

    #[test]
    fn with_title_drops_the_helper_columns_and_keeps_the_rest() {
        let mut row = Row::new();
        row.insert("id".into(), Value::from("j"));
        row.insert("board_slug".into(), Value::Null);
        row.insert("phase_title".into(), Value::Null);
        row.insert("board_phase".into(), Value::Null);
        row.insert("prompt_head".into(), Value::from("# Hello"));
        let row = with_title(row);
        assert_eq!(row.keys().collect::<Vec<_>>(), ["id", "title"]);
        assert_eq!(row["title"], "Hello");
    }

    #[test]
    fn an_error_head_is_the_first_line_redacted_and_cut() {
        assert_eq!(error_head(Some("\n boom \nlater")).as_deref(), Some("boom"));
        assert_eq!(error_head(Some("")), None);
        assert_eq!(error_head(None), None);
        let head = error_head(Some(&"x".repeat(300))).unwrap();
        assert_eq!(head.chars().count(), MAX_ERROR_HEAD_CHARS);
        assert!(head.ends_with('\u{2026}'));
    }
}
