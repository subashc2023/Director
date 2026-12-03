//! A chat's long-lived processes on this machine (`plans/robust-tools.md`): its Python kernel,
//! for `python_run`. One per chat, named by its owner (the server's `chat-<id>`), at most
//! `MAX_KERNELS` here: a new chat's ends the one idle longest. Each is ended when idle for
//! `IDLE_FOR` (`reap`), when the machine locks or
//! its shell is turned off (`end_all`), when the server ends the chat's (`Op::EndSessions`), or
//! when the program exits: dropping a kernel kills its process tree, and a kernel whose input
//! closes exits by itself.
//!
//! The kernel is `kernel.py`, built in, run as `python -c`. It talks JSON lines over its pipes:
//! a cell in, its answer out, tagged so that anything else on the pipe is skipped. A cell runs on
//! the calling thread, its kernel taken out of the table meanwhile; `cancel` and `end` reach it
//! through its wake channel and its process tree.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::Outcome;
use crate::calls::STOPPED_BEFORE_START;
use crate::owned::{Begun, Handle, Owned, Refusal};
use crate::process::{self, Tree};
use crate::shell;

pub use crate::owned::IDLE_FOR;

const KERNEL: &str = include_str!("kernel.py");

/// Most kernels running on a machine.
pub const MAX_KERNELS: usize = 4;
/// A cell's time limit, by default and at most.
pub const DEFAULT_TIMEOUT_SECS: u64 = 120;
pub const MAX_TIMEOUT_SECS: u64 = 600;
/// Longest cell, in characters.
pub const MAX_CODE_CHARS: usize = 100_000;
/// How long an interrupted cell has to stop before its kernel is killed.
const INTERRUPT_GRACE: Duration = Duration::from_secs(3);
/// Characters kept from each end of a long output; the rest is in `_output`.
const KEPT_CHARS: usize = 8_000;
/// Longest value shown, in characters.
const VALUE_CHARS: usize = 4_000;
/// Most of a kernel's own error output kept, for when it dies.
const KEPT_ERROR_BYTES: usize = 4_096;
/// The longest line a kernel's stdout may send: an answer, cut to `KEPT_CHARS` twice and
/// `VALUE_CHARS` and written as JSON, is far under it. Past it the kernel is taken as broken.
const MAX_ANSWER_BYTES: usize = 1 << 20;
/// How long finding Python may take.
const FIND_TIMEOUT: Duration = Duration::from_secs(15);

/// Why a cell that came as its chat was ended doesn't run: for the model.
const ENDED_AS_IT_STARTED: &str = "not run: the chat was archived or deleted, or the machine \
                                   locked or its shell was turned off, as the cell started";

/// What the first cell of a kernel that replaced a lost one starts with.
const FRESH: &str = "(A new Python session: the last one ended, so its variables are gone.)";

/// The chats' kernels here.
pub struct Kernels {
    kernels: Owned<Kernel, Running>,
    /// The Python found to run kernels with, once one is.
    python: Mutex<Option<Python>>,
}

impl Default for Kernels {
    fn default() -> Self {
        Self {
            kernels: Owned::evicting(MAX_KERNELS),
            python: Mutex::new(None),
        }
    }
}

impl std::fmt::Debug for Kernels {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Kernels")
            .field("owners", &self.owners())
            .finish_non_exhaustive()
    }
}

/// A running cell, as `cancel` and `end` reach it.
struct Running {
    wake: Sender<Line>,
    tree: Arc<Tree>,
}

impl Handle for Running {
    fn stop(&self) -> bool {
        self.wake.send(Line::Cancel).is_ok()
    }

    fn end(&self) {
        self.tree.kill();
        let _ = self.wake.send(Line::End);
    }
}

/// What a waiting cell hears.
enum Line {
    Answer(KernelAnswer),
    /// The kernel's output closed: it exited.
    Closed,
    /// Stop: interrupt the cell.
    Cancel,
    /// The kernel is being ended; its tree is already killed.
    End,
}

#[derive(Deserialize)]
struct KernelAnswer {
    id: u64,
    status: String,
    /// At most `KEPT_CHARS` from each end: `kernel.py` cuts it before it sends it.
    output: String,
    /// The characters it cut from the middle of `output`.
    #[serde(default)]
    left_out: usize,
    /// At most `VALUE_CHARS` and one more, to say it was cut.
    value: Option<String>,
}

/// A kernel's process, its pipes and what it last did.
struct Kernel {
    child: Child,
    tree: Arc<Tree>,
    stdin: ChildStdin,
    lines: Receiver<Line>,
    wake: Sender<Line>,
    /// What it wrote to stderr before taking it over, for when it dies early.
    errors: Arc<Mutex<Vec<u8>>>,
    next_id: u64,
}

impl Drop for Kernel {
    fn drop(&mut self) {
        self.tree.kill();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The Python a kernel runs on: the program and the arguments before `-c`.
#[derive(Clone)]
struct Python {
    program: &'static str,
    args: &'static [&'static str],
}

/// How a cell ended, for its kernel.
enum After {
    /// Answered: the kernel is still there.
    Kept,
    /// The kernel is gone, killed or exited.
    Lost,
}

impl Kernels {
    /// Runs `code` in `owner`'s kernel, starting one `at` a folder if it has none, for at most
    /// `timeout`: then, or on `cancel` for `call_id`, the cell is interrupted, and if it hasn't
    /// stopped `INTERRUPT_GRACE` later, its kernel is killed. `now` is the time, for `reap`.
    pub fn python<'a>(
        &self,
        (owner, call_id): (&str, &str),
        at: impl Into<shell::At<'a>>,
        code: &str,
        timeout: Duration,
        now: Instant,
    ) -> Outcome {
        let at = at.into();
        self.reap(now);
        let (mut kernel, fresh) = match self.kernels.begin(owner, call_id) {
            Ok(Begun::Taken(kernel)) => (kernel, false),
            Ok(Begun::New { fresh }) => match self.start(at) {
                Ok(kernel) => (kernel, fresh),
                Err(why) => {
                    self.kernels.release(call_id);
                    return Outcome::error(why);
                }
            },
            Err(Refusal::Full) => {
                return Outcome::error(format!(
                    "not run: {MAX_KERNELS} Python cells are running on this machine already; \
                     run it again when one is done"
                ));
            }
            Err(_) => return Outcome::error(STOPPED_BEFORE_START),
        };
        let running = Running {
            wake: kernel.wake.clone(),
            tree: Arc::clone(&kernel.tree),
        };
        if let Err(refusal) = self.kernels.attach(call_id, running) {
            self.kernels.finish(call_id, Some(kernel));
            return Outcome::error(match refusal {
                Refusal::Ended => ENDED_AS_IT_STARTED,
                _ => STOPPED_BEFORE_START,
            });
        }
        let (outcome, after) = kernel.run(code, timeout);
        self.kernels
            .finish(call_id, matches!(after, After::Kept).then_some(kernel));
        match fresh {
            true => Outcome {
                output: format!("{FRESH}\n{}", outcome.output),
                is_error: outcome.is_error,
            },
            false => outcome,
        }
    }

    /// Interrupts the cell running for `call_id`; whether one was. Otherwise the cell, if it comes
    /// later, doesn't start, since a Stop's `Cancel` can come before the cell it stops.
    pub fn cancel(&self, call_id: &str) -> bool {
        self.kernels.cancel(call_id)
    }

    /// Ends `owner`'s kernel, running or not: its chat was archived or deleted.
    pub fn end(&self, owner: &str) {
        self.kernels.end(owner);
    }

    /// Ends every kernel: the machine locked, or its shell was turned off.
    pub fn end_all(&self) {
        self.kernels.end_all();
    }

    /// Ends the kernels unused for `IDLE_FOR` by `now`.
    pub fn reap(&self, now: Instant) {
        self.kernels.reap(now);
    }

    /// The owners with a kernel now, idle or running, sorted: for tests and the log.
    pub fn owners(&self) -> Vec<String> {
        self.kernels.owners()
    }

    /// A new kernel in `dir`.
    fn start(&self, at: shell::At<'_>) -> Result<Kernel, String> {
        Kernel::start(&self.find_python()?, at)
    }

    /// Python 3.9 or later from the PATH: `python3`, `python`, then `py -3` on Windows. Found
    /// once; not finding it is tried again next time, since it may be installed meanwhile.
    fn find_python(&self) -> Result<Python, String> {
        let mut found = self
            .python
            .lock()
            .expect("no session panics finding Python");
        if let Some(python) = &*found {
            return Ok(python.clone());
        }
        let candidates: &[Python] = &[
            Python {
                program: "python3",
                args: &[],
            },
            Python {
                program: "python",
                args: &[],
            },
            Python {
                program: "py",
                args: &["-3"],
            },
        ];
        for candidate in candidates {
            if candidate.program == "py" && !cfg!(windows) {
                continue;
            }
            if candidate.is_new_enough() {
                *found = Some(candidate.clone());
                return Ok(candidate.clone());
            }
        }
        Err(
            "not run: python_run needs Python 3.9 or later on this machine's PATH (python3, \
             python or py -3)"
                .to_owned(),
        )
    }
}

impl Python {
    fn command(&self) -> Command {
        let mut command = process::sandboxed(self.program);
        command.args(self.args);
        command
    }

    /// Whether this Python runs and is 3.9 or later.
    fn is_new_enough(&self) -> bool {
        let child = self
            .command()
            .args(["-c", "import sys; print('%d %d' % sys.version_info[:2])"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut child) = child else {
            return false;
        };
        let started = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => break,
                Ok(None) if started.elapsed() < FIND_TIMEOUT => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
            }
        }
        let mut said = String::new();
        if let Some(mut out) = child.stdout.take() {
            let _ = out.read_to_string(&mut said);
        }
        let version: Vec<u32> = said
            .split_whitespace()
            .filter_map(|part| part.parse().ok())
            .collect();
        matches!(version[..], [3, minor] if minor >= 9)
    }
}

impl Kernel {
    /// Starts a kernel on `python` in `dir`, in a process tree of its own, with the shell's
    /// minimal environment.
    fn start(python: &Python, at: shell::At<'_>) -> Result<Kernel, String> {
        let mut bytes = [0u8; 8];
        getrandom::fill(&mut bytes).map_err(|err| format!("couldn't start Python: {err}"))?;
        let tag: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        let mut command = python.command();
        shell::temp_in(&mut command, at.scratch);
        command
            .args(["-c", KERNEL, &tag])
            .current_dir(at.dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(|err| format!("couldn't start Python: {err}"))?;
        let tree = match Tree::of(&child) {
            Ok(tree) => Arc::new(tree),
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("couldn't start Python stoppably: {err}"));
            }
        };
        let (stdin, stdout, stderr) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take());
        let (Some(stdin), Some(stdout), Some(stderr)) = (stdin, stdout, stderr) else {
            unreachable!("all three pipes were asked for");
        };
        let (wake, lines) = mpsc::channel();
        let answers = wake.clone();
        let prefix = format!("{tag} ");
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            while let Some(line) = read_line_within(&mut reader, MAX_ANSWER_BYTES) {
                let Ok(line) = String::from_utf8(line) else {
                    continue;
                };
                let Some(json) = line.strip_prefix(&prefix) else {
                    continue;
                };
                if let Ok(answer) = serde_json::from_str::<KernelAnswer>(json)
                    && answers.send(Line::Answer(answer)).is_err()
                {
                    return;
                }
            }
            let _ = answers.send(Line::Closed);
        });
        let errors = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&errors);
        std::thread::spawn(move || {
            let mut stderr = stderr;
            let mut chunk = [0u8; 1024];
            while let Ok(read) = stderr.read(&mut chunk) {
                if read == 0 {
                    break;
                }
                let mut kept = kept.lock().expect("no reader panics holding it");
                let room = KEPT_ERROR_BYTES.saturating_sub(kept.len());
                kept.extend_from_slice(&chunk[..read.min(room)]);
            }
        });
        Ok(Kernel {
            child,
            tree,
            stdin,
            lines,
            wake,
            errors,
            next_id: 0,
        })
    }

    /// Runs `code` for at most `timeout`, as `Kernels::python` says.
    fn run(&mut self, code: &str, timeout: Duration) -> (Outcome, After) {
        self.next_id += 1;
        let id = self.next_id;
        let request = serde_json::json!({ "id": id, "code": code });
        if writeln!(self.stdin, "{request}")
            .and_then(|()| self.stdin.flush())
            .is_err()
        {
            return (self.closed(), After::Lost);
        }
        let started = Instant::now();
        let deadline = started + timeout;
        // When an interrupt was sent, and whether the user's Stop sent it.
        let mut interrupted: Option<(Instant, bool)> = None;
        loop {
            let until = interrupted.map_or(deadline, |(at, _)| at + INTERRUPT_GRACE);
            match self
                .lines
                .recv_timeout(until.saturating_duration_since(Instant::now()))
            {
                Ok(Line::Answer(answer)) if answer.id == id => {
                    let why = interrupted.map(|(_, stopped)| match stopped {
                        true => "stopped by the user".to_owned(),
                        false => format!("timed out after {} s", timeout.as_secs()),
                    });
                    return (shown(&answer, why.as_deref()), After::Kept);
                }
                // An answer to a cell that was given up on.
                Ok(Line::Answer(_)) => {}
                Ok(Line::Cancel) => {
                    if interrupted.is_none() {
                        self.interrupt(id);
                        interrupted = Some((Instant::now(), true));
                    }
                }
                Ok(Line::End) => {
                    let why = "ended: the chat was archived or deleted, or the machine locked or \
                               its shell was turned off; the variables are gone";
                    return (Outcome::error(why), After::Lost);
                }
                Ok(Line::Closed) | Err(RecvTimeoutError::Disconnected) => {
                    return (self.closed(), After::Lost);
                }
                Err(RecvTimeoutError::Timeout) if interrupted.is_none() => {
                    self.interrupt(id);
                    interrupted = Some((Instant::now(), false));
                }
                Err(RecvTimeoutError::Timeout) => {
                    self.tree.kill();
                    let why = match interrupted {
                        Some((_, true)) => "stopped by the user".to_owned(),
                        _ => format!("timed out after {} s", timeout.as_secs()),
                    };
                    let outcome = Outcome::error(format!(
                        "{why}, and the cell didn't stop within {} s of the interrupt (a wait \
                         Python can't break into): the Python session was killed with \
                         everything it started, and its variables are gone",
                        INTERRUPT_GRACE.as_secs()
                    ));
                    return (outcome, After::Lost);
                }
            }
        }
    }

    /// Interrupts cell `id`, now or as soon as it starts.
    fn interrupt(&mut self, id: u64) {
        let _ = writeln!(self.stdin, "{}", serde_json::json!({ "interrupt": id }));
        let _ = self.stdin.flush();
    }

    /// What a cell is told when its kernel exited: how, and what it wrote before it could
    /// answer.
    fn closed(&mut self) -> Outcome {
        let status = self.child.wait().map_or_else(
            |err| format!("couldn't be waited for ({err})"),
            |status| match status.code() {
                Some(code) => format!("exited with code {code}"),
                None => "was killed by a signal".to_owned(),
            },
        );
        let errors = self.errors.lock().expect("no reader panics holding it");
        let said = String::from_utf8_lossy(&errors);
        let said = said.trim();
        let mut why = format!(
            "the Python session {status} before it answered; the next call starts a fresh one"
        );
        if !said.is_empty() {
            why.push_str(&format!(":\n{said}"));
        }
        Outcome::error(why)
    }
}

/// One line of `reader` without its newline (and `\r`), or `None` at its end or once a line runs
/// past `max` bytes, after which the reader isn't read on: a kernel can't make this program hold
/// an endless line. A last line with no newline is a line.
fn read_line_within(reader: &mut impl BufRead, max: usize) -> Option<Vec<u8>> {
    let mut line = Vec::new();
    let limit = u64::try_from(max).unwrap_or(u64::MAX).saturating_add(1);
    if reader.take(limit).read_until(b'\n', &mut line).ok()? == 0 {
        return None;
    }
    if line.last() == Some(&b'\n') {
        line.pop();
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        return Some(line);
    }
    (line.len() <= max).then_some(line)
}

/// A cell's answer as the model sees it: what it printed, its start and end when long, then its
/// last expression's value; `why` it was interrupted, when it was.
fn shown(answer: &KernelAnswer, why: Option<&str>) -> Outcome {
    let mut text = String::new();
    if let Some(why) = why {
        text.push_str(&format!(
            "{why}: the cell was interrupted; the variables are kept\n"
        ));
    }
    let output = answer.output.trim_end_matches('\n');
    let total = output.chars().count();
    if answer.left_out > 0 || total > 2 * KEPT_CHARS {
        let head: String = output.chars().take(KEPT_CHARS).collect();
        let tail: String = output
            .chars()
            .skip(total.saturating_sub(KEPT_CHARS))
            .collect();
        text.push_str(&format!(
            "{head}\n[{} characters left out: the whole output is in _output]\n{tail}",
            answer.left_out + total.saturating_sub(2 * KEPT_CHARS)
        ));
    } else {
        text.push_str(output);
    }
    if let Some(value) = &answer.value {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        match value.char_indices().nth(VALUE_CHARS) {
            Some((end, _)) => text.push_str(&format!("{}…", &value[..end])),
            None => text.push_str(value),
        }
    }
    if text.is_empty() {
        text.push_str("(no output)");
    }
    match answer.status.as_str() {
        "ok" => Outcome::ok(text),
        _ => Outcome::error(text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    const SECOND: Duration = Duration::from_secs(1);

    /// The kernel goes into the binary as it is, so a checkout with CRLF line ends would put
    /// carriage returns in its source. `.gitattributes` checks it out with LF; a checkout made
    /// before that keeps CRLF until the file is deleted and checked out again.
    #[test]
    fn the_kernel_source_has_lf_line_ends() {
        assert!(
            !KERNEL.contains('\r'),
            "kernel.py has CR in it: delete crates/director-machine/src/kernel.py (keep a copy \
             of any local edits first) and check it out again (git checkout -- \
             crates/director-machine/src/kernel.py)"
        );
    }

    fn dir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn run(kernels: &Kernels, owner: &str, dir: &Path, code: &str) -> Outcome {
        kernels.python((owner, "c"), dir, code, 30 * SECOND, Instant::now())
    }

    #[test]
    fn state_lasts_between_cells_and_the_last_expression_is_shown() {
        let (kernels, dir) = (Kernels::default(), dir());
        let first = run(&kernels, "chat-1", dir.path(), "x = 41\nprint('hi')\nx + 1");
        assert_eq!(first, Outcome::ok("hi\n42".into()));
        assert_eq!(
            run(&kernels, "chat-1", dir.path(), "x"),
            Outcome::ok("41".into())
        );
        assert_eq!(
            run(&kernels, "chat-2", dir.path(), "'x' in globals()"),
            Outcome::ok("False".into()),
            "each chat has its own"
        );
        let failed = run(&kernels, "chat-1", dir.path(), "1/0");
        assert!(failed.is_error);
        assert!(
            failed
                .output
                .starts_with("Traceback (most recent call last):\n  File \"<cell>\"")
                && failed
                    .output
                    .ends_with("ZeroDivisionError: division by zero"),
            "{failed:?}"
        );
        let folder = serde_json::to_string(&dir.path().display().to_string()).unwrap();
        assert_eq!(
            run(
                &kernels,
                "chat-1",
                dir.path(),
                &format!("import os; os.path.samefile(os.getcwd(), {folder})")
            ),
            Outcome::ok("True".into()),
            "it runs in the chat's first folder"
        );
    }

    #[test]
    fn input_is_closed_exit_is_ignored_and_long_output_keeps_its_ends() {
        let (kernels, dir) = (Kernels::default(), dir());
        assert!(
            run(&kernels, "chat-1", dir.path(), "input()")
                .output
                .ends_with("EOFError: EOF when reading a line")
        );
        assert_eq!(
            run(
                &kernels,
                "chat-1",
                dir.path(),
                "exit()\nprint('not reached')"
            ),
            Outcome::ok("(exit() is ignored: the Python session keeps running.)".into())
        );
        assert_eq!(
            run(&kernels, "chat-1", dir.path(), "1 + 1"),
            Outcome::ok("2".into())
        );
        let long = run(
            &kernels,
            "chat-1",
            dir.path(),
            "print('a' * 10_000 + 'b' * 10_000)",
        );
        assert!(long.output.starts_with(&"a".repeat(KEPT_CHARS)));
        assert!(
            long.output
                .contains("\n[4000 characters left out: the whole output is in _output]\n")
        );
        assert!(long.output.ends_with(&"b".repeat(KEPT_CHARS)));
        assert_eq!(
            run(&kernels, "chat-1", dir.path(), "len(_output)"),
            Outcome::ok("20001".into())
        );
        // Megabytes of it, and a long value: cut by the kernel before they're sent, so the
        // answer's line stays small; the whole output is still in `_output`.
        let huge = run(
            &kernels,
            "chat-1",
            dir.path(),
            "print('a' * 10_000 + 'x' * 5_000_000 + 'b' * 10_000)",
        );
        assert!(
            huge.output.starts_with(&"a".repeat(KEPT_CHARS)),
            "{}",
            &huge.output[..100]
        );
        assert!(
            huge.output
                .contains("\n[5004000 characters left out: the whole output is in _output]\n"),
        );
        assert!(huge.output.ends_with(&"b".repeat(KEPT_CHARS)));
        assert_eq!(
            run(&kernels, "chat-1", dir.path(), "len(_output)"),
            Outcome::ok("5020001".into())
        );
        // The value is the repr: a quote, then the v's.
        let value = run(&kernels, "chat-1", dir.path(), "'v' * 1_000_000");
        assert_eq!(value.output, format!("'{}…", "v".repeat(VALUE_CHARS - 1)));
    }

    /// `kernel.py` cuts with the same numbers as `shown`.
    #[test]
    fn the_kernel_cuts_as_shown_says() {
        assert!(KERNEL.contains(&format!("\nKEPT_CHARS = {KEPT_CHARS}\n")));
        assert!(KERNEL.contains(&format!("\nVALUE_CHARS = {VALUE_CHARS}\n")));
    }

    /// A line is read to `MAX_ANSWER_BYTES` at most: past it, reading stops.
    #[test]
    fn a_kernel_line_past_the_limit_ends_the_reading() {
        let text = format!("short\r\n{}\nafter\n", "x".repeat(10));
        let mut reader = BufReader::new(text.as_bytes());
        assert_eq!(read_line_within(&mut reader, 8), Some(b"short".to_vec()));
        assert_eq!(read_line_within(&mut reader, 8), None);
        let mut reader = BufReader::new(&b"exactly8\nlast"[..]);
        assert_eq!(read_line_within(&mut reader, 8), Some(b"exactly8".to_vec()));
        assert_eq!(read_line_within(&mut reader, 8), Some(b"last".to_vec()));
        assert_eq!(read_line_within(&mut reader, 8), None);
    }

    #[test]
    fn a_secret_in_the_programs_environment_is_not_in_the_kernels() {
        // SAFETY: set before any kernel starts, in a variable only this test reads.
        unsafe { std::env::set_var("DIRECTOR_TEST_SECRET", "hunter2") };
        let (kernels, dir) = (Kernels::default(), dir());
        assert_eq!(
            run(
                &kernels,
                "chat-1",
                dir.path(),
                "import os; os.environ.get('DIRECTOR_TEST_SECRET')"
            ),
            Outcome::ok("(no output)".into())
        );
    }

    #[test]
    fn stop_interrupts_a_loop_and_the_kernel_keeps_its_variables() {
        let kernels = Arc::new(Kernels::default());
        let dir = dir();
        run(&kernels, "chat-1", dir.path(), "kept = 'yes'");
        let stopper = Arc::clone(&kernels);
        let stopping = std::thread::spawn(move || {
            // A Stop before the cell starts stops it before it starts; this one comes once it runs.
            let deadline = Instant::now() + 10 * SECOND;
            while !stopper.kernels.is_reachable("loop") {
                assert!(Instant::now() < deadline, "the cell didn't start in 10 s");
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(stopper.cancel("loop"));
        });
        let started = Instant::now();
        let looped = kernels.python(
            ("chat-1", "loop"),
            dir.path(),
            "import time\nwhile True:\n    time.sleep(0.05)",
            60 * SECOND,
            Instant::now(),
        );
        stopping.join().unwrap();
        assert!(started.elapsed() < 3 * SECOND, "{:?}", started.elapsed());
        assert!(looped.is_error);
        assert!(
            looped.output.starts_with(
                "stopped by the user: the cell was interrupted; the variables are kept\n"
            ),
            "{looped:?}"
        );
        assert_eq!(
            run(&kernels, "chat-1", dir.path(), "kept"),
            Outcome::ok("'yes'".into())
        );
    }

    #[test]
    fn a_wait_python_cant_break_into_is_killed_and_the_next_cell_starts_fresh() {
        let (kernels, dir) = (Kernels::default(), dir());
        run(&kernels, "chat-1", dir.path(), "kept = 1");
        // A single long sleep: an interrupt waits for it to end.
        let started = Instant::now();
        let stuck = kernels.python(
            ("chat-1", "c"),
            dir.path(),
            "import time\ntime.sleep(60)",
            SECOND,
            Instant::now(),
        );
        assert!(started.elapsed() < 10 * SECOND, "{:?}", started.elapsed());
        assert!(
            stuck.is_error
                && stuck
                    .output
                    .starts_with("timed out after 1 s, and the cell didn't stop"),
            "{stuck:?}"
        );
        let next = run(&kernels, "chat-1", dir.path(), "'kept' in globals()");
        assert_eq!(next, Outcome::ok(format!("{FRESH}\nFalse")));
    }

    /// In the swarm eval, finished hires' kernels sat idle and refused a reviewer's.
    #[test]
    fn at_most_4_kernels_run_and_a_fifth_chat_ends_the_one_idle_longest() {
        let (kernels, dir) = (Kernels::default(), dir());
        for chat in 1..=MAX_KERNELS {
            run(&kernels, &format!("chat-{chat}"), dir.path(), "x = 1");
        }
        assert_eq!(
            run(&kernels, "chat-5", dir.path(), "1"),
            Outcome::ok("1".into())
        );
        assert_eq!(kernels.owners(), ["chat-2", "chat-3", "chat-4", "chat-5"]);
        assert_eq!(
            run(&kernels, "chat-1", dir.path(), "'x' in globals()"),
            Outcome::ok(format!("{FRESH}\nFalse")),
            "ended with its variables"
        );
        assert_eq!(kernels.owners(), ["chat-1", "chat-3", "chat-4", "chat-5"]);
        kernels.end_all();
        assert!(kernels.owners().is_empty());
        assert_eq!(
            run(&kernels, "chat-2", dir.path(), "1"),
            Outcome::ok(format!("{FRESH}\n1")),
            "ended with its variables"
        );
    }

    #[test]
    fn a_kernel_unused_for_a_day_is_ended() {
        let (kernels, dir) = (Kernels::default(), dir());
        run(&kernels, "chat-1", dir.path(), "x = 1");
        kernels.reap(Instant::now() + IDLE_FOR - SECOND);
        assert_eq!(kernels.owners(), ["chat-1"]);
        kernels.reap(Instant::now() + IDLE_FOR);
        assert!(kernels.owners().is_empty());
    }
}
