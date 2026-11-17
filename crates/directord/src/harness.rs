//! Claude Code and Codex as workers on their owner's machines (plans/subscription-workers.md):
//! what each CLI's lines mean for a turn, in common terms. One module per CLI (`claude`, `codex`)
//! turns its protocol into `Event`s and writes its input; both are pure, so the turn that drives
//! them (`chat::harness_turn`) stores, decides and streams the same way for either.

pub mod claude;
pub mod codex;

use std::path::PathBuf;

use serde_json::Value;

use crate::chat_completions::ToolCall;

/// Longest reply or tool result stored from a CLI, in characters: the first and last halves are
/// kept, with the cut marked. The CLI keeps them whole in its own history.
pub const MAX_STORED_CHARS: usize = 20_000;

/// What a turn on a harness starts with.
#[derive(Clone, Debug)]
pub struct Opening {
    /// The chat's folders on its machine; the first is where the CLI runs.
    pub folders: Vec<String>,
    pub model: String,
    pub effort: Option<String>,
    /// What Director tells it beyond its own prompt: its role, who hired it, how to report.
    pub instructions: String,
    /// The CLI's own conversation to resume (Claude Code's session uuid, Codex's thread id);
    /// `None` for its first turn.
    pub session: Option<String>,
    /// The turn's first message.
    pub input: String,
}

/// Tokens a turn used, as the CLI counted them across its model calls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    /// Every prompt token, cached ones included.
    pub prompt: u32,
    pub completion: u32,
    /// Prompt tokens served from the cache.
    pub cached: u32,
}

impl Usage {
    /// What was used since `before`, of a count that only grows.
    pub fn since(&self, before: &Usage) -> Usage {
        Usage {
            prompt: self.prompt.saturating_sub(before.prompt),
            completion: self.completion.saturating_sub(before.completion),
            cached: self.cached.saturating_sub(before.cached),
        }
    }
}

/// What a line from a CLI means for the turn.
#[derive(Debug)]
pub enum Event {
    /// A line to write to the CLI's input.
    Write(String),
    /// The CLI's own id for the chat's conversation, to resume it next turn.
    Session(String),
    /// The conversation it was started to resume is gone from its machine (Claude Code deletes
    /// old ones), as `why` says: it ended without starting.
    SessionGone(String),
    /// Text or thinking of the reply in flight, for the live view.
    Delta { text: String, thinking: String },
    /// A whole reply: stored as the chat's next assistant entry.
    Reply {
        text: String,
        thinking: String,
        calls: Vec<ToolCall>,
    },
    /// The result of call `call_id`, which a reply carried.
    Result {
        call_id: String,
        output: String,
        is_error: bool,
    },
    /// It asks whether it may: Director decides, and the CLI is answered (`Cli::answer`).
    Ask(Ask),
    /// Tokens the turn used, once it ends.
    Usage(Usage),
    /// Something the transcript should say: a compaction, a usage limit.
    Notice(String),
    /// The CLI's turn is over; `error` says why it failed.
    TurnEnded { error: Option<String> },
}

/// A question a CLI asks before it acts.
#[derive(Debug)]
pub struct Ask {
    /// What its answer must name: Claude Code's request id, Codex's JSON-RPC id.
    pub answer_to: Value,
    /// The call it's about, which a reply carried.
    pub call_id: String,
    pub asked: Asked,
}

/// What a CLI asks to do, in the terms Director decides by.
#[derive(Debug, PartialEq)]
pub enum Asked {
    /// Run `command` in `cwd`: decided as `shell_run`.
    Command { command: String, cwd: String },
    /// Write or change these files: decided as `files_write`/`files_edit`.
    Files { paths: Vec<String> },
    /// Read these files: decided as `files_read`. Claude Code asks only for protected names.
    Read { paths: Vec<String> },
}

/// Director's answer to an `Ask`.
#[derive(Debug)]
pub enum Decision {
    Allow,
    /// Not allowed: `why` is what the CLI is told. `interrupt` ends its turn, as when the user
    /// must decide.
    Deny {
        why: String,
        interrupt: bool,
    },
}

/// A CLI's protocol: what to write to start, what each line it writes means, and how to answer
/// it.
pub trait Cli: Send {
    /// The lines that open the turn.
    fn open(&mut self) -> Vec<String>;
    /// What one line of its output means. An error is a known kind of line in a shape this build
    /// doesn't read: the turn stops and says so, rather than lose what it did.
    fn read(&mut self, line: &[u8]) -> Result<Vec<Event>, String>;
    fn answer(&mut self, ask: &Ask, decision: &Decision) -> Vec<String>;
    /// The lines that start another turn in the same process, on `text`.
    fn next_input(&mut self, text: &str) -> Vec<String>;
    /// The lines that interrupt its turn; none when nothing runs.
    fn interrupt(&mut self) -> Vec<String>;
}

/// What a call a CLI made asks to do, as its `Ask` says it, from the call as stored: what lets the
/// call the user allowed be made again (`Start::Approved`). `cwd` is the chat's first folder,
/// where Claude Code's commands run. `None` for a call no CLI asks about in Director's terms.
pub fn asked_of(call: &ToolCall, cwd: &str) -> Option<Asked> {
    let arguments: Value = serde_json::from_str(&call.arguments).ok()?;
    let text = |name: &str| arguments[name].as_str().map(str::to_owned);
    match call.name.as_str() {
        // Codex's.
        "shell" => Some(Asked::Command {
            command: codex::inner_command(&text("command")?),
            cwd: text("cwd").unwrap_or_default(),
        }),
        "apply_patch" => Some(Asked::Files {
            paths: arguments["changes"]
                .as_array()?
                .iter()
                .filter_map(|change| change["path"].as_str().map(str::to_owned))
                .collect(),
        }),
        // Claude Code's, under its own names.
        name => claude::asked(name, &arguments, cwd),
    }
}

/// `text` held to `MAX_STORED_CHARS`: its first and last halves, with the cut marked.
pub fn cut(text: &str) -> String {
    let chars = text.chars().count();
    if chars <= MAX_STORED_CHARS {
        return text.to_owned();
    }
    let half = MAX_STORED_CHARS / 2;
    let head: String = text.chars().take(half).collect();
    let tail: String = text.chars().skip(chars - half).collect();
    format!(
        "{head}\n[… {} characters cut …]\n{tail}",
        chars - MAX_STORED_CHARS
    )
}

/// Whether a CLI's call on `path`, on a machine running `os`, needs the user even where the
/// chat's policy allows it: the path is outside the chat's `folders` (a relative one is in the
/// first), has a protected name (`fs_scope`'s: `.env`, keys, `.ssh`, …), or is inside `.git`.
/// Read by the machine's rules, not this server's: a Windows machine's `C:\work\.env` reaches a
/// Linux server, whose own paths would take it for one name. Checked by name, not on the disk: a
/// link inside the folders that leads out of them isn't seen.
pub fn outside_or_protected(os: &str, folders: &[String], path: &str) -> bool {
    let windows = os == "windows";
    let absolute = match windows {
        true => path.starts_with(['\\', '/']) || path.get(1..2) == Some(":"),
        false => path.starts_with('/'),
    };
    let base = match (absolute, folders.first()) {
        (false, Some(first)) => machine_path(windows, Vec::new(), first),
        _ => Vec::new(),
    };
    let path = machine_path(windows, base, path);
    let inside = folders.iter().any(|folder| {
        let folder = machine_path(windows, Vec::new(), folder);
        !folder.is_empty() && path.starts_with(&folder)
    });
    let protected = director_machine::is_protected_path(&path.iter().collect::<PathBuf>())
        || path.iter().any(|part| part == ".git");
    !inside || protected
}

/// `path`'s names after `base`'s, as a machine reads them: `.` and `..` resolved by name; on
/// Windows, either separator and any case.
fn machine_path(windows: bool, mut names: Vec<String>, path: &str) -> Vec<String> {
    let separators: &[char] = if windows { &['\\', '/'] } else { &['/'] };
    for name in path.split(separators) {
        match name {
            "" | "." => {}
            ".." => {
                names.pop();
            }
            name if windows => names.push(name.to_lowercase()),
            name => names.push(name.to_owned()),
        }
    }
    names
}

/// A Unix time in seconds as UTC, to the minute ("2026-12-17 21:21 UTC"): Howard Hinnant's
/// days-to-civil-date algorithm.
pub fn unix_time(seconds: i64) -> String {
    let (days, of_day) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        of_day / 3600,
        of_day % 3600 / 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_text_keeps_its_first_and_last_halves() {
        assert_eq!(cut("short"), "short");
        let exact = "é".repeat(MAX_STORED_CHARS);
        assert_eq!(cut(&exact), exact);
        let long = format!(
            "{}{}{}",
            "a".repeat(MAX_STORED_CHARS),
            "m".repeat(5),
            "z".repeat(10)
        );
        let kept = cut(&long);
        assert!(kept.starts_with(&"a".repeat(MAX_STORED_CHARS / 2)));
        assert!(kept.ends_with(&format!("{}{}", "m".repeat(5), "z".repeat(10))));
        assert!(kept.contains("[… 15 characters cut …]"), "{kept}");
    }

    #[test]
    fn a_path_outside_the_folders_or_with_a_protected_name_needs_the_user() {
        let folders = [r"C:\Work".to_owned(), r"D:\other".to_owned()];
        let asks = |path: &str| outside_or_protected("windows", &folders, path);
        assert!(!asks(r"C:\work\src\main.rs"));
        // A Windows machine's paths: either separator, any case, relative to the first folder.
        assert!(!asks("c:/WORK/notes.md"));
        assert!(!asks(r"sub\hello.txt"));
        assert!(!asks(r"D:\other\x"));
        assert!(!asks(r"C:\work\sub\..\x"));
        // Read by Windows rules whatever this server runs on.
        assert!(asks(r"C:\work\.env"));
        assert!(asks(r"C:\work\sub\.ENV.local"));
        assert!(asks(r"C:\work\.ssh\known_hosts"));
        assert!(asks(r"C:\work\.git\hooks\pre-commit"));
        // Outside: elsewhere, a sibling whose name starts the same, or climbed out of.
        assert!(asks(r"C:\elsewhere\x"));
        assert!(asks(r"C:\workshop\x"));
        assert!(asks(r"C:\work\..\elsewhere\x"));
        assert!(asks(r"..\x"));
        assert!(asks(r"\x"));
        // A Linux machine's: one separator, case counts.
        let linux = ["/srv/work".to_owned()];
        assert!(!outside_or_protected("linux", &linux, "/srv/work/a.txt"));
        assert!(!outside_or_protected("linux", &linux, "a.txt"));
        assert!(outside_or_protected("linux", &linux, "/srv/Work/a.txt"));
        assert!(outside_or_protected("linux", &linux, "/srv/work/.env"));
        // No folders: nothing is inside.
        assert!(outside_or_protected("linux", &[], "/srv/work/a.txt"));
    }

    #[test]
    fn a_unix_time_reads_as_utc_to_the_minute() {
        assert_eq!(unix_time(0), "1970-01-01 00:00 UTC");
        // The reset time Codex reported on 2026-11-17, and a leap day.
        assert_eq!(unix_time(1_797_542_473), "2026-12-17 21:21 UTC");
        assert_eq!(unix_time(951_782_400), "2000-02-29 00:00 UTC");
    }
}
