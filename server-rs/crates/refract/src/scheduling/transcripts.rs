//! The transcripts of a host session, as a sign of life. Only paths and modification times are read, never content.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The most entries that one scan of a `subagents` directory reads.
const MAX_SCAN_ENTRIES: usize = 4096;

/// The path of a session transcript, or None when the daemon must not use it: it is not an absolute local `.jsonl`
/// file path, or it holds `..`. A UNC or device path is refused before any file system call, because a `stat` of it
/// can send Windows credentials to another host.
pub fn session_transcript(text: &str) -> Option<PathBuf> {
    let separator = |c: char| c == '/' || c == '\\';
    let mut start = text.chars();
    let remote = start.next().is_some_and(separator) && start.next().is_some_and(separator);
    // Windows drops trailing dots and spaces, so ".. " also names the parent.
    let parent = text
        .split(separator)
        .any(|part| part.starts_with("..") && part.trim_end_matches(['.', ' ']).is_empty());
    let path = Path::new(text);
    let usable = !remote
        && !parent
        && !text.chars().any(char::is_control)
        && path.is_absolute()
        && text.ends_with(".jsonl")
        && path.file_stem().is_some();
    usable.then(|| path.to_path_buf())
}

/// The seconds since the newest modification of `<transcript without .jsonl>/subagents/agent-*.jsonl`, or None
/// without such a file. A time in the future counts as now. Links are not followed.
pub fn seconds_since_agent_activity(transcript: &Path) -> Option<f64> {
    let directory = transcript.with_extension("").join("subagents");
    if !fs::symlink_metadata(&directory).ok()?.is_dir() {
        return None;
    }
    let newest = fs::read_dir(&directory)
        .ok()?
        .take(MAX_SCAN_ENTRIES)
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("agent-") && name.ends_with(".jsonl"))
        })
        // The metadata of a directory entry is that of the link itself, so a link is not a file here.
        .filter_map(|entry| entry.metadata().ok().filter(fs::Metadata::is_file))
        .filter_map(|metadata| metadata.modified().ok())
        .max()?;
    Some(
        SystemTime::now()
            .duration_since(newest)
            .map_or(0.0, |age| age.as_secs_f64()),
    )
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn touch(path: &Path, modified: SystemTime) {
        fs::write(path, "{}").unwrap();
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(modified).unwrap();
    }

    #[test]
    fn a_host_transcript_time_in_the_future_counts_as_now() {
        let dir = tempfile::tempdir().unwrap();
        let agents = dir.path().join("s").join("subagents");
        fs::create_dir_all(&agents).unwrap();
        let session = dir.path().join("s.jsonl");
        assert_eq!(seconds_since_agent_activity(&session), None);

        touch(
            &agents.join("agent-a.jsonl"),
            SystemTime::now() + Duration::from_secs(3600),
        );

        assert_eq!(seconds_since_agent_activity(&session), Some(0.0));
    }

    #[cfg(unix)]
    #[test]
    fn a_host_transcript_scan_follows_no_link() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        touch(&outside.join("agent-a.jsonl"), SystemTime::now());

        let linked_file = dir.path().join("one").join("subagents");
        fs::create_dir_all(&linked_file).unwrap();
        std::os::unix::fs::symlink(
            outside.join("agent-a.jsonl"),
            linked_file.join("agent-a.jsonl"),
        )
        .unwrap();
        fs::create_dir_all(dir.path().join("two")).unwrap();
        std::os::unix::fs::symlink(&outside, dir.path().join("two").join("subagents")).unwrap();

        for name in ["one.jsonl", "two.jsonl"] {
            assert_eq!(seconds_since_agent_activity(&dir.path().join(name)), None);
        }
    }
}
