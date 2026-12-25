//! Resolve a path to its registered project, which is the Git
//! root inside Git, else the directory.

use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::config::Config;
use crate::models::{ApiError, ErrorCode, ProjectView};
use crate::store::Database;

fn probe_error() -> ApiError {
    ApiError::new(
        ErrorCode::InvalidPath,
        "Git could not inspect the project path.",
    )
    .with_next_action("Fix the Git error for this directory, or pass another project directory.")
}

/// The path with symbolic links resolved and, on Windows, without the verbatim prefix that `canonicalize` adds.
pub fn resolve_path(path: &Path) -> PathBuf {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    #[cfg(windows)]
    {
        let text = resolved.to_string_lossy().into_owned();
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    resolved
}

fn drain<R: Read + Send + 'static>(stream: Option<R>) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buffer = Vec::new();
        if let Some(mut stream) = stream {
            let _ = stream.read_to_end(&mut buffer);
        }
        buffer
    })
}

/// The Git root of a directory, or `None` outside Git or without a git binary.
pub fn git_toplevel(path: &Path) -> Result<Option<PathBuf>, ApiError> {
    let args = [
        OsString::from("-C"),
        path.as_os_str().to_owned(),
        OsString::from("rev-parse"),
        OsString::from("--show-toplevel"),
    ];
    git_toplevel_with(OsStr::new("git"), &args, Duration::from_secs(10))
}

/// `git_toplevel` with the program, its arguments, and the time limit of the probe. Tests give a program that
/// fails or hangs.
fn git_toplevel_with(
    program: &OsStr,
    args: &[OsString],
    limit: Duration,
) -> Result<Option<PathBuf>, ApiError> {
    let mut command = Command::new(program);
    command
        .args(args)
        .env("LC_ALL", "C")
        .env("LANGUAGE", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(crate::runner::processes::CREATE_NO_WINDOW);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(probe_error()),
    };
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(probe_error());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => return Err(probe_error()),
        }
    };
    let stdout = String::from_utf8_lossy(&stdout.join().unwrap_or_default()).into_owned();
    let stderr = String::from_utf8_lossy(&stderr.join().unwrap_or_default()).into_owned();
    if status.success() && !stdout.trim().is_empty() {
        return Ok(Some(resolve_path(Path::new(stdout.trim()))));
    }
    if stderr.to_lowercase().contains("not a git repository") {
        return Ok(None);
    }
    Err(probe_error())
}

fn expand_user(path: &str) -> PathBuf {
    if path == "~" || path.starts_with("~/") || path.starts_with("~\\") {
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
        if let Some(home) = home {
            return PathBuf::from(home).join(path[1..].trim_start_matches(['/', '\\']));
        }
    }
    PathBuf::from(path)
}

/// The project root of a directory: its Git root inside Git, else the directory. It needs no database.
pub fn project_root(path: &str) -> Result<PathBuf, ApiError> {
    let candidate = expand_user(path);
    if !candidate.is_dir() {
        return Err(ApiError::new(
            ErrorCode::InvalidPath,
            "Project path is not an existing directory.",
        )
        .with_next_action("Pass an existing project directory."));
    }
    Ok(match git_toplevel(&candidate)? {
        Some(root) => root,
        None => resolve_path(&candidate),
    })
}

/// The path with forward slashes, as the `projects.root` column stores it.
fn posix(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

async fn find_project(database: &Database, root: &str) -> Result<Option<ProjectView>, ApiError> {
    Ok(database
        .projects()
        .await
        .map_err(crate::runner::api_error)?
        .into_iter()
        .find(|project| project.root == root))
}

/// Resolve the canonical project root idempotently.
pub async fn resolve_project(
    database: &Database,
    config: &Config,
    path: &str,
) -> Result<ProjectView, ApiError> {
    let path = path.to_owned();
    let resolved = tokio::task::spawn_blocking(move || project_root(&path))
        .await
        .map_err(|error| ApiError::internal(error.to_string()))??;
    if let Some(config_path) = &config.config_path
        && resolve_path(&resolved.join(".refract").join("config.toml")) == resolve_path(config_path)
    {
        return Err(ApiError::new(
            ErrorCode::InvalidPath,
            "Project path holds the global Refract configuration.",
        )
        .with_next_action("Register the project's own directory instead."));
    }
    let root = posix(&resolved);
    if let Some(existing) = find_project(database, &root).await? {
        return Ok(existing);
    }
    match database
        .upsert_project(&uuid::Uuid::new_v4().to_string(), &root)
        .await
    {
        Ok(project) => Ok(project),
        Err(error) => match find_project(database, &root).await? {
            Some(existing) => Ok(existing),
            None => Err(crate::runner::api_error(error)),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::attempts::harness::*;
    use crate::runner::test_support::python;

    fn git(directory: &Path, args: &[&str]) {
        let output = Command::new("git")
            .arg("-C")
            .arg(directory)
            .args(args)
            .output()
            .expect("git must be installed");
        assert!(output.status.success(), "git {args:?}");
    }

    /// The repository of the Python tests: one commit in <tmp>/project.
    fn repository(base: &Path) -> PathBuf {
        let root = base.join("project");
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init"]);
        git(&root, &["config", "user.name", "Refract Tests"]);
        git(&root, &["config", "user.email", "refract@example.invalid"]);
        std::fs::write(root.join("README.md"), "baseline\n").unwrap();
        git(&root, &["add", "README.md"]);
        git(&root, &["commit", "-m", "baseline"]);
        root
    }

    fn text(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn a_project_root_inside_git_is_the_resolved_repository_root() {
        for child in ["", "src/deep"] {
            let dir = tempfile::tempdir().unwrap();
            let root = repository(dir.path());
            let start = root.join(child);
            std::fs::create_dir_all(&start).unwrap();

            assert_eq!(
                project_root(&text(&start)).unwrap(),
                resolve_path(&root),
                "{child:?}"
            );
            assert_eq!(git_toplevel(&start).unwrap(), Some(resolve_path(&root)));
        }
    }

    #[test]
    fn a_project_root_outside_git_is_the_resolved_directory() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("plain").join("deep");
        std::fs::create_dir_all(&outside).unwrap();

        assert_eq!(git_toplevel(&outside).unwrap(), None);
        assert_eq!(
            project_root(&text(&outside)).unwrap(),
            resolve_path(&outside)
        );
        let roundabout = outside.join("..").join("deep");
        assert_eq!(
            project_root(&text(&roundabout)).unwrap(),
            resolve_path(&outside)
        );
    }

    fn probe(program: &OsStr, args: &[&str], limit: Duration) -> Result<Option<PathBuf>, ApiError> {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        git_toplevel_with(program, &args, limit)
    }

    fn assert_probe_failure(result: Result<Option<PathBuf>, ApiError>) {
        let error = result.expect_err("the probe must fail");
        assert_eq!(error.code, ErrorCode::InvalidPath);
        assert_eq!(error.message, "Git could not inspect the project path.");
    }

    #[test]
    fn a_missing_git_binary_returns_the_directory() {
        let found = probe(
            OsStr::new("refract-no-such-git-binary"),
            &["rev-parse"],
            Duration::from_secs(10),
        );

        assert_eq!(found.unwrap(), None);
    }

    #[test]
    fn a_git_probe_that_cannot_start_raises_invalid_path() {
        // Python: PermissionError. A plain file cannot run as a program.
        let dir = tempfile::tempdir().unwrap();
        let not_a_program = dir.path().join("not-a-program");
        std::fs::write(&not_a_program, "data").unwrap();

        assert_probe_failure(probe(
            not_a_program.as_os_str(),
            &["rev-parse"],
            Duration::from_secs(10),
        ));
    }

    #[test]
    fn a_git_probe_that_fails_for_another_reason_raises_invalid_path() {
        // Python: git exits 128 with "dubious ownership".
        require_python!();
        let script = "import sys; sys.stderr.write('fatal: detected dubious ownership in repository'); sys.exit(128)";

        assert_probe_failure(probe(
            OsStr::new(python().unwrap()),
            &["-c", script],
            Duration::from_secs(60),
        ));
    }

    #[test]
    fn a_git_probe_that_says_it_is_no_repository_returns_none() {
        require_python!();
        let script = "import sys; sys.stderr.write('fatal: Not a git repository (or any parent)'); sys.exit(128)";

        let found = probe(
            OsStr::new(python().unwrap()),
            &["-c", script],
            Duration::from_secs(60),
        );

        assert_eq!(found.unwrap(), None);
    }

    #[test]
    fn a_git_probe_that_runs_past_its_limit_raises_invalid_path() {
        require_python!();
        let started = Instant::now();

        assert_probe_failure(probe(
            OsStr::new(python().unwrap()),
            &["-c", "import time; time.sleep(60)"],
            Duration::from_millis(300),
        ));

        assert!(started.elapsed() < Duration::from_secs(30));
    }

    #[test]
    fn a_project_root_rejects_a_file_or_a_missing_path() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("target-file");
        std::fs::write(&file, "x").unwrap();
        for path in [file, dir.path().join("missing")] {
            let error = project_root(&text(&path)).unwrap_err();

            assert_eq!(error.code, ErrorCode::InvalidPath);
            assert_eq!(error.message, "Project path is not an existing directory.");
            assert_eq!(error.next_action, "Pass an existing project directory.");
        }
    }

    #[tokio::test]
    async fn resolve_project_registers_a_root_once() {
        let fixture = Fixture::new(ScriptedDrivers::of(vec![]), vec![target("a")]).await;
        let root = fixture.dir.path().join("second");
        std::fs::create_dir_all(&root).unwrap();

        let first = resolve_project(fixture.database(), &fixture.config, &text(&root))
            .await
            .unwrap();
        let second = resolve_project(fixture.database(), &fixture.config, &text(&root.join(".")))
            .await
            .unwrap();

        assert_eq!(first.id, second.id);
        assert_eq!(first.root, posix(&resolve_path(&root)));
        assert_ne!(first.id, fixture.project.id);
    }

    #[tokio::test]
    async fn resolve_project_does_not_pass_the_path_through_a_shell() {
        let fixture = Fixture::new(ScriptedDrivers::of(vec![]), vec![target("a")]).await;
        let root = repository(fixture.dir.path());
        let hostile = root.join("x; touch pwned $(touch pwned2)");
        std::fs::create_dir(&hostile).unwrap();

        let project = resolve_project(fixture.database(), &fixture.config, &text(&hostile))
            .await
            .unwrap();

        assert_eq!(project.root, posix(&resolve_path(&root)));
        // A shell would create the files in the hostile directory, the repository, or the test's own directory.
        for directory in [&hostile, &root, &std::env::current_dir().unwrap()] {
            for name in ["pwned", "pwned2"] {
                assert!(!directory.join(name).exists(), "{directory:?} {name}");
            }
        }
    }

    #[tokio::test]
    async fn resolve_project_rejects_the_directory_of_the_global_configuration() {
        let fixture = Fixture::new(ScriptedDrivers::of(vec![]), vec![target("a")]).await;
        let root = fixture.dir.path().join("holds-config");
        std::fs::create_dir_all(root.join(".refract")).unwrap();
        let config_path = root.join(".refract").join("config.toml");
        std::fs::write(&config_path, "").unwrap();
        let mut config = fixture.config.clone();
        config.config_path = Some(config_path);

        let error = resolve_project(fixture.database(), &config, &text(&root))
            .await
            .unwrap_err();

        assert_eq!(error.code, ErrorCode::InvalidPath);
        assert_eq!(
            error.message,
            "Project path holds the global Refract configuration."
        );
    }
}
