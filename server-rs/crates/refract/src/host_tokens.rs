//! Port of `server/src/refract/host_tokens.py`: the token files of host jobs, `<home>/host-tokens/<job-id>`.
//!
//! A file is readable by its owner only on POSIX. `FileHostTokens` plugs the files into the runtime seam
//! `HostTokenFiles`.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::runtime::HostTokenFiles;

/// The directory of the token files in the home.
pub const DIRECTORY: &str = "host-tokens";

fn invalid(message: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidInput, message.to_owned())
}

/// True for a job ID that is one plain file name: `[A-Za-z0-9][A-Za-z0-9._-]*`.
fn valid_job_id(job_id: &str) -> bool {
    let mut chars = job_id.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphanumeric())
        && chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
}

/// The token file of `job_id`. A job ID with a path separator or a dot start is an `InvalidInput` error.
pub fn token_path(home: &Path, job_id: &str) -> std::io::Result<PathBuf> {
    if !valid_job_id(job_id) {
        return Err(invalid("job_id is not a valid job ID"));
    }
    Ok(home.join(DIRECTORY).join(job_id))
}

fn create_directory(directory: &Path) -> std::io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(directory)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Write `token` to the file of the job with mode 0600 in a directory with mode 0700. The modes apply on POSIX only.
pub fn write_token(home: &Path, job_id: &str, token: &str) -> std::io::Result<PathBuf> {
    let path = token_path(home, job_id)?;
    let directory = path
        .parent()
        .ok_or_else(|| invalid("token path has no parent"))?
        .to_path_buf();
    create_directory(&directory)?;
    let temporary = directory.join(format!(".{job_id}.tmp"));
    let written = (|| {
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut handle = options.open(&temporary)?;
        handle.write_all(token.as_bytes())?;
        handle.flush()?;
        drop(handle);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600))?;
        }
        fs::rename(&temporary, &path)
    })();
    if let Err(error) = written {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    Ok(path)
}

/// The token in the file of the job, trimmed.
pub fn read_token(home: &Path, job_id: &str) -> std::io::Result<String> {
    Ok(fs::read_to_string(token_path(home, job_id)?)?
        .trim()
        .to_owned())
}

/// Delete the token file of the job. A missing file is no error.
pub fn remove_token(home: &Path, job_id: &str) -> std::io::Result<()> {
    match fs::remove_file(token_path(home, job_id)?) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Delete every token file and return how many were deleted. A missing directory holds none.
pub fn purge_tokens(home: &Path) -> usize {
    let Ok(entries) = fs::read_dir(home.join(DIRECTORY)) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if (kind.is_file() || kind.is_symlink()) && fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// The runtime seam over the token files.
#[derive(Clone, Copy, Debug, Default)]
pub struct FileHostTokens;

impl HostTokenFiles for FileHostTokens {
    fn write_token(&self, home: &Path, job_id: &str, token: &str) -> std::io::Result<()> {
        write_token(home, job_id, token).map(|_| ())
    }

    fn remove_token(&self, home: &Path, job_id: &str) {
        let _ = remove_token(home, job_id);
    }

    fn purge_tokens(&self, home: &Path) {
        purge_tokens(home);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_id_with_a_separator_or_a_dot_start_is_refused() {
        let home = Path::new("home");
        for bad in ["", ".hidden", "..", "a/b", "a\\b", "-x", "a b", "a:b"] {
            assert!(token_path(home, bad).is_err(), "{bad:?}");
        }
        for good in [
            "abc",
            "A1",
            "0a.b_c-d",
            "4c1f9d2e-aaaa-bbbb-cccc-0123456789ab",
        ] {
            assert_eq!(
                token_path(home, good).unwrap(),
                home.join("host-tokens").join(good)
            );
        }
    }

    #[test]
    fn a_token_is_written_read_and_removed() {
        let home = tempfile::tempdir().unwrap();
        let path = write_token(home.path(), "job-1", "secret-token\n").unwrap();
        assert_eq!(path, home.path().join("host-tokens").join("job-1"));
        assert_eq!(read_token(home.path(), "job-1").unwrap(), "secret-token");
        write_token(home.path(), "job-1", "second").unwrap();
        assert_eq!(read_token(home.path(), "job-1").unwrap(), "second");
        assert!(!home.path().join("host-tokens").join(".job-1.tmp").exists());
        remove_token(home.path(), "job-1").unwrap();
        remove_token(home.path(), "job-1").unwrap();
        assert!(read_token(home.path(), "job-1").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn the_file_and_the_directory_are_private_on_posix() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let path = write_token(home.path(), "job-1", "t").unwrap();
        let file_mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        let directory_mode = fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!((file_mode, directory_mode), (0o600, 0o700));
    }

    #[test]
    fn purge_removes_every_file_and_counts_them() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(purge_tokens(home.path()), 0);
        write_token(home.path(), "a", "1").unwrap();
        write_token(home.path(), "b", "2").unwrap();
        assert_eq!(purge_tokens(home.path()), 2);
        assert_eq!(purge_tokens(home.path()), 0);
    }

    #[test]
    fn the_seam_writes_and_removes_through_the_files() {
        let home = tempfile::tempdir().unwrap();
        let files = FileHostTokens;
        files.write_token(home.path(), "job-2", "tok").unwrap();
        assert_eq!(read_token(home.path(), "job-2").unwrap(), "tok");
        files.remove_token(home.path(), "job-2");
        assert!(read_token(home.path(), "job-2").is_err());
        assert!(files.write_token(home.path(), "../x", "tok").is_err());
    }
}
