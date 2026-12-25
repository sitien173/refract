//! Port of `server/src/refract/runner/instructions.py`: the progress-steps instruction for one attempt and the
//! run folder that carries it.

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// The progress-steps instruction that Refract adds to the instruction text of every worker.
pub const STEPS_INSTRUCTION: &str = concat!(
    "## Progress steps\n",
    "\n",
    "Report live step progress by piping `{\"steps\":[{\"title\":\"...\",\"status\":\"...\"}]}` as UTF-8 JSON ",
    "to `refract update-steps`.\n",
    "Run it as a shell command. Do not call a built-in step, plan, or task tool, ",
    "because it does not report to Refract.\n",
    "Send the full ordered list of 1 to 12 short step titles at the start, on each step change, ",
    "and with all steps `done` before the final reply.\n",
    "Valid statuses are `pending`, `in_progress`, `done`, `skipped`, and `failed`.\n",
    "A failed call never stops the work.\n",
    "Keep the ask URL and token values out of all output."
);

const AGY_SESSIONS: &str = "agy-sessions";

/// The run folder that one agy worker session keeps across jobs.
///
/// Agy stores the first `--add-dir` of a conversation as its default command folder and keeps it on resume, so
/// this folder must outlive the attempt.
pub fn agy_session_dir(
    home: &Path,
    project_id: &str,
    session: &str,
    agent: &str,
    target_key: &str,
) -> PathBuf {
    let key = format!("{project_id}\0{session}\0{agent}\0{target_key}");
    let digest = Sha256::digest(key.as_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    home.join(AGY_SESSIONS).join(&hex[..32])
}

/// Delete one attempt's run folder, then its job folder when it is empty. A file held open on Windows stays.
///
/// An agy session folder stays for the next job of the session.
pub fn remove_run_dir(run_dir: &Path) {
    let parent = run_dir.parent();
    if parent
        .and_then(Path::file_name)
        .is_some_and(|name| name == AGY_SESSIONS)
    {
        return;
    }
    let _ = std::fs::remove_dir_all(run_dir);
    if let Some(parent) = parent {
        // `remove_dir` fails when the folder holds something, like `Path.rmdir`.
        let _ = std::fs::remove_dir(parent);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::drivers::instruction_args;

    const TEXT: &str =
        "Agent body.\n\n## Rule: testing\n\nRun the tests. Use \"quotes\" and \u{fc}n\u{ef}code.";

    fn sha256_hex(text: &str) -> String {
        Sha256::digest(text.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// Port of `test_steps_instruction_meets_size_and_content_contract`.
    #[test]
    fn steps_instruction_meets_size_and_content_contract() {
        assert!(!STEPS_INSTRUCTION.is_empty() && STEPS_INSTRUCTION.len() < 1_000);
        for needle in [
            "{\"steps\":[{\"title\":\"...\",\"status\":\"...\"}]}",
            "UTF-8 JSON",
            "refract update-steps",
            "shell command",
            "built-in",
            "Do not call a built-in step, plan, or task tool",
            "pending",
            "in_progress",
            "done",
            "skipped",
            "failed",
            "start",
            "step change",
            "final reply",
            "never stops the work",
            "token values",
        ] {
            assert!(STEPS_INSTRUCTION.contains(needle), "{needle}");
        }
        assert!(!STEPS_INSTRUCTION.contains("http://"));
        assert!(!STEPS_INSTRUCTION.contains("REFRACT_ASK_TOKEN"));
    }

    /// The length and the SHA-256 come from the Python constant, so the text is the same byte for byte.
    #[test]
    fn steps_instruction_equals_the_python_text() {
        assert_eq!(STEPS_INSTRUCTION.len(), 563);
        assert_eq!(
            sha256_hex(STEPS_INSTRUCTION),
            "c7aa68f44be601d50f61bdc54039cca42111f6195e06f7faa32c662a499b4529"
        );
    }

    /// The names come from `agy_session_dir` of Python.
    #[test]
    fn the_agy_session_folder_name_equals_the_python_name() {
        let dir = agy_session_dir(Path::new("home"), "project", "session", "agent", "target");
        assert_eq!(
            dir,
            Path::new("home")
                .join("agy-sessions")
                .join("546eed59caa0bf222fac9562521afdb7")
        );
        let accented = agy_session_dir(Path::new("home"), "p\u{e9}", "s", "a", "t");
        assert_eq!(
            accented.file_name().unwrap().to_string_lossy(),
            "9a6596d65f5a8f3ffbe6183f24a583fb"
        );
    }

    #[test]
    fn remove_run_dir_removes_the_attempt_and_the_empty_job_folder() {
        let dir = tempfile::tempdir().unwrap();
        let run_dir = dir.path().join("runs").join("job").join("1");
        instruction_args("claude", TEXT, &run_dir).unwrap();

        remove_run_dir(&run_dir);

        assert!(!dir.path().join("runs").join("job").exists());
        assert!(dir.path().join("runs").is_dir());
    }

    #[test]
    fn remove_run_dir_keeps_a_job_folder_that_holds_another_attempt() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("runs").join("job").join("1");
        let second = dir.path().join("runs").join("job").join("2");
        instruction_args("claude", TEXT, &first).unwrap();
        instruction_args("claude", TEXT, &second).unwrap();

        remove_run_dir(&first);

        assert!(!first.exists());
        assert!(second.join("instructions.md").is_file());
    }

    #[test]
    fn remove_run_dir_keeps_an_agy_session_folder() {
        let dir = tempfile::tempdir().unwrap();
        let run_dir = agy_session_dir(dir.path(), "project", "session", "agent", "target");
        instruction_args("agy", TEXT, &run_dir).unwrap();

        remove_run_dir(&run_dir);

        assert!(run_dir.join("agy").join("AGENTS.md").is_file());
    }

    #[test]
    fn remove_run_dir_of_a_missing_folder_does_nothing() {
        let dir = tempfile::tempdir().unwrap();
        remove_run_dir(&dir.path().join("runs").join("job").join("1"));
    }
}
