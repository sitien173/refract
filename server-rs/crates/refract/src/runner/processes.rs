//! Worker launch and process-tree teardown.
//!
//! Backend CLIs often launch child processes (for example, an npm `.cmd` launcher starts Node on Windows).
//! Keeping process-group creation and teardown in one module prevents cancellation from leaking those children.
//! A worker starts in its own session on POSIX. On Windows it starts in a Job Object with
//! `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, so a grandchild that outlives its parent is still killed.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::time::{Duration, Instant};

#[cfg(unix)]
use process_wrap::tokio::ProcessSession;
use process_wrap::tokio::{ChildWrapper, CommandWrap, KillOnDrop};
#[cfg(windows)]
use process_wrap::tokio::{CreationFlags, JobObject};
use tokio::process::{ChildStderr, ChildStdin, ChildStdout};

/// A console program that a process without a console starts opens a visible window on Windows.
/// `CREATE_NO_WINDOW` gives it a console with no window instead. The console programs it starts share that
/// hidden console.
#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

/// Use a safe native launcher for a resolved command.
///
/// npm exposes both `.cmd` and `.ps1` shims on Windows. Passing untrusted prompt text through a batch shim lets
/// `cmd.exe` interpret characters such as `&` and `%`. Prefer the companion PowerShell shim, whose `-File`
/// arguments keep their literal values. The command stays as it is on other systems and for other executables.
pub fn prepare_command(command: &[OsString]) -> io::Result<Vec<OsString>> {
    let is_batch = command.first().is_some_and(|first| {
        Path::new(first).extension().is_some_and(|extension| {
            extension.eq_ignore_ascii_case("bat") || extension.eq_ignore_ascii_case("cmd")
        })
    });
    if !cfg!(windows) || !is_batch {
        return Ok(command.to_vec());
    }
    let text: Vec<String> = command
        .iter()
        .map(|part| part.to_string_lossy().into_owned())
        .collect();
    Ok(refract_agent_cli::platform::prepare_command(&text)?
        .into_iter()
        .map(OsString::from)
        .collect())
}

/// Make `command` a new, independently killable process group that opens no window on Windows.
///
/// On POSIX the process leads a new group. Python also calls `setsid`. A caller that must leave the session of
/// its terminal uses `process_wrap::std::ProcessSession`, because `setsid` needs `unsafe` code in this crate.
pub fn process_group_command(command: &mut std::process::Command) -> &mut std::process::Command {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
    command
}

/// Why `run_captured` gave no output.
#[derive(Debug)]
pub enum CommandError {
    TimedOut,
    Io(io::Error),
}

fn drain<R: io::Read + Send + 'static>(stream: Option<R>) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut data = Vec::new();
        if let Some(mut stream) = stream {
            let _ = stream.read_to_end(&mut data);
        }
        data
    })
}

/// Run `command` with no input and return (code, stdout, stderr). A run that outlives `timeout` loses its whole
/// process tree and returns `TimedOut`. The tree kill on POSIX needs a command from `process_group_command`.
pub fn run_captured(
    command: &mut std::process::Command,
    timeout: Duration,
) -> Result<(i32, String, String), CommandError> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(CommandError::Io)?;
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait().map_err(CommandError::Io)? {
            Some(status) => break Some(status),
            None if Instant::now() >= deadline => break None,
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    let Some(status) = status else {
        kill_process_tree(child.id());
        let grace = Instant::now() + Duration::from_secs(5);
        while child.try_wait().ok().flatten().is_none() && Instant::now() < grace {
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = child.kill();
        let _ = child.wait();
        // A grandchild that the tree kill missed can hold the pipes open, so wait for the readers only until
        // the grace ends. A reader that is still blocked ends when that process exits.
        while !(stdout.is_finished() && stderr.is_finished()) && Instant::now() < grace {
            std::thread::sleep(Duration::from_millis(20));
        }
        return Err(CommandError::TimedOut);
    };
    // A process below the command can hold the pipes open after the command exits. That run also outlives its
    // timeout. The readers get at least 1 s after a late exit.
    let drain_deadline = deadline.max(Instant::now() + Duration::from_secs(1));
    while !(stdout.is_finished() && stderr.is_finished()) {
        if Instant::now() >= drain_deadline {
            kill_process_tree(child.id());
            return Err(CommandError::TimedOut);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let decode = |data: Vec<u8>| String::from_utf8_lossy(&data).into_owned();
    let stdout = decode(stdout.join().unwrap_or_default());
    let stderr = decode(stderr.join().unwrap_or_default());
    Ok((status.code().unwrap_or(-1), stdout, stderr))
}

/// Make `command` a background process apart from the caller's console.
///
/// On Windows the process gets its own hidden console, not `DETACHED_PROCESS`: a detached process has no console,
/// so each console program it starts, such as a worker CLI, opens a window.
pub fn detached_command(command: &mut std::process::Command) -> &mut std::process::Command {
    process_group_command(command)
}

#[cfg(windows)]
fn taskkill(process_id: u32, force: bool, timeout: std::time::Duration) {
    use std::os::windows::process::CommandExt;
    use std::time::Instant;

    let Some(taskkill) = refract_agent_cli::platform::which(
        "taskkill",
        &refract_agent_cli::platform::process_path(),
    ) else {
        return;
    };
    let mut command = std::process::Command::new(taskkill);
    command.args(["/PID", &process_id.to_string(), "/T"]);
    if force {
        command.arg("/F");
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    let Ok(mut child) = command.spawn() else {
        return;
    };
    let deadline = Instant::now() + timeout.max(std::time::Duration::from_secs(1));
    loop {
        match child.try_wait() {
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
            Ok(Some(_)) | Err(_) => return,
        }
    }
}

/// Stop a child of this process from inheriting the standard handles of this process.
///
/// Rust passes every inheritable handle to a child on Windows, so a background daemon would hold the pipes of the
/// caller of `refract restart` open. Python passes only the handles that it names.
pub fn keep_std_handles_private() {
    #[cfg(windows)]
    windows_handles::clear_inherit();
}

#[cfg(windows)]
mod windows_handles {
    use std::ffi::c_void;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};

    const HANDLE_FLAG_INHERIT: u32 = 1;

    unsafe extern "system" {
        fn SetHandleInformation(object: *mut c_void, mask: u32, flags: u32) -> i32;
    }

    const KILL_ON_JOB_CLOSE: u32 = 0x2000;
    const SILENT_BREAKAWAY_OK: u32 = 0x1000;
    const EXTENDED_LIMIT_INFORMATION: i32 = 9;

    /// `JOBOBJECT_BASIC_LIMIT_INFORMATION`
    #[repr(C)]
    #[derive(Default)]
    struct BasicLimits {
        per_process_user_time: i64,
        per_job_user_time: i64,
        limit_flags: u32,
        minimum_working_set: usize,
        maximum_working_set: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    /// `JOBOBJECT_EXTENDED_LIMIT_INFORMATION`
    #[repr(C)]
    #[derive(Default)]
    struct ExtendedLimits {
        basic: BasicLimits,
        io_counters: [u64; 6],
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory: usize,
        peak_job_memory: usize,
    }

    unsafe extern "system" {
        fn CreateJobObjectW(attributes: *mut c_void, name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(
            job: *mut c_void,
            class: i32,
            information: *const c_void,
            length: u32,
        ) -> i32;
        fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
    }

    /// A job that ends its process when the last handle to the job closes.
    pub struct KillOnClose(#[allow(dead_code)] OwnedHandle);

    impl KillOnClose {
        pub fn holding(child: &std::process::Child) -> std::io::Result<Self> {
            // SAFETY: both arguments may be null, which gives an unnamed job with the default security.
            let raw = unsafe { CreateJobObjectW(std::ptr::null_mut(), std::ptr::null()) };
            if raw.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            // SAFETY: `raw` is a new handle that nothing else owns.
            let job = unsafe { OwnedHandle::from_raw_handle(raw.cast()) };
            let mut limits = ExtendedLimits::default();
            limits.basic.limit_flags = KILL_ON_JOB_CLOSE | SILENT_BREAKAWAY_OK;
            // SAFETY: `limits` has the layout of the information class and lives for the whole call.
            let set = unsafe {
                SetInformationJobObject(
                    job.as_raw_handle().cast(),
                    EXTENDED_LIMIT_INFORMATION,
                    std::ptr::from_ref(&limits).cast(),
                    size_of::<ExtendedLimits>() as u32,
                )
            };
            // SAFETY: both handles are open and owned by `job` and `child`.
            if set == 0
                || unsafe {
                    AssignProcessToJobObject(
                        job.as_raw_handle().cast(),
                        child.as_raw_handle().cast(),
                    )
                } == 0
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(Self(job))
        }
    }

    pub fn clear_inherit() {
        let handles: [RawHandle; 3] = [
            std::io::stdin().as_raw_handle(),
            std::io::stdout().as_raw_handle(),
            std::io::stderr().as_raw_handle(),
        ];
        for handle in handles.into_iter().filter(|handle| !handle.is_null()) {
            // SAFETY: the call only changes a flag of a handle that this process owns, and it reads no memory.
            unsafe {
                SetHandleInformation(handle.cast(), HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}

/// Run `command` and wait for it. The child does not outlive this process.
///
/// A job object with `KILL_ON_JOB_CLOSE` holds the child, so a forced kill of this process also ends it. The processes
/// that the child starts stay outside the job, so they live as long as they do under a daemon with no parent.
#[cfg(windows)]
pub fn status_bound_to_this_process(
    command: &mut std::process::Command,
) -> std::io::Result<std::process::ExitStatus> {
    let mut child = command.spawn()?;
    let job = windows_handles::KillOnClose::holding(&child);
    if let Err(error) = &job {
        tracing::warn!(event = "process.job_failed", error = %error, "The daemon can outlive its parent process");
    }
    child.wait()
}

/// Kill a POSIX process group or a Windows process tree. A process that is gone is no error.
///
/// POSIX sends `SIGKILL` to the group and does not wait. Windows runs `taskkill /T /F` and waits at most 5 s.
///
/// On Windows the caller must hold a handle to the process, such as its `Child` or a `ProcessHold`. A bare ID
/// can name an unrelated process once the last handle closes.
pub fn kill_process_tree(pid: u32) {
    #[cfg(windows)]
    taskkill(pid, true, std::time::Duration::from_secs(5));
    #[cfg(unix)]
    {
        let _ = posix::kill_group(pid);
    }
    #[cfg(not(any(windows, unix)))]
    let _ = pid;
}

#[cfg(unix)]
mod posix {
    use rustix::io::Errno;
    use rustix::process::{Pid, Signal, kill_process_group};

    /// Send `SIGKILL` to the group. Return `Ok(false)` when no such group exists.
    pub fn kill_group(group_id: u32) -> std::io::Result<bool> {
        let Some(pid) = i32::try_from(group_id).ok().and_then(Pid::from_raw) else {
            return Ok(false);
        };
        match kill_process_group(pid, Signal::KILL) {
            Ok(()) => Ok(true),
            Err(Errno::SRCH) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }
}

/// Whether the error of a kill says that the process or the group no longer exists.
fn is_gone(error: &io::Error) -> bool {
    #[cfg(unix)]
    if error.raw_os_error() == Some(rustix::io::Errno::SRCH.raw_os_error()) {
        return true;
    }
    error.kind() == io::ErrorKind::NotFound
}

/// Whether the error of a kill says that every process of the group already ended and only waits to be reaped.
///
/// macOS returns `EPERM` for such a group. A worker runs as the user of the daemon, so `EPERM` has no other cause here.
#[cfg(unix)]
fn only_zombies(error: &io::Error) -> bool {
    cfg!(target_os = "macos")
        && error.raw_os_error() == Some(rustix::io::Errno::PERM.raw_os_error())
}

/// The processes of a group, read from `/proc`. Without `/proc` the list is empty.
#[cfg(unix)]
fn group_members(group_id: u32) -> Vec<std::path::PathBuf> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let wanted = group_id.to_string();
    entries
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .bytes()
                .all(|b| b.is_ascii_digit())
        })
        .filter(|entry| {
            let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
                return false;
            };
            // The command name sits in parentheses and can hold spaces, so the fields start after the last one.
            let Some((_, rest)) = stat.rsplit_once(')') else {
                return false;
            };
            rest.split_whitespace().nth(2) == Some(wanted.as_str())
        })
        .map(|entry| entry.path())
        .collect()
}

/// Kill a worker process group that a crashed daemon left. Return whether it was killed.
///
/// A PGID can be reused by an unrelated process once the old group is gone. Workers run with `REFRACT_JOB_ID`
/// in their environment, so the group is killed only when a member read from `/proc` carries the ID of this job.
/// Without `/proc`, and on Windows, nothing is killed.
pub fn kill_stale_group(group_id: u32, job_id: &str) -> bool {
    #[cfg(unix)]
    {
        let marker = format!("REFRACT_JOB_ID={job_id}").into_bytes();
        for member in group_members(group_id) {
            let Ok(environ) = std::fs::read(member.join("environ")) else {
                continue;
            };
            if environ
                .split(|byte| *byte == 0)
                .any(|entry| entry == marker)
            {
                // Python lets an error other than "no such group" escape. This port reports no kill.
                return posix::kill_group(group_id).unwrap_or(false);
            }
        }
        false
    }
    #[cfg(not(unix))]
    {
        let _ = (group_id, job_id);
        false
    }
}

/// A running worker and the process tree under it.
///
/// Dropping a worker that has not exited kills its process tree. On Windows the Job Object also kills a tree
/// whose parent already exited, when the worker is dropped.
pub struct WorkerProcess {
    child: Box<dyn ChildWrapper>,
    pid: u32,
}

impl WorkerProcess {
    /// The process ID of the worker. On POSIX it is also the ID of the process group.
    pub fn id(&self) -> u32 {
        self.pid
    }

    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.child.stdin().take()
    }

    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.child.stdout().take()
    }

    pub fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.child.stderr().take()
    }

    /// The exit status when the worker has exited.
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    /// Wait for the worker to exit. On Windows this also waits for every process of the Job Object.
    pub async fn wait(&mut self) -> io::Result<ExitStatus> {
        self.child.wait().await
    }

    /// Kill the whole process tree of the worker and wait for the worker to exit.
    ///
    /// A worker that already exited is no error. A grandchild that outlives its parent is still killed.
    #[cfg(unix)]
    pub async fn kill(&mut self) -> io::Result<()> {
        match self.child.start_kill() {
            Err(error) if is_gone(&error) => return Ok(()),
            Err(error) if !only_zombies(&error) => return Err(error),
            _ => {}
        }
        // One signal reaches the whole group. A second one can find only zombies, which macOS reports as an error.
        self.child.wait().await.map(drop)
    }

    /// Whether the worker process itself still runs. While it does, the child handle keeps `pid` from reuse.
    ///
    /// This asks the leader, not the Job Object: the `try_wait` of the job stays `None` while a descendant lives,
    /// although it has already reaped an exited leader, after which Windows can give `pid` to another process.
    #[cfg(windows)]
    fn leader_runs(&mut self) -> bool {
        matches!(self.child.inner_mut().try_wait(), Ok(None))
    }

    /// Kill the whole process tree of the worker and wait for the worker to exit.
    ///
    /// A worker that already exited is no error. A grandchild that outlives its parent is still killed.
    #[cfg(not(unix))]
    pub async fn kill(&mut self) -> io::Result<()> {
        #[cfg(windows)]
        let leader_runs = self.leader_runs();
        if let Err(error) = self.child.start_kill()
            && !is_gone(&error)
        {
            return Err(error);
        }
        // A child of an MSIX `pwsh.exe` can sit outside the Job Object, so the parent and child tree goes too.
        #[cfg(windows)]
        if leader_runs {
            let pid = self.pid;
            let _ = tokio::task::spawn_blocking(move || kill_process_tree(pid)).await;
        }
        Box::into_pin(self.child.kill()).await.or_else(|error| {
            // The group is already gone when the start of the kill found no process.
            if is_gone(&error) { Ok(()) } else { Err(error) }
        })
    }
}

impl Drop for WorkerProcess {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.start_kill();
        }
    }
}

/// Start a worker in its own process group, with `cwd` as the working directory and `env` laid over the
/// environment of this process. No shell reads `argv`.
///
/// Stdin is the null device. Stdout and stderr are pipes. On POSIX the worker leads a new session. On Windows it
/// runs in a Job Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, created before the worker runs its first
/// instruction. An npm `.cmd` launcher runs through its `.ps1` shim (see `prepare_command`).
pub async fn spawn_worker(
    argv: &[OsString],
    cwd: &Path,
    env: &HashMap<String, String>,
) -> io::Result<WorkerProcess> {
    let prepared = prepare_command(argv)?;
    let Some((program, args)) = prepared.split_first() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a worker needs a command",
        ));
    };
    let mut wrapped = CommandWrap::with_new(program, |command| {
        command
            .args(args)
            .current_dir(cwd)
            .envs(env)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
    });
    wrapped.wrap(KillOnDrop);
    #[cfg(unix)]
    wrapped.wrap(ProcessSession);
    #[cfg(windows)]
    {
        wrapped.wrap(CreationFlags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW));
        wrapped.wrap(JobObject);
    }
    let child = wrapped.spawn()?;
    let pid = child
        .id()
        .ok_or_else(|| io::Error::other("the worker exited before its process ID was read"))?;
    Ok(WorkerProcess { child, pid })
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::path::Path;
    use std::time::Duration;

    use tokio::io::{AsyncBufReadExt, BufReader};

    use super::*;
    use crate::runner::test_support::{fake_cli, process_alive, python, wait_until};

    fn argv(script: &str, args: &[&Path]) -> Vec<OsString> {
        let mut argv = vec![
            OsString::from(python().expect("a Python interpreter")),
            fake_cli(script).into_os_string(),
        ];
        argv.extend(args.iter().map(|arg| arg.as_os_str().to_owned()));
        argv
    }

    /// Read the first stdout line of the worker, which the fake CLI prints after it records the grandchild.
    async fn first_line(worker: &mut WorkerProcess) -> String {
        let stdout = worker.take_stdout().expect("piped stdout");
        let mut lines = BufReader::new(stdout).lines();
        tokio::time::timeout(Duration::from_secs(60), lines.next_line())
            .await
            .expect("the worker prints a line")
            .expect("readable stdout")
            .unwrap_or_default()
    }

    fn read_pid(path: &Path) -> u32 {
        std::fs::read_to_string(path)
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    fn assert_gone(pid: u32, what: &str) {
        assert!(
            wait_until(Duration::from_secs(20), || !process_alive(pid)),
            "{what} {pid} lives"
        );
    }

    #[tokio::test]
    async fn killing_a_worker_kills_its_grandchild() {
        require_python!();
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("grandchild.pid");
        let mut worker = spawn_worker(
            &argv("spawn_and_sleep", &[&pid_file]),
            dir.path(),
            &HashMap::new(),
        )
        .await
        .unwrap();
        assert_eq!(first_line(&mut worker).await, "ready");
        let (leader, grandchild) = (worker.id(), read_pid(&pid_file));
        assert!(process_alive(grandchild), "the grandchild starts");

        worker.kill().await.unwrap();

        assert_gone(grandchild, "grandchild");
        assert_gone(leader, "worker");
    }

    #[tokio::test]
    async fn killing_a_worker_whose_parent_already_exited_kills_the_grandchild() {
        require_python!();
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("grandchild.pid");
        let mut worker = spawn_worker(
            &argv("grandchild", &[&pid_file]),
            dir.path(),
            &HashMap::new(),
        )
        .await
        .unwrap();
        assert_eq!(first_line(&mut worker).await, "parent-done");
        let grandchild = read_pid(&pid_file);
        assert!(
            wait_until(Duration::from_secs(20), || worker
                .try_wait()
                .unwrap()
                .is_some()
                || !process_alive(worker.id())),
            "the parent exits"
        );
        assert!(
            process_alive(grandchild),
            "the grandchild outlives its parent"
        );

        worker.kill().await.unwrap();

        assert_gone(grandchild, "grandchild");
    }

    #[tokio::test]
    async fn dropping_a_worker_kills_its_grandchild() {
        require_python!();
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("grandchild.pid");
        let mut worker = spawn_worker(
            &argv("spawn_and_sleep", &[&pid_file]),
            dir.path(),
            &HashMap::new(),
        )
        .await
        .unwrap();
        assert_eq!(first_line(&mut worker).await, "ready");
        let grandchild = read_pid(&pid_file);

        drop(worker);

        assert_gone(grandchild, "grandchild");
    }

    #[tokio::test]
    async fn kill_process_tree_kills_the_tree_of_a_pid() {
        require_python!();
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("grandchild.pid");
        let mut worker = spawn_worker(
            &argv("spawn_and_sleep", &[&pid_file]),
            dir.path(),
            &HashMap::new(),
        )
        .await
        .unwrap();
        assert_eq!(first_line(&mut worker).await, "ready");
        let grandchild = read_pid(&pid_file);

        kill_process_tree(worker.id());

        assert_gone(grandchild, "grandchild");
        assert_gone(worker.id(), "worker");
    }

    #[tokio::test]
    async fn killing_a_worker_that_already_exited_succeeds() {
        require_python!();
        let dir = tempfile::tempdir().unwrap();
        let mut worker = spawn_worker(&argv("exit_now", &[]), dir.path(), &HashMap::new())
            .await
            .unwrap();
        let status = worker.wait().await.unwrap();
        assert!(status.success(), "{status:?}");

        worker.kill().await.unwrap();
        worker.kill().await.unwrap();
    }

    /// The argv of a parent that starts a long-sleeping grandchild, records its PID, prints, and exits. The reuse
    /// loop can run for minutes, so the grandchild must outlive it.
    #[cfg(windows)]
    fn orphaning_parent(dir: &Path, pid_file: &Path) -> Vec<OsString> {
        let script = dir.join("orphan.py");
        std::fs::write(
            &script,
            "import subprocess, sys\nchild = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(600)'], creationflags=subprocess.DETACHED_PROCESS)\nopen(sys.argv[1], 'w').write(str(child.pid))\nprint('parent-done', flush=True)\n",
        )
        .unwrap();
        vec![
            OsString::from(python().expect("a Python interpreter")),
            script.into_os_string(),
            pid_file.as_os_str().to_owned(),
        ]
    }

    /// Start suspended processes until one gets `pid`. A suspended process never runs, so a try is cheap.
    #[cfg(windows)]
    fn process_with_reused_pid(pid: u32) -> Option<std::process::Child> {
        use std::os::windows::process::CommandExt;
        const CREATE_SUSPENDED: u32 = 0x0000_0004;
        let deadline = std::time::Instant::now() + Duration::from_secs(120);
        let mut attempts = 0u32;
        while std::time::Instant::now() < deadline {
            attempts += 1;
            let mut child = std::process::Command::new("cmd.exe")
                .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            if child.id() == pid {
                println!("PID {pid} reused after {attempts} attempts");
                return Some(child);
            }
            child.kill().unwrap();
            child.wait().unwrap();
        }
        println!("PID {pid} not reused after {attempts} attempts");
        None
    }

    #[cfg(windows)]
    #[test]
    fn kill_process_tree_of_a_reused_pid_kills_the_new_owner_but_not_older_orphans() {
        require_python!();
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("grandchild.pid");
        let command = orphaning_parent(dir.path(), &pid_file);
        let mut parent = std::process::Command::new(&command[0])
            .args(&command[1..])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let stale = parent.id();
        assert!(parent.wait().unwrap().success());
        drop(parent);
        let orphan = read_pid(&pid_file);
        assert!(process_alive(orphan), "the orphan outlives its parent");

        let Some(mut unrelated) = process_with_reused_pid(stale) else {
            kill_process_tree(orphan);
            return;
        };
        kill_process_tree(stale);
        std::thread::sleep(Duration::from_secs(1));
        let unrelated_survives = unrelated.try_wait().unwrap().is_none();
        let orphan_survives = process_alive(orphan);
        println!("unrelated survives: {unrelated_survives}, orphan survives: {orphan_survives}");
        let _ = unrelated.kill();
        let _ = unrelated.wait();
        if orphan_survives {
            kill_process_tree(orphan);
        }
        // A bare PID names whatever process holds it now, so a caller must pass only a PID that it still holds.
        assert!(
            !unrelated_survives,
            "taskkill spared the new owner of the PID"
        );
        // The tree walk does not adopt a process that is older than its parent.
        assert!(orphan_survives, "taskkill killed an older orphan");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn killing_a_worker_whose_pid_was_reused_spares_the_new_process() {
        require_python!();
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("grandchild.pid");
        let mut worker = spawn_worker(
            &orphaning_parent(dir.path(), &pid_file),
            dir.path(),
            &HashMap::new(),
        )
        .await
        .unwrap();
        assert_eq!(first_line(&mut worker).await, "parent-done");
        let grandchild = read_pid(&pid_file);
        // The grandchild has no console. A console that it shared with the leader would keep the leader's PID taken.
        // The live grandchild keeps the job busy, so `try_wait` stays `None` after it reaps the leader.
        assert!(
            wait_until(Duration::from_secs(20), || {
                assert!(worker.try_wait().unwrap().is_none());
                !process_alive(worker.id())
            }),
            "the parent exits"
        );
        assert!(worker.try_wait().unwrap().is_none());
        // Checked here too, because Windows does not always give the PID back below.
        assert!(!worker.leader_runs(), "an exited leader counts as running");
        let Some(mut unrelated) = process_with_reused_pid(worker.id()) else {
            worker.kill().await.unwrap();
            return;
        };
        assert!(process_alive(grandchild), "the job still holds a process");

        worker.kill().await.unwrap();
        std::thread::sleep(Duration::from_secs(1));
        let survives = unrelated.try_wait().unwrap().is_none();
        let _ = unrelated.kill();
        let _ = unrelated.wait();

        assert!(survives, "the new owner of the PID was killed");
        assert_gone(grandchild, "grandchild");
    }

    #[test]
    fn run_captured_times_out_when_a_grandchild_keeps_the_pipes_open() {
        require_python!();
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("grandchild.pid");
        let argv = argv("grandchild", &[&pid_file]);
        let mut command = std::process::Command::new(&argv[0]);
        command.args(&argv[1..]);
        let started = std::time::Instant::now();

        let result = run_captured(process_group_command(&mut command), Duration::from_secs(5));

        kill_process_tree(read_pid(&pid_file));
        assert!(
            matches!(result, Err(CommandError::TimedOut)),
            "{result:?} after {:?}",
            started.elapsed()
        );
        assert!(started.elapsed() < Duration::from_secs(40));
    }

    #[test]
    fn kill_process_tree_of_a_missing_process_does_nothing() {
        // A large process ID that no process holds. The call must neither panic nor hang.
        kill_process_tree(u32::MAX / 2);
    }

    #[tokio::test]
    async fn a_worker_gets_the_working_directory_and_the_environment_overlay() {
        require_python!();
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("show.py");
        std::fs::write(
            &script,
            "import os, sys\nprint(os.getcwd())\nprint(os.environ.get('REFRACT_WORKER_MARK', ''))\nsys.stdout.flush()\n",
        )
        .unwrap();
        let env = HashMap::from([("REFRACT_WORKER_MARK".to_string(), "mark-7".to_string())]);
        let mut worker = spawn_worker(
            &[
                OsString::from(python().unwrap()),
                script.clone().into_os_string(),
            ],
            dir.path(),
            &env,
        )
        .await
        .unwrap();
        let stdout = worker.take_stdout().unwrap();
        let mut lines = BufReader::new(stdout).lines();
        let cwd = lines.next_line().await.unwrap().unwrap();
        let mark = lines.next_line().await.unwrap().unwrap();
        worker.wait().await.unwrap();
        assert_eq!(
            std::fs::canonicalize(&cwd).unwrap(),
            std::fs::canonicalize(dir.path()).unwrap()
        );
        assert_eq!(mark, "mark-7");
    }

    #[tokio::test]
    async fn a_missing_executable_is_an_io_error() {
        let dir = tempfile::tempdir().unwrap();
        let error = spawn_worker(
            &[OsString::from("refract-no-such-worker-binary")],
            dir.path(),
            &HashMap::new(),
        )
        .await
        .err()
        .expect("the spawn fails");
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn an_empty_argv_is_an_invalid_input_error() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let error = runtime
            .block_on(spawn_worker(&[], Path::new("."), &HashMap::new()))
            .err()
            .expect("the spawn fails");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    }

    const RECORD_ARGV: &str = "import json\nimport sys\n\ncode, record, *rest = sys.argv[1:]\nwith open(record, 'w', encoding='utf-8') as handle:\n    json.dump(rest, handle)\nsys.exit(int(code))\n";

    #[test]
    fn a_launcher_preserves_arguments_and_the_exit_code() {
        require_python!();
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("record_argv.py");
        std::fs::write(&script, RECORD_ARGV).unwrap();
        let record = dir.path().join("argv.json");
        let bin_dir = dir.path().join("bin");
        std::fs::create_dir(&bin_dir).unwrap();
        let launcher = crate::runner::test_support::install_launcher(
            &bin_dir,
            "fakecli",
            &script,
            &["3".to_string(), record.to_string_lossy().into_owned()],
        );
        let args = ["a&b", "100%", "\"quoted\"", "with space", "caf\u{e9}"];
        let mut command = vec![launcher.into_os_string()];
        command.extend(args.iter().map(OsString::from));

        let prepared = prepare_command(&command).unwrap();
        let status = std::process::Command::new(&prepared[0])
            .args(&prepared[1..])
            .current_dir(dir.path())
            .status()
            .unwrap();

        assert_eq!(status.code(), Some(3));
        let recorded: Vec<String> =
            serde_json::from_str(&std::fs::read_to_string(&record).unwrap()).unwrap();
        assert_eq!(recorded, args);
    }

    const RECORD_STDIN: &str = "import json\nimport sys\n\nrecord = sys.argv[1]\nraw = sys.stdin.buffer.read()\nwith open(record, 'w', encoding='utf-8') as handle:\n    json.dump({'hex': raw.hex(), 'text': raw.decode('utf-8')}, handle)\n";

    #[test]
    fn a_launcher_delivers_stdin_unchanged() {
        use std::io::Write;

        require_python!();
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("record_stdin.py");
        std::fs::write(&script, RECORD_STDIN).unwrap();
        let record = dir.path().join("stdin.json");
        let bin_dir = dir.path().join("bin");
        std::fs::create_dir(&bin_dir).unwrap();
        let launcher = crate::runner::test_support::install_launcher(
            &bin_dir,
            "fakecli",
            &script,
            &[record.to_string_lossy().into_owned()],
        );
        let payload = "the prompt caf\u{e9}";

        let prepared = prepare_command(&[launcher.into_os_string()]).unwrap();
        let mut child = std::process::Command::new(&prepared[0])
            .args(&prepared[1..])
            .current_dir(dir.path())
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.as_bytes())
            .unwrap();
        assert!(child.wait().unwrap().success());

        let recorded: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&record).unwrap()).unwrap();
        let hex: String = payload.bytes().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(recorded, serde_json::json!({"hex": hex, "text": payload}));
    }

    #[test]
    fn a_command_that_is_not_a_batch_launcher_stays_as_it_is() {
        let command: Vec<OsString> = ["claude.exe", "-p", "a&b"].map(OsString::from).to_vec();
        assert_eq!(prepare_command(&command).unwrap(), command);
        assert!(prepare_command(&[]).unwrap().is_empty());
    }

    #[test]
    fn a_process_group_command_runs_and_its_tree_can_be_killed() {
        require_python!();
        let mut command = std::process::Command::new(python().unwrap());
        command
            .args(["-c", "import time; time.sleep(60)"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = process_group_command(&mut command).spawn().unwrap();

        kill_process_tree(child.id());

        assert!(
            wait_until(Duration::from_secs(20), || child
                .try_wait()
                .unwrap()
                .is_some()),
            "the process lives"
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn kill_stale_group_kills_only_a_group_that_carries_the_job_id() {
        require_python!();
        let dir = tempfile::tempdir().unwrap();
        let env = HashMap::from([("REFRACT_JOB_ID".to_string(), "job-stale".to_string())]);
        let mut worker = spawn_worker(
            &[
                OsString::from(python().unwrap()),
                OsString::from("-c"),
                OsString::from("import time; time.sleep(60)"),
            ],
            dir.path(),
            &env,
        )
        .await
        .unwrap();
        let group = worker.id();

        assert!(!kill_stale_group(group, "another-job"));
        assert!(process_alive(group));
        assert!(kill_stale_group(group, "job-stale"));

        let status = worker.wait().await.unwrap();
        assert!(!status.success());
    }

    #[test]
    fn kill_stale_group_leaves_a_group_that_no_process_holds() {
        assert!(!kill_stale_group(u32::MAX / 2, "job-1"));
    }
}
