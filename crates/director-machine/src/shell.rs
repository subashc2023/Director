//! The `shell` tool: runs a command in one of the chat's folders.
//!
//! - **Environment:** it starts from an empty environment plus an allowlist (`ALLOWED_VARS`), so
//!   the serving program's secrets, such as a server's API keys, never reach it.
//! - **Process tree:** a timeout or Stop (`Shells::cancel`) kills the command and everything it
//!   started, through a Job Object on Windows and a process group elsewhere. So does the command
//!   ending: nothing it left running in the background outlives it.
//! - **Limits:** at most 4 run at once on a machine.
//!
//! Known limit: on Windows the process joins its job just after it starts, before PowerShell has
//! loaded, so it can't have started anything yet; on Unix a process group's id could in theory be
//! reused by then for the final kill after the command exits, which needs the PIDs to wrap around
//! within microseconds.

use std::collections::{HashMap, VecDeque};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::Outcome;

/// A command's timeout when the model gives none, and the longest it may give, in seconds.
pub const DEFAULT_TIMEOUT_SECS: u64 = 120;
pub const MAX_TIMEOUT_SECS: u64 = 600;
/// Most shells running at once on one machine.
const MAX_RUNNING: usize = 4;
/// Longest command, in characters.
const MAX_COMMAND_CHARS: usize = 20_000;
/// Bytes of each stream kept from its start and from its end; both streams' together stay under
/// `MAX_OUTPUT_CHARS`.
const KEPT_BYTES: usize = 4_500;
/// How often a running command is checked for its end, a Stop or its timeout.
const CHECK_EVERY: Duration = Duration::from_millis(50);
/// How long the output is still read once the command's tree is killed. On Unix, a process it
/// started in a session of its own (`setsid`) escapes the kill, and holds the pipes open for as
/// long as it runs.
const READ_AFTER_KILL: Duration = Duration::from_secs(2);
/// Ends the output when something still held the pipes open then.
const HELD: &str = "(Something it started still runs and holds its output open; what that \
                    writes now isn't read.)";

/// The environment variables a command gets, from the serving program's own; names are matched
/// ignoring case on Windows. Paths and locale only: nothing that holds a secret.
const ALLOWED_VARS: &[&str] = if cfg!(windows) {
    &[
        "PATH",
        "PATHEXT",
        "SystemRoot",
        "SystemDrive",
        "windir",
        "ComSpec",
        "TEMP",
        "TMP",
        "USERPROFILE",
        "HOMEDRIVE",
        "HOMEPATH",
        "APPDATA",
        "LOCALAPPDATA",
        "ProgramData",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
        "CommonProgramFiles",
        "CommonProgramFiles(x86)",
        "CommonProgramW6432",
        "USERNAME",
        "USERDOMAIN",
        "COMPUTERNAME",
        "OS",
        "PROCESSOR_ARCHITECTURE",
        "NUMBER_OF_PROCESSORS",
        "LANG",
        "TERM",
    ]
} else {
    &[
        "PATH", "HOME", "USER", "LOGNAME", "SHELL", "TMPDIR", "LANG", "LC_ALL", "LC_CTYPE", "TERM",
        "TZ",
    ]
};

/// A `shell` call, checked when parsed.
#[derive(Debug, Clone, PartialEq)]
pub struct ShellCall {
    pub command: String,
    /// Where it runs, as the model gave it; "." (the first folder) when it gave none.
    pub cwd: String,
    pub timeout: Duration,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ShellArguments {
    command: String,
    cwd: Option<String>,
    timeout_seconds: Option<u64>,
}

impl ShellCall {
    /// Parses a call to the tool `name` as the model wrote it; `Ok(None)` when `name` isn't
    /// `shell`. The error is a message for the model.
    pub fn parse(name: &str, arguments: &str) -> Result<Option<ShellCall>, String> {
        if name != "shell" {
            return Ok(None);
        }
        let args: ShellArguments = serde_json::from_str(arguments)
            .map_err(|err| format!("invalid arguments for shell: {err}"))?;
        check_command(&args.command)?;
        let seconds = args.timeout_seconds.unwrap_or(DEFAULT_TIMEOUT_SECS);
        if seconds == 0 || seconds > MAX_TIMEOUT_SECS {
            return Err(format!("timeout_seconds must be 1 to {MAX_TIMEOUT_SECS}"));
        }
        Ok(Some(ShellCall {
            command: args.command,
            cwd: args.cwd.unwrap_or_else(|| ".".to_owned()),
            timeout: Duration::from_secs(seconds),
        }))
    }
}

/// Why `command` can't be run, as a message for the model: it is blank, or too long.
pub(crate) fn check_command(command: &str) -> Result<(), String> {
    if command.trim().is_empty() {
        return Err("the command is empty".to_owned());
    }
    if command.chars().count() > MAX_COMMAND_CHARS {
        return Err(format!(
            "the command is longer than {MAX_COMMAND_CHARS} characters"
        ));
    }
    Ok(())
}

/// Most cancels kept for calls that haven't started (see `Shells::cancel`).
pub(crate) const MAX_EARLY_CANCELS: usize = 64;

/// The shells running on a machine, by their tool call's id, so Stop can reach them.
#[derive(Debug, Default)]
pub struct Shells {
    state: Mutex<ShellsState>,
}

#[derive(Debug, Default)]
struct ShellsState {
    running: HashMap<String, Arc<AtomicBool>>,
    /// Calls cancelled before they started, newest last: a machine serves one poll's requests at
    /// once, so a Stop's `Cancel` can come before its `Run`.
    early: VecDeque<String>,
}

impl Shells {
    fn lock(&self) -> MutexGuard<'_, ShellsState> {
        // Nothing that could panic runs while the lock is held.
        self.state
            .lock()
            .expect("the shells' lock is never poisoned")
    }

    /// Stops the shell running for tool call `call_id`, and everything it started, within 50 ms;
    /// false when none is. Then the call, if it comes later, doesn't start (the last 64 such
    /// calls are remembered).
    pub fn cancel(&self, call_id: &str) -> bool {
        let mut state = self.lock();
        if let Some(stopped) = state.running.get(call_id) {
            stopped.store(true, Ordering::SeqCst);
            return true;
        }
        if state.early.len() == MAX_EARLY_CANCELS {
            state.early.pop_front();
        }
        state.early.push_back(call_id.to_owned());
        false
    }

    /// Whether a Stop came for tool call `call_id` before it started (`cancel`), using it up: a
    /// background command (`jobs`) checks this once it holds its place, so a Stop is never lost
    /// between the two.
    pub(crate) fn take_early(&self, call_id: &str) -> bool {
        let mut state = self.lock();
        let at = state.early.iter().position(|id| id == call_id);
        at.and_then(|at| state.early.remove(at)).is_some()
    }

    /// How many shells are running.
    pub fn running(&self) -> usize {
        self.lock().running.len()
    }

    /// Stops every running shell: the serving program is stopping, or its lock closed.
    pub fn cancel_all(&self) {
        for stopped in self.lock().running.values() {
            stopped.store(true, Ordering::SeqCst);
        }
    }
}

/// Runs `call` in `dir`, a folder `fs_scope` allowed, as tool call `call_id`. Blocks until the
/// command ends, times out or is stopped. A non-zero exit code is an error result.
pub(crate) fn run(call: &ShellCall, dir: &Path, shells: &Shells, call_id: &str) -> Outcome {
    let stopped = Arc::new(AtomicBool::new(false));
    {
        let mut state = shells.lock();
        if let Some(at) = state.early.iter().position(|id| id == call_id) {
            state.early.remove(at);
            return Outcome::error("not run: stopped by the user before it started");
        }
        let running = &mut state.running;
        if running.len() >= MAX_RUNNING {
            return Outcome::error(format!(
                "not run: {MAX_RUNNING} shell commands are running on this machine already; try \
                 again when one ends"
            ));
        }
        if running.contains_key(call_id) {
            return Outcome::error("not run: this call is running already");
        }
        running.insert(call_id.to_owned(), Arc::clone(&stopped));
    }
    let outcome = run_tree(call, dir, &stopped);
    shells.lock().running.remove(call_id);
    outcome
}

/// How a command ended.
pub(crate) enum Ended {
    Exited(ExitStatus),
    Stopped,
    TimedOut,
    /// Waiting on it failed: it was killed.
    Lost(io::Error),
}

fn run_tree(call: &ShellCall, dir: &Path, stopped: &AtomicBool) -> Outcome {
    let ran = match spawn(&call.command, dir) {
        Ok(spawned) => spawned.finish(call.timeout, stopped),
        Err(why) => return Outcome::error(why),
    };
    let (label, took) = (ran.label, format_seconds(ran.took));
    let (head, is_error) = match ran.ended {
        Ended::Exited(status) => match status.code() {
            Some(0) => (format!("{label} exited with code 0 after {took}"), false),
            Some(code) => (
                format!("{label} exited with code {code} after {took}"),
                true,
            ),
            None => (format!("{label} was killed by a signal after {took}"), true),
        },
        Ended::Stopped => (
            format!(
                "stopped by the user after {took}: the command and everything it started were \
                 killed"
            ),
            true,
        ),
        Ended::TimedOut => (
            format!(
                "timed out after {took}: the command and everything it started were killed; give \
                 a longer timeout_seconds if it needs one (at most {MAX_TIMEOUT_SECS})"
            ),
            true,
        ),
        Ended::Lost(err) => (
            format!("waiting for {label} failed ({err}); it was killed"),
            true,
        ),
    };
    let output = format!("{head}\n{}", ran.output);
    if is_error {
        Outcome::error(output)
    } else {
        Outcome::ok(output)
    }
}

/// A command that has started, in a process tree of its own, its output being read.
pub(crate) struct Spawned {
    child: Child,
    tree: Tree,
    stdout: Reader,
    stderr: Reader,
    /// The shell's name, for messages.
    label: &'static str,
    started: Instant,
}

/// What a command did: how it ended, after how long, and what it wrote.
pub(crate) struct Ran {
    pub ended: Ended,
    pub took: Duration,
    /// Each stream it wrote to, as `stdout:\n…` and `stderr:\n…` (its start and end when long),
    /// or `(no output)`; then a note when something it started held its output open.
    pub output: String,
    /// The shell it ran in, for messages.
    pub label: &'static str,
}

/// Starts `command` in a shell in `dir`, a folder `fs_scope` allowed, with the allowed
/// environment and no input, in a process tree that can be killed whole. Why not, for the model.
pub(crate) fn spawn(command_line: &str, dir: &Path) -> Result<Spawned, String> {
    let (program, label, args) = shell_for(command_line);
    let mut command = Command::new(&program);
    command
        .args(args)
        .current_dir(dir)
        .env_clear()
        .envs(allowed_env())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // No console window pops up on the machine.
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Its own process group, which the kill takes whole.
        command.process_group(0);
    }
    let started = Instant::now();
    let mut child = command
        .spawn()
        .map_err(|err| format!("couldn't start {label}: {err}"))?;
    let tree = match Tree::of(&child) {
        Ok(tree) => tree,
        Err(err) => {
            // Without its tree it couldn't be stopped: don't let it run.
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("couldn't start {label} stoppably: {err}"));
        }
    };
    let stdout = capture(child.stdout.take());
    let stderr = capture(child.stderr.take());
    Ok(Spawned {
        child,
        tree,
        stdout,
        stderr,
        label,
        started,
    })
}

impl Spawned {
    /// Waits for the command to end, killing it after `timeout` or once `stopped`, then kills
    /// whatever it left running and reads the rest of its output. Blocks.
    pub(crate) fn finish(mut self, timeout: Duration, stopped: &AtomicBool) -> Ran {
        let ended = wait(&mut self.child, &self.tree, timeout, stopped);
        // Whatever it left running in the background goes with it, which also closes the pipes,
        // unless it escaped the kill (`READ_AFTER_KILL`).
        self.tree.kill();
        let (stdout, stderr) = (self.stdout, self.stderr);
        let read_until = Instant::now() + READ_AFTER_KILL;
        while !(stdout.done() && stderr.done()) && Instant::now() < read_until {
            std::thread::sleep(Duration::from_millis(10));
        }
        let held = !(stdout.done() && stderr.done());
        let took = self.started.elapsed();
        let mut output = String::new();
        for (name, captured) in [("stdout", stdout.take()), ("stderr", stderr.take())] {
            if captured.total > 0 {
                if !output.is_empty() {
                    output.push('\n');
                }
                output.push_str(&format!("{name}:\n{}", captured.text()));
            }
        }
        if output.is_empty() {
            output.push_str("(no output)");
        }
        if held {
            output.push('\n');
            output.push_str(HELD);
        }
        Ran {
            ended,
            took,
            output,
            label: self.label,
        }
    }
}

/// Waits for `child` to end, killing its tree after `timeout` or once `stopped`.
fn wait(child: &mut Child, tree: &Tree, timeout: Duration, stopped: &AtomicBool) -> Ended {
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ended::Exited(status),
            Ok(None) => {}
            Err(err) => {
                tree.kill();
                let _ = child.wait();
                return Ended::Lost(err);
            }
        }
        let ended = if stopped.load(Ordering::SeqCst) {
            Ended::Stopped
        } else if started.elapsed() >= timeout {
            Ended::TimedOut
        } else {
            std::thread::sleep(CHECK_EVERY);
            continue;
        };
        tree.kill();
        // The kill has been asked for; reaping the process is all that's left.
        let _ = child.wait();
        return ended;
    }
}

/// The shell to run `command` in: its program, its name for the result, and its arguments.
/// PowerShell 7 (`pwsh`) on Windows when it's on the PATH, else Windows PowerShell 5.1; `/bin/sh`
/// elsewhere.
fn shell_for(command: &str) -> (PathBuf, &'static str, Vec<String>) {
    if cfg!(windows) {
        let pwsh = std::env::var_os("PATH").and_then(|path| {
            std::env::split_paths(&path)
                .map(|dir| dir.join("pwsh.exe"))
                .find(|candidate| candidate.is_file())
        });
        let (program, label) = match pwsh {
            Some(pwsh) => (pwsh, "PowerShell 7"),
            None => {
                let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
                let program = PathBuf::from(root)
                    .join("System32")
                    .join("WindowsPowerShell")
                    .join("v1.0")
                    .join("powershell.exe");
                (program, "Windows PowerShell")
            }
        };
        // UTF-8 output, and no progress bars written into it.
        let script = format!(
            "$ProgressPreference = 'SilentlyContinue'; \
             [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false); {command}"
        );
        let args = ["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"]
            .into_iter()
            .map(str::to_owned)
            .chain([script])
            .collect();
        (program, label, args)
    } else {
        let args = vec!["-c".to_owned(), command.to_owned()];
        (PathBuf::from("/bin/sh"), "/bin/sh", args)
    }
}

/// The serving program's environment variables that `ALLOWED_VARS` names.
pub(crate) fn allowed_env() -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    std::env::vars_os()
        .filter(|(name, _)| {
            let name = name.to_string_lossy();
            ALLOWED_VARS.iter().any(|allowed| {
                if cfg!(windows) {
                    allowed.eq_ignore_ascii_case(&name)
                } else {
                    *allowed == name
                }
            })
        })
        .collect()
}

fn format_seconds(elapsed: Duration) -> String {
    format!("{:.1} s", elapsed.as_secs_f64())
}

/// One stream's output: its first and last `KEPT_BYTES`, and how much there was.
#[derive(Default)]
struct Captured {
    head: Vec<u8>,
    tail: Vec<u8>,
    total: usize,
}

impl Captured {
    fn text(&self) -> String {
        let head = String::from_utf8_lossy(&self.head);
        let left_out = self.total - self.head.len() - self.tail.len();
        if left_out == 0 {
            return format!("{head}{}", String::from_utf8_lossy(&self.tail));
        }
        format!(
            "{head}\n[{left_out} bytes left out]\n{}",
            String::from_utf8_lossy(&self.tail)
        )
    }

    fn add(&mut self, mut bytes: &[u8]) {
        self.total += bytes.len();
        let room = KEPT_BYTES - self.head.len();
        if room > 0 {
            let taken = room.min(bytes.len());
            self.head.extend_from_slice(&bytes[..taken]);
            bytes = &bytes[taken..];
        }
        self.tail.extend_from_slice(bytes);
        if self.tail.len() > KEPT_BYTES {
            let extra = self.tail.len() - KEPT_BYTES;
            self.tail.drain(..extra);
        }
    }
}

/// One stream, read to its end on its own thread, so the command never blocks on a full pipe.
struct Reader {
    captured: Arc<Mutex<Captured>>,
    thread: std::thread::JoinHandle<()>,
}

impl Reader {
    /// Whether the stream has ended.
    fn done(&self) -> bool {
        self.thread.is_finished()
    }

    /// What was read so far. A thread still reading is left to end with its pipe.
    fn take(self) -> Captured {
        let mut captured = self.captured.lock().unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut captured)
    }
}

fn capture(pipe: Option<impl Read + Send + 'static>) -> Reader {
    let captured = Arc::new(Mutex::new(Captured::default()));
    let filled = Arc::clone(&captured);
    let thread = std::thread::spawn(move || {
        let Some(mut pipe) = pipe else {
            return;
        };
        let mut buffer = [0u8; 8192];
        // A read error ends the stream like its end does: what was read so far is kept.
        while let Ok(read) = pipe.read(&mut buffer) {
            if read == 0 {
                break;
            }
            let mut captured = filled.lock().unwrap_or_else(PoisonError::into_inner);
            captured.add(&buffer[..read]);
        }
    });
    Reader { captured, thread }
}

/// A command's process tree, killed whole.
#[cfg(windows)]
pub(crate) struct Tree {
    job: windows_sys::Win32::Foundation::HANDLE,
}

// SAFETY: a job's handle is a kernel object's, usable from any thread, and only `Tree` holds it.
#[cfg(windows)]
unsafe impl Send for Tree {}
// SAFETY: as above; `kill` (TerminateJobObject) may run on several threads at once, and closing
// the handle needs `&mut` (`drop`).
#[cfg(windows)]
unsafe impl Sync for Tree {}

#[cfg(windows)]
impl Tree {
    /// A Job Object holding `child`. Closing it kills whatever is still in it.
    pub(crate) fn of(child: &Child) -> io::Result<Tree> {
        use std::os::windows::io::AsRawHandle;
        Self::holding(child.as_raw_handle())
    }

    /// A Job Object holding the process `process` is a handle to.
    pub(crate) fn holding(process: std::os::windows::io::RawHandle) -> io::Result<Tree> {
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };
        // SAFETY: plain Win32 calls on a job this function creates and a process handle its
        // caller's child owns for the duration of the call; the limits struct outlives the call
        // that reads it.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err(io::Error::last_os_error());
            }
            // Dropped on every error below, which closes the job.
            let tree = Tree { job };
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let set = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if set == 0 || AssignProcessToJobObject(job, process) == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(tree)
        }
    }

    pub(crate) fn kill(&self) {
        // SAFETY: `job` is a live job handle until `drop`. A failure (the job is empty) is fine.
        unsafe {
            windows_sys::Win32::System::JobObjects::TerminateJobObject(self.job, 1);
        }
    }
}

#[cfg(windows)]
impl Drop for Tree {
    fn drop(&mut self) {
        // SAFETY: `job` was created by `of` and is closed only here.
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.job);
        }
    }
}

#[cfg(unix)]
pub(crate) struct Tree {
    group: libc::pid_t,
}

#[cfg(unix)]
impl Tree {
    /// `child`'s process group, which it leads (`process_group(0)`).
    pub(crate) fn of(child: &Child) -> io::Result<Tree> {
        Self::led_by(child.id())
    }

    /// The process group the process `pid` leads (`process_group(0)`).
    pub(crate) fn led_by(pid: u32) -> io::Result<Tree> {
        let group = libc::pid_t::try_from(pid)
            .map_err(|_| io::Error::other("the process id doesn't fit a pid_t"))?;
        Ok(Tree { group })
    }

    pub(crate) fn kill(&self) {
        // SAFETY: signals the group this command leads. A failure (the group is gone) is fine.
        unsafe {
            libc::kill(-self.group, libc::SIGKILL);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn call(command: &str, timeout_seconds: u64) -> ShellCall {
        ShellCall {
            command: command.to_owned(),
            cwd: ".".to_owned(),
            timeout: Duration::from_secs(timeout_seconds),
        }
    }

    #[test]
    fn a_shell_call_is_checked_when_parsed() {
        assert_eq!(
            ShellCall::parse("shell", r#"{"command":"git status"}"#),
            Ok(Some(ShellCall {
                command: "git status".to_owned(),
                cwd: ".".to_owned(),
                timeout: Duration::from_secs(DEFAULT_TIMEOUT_SECS),
            }))
        );
        assert_eq!(ShellCall::parse("read_file", "{}"), Ok(None));
        for (arguments, says) in [
            (r#"{"command":"  "}"#, "the command is empty"),
            (r#"{"command":"ls","timeout_seconds":0}"#, "1 to 600"),
            (r#"{"command":"ls","timeout_seconds":601}"#, "1 to 600"),
            (r#"{"command":"ls","env":{}}"#, "unknown field"),
        ] {
            let err = ShellCall::parse("shell", arguments).unwrap_err();
            assert!(err.contains(says), "{arguments}: {err}");
        }
    }

    #[test]
    fn a_command_runs_in_its_folder_and_reports_its_exit_code() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("marker.txt"), "here").unwrap();
        let shells = Shells::default();
        let listing = if cfg!(windows) {
            "Get-Content marker.txt"
        } else {
            "cat marker.txt"
        };
        let ran = run(&call(listing, 30), dir.path(), &shells, "c1");
        assert!(!ran.is_error, "{}", ran.output);
        assert!(ran.output.contains("exited with code 0"), "{}", ran.output);
        assert!(ran.output.contains("stdout:\nhere"), "{}", ran.output);
        let failed = run(&call("exit 3", 30), dir.path(), &shells, "c2");
        assert!(
            failed.is_error && failed.output.contains("exited with code 3"),
            "{}",
            failed.output
        );
    }

    #[test]
    fn the_command_gets_only_the_allowed_environment() {
        let dir = tempfile::tempdir().unwrap();
        let dump = if cfg!(windows) {
            "Get-ChildItem env: | ForEach-Object { \"$($_.Name)=\" }"
        } else {
            "env | sed 's/=.*/=/'"
        };
        let ran = run(&call(dump, 30), dir.path(), &Shells::default(), "c1");
        assert!(!ran.is_error, "{}", ran.output);
        assert!(ran.output.contains("PATH="), "{}", ran.output);
        // Cargo gives this test process variables of its own; none of them, nor any other this
        // process has outside the allowlist (an API key, say), reaches the command.
        assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
        let names = || std::env::vars_os().map(|(name, _)| name.to_string_lossy().into_owned());
        // The shells set these themselves, whatever they're given.
        let own = ["PSModulePath", "PWD", "OLDPWD", "SHLVL", "_"];
        let leaked: Vec<String> = names()
            .filter(|name| !ALLOWED_VARS.iter().any(|a| a.eq_ignore_ascii_case(name)))
            .filter(|name| !own.contains(&name.as_str()))
            .filter(|name| ran.output.lines().any(|line| line == format!("{name}=")))
            .collect();
        assert!(leaked.is_empty(), "leaked: {leaked:?}");
    }

    #[test]
    fn a_timeout_kills_what_the_command_started_too() {
        let dir = tempfile::tempdir().unwrap();
        // The command starts a child that would outlive it, records its id, and waits.
        let start = if cfg!(windows) {
            "$p = Start-Process -PassThru -WindowStyle Hidden pwsh -ArgumentList '-NoProfile','-Command','Start-Sleep 60'; \
             Set-Content pid.txt $p.Id; Start-Sleep 60"
        } else {
            "sleep 60 & echo $! > pid.txt; sleep 60"
        };
        let started = Instant::now();
        let ran = run(&call(start, 6), dir.path(), &Shells::default(), "c1");
        assert!(
            ran.is_error && ran.output.starts_with("timed out after"),
            "{}",
            ran.output
        );
        assert!(started.elapsed() < Duration::from_secs(20));
        let pid = std::fs::read_to_string(dir.path().join("pid.txt")).unwrap();
        assert!(!alive(pid.trim()), "the child {pid} outlived the timeout");
    }

    /// A child in a session of its own (`setsid`) escapes the kill and keeps the output pipes
    /// open; the call returns anyway, with what was written before and a note. Linux only: macOS
    /// has no `setsid` command, and on Windows the job holds every child.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_child_that_escapes_the_kill_with_the_output_open_doesnt_hold_the_call() {
        let dir = tempfile::tempdir().unwrap();
        let command = "echo before; setsid sleep 30 & echo $! > pid.txt; echo after";
        let started = Instant::now();
        let ran = run(&call(command, 10), dir.path(), &Shells::default(), "c1");
        assert!(
            started.elapsed() < Duration::from_secs(8),
            "took {:?}",
            started.elapsed()
        );
        assert!(!ran.is_error, "{}", ran.output);
        assert!(
            ran.output.contains("stdout:\nbefore\nafter"),
            "{}",
            ran.output
        );
        assert!(ran.output.ends_with(HELD), "{}", ran.output);
        let pid = std::fs::read_to_string(dir.path().join("pid.txt")).unwrap();
        run(
            &call(&format!("kill {}", pid.trim()), 10),
            dir.path(),
            &Shells::default(),
            "c2",
        );
    }

    #[test]
    fn cancel_stops_a_running_command_and_four_run_at_most() {
        let dir = tempfile::tempdir().unwrap();
        let shells = Arc::new(Shells::default());
        let long = if cfg!(windows) {
            "Start-Sleep 60"
        } else {
            "sleep 60"
        };
        let running: Vec<_> = (0..MAX_RUNNING)
            .map(|i| {
                let (shells, dir) = (Arc::clone(&shells), dir.path().to_path_buf());
                std::thread::spawn(move || run(&call(long, 60), &dir, &shells, &format!("c{i}")))
            })
            .collect();
        let deadline = Instant::now() + Duration::from_secs(10);
        while shells.lock().running.len() < MAX_RUNNING {
            assert!(
                Instant::now() < deadline,
                "the commands didn't all start within 10 s"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let fifth = run(&call(long, 60), dir.path(), &shells, "c9");
        assert!(
            fifth.output.contains("4 shell commands are running"),
            "{}",
            fifth.output
        );
        assert!(!shells.cancel("c9"), "nothing runs for an unknown call");
        let started = Instant::now();
        assert!(shells.cancel("c0"));
        shells.cancel_all();
        for handle in running {
            let ran = handle.join().unwrap();
            assert!(
                ran.output.starts_with("stopped by the user"),
                "{}",
                ran.output
            );
        }
        assert!(started.elapsed() < Duration::from_secs(20));
        assert!(shells.lock().running.is_empty());

        // A Stop that comes before its call keeps the call from starting.
        assert!(!shells.cancel("later"));
        let late = run(&call(long, 60), dir.path(), &shells, "later");
        assert!(
            late.is_error && late.output == "not run: stopped by the user before it started",
            "{}",
            late.output
        );
        assert!(
            !shells.lock().early.iter().any(|id| id == "later"),
            "used up"
        );
    }

    #[test]
    fn long_output_keeps_its_start_and_end() {
        let dir = tempfile::tempdir().unwrap();
        let many = if cfg!(windows) {
            "1..5000 | ForEach-Object { \"line $_\" }"
        } else {
            "i=1; while [ $i -le 5000 ]; do echo \"line $i\"; i=$((i+1)); done"
        };
        let ran = run(&call(many, 60), dir.path(), &Shells::default(), "c1");
        assert!(!ran.is_error, "{}", ran.output);
        // PowerShell ends lines with CRLF; the tool passes output on as written.
        let output = ran.output.replace("\r\n", "\n");
        assert!(output.contains("\nline 1\n"), "{output}");
        assert!(output.contains("line 5000"), "the end is kept");
        assert!(output.contains("bytes left out]"));
        assert!(!output.contains("line 2500\n"));
    }

    /// Whether a process with this id runs.
    pub(crate) fn alive(pid: &str) -> bool {
        let probe = if cfg!(windows) {
            format!("if (Get-Process -Id {pid} -ErrorAction SilentlyContinue) {{ 'alive' }}")
        } else {
            format!("kill -0 {pid} 2>/dev/null && echo alive")
        };
        let dir = tempfile::tempdir().unwrap();
        let ran = run(&call(&probe, 30), dir.path(), &Shells::default(), "probe");
        ran.output.contains("alive")
    }
}
