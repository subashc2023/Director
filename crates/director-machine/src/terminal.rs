//! A chat's terminal on this machine, for `terminal_send` (`plans/robust-tools.md`, §1): the
//! machine's shell in a pseudo-terminal (`pty`), `ROWS` by `COLS`, whose screen (`vt100`) is what
//! a send answers with. One per chat, by owner, at most `MAX_TERMINALS` here, each ended as a
//! kernel is (`sessions`): after a day unused, with its chat, when the machine locks or its shell
//! is turned off, or with the program.
//!
//! Keys are tmux's names, which models know from Terminus; anything else is typed as written. A
//! line typed in one send can't be submitted by a bare Enter in a later one (`typed`): the
//! sentinel reviews a send that presses Enter, so it must see the whole line.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::Outcome;
use crate::process;
use crate::pty::{Pty, Read};
use crate::sessions::IDLE_FOR;
use crate::shell::MAX_EARLY_CANCELS;

/// Most terminals running on a machine.
pub const MAX_TERMINALS: usize = 4;
/// The terminal's size.
pub const ROWS: u16 = 40;
pub const COLS: u16 = 160;
/// How long a send waits, by default and at most.
pub const DEFAULT_WAIT_MS: u64 = 2_000;
pub const MAX_WAIT_MS: u64 = 60_000;
/// Most items in one send, and characters typed in all.
pub const MAX_KEYS: usize = 100;
pub const MAX_TYPED_CHARS: usize = 20_000;
/// How long the screen must stay still, once it has changed, for a send to answer.
const SETTLE: Duration = Duration::from_secs(1);
/// How long a new terminal's shell has to draw its first prompt before keys are typed.
const OPENING: Duration = Duration::from_secs(10);
/// How long a new terminal's screen must stay still to count as ready.
const OPENED: Duration = Duration::from_millis(300);
/// How often a wait looks for Stop.
const POLL: Duration = Duration::from_millis(50);

/// The keys a send may name, and what each types.
const NAMED: &[(&str, &[u8])] = &[
    ("Enter", b"\r"),
    ("Tab", b"\t"),
    ("Escape", b"\x1b"),
    ("Backspace", b"\x7f"),
    ("Space", b" "),
    ("Up", b"\x1b[A"),
    ("Down", b"\x1b[B"),
    ("Right", b"\x1b[C"),
    ("Left", b"\x1b[D"),
    ("Home", b"\x1b[H"),
    ("End", b"\x1b[F"),
    ("PageUp", b"\x1b[5~"),
    ("PageDown", b"\x1b[6~"),
    ("Delete", b"\x1b[3~"),
    ("F1", b"\x1bOP"),
    ("F2", b"\x1bOQ"),
    ("F3", b"\x1bOR"),
    ("F4", b"\x1bOS"),
    ("F5", b"\x1b[15~"),
    ("F6", b"\x1b[17~"),
    ("F7", b"\x1b[18~"),
    ("F8", b"\x1b[19~"),
    ("F9", b"\x1b[20~"),
    ("F10", b"\x1b[21~"),
    ("F11", b"\x1b[23~"),
    ("F12", b"\x1b[24~"),
];

/// One item of a send, read.
enum Key<'a> {
    /// A key name's bytes.
    Named(Vec<u8>),
    Text(&'a str),
}

fn key(item: &str) -> Key<'_> {
    if let Some((_, bytes)) = NAMED.iter().find(|(name, _)| *name == item) {
        return Key::Named(bytes.to_vec());
    }
    if let Some(letter) = item.strip_prefix("C-")
        && let [letter] = letter.as_bytes()
        && letter.is_ascii_lowercase()
    {
        return Key::Named(vec![letter - b'a' + 1]);
    }
    Key::Text(item)
}

/// Whether `bytes` (a key's) press Enter: `Enter`, `C-m` or `C-j`.
fn is_enter(bytes: &[u8]) -> bool {
    matches!(bytes, b"\r" | b"\n")
}

/// Whether `bytes` (a key's) clear the line: `C-c` or `C-u`.
fn is_clear(bytes: &[u8]) -> bool {
    matches!(bytes, [0x03] | [0x15])
}

/// What `keys` type, and whether text is left on the line after them. `carried`: text typed in
/// an earlier send is still on the line. `Err` when an Enter comes while it is, before a `C-c` or
/// `C-u` clears it: the sentinel saw only this send, so a line pieced together across sends would
/// run unreviewed.
pub fn typed(keys: &[String], carried: bool) -> Result<(Vec<u8>, bool), String> {
    let mut bytes = Vec::new();
    let (mut carried, mut left) = (carried, false);
    let enter = |bytes: &mut Vec<u8>, carried: &mut bool, left: &mut bool| {
        if *carried {
            return Err(
                "refused: text typed in an earlier call is still on the line; type the \
                        whole line and its Enter in one call, or clear the line with C-u first"
                    .to_owned(),
            );
        }
        bytes.push(b'\r');
        *left = false;
        Ok(())
    };
    for item in keys {
        match key(item) {
            Key::Named(named) if is_enter(&named) => enter(&mut bytes, &mut carried, &mut left)?,
            Key::Named(named) => {
                if is_clear(&named) {
                    (carried, left) = (false, false);
                } else {
                    left = true;
                }
                bytes.extend_from_slice(&named);
            }
            Key::Text(text) => {
                let text = text.replace("\r\n", "\n").replace('\r', "\n");
                for (i, line) in text.split('\n').enumerate() {
                    if i > 0 {
                        enter(&mut bytes, &mut carried, &mut left)?;
                    }
                    if !line.is_empty() {
                        bytes.extend_from_slice(line.as_bytes());
                        left = true;
                    }
                }
            }
        }
    }
    Ok((bytes, carried || left))
}

/// Whether `keys` press Enter anywhere: the send the sentinel reviews.
pub fn presses_enter(keys: &[String]) -> bool {
    keys.iter().any(|item| match key(item) {
        Key::Named(named) => is_enter(&named),
        Key::Text(text) => text.contains(['\n', '\r']),
    })
}

/// The text `keys` type, as the terminal gets it, each key name a line break: what the
/// sentinel's rules read. With whether it is all that runs: not when a key other than Enter, C-c
/// or C-u, or a control character typed as text, is in it, since those may edit or recall the
/// line (Tab, Backspace, the arrows, history, C-r, C-y).
pub fn typed_text(keys: &[String]) -> (String, bool) {
    let (mut text, mut exact) = (String::new(), true);
    for item in keys {
        match key(item) {
            Key::Named(named) => {
                exact &= is_enter(&named) || is_clear(&named);
                text.push('\n');
            }
            Key::Text(typed) => {
                let typed = typed.replace("\r\n", "\n").replace('\r', "\n");
                exact &= !typed.chars().any(|c| c.is_control() && c != '\n');
                text.push_str(&typed);
            }
        }
    }
    (text, exact)
}

/// Why `keys` can't be sent, if they can't: too many, or too much text.
pub fn check_keys(keys: &[String]) -> Result<(), String> {
    if keys.len() > MAX_KEYS {
        return Err(format!("keys must hold at most {MAX_KEYS} items"));
    }
    let typed: usize = keys.iter().map(|item| item.chars().count()).sum();
    if typed > MAX_TYPED_CHARS {
        return Err(format!(
            "keys must type at most {MAX_TYPED_CHARS} characters in all; write long text to a \
             file instead"
        ));
    }
    Ok(())
}

/// The chats' terminals here.
#[derive(Default)]
pub struct Terminals {
    state: Mutex<State>,
}

impl std::fmt::Debug for Terminals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Terminals")
            .field("owners", &self.owners())
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
struct State {
    /// Terminals between sends, by owner.
    idle: HashMap<String, Terminal>,
    /// Sends waiting on their screen, by call id: their owner, and how to end the wait.
    waiting: HashMap<String, (String, Sender<()>)>,
    /// Owners whose send is starting: its terminal was taken from `idle` or is opening (up to
    /// `OPENING`), and it isn't `waiting` yet. Each holds a slot (`take_or_open`).
    starting: Vec<String>,
    /// Owners whose terminal was ended while a send was starting or waiting on it: it goes when
    /// the send gets to that point.
    ended: HashSet<String>,
    /// Calls stopped before their send started, newest last (`Terminals::cancel`).
    early: VecDeque<String>,
}

/// A shell in a pseudo-terminal, and its screen.
struct Terminal {
    pty: Pty,
    screen: vt100::Parser,
    /// The shell's name, for the answer.
    shell: String,
    /// Text typed in an earlier send is still on the line (`typed`).
    pending: bool,
    used: Instant,
}

/// How a send's wait ended.
enum Waited {
    /// The screen settled, or the time ran out.
    Done,
    /// Stop came; the terminal keeps running.
    Stopped,
    /// The shell exited, with this code.
    Exited(i64),
}

impl Terminals {
    /// Types `keys` into `owner`'s terminal, opening one in `dir` if it has none, then waits
    /// until its screen has changed and stayed still for `SETTLE`, or `wait` is up, or `cancel`
    /// for `call_id`, and answers with the screen. `Err` for keys the whole-line rule refuses, or
    /// a terminal that can't open. `now` is the time, for `reap`.
    pub fn send(
        &self,
        (owner, call_id): (&str, &str),
        dir: &Path,
        keys: &[String],
        wait: Duration,
        now: Instant,
    ) -> Result<Outcome, String> {
        self.reap(now);
        let (mut terminal, opened) = self.take_or_open((owner, call_id), dir)?;
        let (bytes, pending) = match typed(keys, terminal.pending) {
            Ok(typed) => typed,
            Err(why) => {
                let mut state = self.lock();
                state.stop_starting(owner);
                if !state.ended.remove(owner) {
                    state.idle.insert(owner.to_owned(), terminal);
                }
                return Err(why);
            }
        };
        let (stop, stopped) = mpsc::channel();
        {
            let mut state = self.lock();
            state.stop_starting(owner);
            let ended = state.ended.remove(owner);
            let early = state.take_early(call_id);
            if ended || early {
                if early && !ended {
                    state.idle.insert(owner.to_owned(), terminal);
                }
                return Err(match early {
                    true => STOPPED_BEFORE.to_owned(),
                    false => ENDED_AS_IT_STARTED.to_owned(),
                });
            }
            state
                .waiting
                .insert(call_id.to_owned(), (owner.to_owned(), stop));
        }
        let waited = match terminal.pty.write(&bytes) {
            Ok(()) => terminal.wait(wait, &stopped),
            Err(_) => Waited::Exited(terminal.pty.exited().unwrap_or(-1)),
        };
        terminal.pending = pending;
        terminal.used = Instant::now();
        let mut text = String::new();
        if opened {
            text.push_str(&format!("(A new terminal, in {}.)\n", dir.display()));
        }
        text.push_str(&terminal.shown());
        let mut state = self.lock();
        state.waiting.remove(call_id);
        let ended = state.ended.remove(owner);
        match waited {
            Waited::Exited(code) => {
                text.push_str(&format!(
                    "\n(The shell exited with code {code}; the next call opens a new terminal.)"
                ));
            }
            Waited::Stopped => {
                text.push_str("\n(Stopped waiting; the terminal keeps running.)");
                if !ended {
                    state.idle.insert(owner.to_owned(), terminal);
                }
            }
            Waited::Done if !ended => {
                state.idle.insert(owner.to_owned(), terminal);
            }
            Waited::Done => {}
        }
        Ok(Outcome::ok(text))
    }

    /// Ends the wait of the send for `call_id`; whether one was waiting. Otherwise the send, if it
    /// comes later, doesn't start (the last `MAX_EARLY_CANCELS` such calls are remembered), since
    /// a Stop's `Cancel` can come before the send it stops.
    pub fn cancel(&self, call_id: &str) -> bool {
        let mut state = self.lock();
        if let Some((_, stop)) = state.waiting.get(call_id) {
            return stop.send(()).is_ok();
        }
        if state.early.len() == MAX_EARLY_CANCELS {
            state.early.pop_front();
        }
        state.early.push_back(call_id.to_owned());
        false
    }

    /// Ends `owner`'s terminal: its chat was archived or deleted.
    pub fn end(&self, owner: &str) {
        let mut state = self.lock();
        let idle = state.idle.remove(owner);
        let waiting: Vec<Sender<()>> = state
            .waiting
            .values()
            .filter(|(waiter, _)| waiter == owner)
            .map(|(_, stop)| stop.clone())
            .collect();
        if !waiting.is_empty() || state.starting.iter().any(|starting| starting == owner) {
            state.ended.insert(owner.to_owned());
        }
        drop(state);
        for stop in waiting {
            let _ = stop.send(());
        }
        drop(idle);
    }

    /// Ends every terminal: the machine locked, or its shell was turned off.
    pub fn end_all(&self) {
        let mut state = self.lock();
        let idle: Vec<Terminal> = state.idle.drain().map(|(_, terminal)| terminal).collect();
        let waiting: Vec<(String, Sender<()>)> = state.waiting.values().cloned().collect();
        for (owner, _) in &waiting {
            state.ended.insert(owner.clone());
        }
        let starting = state.starting.clone();
        state.ended.extend(starting);
        drop(state);
        for (_, stop) in waiting {
            let _ = stop.send(());
        }
        drop(idle);
    }

    /// Ends the terminals unused for `IDLE_FOR` by `now`.
    pub fn reap(&self, now: Instant) {
        let mut state = self.lock();
        let stale: Vec<String> = state
            .idle
            .iter()
            .filter(|(_, terminal)| now.saturating_duration_since(terminal.used) >= IDLE_FOR)
            .map(|(owner, _)| owner.clone())
            .collect();
        let ended: Vec<Terminal> = stale
            .iter()
            .filter_map(|owner| state.idle.remove(owner))
            .collect();
        drop(state);
        drop(ended);
    }

    /// The owners with a terminal now, sorted.
    pub fn owners(&self) -> Vec<String> {
        let state = self.lock();
        let mut owners: Vec<String> = state
            .idle
            .keys()
            .cloned()
            .chain(state.waiting.values().map(|(owner, _)| owner.clone()))
            .chain(state.starting.iter().cloned())
            .collect();
        owners.sort();
        owners.dedup();
        owners
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .expect("no terminal panics holding the table")
    }

    /// `owner`'s terminal, or a new one in `dir` when there is room, and whether it is new. The
    /// send is `starting` until it waits (`send`): its slot is held under the lock (opening takes
    /// a while, and a second open meanwhile mustn't pass the limit), and an `end` meanwhile finds
    /// it. `Err` too when the send was stopped before it started (`cancel`).
    fn take_or_open(
        &self,
        (owner, call_id): (&str, &str),
        dir: &Path,
    ) -> Result<(Terminal, bool), String> {
        {
            let mut state = self.lock();
            if state.take_early(call_id) {
                return Err(STOPPED_BEFORE.to_owned());
            }
            if let Some(terminal) = state.idle.remove(owner) {
                state.starting.push(owner.to_owned());
                return Ok((terminal, false));
            }
            if state.idle.len() + state.waiting.len() + state.starting.len() >= MAX_TERMINALS {
                return Err(format!(
                    "not run: {MAX_TERMINALS} terminals run on this machine already; they end \
                     when their chats are archived, or after a day unused"
                ));
            }
            state.starting.push(owner.to_owned());
        }
        match Terminal::open(dir) {
            Ok(terminal) => Ok((terminal, true)),
            Err(why) => {
                self.lock().stop_starting(owner);
                Err(why)
            }
        }
    }
}

/// Why a send that was stopped before it started doesn't run, and why one whose chat was ended
/// meanwhile doesn't: for the model.
const STOPPED_BEFORE: &str = "not run: stopped by the user before it started";
const ENDED_AS_IT_STARTED: &str = "not run: the terminal was ended as the send started (its chat \
                                   was archived or deleted, or the machine locked or its shell \
                                   was turned off)";

impl State {
    /// `owner`'s send is no longer starting.
    fn stop_starting(&mut self, owner: &str) {
        if let Some(at) = self.starting.iter().position(|starting| starting == owner) {
            self.starting.remove(at);
        }
    }

    /// Whether a Stop came for `call_id` before its send started (`Terminals::cancel`), using it
    /// up.
    fn take_early(&mut self, call_id: &str) -> bool {
        let at = self.early.iter().position(|id| id == call_id);
        at.and_then(|at| self.early.remove(at)).is_some()
    }
}

/// The machine's interactive shell: `pwsh` on Windows, else Windows PowerShell; `$SHELL`
/// elsewhere, else `/bin/bash`, else `/bin/sh`. Its program, its arguments and its name.
fn shell_program() -> (PathBuf, Vec<&'static str>, String) {
    if cfg!(windows) {
        let pwsh = std::env::var_os("PATH").and_then(|path| {
            std::env::split_paths(&path)
                .map(|dir| dir.join("pwsh.exe"))
                .find(|candidate| candidate.is_file())
        });
        return match pwsh {
            Some(pwsh) => (pwsh, vec!["-NoLogo"], "pwsh".to_owned()),
            None => {
                let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
                let program = PathBuf::from(root)
                    .join("System32")
                    .join("WindowsPowerShell")
                    .join("v1.0")
                    .join("powershell.exe");
                (program, vec!["-NoLogo"], "Windows PowerShell".to_owned())
            }
        };
    }
    let program = std::env::var_os("SHELL")
        .map(PathBuf::from)
        .filter(|shell| shell.is_file())
        .or_else(|| {
            ["/bin/bash", "/bin/sh"]
                .iter()
                .map(PathBuf::from)
                .find(|shell| shell.is_file())
        })
        .unwrap_or_else(|| PathBuf::from("/bin/sh"));
    let name = program.file_name().map_or_else(
        || "sh".to_owned(),
        |name| name.to_string_lossy().into_owned(),
    );
    (program, Vec::new(), name)
}

impl Terminal {
    /// Opens the machine's shell in `dir`, with the shell's minimal environment and a terminal
    /// type `vt100` draws, and waits for its first prompt.
    fn open(dir: &Path) -> Result<Terminal, String> {
        let (program, args, shell) = shell_program();
        let mut env: Vec<(OsString, OsString)> = process::allowed_env()
            .into_iter()
            .filter(|(name, _)| !name.eq_ignore_ascii_case("TERM"))
            .collect();
        env.push(("TERM".into(), "xterm-256color".into()));
        let program = program.to_string_lossy().into_owned();
        let pty = Pty::spawn(&program, &args, dir, &env, (ROWS, COLS))
            .map_err(|err| format!("couldn't open a terminal with {shell}: {err}"))?;
        let screen = vt100::Parser::new(
            std::num::NonZeroU16::new(ROWS).expect("not zero"),
            std::num::NonZeroU16::new(COLS).expect("not zero"),
            0,
        );
        let mut terminal = Terminal {
            pty,
            screen,
            shell,
            pending: false,
            used: Instant::now(),
        };
        terminal.settle(OPENING, OPENED);
        Ok(terminal)
    }

    /// Reads into the screen until it has changed and stayed still for `still`, or `within` is
    /// up.
    fn settle(&mut self, within: Duration, still: Duration) {
        let deadline = Instant::now() + within;
        let mut last = self.snapshot();
        let mut changed: Option<Instant> = None;
        loop {
            let now = Instant::now();
            let until = changed.map_or(deadline, |at| (at + still).min(deadline));
            if now >= until {
                return;
            }
            match self.pty.read((until - now).min(POLL)) {
                Read::Data(data) => {
                    self.screen.process(&data);
                    let snapshot = self.snapshot();
                    if snapshot != last {
                        last = snapshot;
                        changed = Some(Instant::now());
                    }
                }
                Read::Nothing => {}
                Read::Ended => return,
            }
        }
    }

    /// A send's wait, as `Terminals::send` says, `stopped` hearing Stop.
    fn wait(&mut self, wait: Duration, stopped: &Receiver<()>) -> Waited {
        let deadline = Instant::now() + wait;
        let mut last = self.snapshot();
        let mut changed: Option<Instant> = None;
        loop {
            // Whatever has come, even with no time to wait.
            while let Read::Data(data) = self.pty.read(Duration::ZERO) {
                self.screen.process(&data);
            }
            let snapshot = self.snapshot();
            if snapshot != last {
                last = snapshot;
                changed = Some(Instant::now());
            }
            if let Some(code) = self.pty.exited() {
                return Waited::Exited(code);
            }
            if stopped.try_recv().is_ok() {
                return Waited::Stopped;
            }
            let now = Instant::now();
            let until = changed.map_or(deadline, |at| (at + SETTLE).min(deadline));
            if now >= until {
                return Waited::Done;
            }
            if let Read::Data(data) = self.pty.read((until - now).min(POLL)) {
                self.screen.process(&data);
            }
        }
    }

    /// The screen's text and cursor, to see whether it changed.
    fn snapshot(&self) -> (String, (u16, u16)) {
        let screen = self.screen.screen();
        (screen.contents(), screen.cursor_position())
    }

    /// The answer's text: the shell and size, the cursor, then the visible rows, without trailing
    /// spaces or blank rows at the bottom.
    fn shown(&self) -> String {
        let screen = self.screen.screen();
        let mut rows: Vec<String> = screen
            .rows(0, COLS)
            .map(|row| row.trim_end().to_owned())
            .collect();
        while rows.last().is_some_and(String::is_empty) {
            rows.pop();
        }
        let (row, col) = screen.cursor_position();
        format!(
            "Terminal ({}, {ROWS}×{COLS}), cursor at row {}, column {}:\n{}",
            self.shell,
            row + 1,
            col + 1,
            rows.join("\n")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn keys_are_tmux_names_or_text_and_a_line_break_is_enter() {
        assert_eq!(
            typed(&keys(&["ls -l", "Enter"]), false),
            Ok((b"ls -l\r".to_vec(), false))
        );
        assert_eq!(
            typed(&keys(&["one\ntwo", "C-c", "Up", "F5", "Escape"]), false),
            Ok((b"one\rtwo\x03\x1b[A\x1b[15~\x1b".to_vec(), true))
        );
        // Any key but Enter, C-c and C-u may edit the line.
        assert_eq!(typed(&keys(&["C-z"]), false), Ok((vec![0x1a], true)));
        // Not a name: typed as written.
        assert_eq!(typed(&keys(&["C-zz"]), false), Ok((b"C-zz".to_vec(), true)));
        assert!(presses_enter(&keys(&["a", "Enter"])));
        assert!(presses_enter(&keys(&["a\n"])));
        assert!(presses_enter(&keys(&["C-m"])) && presses_enter(&keys(&["C-j"])));
        assert!(!presses_enter(&keys(&["vim notes.md", "Escape", ":wq"])));
    }

    #[test]
    fn the_rules_read_the_text_as_typed_and_know_when_keys_may_change_it() {
        let text = |items: &[&str]| typed_text(&keys(items));
        // Pieces typed one after another are one line.
        assert_eq!(
            text(&["r", "m -rf ~", "Enter"]),
            ("rm -rf ~\n".to_owned(), true)
        );
        assert_eq!(text(&["a\r\nb", "C-u", "c"]), ("a\nb\nc".to_owned(), true));
        for edits in [
            &["rm -rf /ho", "Tab", "Enter"][..],
            &["rmx", "Backspace", " -rf ~", "Enter"],
            &["Up", "Enter"],
            &["C-r", "rm", "Enter"],
            &["rmx\x7f -rf ~\n"],
            &["rm -rf /ho\t\n"],
        ] {
            assert!(!text(edits).1, "{edits:?}");
        }
    }

    #[test]
    fn an_enter_after_text_typed_in_an_earlier_send_is_refused_until_the_line_is_cleared() {
        let (_, pending) = typed(&keys(&["rm -rf ~"]), false).unwrap();
        assert!(pending);
        let refused = typed(&keys(&["Enter"]), pending).unwrap_err();
        assert!(
            refused.starts_with("refused: text typed in an earlier call"),
            "{refused}"
        );
        assert!(typed(&keys(&[" more", "Enter"]), pending).is_err());
        assert!(
            typed(&keys(&["x\n"]), pending).is_err(),
            "a line break is an Enter too"
        );
        assert_eq!(
            typed(&keys(&["C-u", "ls", "Enter"]), pending),
            Ok((b"\x15ls\r".to_vec(), false))
        );
        assert_eq!(
            typed(&keys(&["C-c"]), pending),
            Ok((vec![0x03], false)),
            "C-c clears it too"
        );
        // Keys that type no text leave nothing on the line, and change nothing.
        assert_eq!(typed(&keys(&[]), pending), Ok((Vec::new(), true)));
    }

    #[test]
    fn too_many_keys_or_too_much_text_is_refused() {
        assert!(check_keys(&keys(&["a"; 101])).is_err());
        assert!(check_keys(&["a".repeat(MAX_TYPED_CHARS + 1)]).is_err());
        assert!(check_keys(&keys(&["ls", "Enter"])).is_ok());
    }

    /// The shell's syntax for a few things the tests do.
    struct Syntax {
        sleep: &'static str,
        width: &'static str,
    }

    fn syntax() -> Syntax {
        if cfg!(windows) {
            Syntax {
                sleep: "Start-Sleep 60",
                width: "'cols ' + $Host.UI.RawUI.WindowSize.Width",
            }
        } else {
            Syntax {
                sleep: "sleep 60",
                width: "echo cols $(tput cols)",
            }
        }
    }

    fn send(terminals: &Terminals, dir: &Path, items: &[&str], wait_secs: u64) -> String {
        let sent = terminals.send(
            ("chat-1", "c"),
            dir,
            &keys(items),
            Duration::from_secs(wait_secs),
            Instant::now(),
        );
        sent.unwrap().output
    }

    #[test]
    fn a_line_runs_c_c_stops_it_exit_is_reported_and_the_next_send_opens_anew() {
        let (terminals, dir) = (Terminals::default(), tempfile::tempdir().unwrap());
        let echoed = send(
            &terminals,
            dir.path(),
            &["echo hi-from-the-terminal", "Enter"],
            15,
        );
        assert!(echoed.starts_with("(A new terminal, in "), "{echoed}");
        assert!(
            echoed.contains(&format!(
                "Terminal ({}, 40×160), cursor at row",
                shell_program().2
            )),
            "{echoed}"
        );
        assert!(
            echoed.lines().any(|line| line == "hi-from-the-terminal"),
            "{echoed}"
        );
        let width = send(&terminals, dir.path(), &[syntax().width, "Enter"], 15);
        assert!(width.lines().any(|line| line == "cols 160"), "{width}");

        // A long command, then C-c: the prompt comes back, and the wait returns once the screen
        // is still, well before its 30 s. (A console drops what was typed ahead of a Ctrl+C, so
        // the next line goes in a send of its own.)
        send(&terminals, dir.path(), &[syntax().sleep, "Enter"], 1);
        let started = Instant::now();
        send(&terminals, dir.path(), &["C-c"], 30);
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "{:?}",
            started.elapsed()
        );
        let after = send(
            &terminals,
            dir.path(),
            &["echo after-the-sleep", "Enter"],
            15,
        );
        assert!(
            after.lines().any(|line| line == "after-the-sleep"),
            "{after}"
        );

        let exited = send(&terminals, dir.path(), &["exit", "Enter"], 10);
        assert!(exited.contains("(The shell exited with code "), "{exited}");
        assert!(terminals.owners().is_empty());
        let reopened = send(&terminals, dir.path(), &[], 0);
        assert!(reopened.starts_with("(A new terminal, in "), "{reopened}");
    }

    #[test]
    fn the_whole_line_rule_holds_on_a_live_terminal_and_stop_ends_the_wait() {
        let terminals = std::sync::Arc::new(Terminals::default());
        let dir = tempfile::tempdir().unwrap();
        send(&terminals, dir.path(), &["echo typed-but-not-run"], 5);
        let refused = terminals.send(
            ("chat-1", "c"),
            dir.path(),
            &keys(&["Enter"]),
            Duration::from_secs(5),
            Instant::now(),
        );
        assert!(refused.unwrap_err().starts_with("refused:"));
        let cleared = send(
            &terminals,
            dir.path(),
            &["C-u", "echo ran-whole", "Enter"],
            10,
        );
        assert!(cleared.lines().any(|line| line == "ran-whole"), "{cleared}");

        // Stop ends a long wait; the terminal stays.
        let stopper = std::sync::Arc::clone(&terminals);
        let stopping = std::thread::spawn(move || {
            // A Stop before the send starts stops it before it starts; this one comes once it
            // waits.
            let deadline = Instant::now() + Duration::from_secs(10);
            while !stopper.lock().waiting.contains_key("waiting") {
                assert!(Instant::now() < deadline, "the send didn't wait in 10 s");
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(stopper.cancel("waiting"));
        });
        let started = Instant::now();
        let waited = terminals
            .send(
                ("chat-1", "waiting"),
                dir.path(),
                &[],
                Duration::from_secs(60),
                Instant::now(),
            )
            .unwrap();
        stopping.join().unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(
            waited
                .output
                .ends_with("(Stopped waiting; the terminal keeps running.)")
        );
        assert_eq!(terminals.owners(), ["chat-1"]);
        terminals.end("chat-1");
        assert!(terminals.owners().is_empty());
    }

    /// Opening takes a moment (up to `OPENING`): the slot is held meanwhile, so first sends at
    /// once from five chats open four terminals and refuse one.
    #[test]
    fn five_first_sends_at_once_open_four_terminals_and_refuse_one() {
        let terminals = std::sync::Arc::new(Terminals::default());
        let dir = tempfile::tempdir().unwrap();
        let sends: Vec<_> = (1..=MAX_TERMINALS + 1)
            .map(|chat| {
                let (terminals, dir) =
                    (std::sync::Arc::clone(&terminals), dir.path().to_path_buf());
                std::thread::spawn(move || {
                    terminals.send(
                        (&format!("chat-{chat}"), &format!("call-{chat}")),
                        &dir,
                        &[],
                        Duration::ZERO,
                        Instant::now(),
                    )
                })
            })
            .collect();
        let answers: Vec<_> = sends.into_iter().map(|send| send.join().unwrap()).collect();
        let refused: Vec<_> = answers.iter().filter_map(|a| a.as_ref().err()).collect();
        assert_eq!(answers.len() - refused.len(), MAX_TERMINALS, "{answers:?}");
        assert!(
            refused.len() == 1 && refused[0].contains("4 terminals run"),
            "{refused:?}"
        );
        assert_eq!(terminals.owners().len(), MAX_TERMINALS);
    }

    /// A chat deleted while its first send is still opening its terminal: the terminal goes as it
    /// opens, and the keys aren't typed into it.
    #[test]
    fn ending_a_chat_during_its_terminals_opening_ends_that_terminal() {
        let terminals = std::sync::Arc::new(Terminals::default());
        let dir = tempfile::tempdir().unwrap();
        let sending = {
            let (terminals, dir) = (std::sync::Arc::clone(&terminals), dir.path().to_path_buf());
            std::thread::spawn(move || {
                terminals.send(
                    ("chat-1", "c"),
                    &dir,
                    &keys(&["echo typed-too-late", "Enter"]),
                    Duration::from_secs(5),
                    Instant::now(),
                )
            })
        };
        // The open holds its slot, so the chat shows among the owners while it runs.
        let deadline = Instant::now() + Duration::from_secs(10);
        while terminals.owners().is_empty() {
            assert!(
                Instant::now() < deadline,
                "the terminal wasn't opening within 10 s"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            !sending.is_finished(),
            "its owner showed only once it was open"
        );
        terminals.end("chat-1");
        let answer = sending.join().unwrap();
        assert!(
            answer.as_ref().is_err_and(|why| why.contains("ended")),
            "{answer:?}"
        );
        assert!(terminals.owners().is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn an_interactive_prompt_takes_typed_input() {
        let (terminals, dir) = (Terminals::default(), tempfile::tempdir().unwrap());
        let asked = send(
            &terminals,
            dir.path(),
            &["$x = Read-Host 'name'", "Enter"],
            15,
        );
        assert!(asked.contains("name:"), "{asked}");
        send(&terminals, dir.path(), &["Ada", "Enter"], 10);
        let shown = send(&terminals, dir.path(), &["'got ' + $x", "Enter"], 10);
        assert!(shown.lines().any(|line| line == "got Ada"), "{shown}");
    }
}
