//! Helpers that the schema module and its migrations share, the UTC clock and exclusive-create database backups.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

use serde_json::Value;

pub use crate::config::utc_now;

/// The suffixes of the files that make one SQLite database: the main file, the write-ahead log, and the shared memory.
pub const SIDECARS: [&str; 3] = ["", "-wal", "-shm"];

/// One copy step of a backup: the source name or None for an empty placeholder, the target name, and the targets made so far.
pub(crate) type CopyStep<'a> =
    dyn FnMut(Option<&str>, &str, &mut Vec<String>) -> io::Result<()> + 'a;

/// Copy the database and its -wal and -shm to `<name>.<version>.bak*` using exclusive create.
///
/// Every name in `SIDECARS` is claimed for the backup with create-new, an empty file standing in for an absent source
/// sidecar. Any existing entry, even a dangling symlink, fails with `AlreadyExists`. The copies this attempt made are
/// removed and the whole set retries under the next counter. No existing file is overwritten.
pub fn backup_files(path: &Path, version: i64) -> io::Result<(String, Vec<&'static str>)> {
    backup_files_with(path, version, &mut copy_exclusive)
}

pub(crate) fn backup_files_with(
    path: &Path,
    version: i64,
    copy: &mut CopyStep<'_>,
) -> io::Result<(String, Vec<&'static str>)> {
    let base = path.to_string_lossy().into_owned();
    let present: Vec<&'static str> = SIDECARS
        .iter()
        .copied()
        .filter(|suffix| fs::symlink_metadata(format!("{base}{suffix}")).is_ok())
        .collect();
    let mut counter = 0u32;
    let backup = loop {
        let backup = if counter == 0 {
            format!("{base}.{version}.bak")
        } else {
            format!("{base}.{version}.bak.{counter}")
        };
        counter += 1;
        let mut created: Vec<String> = Vec::new();
        let mut outcome = Ok(());
        for suffix in SIDECARS {
            let source = present.contains(&suffix).then(|| format!("{base}{suffix}"));
            outcome = copy(
                source.as_deref(),
                &format!("{backup}{suffix}"),
                &mut created,
            );
            if outcome.is_err() {
                break;
            }
        }
        match outcome {
            Ok(()) => break backup,
            Err(error) => {
                for name in &created {
                    fs::remove_file(name)?;
                }
                if error.kind() == io::ErrorKind::AlreadyExists {
                    continue;
                }
                return Err(error);
            }
        }
    };
    if let Some(parent) = path.parent() {
        fsync_directory(parent)?;
        #[cfg(test)]
        SYNCED_DIRECTORIES.with_borrow_mut(|synced| synced.push(parent.to_path_buf()));
    }
    Ok((backup, present))
}

#[cfg(test)]
thread_local! {
    /// The directories that this thread has passed to `fsync_directory`, so a test can check the order of a backup.
    pub(crate) static SYNCED_DIRECTORIES: std::cell::RefCell<Vec<std::path::PathBuf>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(unix)]
fn fsync_directory(directory: &Path) -> io::Result<()> {
    let directory = if directory.as_os_str().is_empty() {
        Path::new(".")
    } else {
        directory
    };
    fs::File::open(directory)?.sync_all()
}

/// Windows cannot open a directory for fsync. NTFS journals metadata.
#[cfg(not(unix))]
fn fsync_directory(_directory: &Path) -> io::Result<()> {
    Ok(())
}

fn copy_exclusive(source: Option<&str>, target: &str, created: &mut Vec<String>) -> io::Result<()> {
    // Create-new follows a dangling symlink on Windows and creates its target, so test the name first.
    if fs::symlink_metadata(target).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            target.to_string(),
        ));
    }
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)?;
    created.push(target.to_string());
    if let Some(source) = source {
        io::copy(&mut fs::File::open(source)?, &mut out)?;
    }
    out.flush()?;
    out.sync_all()
}

/// Write `value` like Python `json.dumps` with its defaults: ", " and ": " separators and ASCII output.
pub fn python_json_dumps(value: &Value) -> String {
    let mut out = String::new();
    write_json(value, &mut out);
    out
}

/// Python `repr` of a value that came from `json.loads`.
pub fn python_repr(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                int.to_string()
            } else if let Some(int) = number.as_u64() {
                int.to_string()
            } else {
                python_float_repr(number.as_f64().unwrap_or(f64::NAN))
            }
        }
        Value::String(text) => python_string_repr(text),
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(python_repr).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(key, item)| format!("{}: {}", python_string_repr(key), python_repr(item)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn python_string_repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::new();
    out.push(quote);
    for character in text.chars() {
        match character {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other if other == quote => {
                out.push('\\');
                out.push(other);
            }
            other => out.push(other),
        }
    }
    out.push(quote);
    out
}

fn write_json(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                out.push_str(&int.to_string());
            } else if let Some(int) = number.as_u64() {
                out.push_str(&int.to_string());
            } else {
                out.push_str(&python_float_repr(number.as_f64().unwrap_or(f64::NAN)));
            }
        }
        Value::String(text) => write_json_string(text, out),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                write_json(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (index, (key, item)) in map.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                write_json_string(key, out);
                out.push_str(": ");
                write_json(item, out);
            }
            out.push('}');
        }
    }
}

fn write_json_string(text: &str, out: &mut String) {
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            ' '..='~' => out.push(character),
            other => {
                let mut units = [0u16; 2];
                for unit in other.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
        }
    }
    out.push('"');
}

/// A float as Python `repr` writes it.
fn python_float_repr(value: f64) -> String {
    if value.is_nan() {
        return "NaN".to_string();
    }
    if value.is_infinite() {
        return if value > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }
    if value == 0.0 {
        return if value.is_sign_negative() {
            "-0.0"
        } else {
            "0.0"
        }
        .to_string();
    }
    let scientific = format!("{value:e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let (sign, mantissa) = match mantissa.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", mantissa),
    };
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    if (-4..16).contains(&exponent) {
        let body = if exponent >= 0 {
            let integer_len = exponent as usize + 1;
            if digits.len() <= integer_len {
                format!("{digits}{}.0", "0".repeat(integer_len - digits.len()))
            } else {
                format!("{}.{}", &digits[..integer_len], &digits[integer_len..])
            }
        } else {
            format!("0.{}{digits}", "0".repeat((-exponent - 1) as usize))
        };
        return format!("{sign}{body}");
    }
    let fraction = if digits.len() > 1 {
        format!("{}.{}", &digits[..1], &digits[1..])
    } else {
        digits.clone()
    };
    let exponent_sign = if exponent < 0 { '-' } else { '+' };
    format!("{sign}{fraction}e{exponent_sign}{:02}", exponent.abs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn json_dumps_matches_python_defaults() {
        let value =
            json!({"agent": "worker", "n": [1, 2.5, null, true], "s": "\u{e9}\u{1f600}\n\"x\""});
        let bs = '\\';
        assert_eq!(
            python_json_dumps(&value),
            format!(
                r#"{{"agent": "worker", "n": [1, 2.5, null, true], "s": "{bs}u00e9{bs}ud83d{bs}ude00{bs}n{bs}"x{bs}""}}"#
            )
        );
        assert_eq!(python_json_dumps(&json!({})), "{}");
        assert_eq!(python_json_dumps(&json!([])), "[]");
    }

    #[test]
    fn float_repr_matches_python() {
        for (value, expected) in [
            (1.0, "1.0"),
            (0.1, "0.1"),
            (123456.789, "123456.789"),
            (1e16, "1e+16"),
            (1e15, "1000000000000000.0"),
            (1.5e-7, "1.5e-07"),
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (-2.5, "-2.5"),
        ] {
            assert_eq!(python_float_repr(value), expected);
        }
    }

    #[test]
    fn backup_names_every_sidecar_and_uses_empty_placeholders() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        fs::write(&path, b"main").unwrap();
        let (backup, present) = backup_files(&path, 7).unwrap();
        assert_eq!(present, vec![""]);
        assert_eq!(backup, format!("{}.7.bak", path.display()));
        assert_eq!(fs::read(&backup).unwrap(), b"main");
        assert_eq!(fs::read(format!("{backup}-wal")).unwrap(), b"");
        assert_eq!(fs::read(format!("{backup}-shm")).unwrap(), b"");
    }

    #[test]
    fn backup_never_overwrites_and_takes_the_next_counter() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        fs::write(&path, b"main").unwrap();
        fs::write(dir.path().join("refract.db.7.bak"), b"older").unwrap();
        let (backup, _) = backup_files(&path, 7).unwrap();
        assert_eq!(backup, format!("{}.7.bak.1", path.display()));
        assert_eq!(
            fs::read(dir.path().join("refract.db.7.bak")).unwrap(),
            b"older"
        );
    }

    #[test]
    fn backup_retries_the_whole_set_and_removes_partial_copies_when_a_name_is_taken_mid_set() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        fs::write(&path, b"main").unwrap();
        fs::write(format!("{}-wal", path.display()), b"wal").unwrap();
        let taken = format!("{}.7.bak-wal", path.display());
        let mut copy = |source: Option<&str>, target: &str, created: &mut Vec<String>| {
            if target == taken && !Path::new(&taken).exists() {
                // Another process claims the second name after the main copy exists.
                fs::write(&taken, b"foreign")?;
            }
            copy_exclusive(source, target, created)
        };
        let (backup, _) = backup_files_with(&path, 7, &mut copy).unwrap();
        assert_eq!(backup, format!("{}.7.bak.1", path.display()));
        assert!(!Path::new(&format!("{}.7.bak", path.display())).exists());
        assert_eq!(fs::read(&taken).unwrap(), b"foreign");
        assert_eq!(fs::read(&backup).unwrap(), b"main");
        assert_eq!(fs::read(format!("{backup}-wal")).unwrap(), b"wal");
    }

    #[test]
    fn backup_copy_error_removes_partial_copies_and_reraises() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        fs::write(&path, b"main").unwrap();
        let mut copy = |source: Option<&str>, target: &str, created: &mut Vec<String>| {
            if target.ends_with("-shm") {
                return Err(io::Error::other("disk full"));
            }
            copy_exclusive(source, target, created)
        };
        let error = backup_files_with(&path, 7, &mut copy).unwrap_err();
        assert_eq!(error.to_string(), "disk full");
        assert_eq!(fs::read(&path).unwrap(), b"main");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn backup_leaves_a_dangling_symlink_intact_and_uses_the_next_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        fs::write(&path, b"main").unwrap();
        let link = dir.path().join("refract.db.7.bak");
        std::os::unix::fs::symlink(dir.path().join("missing-target"), &link).unwrap();
        let (backup, _) = backup_files(&path, 7).unwrap();
        assert_eq!(backup, format!("{}.7.bak.1", path.display()));
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(!dir.path().join("missing-target").exists());
    }
}
