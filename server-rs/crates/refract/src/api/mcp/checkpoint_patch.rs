//! Write a checkpoint diff patch to an owner-only file.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Write the patch to a new owner-only file in `directory`.
pub(crate) fn write_patch(directory: &Path, patch: &str) -> io::Result<PathBuf> {
    if !directory.is_dir() {
        if let Some(parent) = directory.parent() {
            std::fs::create_dir_all(parent)?;
        }
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(directory) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    let target = directory.join(format!("{}.patch", uuid::Uuid::new_v4()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut handle = options.open(&target)?;
    handle.write_all(patch.as_bytes())?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn a_patch_goes_to_a_new_owner_only_file() {
        let dir = tempfile::tempdir().unwrap();
        let directory = dir.path().join("home").join("diffs");
        let first = write_patch(&directory, "patch text\n").unwrap();
        let second = write_patch(&directory, "other\n").unwrap();
        assert_ne!(first, second);
        assert_eq!(first.extension().unwrap(), "patch");
        assert_eq!(fs::read_to_string(&first).unwrap(), "patch text\n");
        assert_eq!(fs::read_to_string(&second).unwrap(), "other\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&directory), 0o700);
            assert_eq!(mode(&first), 0o600);
        }
    }
}
