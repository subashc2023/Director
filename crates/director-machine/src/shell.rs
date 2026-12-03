//! The `shell` tool: runs a command in one of the chat's folders.
//!
//! - **Environment:** it starts from an empty environment plus an allowlist
//!   (`process::ALLOWED_VARS`), so the serving program's secrets, such as a server's API keys,
//!   never reach it.
//! - **Process tree:** a timeout or Stop (`Shells::cancel`) kills the command and everything it
//!   started, through a Job Object on Windows and a process group elsewhere. So does the command
//!   ending: nothing it left running in the background outlives it.
//! - **Limits:** at most 4 run at once on a machine.
//! - **Output:** each stream's first and last `KEPT_BYTES`; a longer one goes whole, up to
//!   `MAX_WHOLE_BYTES`, to a file in the chat's scratch folder, which the cut names.
//!
//! Known limit: on Windows the process joins its job just after it starts, before PowerShell has
//! loaded, so it can't have started anything yet; on Unix a process group's id could in theory be
//! reused by then for the final kill after the command exits, which needs the PIDs to wrap around
//! within microseconds.

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::Outcome;
use crate::calls::{CallTable, STOPPED_BEFORE_START};
use crate::process::{self, Tree};

/// A command's timeout when the model gives none, and the longest it may give, in seconds.
pub const DEFAULT_TIMEOUT_SECS: u64 = 120;

/// Where a command runs: `dir`, a folder `fs_scope` allowed, and with the chat's scratch folder
/// (`scratch`) as its temp folder, when it has one.
#[derive(Clone, Copy, Debug)]
pub struct At<'a> {
    pub dir: &'a Path,
    pub scratch: Option<&'a Path>,
}

impl<'a> From<&'a Path> for At<'a> {
    fn from(dir: &'a Path) -> Self {
        At { dir, scratch: None }
    }
}

/// `command` with `scratch` as its temp folder: `TMPDIR` (`TEMP` and `TMP` on Windows), which
/// Python's `tempfile` and most tools use.
pub(crate) fn temp_in(command: &mut std::process::Command, scratch: Option<&Path>) {
    let Some(scratch) = scratch else {
        return;
    };
    if cfg!(windows) {
        command.env("TEMP", scratch).env("TMP", scratch);
    } else {
        command.env("TMPDIR", scratch);
    }
}
pub const MAX_TIMEOUT_SECS: u64 = 600;
/// Most shells running at once on one machine.
const MAX_RUNNING: usize = 4;
/// Longest command, in characters.
const MAX_COMMAND_CHARS: usize = 20_000;
/// Bytes of each stream kept from its start and from its end; both streams' together stay under
/// `MAX_OUTPUT_CHARS`.
const KEPT_BYTES: usize = 4_500;
/// The most of a stream kept in its file in the scratch folder once it's cut (`Captured::whole`).
const MAX_WHOLE_BYTES: usize = 64 << 20;
/// The folder in a chat's scratch folder that holds its cut streams.
const OUTPUT: &str = "output";
/// How often a running command is checked for its end, a Stop or its timeout.
const CHECK_EVERY: Duration = Duration::from_millis(50);
/// How long the output is still read once the command's tree is killed. On Unix, a process it
/// started in a session of its own (`setsid`) escapes the kill, and holds the pipes open for as
/// long as it runs.
const READ_AFTER_KILL: Duration = Duration::from_secs(2);
/// Ends the output when something still held the pipes open then.
const HELD: &str = "(Something it started still runs and holds its output open; what that \
                    writes now isn't read.)";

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

/// The shells running on a machine, by their tool call's id, so Stop can reach them.
#[derive(Debug, Default)]
pub struct Shells {
    state: Mutex<CallTable<Arc<AtomicBool>>>,
}

impl Shells {
    fn lock(&self) -> MutexGuard<'_, CallTable<Arc<AtomicBool>>> {
        // Nothing that could panic runs while the lock is held.
        self.state
            .lock()
            .expect("the shells' lock is never poisoned")
    }

    /// Stops the shell running for tool call `call_id`, and everything it started, within 50 ms;
    /// false when none is. Then the call, if it comes later, doesn't start (the last 64 such
    /// calls are remembered).
    pub fn cancel(&self, call_id: &str) -> bool {
        self.lock().cancel(call_id, |stopped| {
            stopped.store(true, Ordering::SeqCst);
            true
        })
    }

    /// Whether a Stop came for tool call `call_id` before it started (`cancel`), using it up: a
    /// background command (`jobs`) checks this once it holds its place, so a Stop is never lost
    /// between the two.
    pub(crate) fn take_early(&self, call_id: &str) -> bool {
        self.lock().take_early(call_id)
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
pub(crate) fn run<'a>(
    call: &ShellCall,
    at: impl Into<At<'a>>,
    shells: &Shells,
    call_id: &str,
) -> Outcome {
    let at = at.into();
    let stopped = Arc::new(AtomicBool::new(false));
    {
        let mut state = shells.lock();
        if state.take_early(call_id) {
            return Outcome::error(STOPPED_BEFORE_START);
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
    let outcome = run_tree(call, at, call_id, &stopped);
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

fn run_tree(call: &ShellCall, at: At<'_>, call_id: &str, stopped: &AtomicBool) -> Outcome {
    let ran = match spawn(&call.command, at, call_id) {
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
    /// Each stream it wrote to, as `stdout:\n…` and `stderr:\n…` (its start and end when long,
    /// and the file in the scratch folder that holds it whole), or `(no output)`; then a note when
    /// something it started held its output open.
    pub output: String,
    /// The shell it ran in, for messages.
    pub label: &'static str,
}

/// Starts `command` in a shell `at` a folder `fs_scope` allowed, with the allowed environment and
/// no input, in a process tree that can be killed whole, as call `call_id`: a stream too long to
/// keep whole goes to a file named for it in the scratch folder. Why not, for the model.
pub(crate) fn spawn(command_line: &str, at: At<'_>, call_id: &str) -> Result<Spawned, String> {
    let (program, label, args) = shell_for(command_line);
    let mut command = process::sandboxed(&program);
    temp_in(&mut command, at.scratch);
    command
        .args(args)
        .current_dir(at.dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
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
    let whole = |stream: &str| {
        at.scratch
            .map(|scratch| scratch.join(OUTPUT).join(whole_name(call_id, stream)))
    };
    let stdout = capture(child.stdout.take(), whole("stdout"));
    let stderr = capture(child.stderr.take(), whole("stderr"));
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

fn format_seconds(elapsed: Duration) -> String {
    format!("{:.1} s", elapsed.as_secs_f64())
}

/// The file a cut stream of call `call_id` goes to: `<call>-<stream>.txt`, the call's id kept to
/// what is safe in a file name.
fn whole_name(call_id: &str, stream: &str) -> String {
    let call: String = call_id
        .chars()
        .take(64)
        .map(
            |c| match c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                true => c,
                false => '_',
            },
        )
        .collect();
    format!("{call}-{stream}.txt")
}

/// One stream's output: its first and last `KEPT_BYTES`, and how much there was. Once it's longer
/// than both, the whole of it goes to a file too (`whole`), up to `MAX_WHOLE_BYTES`.
#[derive(Default)]
struct Captured {
    head: Vec<u8>,
    tail: Vec<u8>,
    total: usize,
    whole: Option<Whole>,
}

/// A stream's file in the scratch folder.
struct Whole {
    path: PathBuf,
    /// Whether it was opened (or tried), once the stream was cut.
    started: bool,
    /// Open from then on; none when that failed, a write failed, or it's full.
    file: Option<std::fs::File>,
    /// How much of the stream it holds.
    written: usize,
}

impl Whole {
    /// Adds `bytes` to the file, opening it first when it isn't. What fails or doesn't fit is
    /// left out, and the file holds only the stream's start.
    fn write(&mut self, bytes: &[u8]) {
        use std::io::Write;
        if !self.started {
            self.started = true;
            let opened = self
                .path
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::File::create(&self.path));
            self.file = opened.ok();
        }
        let Some(file) = &mut self.file else {
            return;
        };
        let fits = &bytes[..bytes.len().min(MAX_WHOLE_BYTES - self.written)];
        match file.write_all(fits) {
            Ok(()) => self.written += fits.len(),
            Err(_) => self.file = None,
        }
        if self.written == MAX_WHOLE_BYTES {
            self.file = None;
        }
    }
}

impl Captured {
    /// A stream whose whole goes to `path` once it's cut; none keeps only its start and end.
    fn new(whole: Option<PathBuf>) -> Self {
        Self {
            whole: whole.map(|path| Whole {
                path,
                started: false,
                file: None,
                written: 0,
            }),
            ..Self::default()
        }
    }

    fn text(&self) -> String {
        let head = String::from_utf8_lossy(&self.head);
        let left_out = self.total - self.head.len() - self.tail.len();
        if left_out == 0 {
            return format!("{head}{}", String::from_utf8_lossy(&self.tail));
        }
        let kept = match &self.whole {
            Some(whole) if whole.written == self.total => {
                format!(": the whole stream is in {}", whole.path.display())
            }
            Some(whole) if whole.written > 0 => format!(
                ": its first {} bytes are in {}",
                whole.written,
                whole.path.display()
            ),
            _ => String::new(),
        };
        format!(
            "{head}\n[{left_out} bytes left out{kept}]\n{}",
            String::from_utf8_lossy(&self.tail)
        )
    }

    fn add(&mut self, mut bytes: &[u8]) {
        if let Some(whole) = &mut self.whole {
            let cut = self.total + bytes.len() > 2 * KEPT_BYTES;
            if cut && !whole.started {
                // Nothing is cut yet: the start and end so far are all of it.
                whole.write(&self.head);
                whole.write(&self.tail);
            }
            if cut && whole.written == self.total {
                whole.write(bytes);
            }
        }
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

/// Reads `pipe` on a thread of its own; once it's cut, its whole goes to `whole` too.
fn capture(pipe: Option<impl Read + Send + 'static>, whole: Option<PathBuf>) -> Reader {
    let captured = Arc::new(Mutex::new(Captured::new(whole)));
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
            .filter(|name| {
                !process::ALLOWED_VARS
                    .iter()
                    .any(|a| a.eq_ignore_ascii_case(name))
            })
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
        // The child writes its id once in its own session, and the command waits for that (5 s
        // at most): a shell that exits first has its child killed before it escapes.
        let command = "echo before; setsid sh -c 'echo $$ > pid.txt; exec sleep 30' & \
                       for _ in $(seq 100); do [ -s pid.txt ] && break; sleep 0.05; done; \
                       echo after";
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
                std::thread::spawn(move || {
                    run(&call(long, 60), dir.as_path(), &shells, &format!("c{i}"))
                })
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

    /// A command that prints "line 1" to "line 5000", more than a stream keeps.
    const MANY: &str = if cfg!(windows) {
        "1..5000 | ForEach-Object { \"line $_\" }"
    } else {
        "i=1; while [ $i -le 5000 ]; do echo \"line $i\"; i=$((i+1)); done"
    };

    #[test]
    fn long_output_keeps_its_start_and_end() {
        let dir = tempfile::tempdir().unwrap();
        let ran = run(&call(MANY, 60), dir.path(), &Shells::default(), "c1");
        assert!(!ran.is_error, "{}", ran.output);
        // PowerShell ends lines with CRLF; the tool passes output on as written.
        let output = ran.output.replace("\r\n", "\n");
        assert!(output.contains("\nline 1\n"), "{output}");
        assert!(output.contains("line 5000"), "the end is kept");
        assert!(output.contains("bytes left out]"));
        assert!(!output.contains("line 2500\n"));
    }

    #[test]
    fn a_cut_stream_is_kept_whole_in_the_scratch_folder_and_a_short_one_isnt() {
        let dir = tempfile::tempdir().unwrap();
        let scratch = dir.path().join("scratch");
        std::fs::create_dir(&scratch).unwrap();
        let at = At {
            dir: dir.path(),
            scratch: Some(&scratch),
        };
        let ran = run(&call(MANY, 60), at, &Shells::default(), "toolu/01");
        assert!(!ran.is_error, "{}", ran.output);
        let file = scratch.join(OUTPUT).join("toolu_01-stdout.txt");
        let named = format!("bytes left out: the whole stream is in {}]", file.display());
        assert!(ran.output.contains(&named), "{}", ran.output);
        let whole = std::fs::read_to_string(&file)
            .unwrap()
            .replace("\r\n", "\n");
        assert!(whole.starts_with("line 1\n"), "{whole}");
        assert!(whole.contains("\nline 2500\n") && whole.ends_with("\nline 5000\n"));

        let ran = run(&call("echo short", 60), at, &Shells::default(), "c2");
        assert!(!ran.output.contains("left out"), "{}", ran.output);
        assert!(!scratch.join(OUTPUT).join("c2-stdout.txt").exists());
    }

    #[test]
    fn a_cut_streams_file_starts_once_its_cut_and_holds_at_most_its_start() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(OUTPUT).join("c1-stdout.txt");
        let mut captured = Captured::new(Some(path.clone()));
        captured.add(&[b'a'; 2 * KEPT_BYTES]);
        assert!(!path.exists(), "nothing is cut yet");
        captured.add(b"b");
        let named = format!(
            "[1 bytes left out: the whole stream is in {}]",
            path.display()
        );
        assert!(captured.text().contains(&named));
        let size = |path: &Path| std::fs::metadata(path).unwrap().len();
        assert_eq!(size(&path), 2 * KEPT_BYTES as u64 + 1);
        captured.add(&vec![b'c'; MAX_WHOLE_BYTES]);
        let named = format!(
            ": its first {MAX_WHOLE_BYTES} bytes are in {}]",
            path.display()
        );
        assert!(captured.text().contains(&named));
        assert_eq!(size(&path), MAX_WHOLE_BYTES as u64);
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
