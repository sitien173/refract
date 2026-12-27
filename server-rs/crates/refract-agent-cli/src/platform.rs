//! Cross-platform launch and process-tree kill helpers.
//!
//! Agent CLIs often start child processes (an npm `.cmd` launcher starts Node on Windows). Each CLI
//! runs in its own process group so the whole tree can be killed.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long a POSIX group gets after `SIGTERM` before `SIGKILL`.
pub const TERM_GRACE: Duration = Duration::from_secs(1);
#[cfg(unix)]
const POLL: Duration = Duration::from_millis(50);
#[cfg(windows)]
const TASKKILL_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(windows)]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

/// Look up `cmd` in the folders of `path` like Python `shutil.which`.
///
/// The lookup never reads the current directory, also on Windows. On Windows a name without a `PATHEXT`
/// extension gets each extension in turn.
pub fn which(cmd: &str, path: &str) -> Option<PathBuf> {
    if cmd.is_empty() {
        return None;
    }
    let names = candidate_names(cmd);
    if Path::new(cmd)
        .parent()
        .is_some_and(|parent| !parent.as_os_str().is_empty())
    {
        return names
            .iter()
            .map(PathBuf::from)
            .find(|candidate| is_executable(candidate));
    }
    let mut seen: Vec<String> = Vec::new();
    for folder in std::env::split_paths(path) {
        if folder.as_os_str().is_empty() {
            continue;
        }
        let key = folder.to_string_lossy().to_lowercase();
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        for name in &names {
            let candidate = folder.join(name);
            if is_executable(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(windows)]
fn candidate_names(cmd: &str) -> Vec<String> {
    let source = std::env::var("PATHEXT")
        .ok()
        .filter(|value| !value.is_empty());
    let source = source.unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD;.VBS;.JS;.WS;.MSC".to_string());
    let extensions: Vec<&str> = source.split(';').filter(|ext| !ext.is_empty()).collect();
    let lowered = cmd.to_lowercase();
    if extensions
        .iter()
        .any(|ext| lowered.ends_with(&ext.to_lowercase()))
    {
        return vec![cmd.to_string()];
    }
    let mut names: Vec<String> = extensions.iter().map(|ext| format!("{cmd}{ext}")).collect();
    if cmd.contains('.') {
        names.push(cmd.to_string());
    }
    names
}

#[cfg(not(windows))]
fn candidate_names(cmd: &str) -> Vec<String> {
    vec![cmd.to_string()]
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

/// Resolve `path` to an absolute path without links, like Python `Path.resolve()`.
///
/// On Windows the extended-length prefix that `canonicalize` adds is removed.
pub fn resolve_path(path: &Path) -> io::Result<PathBuf> {
    let resolved = std::fs::canonicalize(path)?;
    Ok(strip_verbatim_prefix(resolved))
}

#[cfg(windows)]
fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        Some(rest) if rest.starts_with("UNC\\") => PathBuf::from(format!(r"\\{}", &rest[4..])),
        _ => path,
    }
}

#[cfg(not(windows))]
fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    path
}

/// The `PATH` value of this process.
pub fn process_path() -> String {
    std::env::var("PATH").unwrap_or_default()
}

/// Use a safe native launcher for a resolved command.
///
/// npm exposes both `.cmd` and `.ps1` shims on Windows. Passing untrusted prompt text through a batch
/// shim lets `cmd.exe` interpret characters such as `&` and `%`. Prefer the companion PowerShell shim,
/// whose `-File` arguments keep their literal values.
pub fn prepare_command(command: &[String]) -> io::Result<Vec<String>> {
    prepare_command_for(command, cfg!(windows))
}

fn prepare_command_for(command: &[String], windows: bool) -> io::Result<Vec<String>> {
    if !windows || command.is_empty() {
        return Ok(command.to_vec());
    }
    let executable = Path::new(&command[0]);
    let suffix = executable
        .extension()
        .map(|ext| ext.to_string_lossy().to_lowercase());
    if !matches!(suffix.as_deref(), Some("bat" | "cmd")) {
        return Ok(command.to_vec());
    }
    let shim = executable.with_extension("ps1");
    let path = process_path();
    let powershell = which("pwsh", &path).or_else(|| which("powershell", &path));
    let (true, Some(powershell)) = (shim.is_file(), powershell) else {
        return Err(io::Error::other(format!(
            "Windows batch launcher {} requires a matching .ps1 shim and PowerShell so arguments can be passed safely",
            executable.display()
        )));
    };
    let mut prepared = vec![
        powershell.to_string_lossy().into_owned(),
        "-NoLogo".to_string(),
        "-NoProfile".to_string(),
        "-NonInteractive".to_string(),
        "-ExecutionPolicy".to_string(),
        "Bypass".to_string(),
        "-File".to_string(),
        shim.to_string_lossy().into_owned(),
    ];
    prepared.extend(command[1..].iter().cloned());
    Ok(prepared)
}

/// Make a new, independently killable group: a new session leader on POSIX, a new process group
/// on Windows.
pub fn configure_process_group(command: &mut tokio::process::Command) {
    #[cfg(unix)]
    {
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        command.creation_flags(CREATE_NEW_PROCESS_GROUP);
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = command;
    }
}

/// Keeps the ID of a process from being given to another process while this value lives.
///
/// Windows frees a process ID when the last handle to the process closes, so a kill by a bare ID can end an
/// unrelated process. This holds such a handle. POSIX has no such handle, and there the value holds only the ID.
#[derive(Debug)]
pub struct ProcessHold {
    id: u32,
    #[cfg(windows)]
    _handle: std::os::windows::io::OwnedHandle,
}

impl ProcessHold {
    /// The process ID that this value keeps.
    pub fn id(&self) -> u32 {
        self.id
    }
}

/// Hold the ID of a process. Take it while the `Child` of the process is still alive, so that the ID cannot name
/// another process yet. `None` when Windows cannot open the process.
pub fn hold_process(process_id: u32) -> Option<ProcessHold> {
    #[cfg(windows)]
    {
        windows_job::open(process_id).map(|handle| ProcessHold {
            id: process_id,
            _handle: handle,
        })
    }
    #[cfg(not(windows))]
    {
        Some(ProcessHold { id: process_id })
    }
}

/// Put a Windows process in a job object so descendants it orphans can still be killed.
///
/// `taskkill /T` finds descendants through their parent, so it misses a grandchild whose parent
/// already exited. A job holds every descendant started after this call. A no-op on POSIX, where the
/// process group covers this.
pub fn track_process_tree(process_id: u32) {
    #[cfg(windows)]
    windows_job::track(process_id);
    #[cfg(not(windows))]
    let _ = process_id;
}

/// Kill a POSIX process group or a Windows process tree without blocking the runtime.
///
/// POSIX sends `SIGTERM`, waits up to `grace` for the group to go away, then sends `SIGKILL`. Windows
/// terminates the tracked job, or runs `taskkill /T /F`.
pub async fn kill_process_tree(process_id: u32, grace: Duration) {
    #[cfg(windows)]
    {
        let _ = grace;
        match windows_job::take(process_id) {
            Some(job) => windows_job::terminate_and_close(job),
            None => taskkill(process_id).await,
        }
    }
    #[cfg(unix)]
    {
        if !posix::signal_group(process_id, posix::Sig::Term) {
            return;
        }
        let deadline = std::time::Instant::now() + grace;
        while posix::group_exists(process_id) && std::time::Instant::now() < deadline {
            tokio::time::sleep(POLL).await;
        }
        if posix::group_exists(process_id) {
            posix::signal_group(process_id, posix::Sig::Kill);
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (process_id, grace);
    }
}

/// Kill a Windows process and everything below it by parent and child, also outside its job. A no-op on POSIX.
///
/// A Store (MSIX) `pwsh` puts its children outside the job, so the job alone leaves them running. Call this
/// while the process still runs and before the job ends it: a child is found only through a live parent. The
/// caller holds the ID with [`hold_process`], so that it cannot name an unrelated process.
pub async fn kill_tree_by_parent(process_id: u32) {
    #[cfg(windows)]
    taskkill(process_id).await;
    #[cfg(not(windows))]
    let _ = process_id;
}

/// Kill the process tree from a destructor, when a run is dropped before its cleanup.
///
/// POSIX sends `SIGKILL` to the group. Windows runs `taskkill /T /F`, waits at most 5 s, and ends the job.
pub(crate) fn kill_process_tree_on_drop(process_id: u32) {
    #[cfg(windows)]
    {
        taskkill_blocking(process_id);
        if let Some(job) = windows_job::take(process_id) {
            windows_job::terminate_and_close(job);
        }
    }
    #[cfg(unix)]
    {
        posix::signal_group(process_id, posix::Sig::Kill);
    }
    #[cfg(not(any(unix, windows)))]
    let _ = process_id;
}

#[cfg(windows)]
fn taskkill_blocking(process_id: u32) {
    let Some(taskkill) = which("taskkill", &process_path()) else {
        return;
    };
    let mut command = std::process::Command::new(taskkill);
    command
        .args(["/PID", &process_id.to_string(), "/T", "/F"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let Ok(mut child) = command.spawn() else {
        return;
    };
    let deadline = std::time::Instant::now() + TASKKILL_TIMEOUT;
    while matches!(child.try_wait(), Ok(None)) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Immediately kill the tracked process tree after a cleanup deadline expires.
pub async fn force_kill_process_tree(process_id: u32) {
    #[cfg(windows)]
    match windows_job::take(process_id) {
        Some(job) => windows_job::terminate_and_close(job),
        None => taskkill(process_id).await,
    }
    #[cfg(unix)]
    {
        posix::signal_group(process_id, posix::Sig::Kill);
    }
    #[cfg(not(any(unix, windows)))]
    let _ = process_id;
}

#[cfg(windows)]
async fn taskkill(process_id: u32) {
    let Some(taskkill) = which("taskkill", &process_path()) else {
        return;
    };
    let mut command = tokio::process::Command::new(taskkill);
    command
        .args(["/PID", &process_id.to_string(), "/T", "/F"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let Ok(mut child) = command.spawn() else {
        return;
    };
    let _ = tokio::time::timeout(TASKKILL_TIMEOUT, child.wait()).await;
}

#[cfg(unix)]
mod posix {
    use rustix::io::Errno;
    use rustix::process::{Pid, Signal, kill_process_group, test_kill_process_group};

    #[derive(Clone, Copy)]
    pub enum Sig {
        Term,
        Kill,
    }

    fn pid(group_id: u32) -> Option<Pid> {
        Pid::from_raw(i32::try_from(group_id).ok()?)
    }

    pub fn group_exists(group_id: u32) -> bool {
        let Some(pid) = pid(group_id) else {
            return false;
        };
        !matches!(test_kill_process_group(pid), Err(Errno::SRCH))
    }

    /// Send the signal to the group. Return false when the group is gone.
    pub fn signal_group(group_id: u32, sig: Sig) -> bool {
        let Some(pid) = pid(group_id) else {
            return false;
        };
        let signal = match sig {
            Sig::Term => Signal::TERM,
            Sig::Kill => Signal::KILL,
        };
        !matches!(kill_process_group(pid, signal), Err(Errno::SRCH))
    }
}

/// Job objects need Win32 calls that Rust marks as unsafe. This module holds all of them.
#[cfg(windows)]
#[allow(unsafe_code)]
mod windows_job {
    use std::collections::BTreeMap;
    use std::ffi::c_void;
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use std::sync::Mutex;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
    };

    /// The job handle of each tracked process ID. A handle is stored as an integer so the map is `Send`.
    static JOBS: Mutex<BTreeMap<u32, usize>> = Mutex::new(BTreeMap::new());

    fn jobs() -> std::sync::MutexGuard<'static, BTreeMap<u32, usize>> {
        JOBS.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn track(process_id: u32) {
        // SAFETY: each call gets valid arguments. The structure is zeroed, which is a valid value for
        // JOBOBJECT_EXTENDED_LIMIT_INFORMATION, and the handles are closed on every path that does not
        // store them.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return;
            }
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let configured = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&limits).cast::<c_void>(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ) != 0;
            if !configured {
                CloseHandle(job);
                return;
            }
            let process = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, process_id);
            let assigned = !process.is_null() && AssignProcessToJobObject(job, process) != 0;
            if !process.is_null() {
                CloseHandle(process);
            }
            if assigned {
                jobs().insert(process_id, job as usize);
            } else {
                CloseHandle(job);
            }
        }
    }

    /// A handle that only keeps the process object, and so its ID, alive.
    pub fn open(process_id: u32) -> Option<OwnedHandle> {
        // SAFETY: the call takes no pointer. It returns null or a new handle.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process_id) };
        // SAFETY: a handle that is not null is new, and nothing else owns it.
        (!handle.is_null()).then(|| unsafe { OwnedHandle::from_raw_handle(handle) })
    }

    pub fn take(process_id: u32) -> Option<usize> {
        jobs().remove(&process_id)
    }

    pub fn terminate_and_close(job: usize) {
        let job = job as HANDLE;
        // SAFETY: `job` came out of `take`, so this module owns it and nobody closes it twice.
        unsafe {
            TerminateJobObject(job, 1);
            CloseHandle(job);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::test_support::TempDir;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn a_command_that_is_not_a_batch_launcher_stays_as_it_is() {
        let command = strings(&["claude.exe", "-p", "a&b"]);
        assert_eq!(prepare_command_for(&command, true).unwrap(), command);
        let batch = strings(&["x.cmd", "a"]);
        assert_eq!(prepare_command_for(&batch, false).unwrap(), batch);
    }

    #[test]
    fn a_batch_launcher_without_a_ps1_shim_is_rejected() {
        let dir = TempDir::new();
        let launcher = dir.path().join("tool.cmd");
        std::fs::write(&launcher, "@echo off\r\n").unwrap();
        let command = vec![launcher.to_string_lossy().into_owned(), "arg".to_string()];
        let error = prepare_command_for(&command, true).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("requires a matching .ps1 shim and PowerShell"),
            "{error}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_batch_launcher_runs_its_ps1_shim_through_powershell() {
        let dir = TempDir::new();
        let launcher = dir.path().join("tool.CMD");
        let shim = dir.path().join("tool.ps1");
        std::fs::write(&launcher, "@echo off\r\n").unwrap();
        std::fs::write(&shim, "exit 0\r\n").unwrap();
        let command = vec![
            launcher.to_string_lossy().into_owned(),
            "a&b".to_string(),
            "%PATH%".to_string(),
        ];
        let prepared = prepare_command_for(&command, true).unwrap();
        assert!(
            prepared[0].to_lowercase().contains("powershell")
                || prepared[0].to_lowercase().contains("pwsh")
        );
        assert_eq!(
            prepared[1..8],
            [
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                &shim.to_string_lossy()
            ]
        );
        assert_eq!(prepared[8..], ["a&b", "%PATH%"]);
    }

    #[test]
    fn which_finds_an_executable_in_the_given_path_only() {
        let dir = TempDir::new();
        let name = if cfg!(windows) { "tool.exe" } else { "tool" };
        let file = dir.path().join(name);
        std::fs::write(&file, "x").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = std::env::join_paths([dir.path()])
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let found = which("tool", &path).unwrap();
        assert_eq!(
            found.to_string_lossy().to_lowercase(),
            file.to_string_lossy().to_lowercase()
        );
        assert_eq!(which("tool", ""), None);
        assert_eq!(which("no-such-tool", &path), None);
    }

    #[cfg(unix)]
    #[test]
    fn which_skips_a_file_without_the_execute_bit() {
        let dir = TempDir::new();
        std::fs::write(dir.path().join("plain"), "x").unwrap();
        let path = dir.path().to_string_lossy().into_owned();
        assert_eq!(which("plain", &path), None);
    }

    #[test]
    fn resolve_path_returns_a_plain_absolute_path() {
        let dir = TempDir::new();
        let resolved = resolve_path(dir.path()).unwrap();
        assert!(resolved.is_absolute());
        assert!(!resolved.to_string_lossy().starts_with(r"\\?\"));
    }
}
