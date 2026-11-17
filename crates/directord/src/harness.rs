//! Claude Code and Codex as workers on their owner's machines (plans/subscription-workers.md):
//! what each CLI's lines mean for a turn, in common terms. One module per CLI (`claude`, `codex`)
//! turns its protocol into `Event`s and writes its input; both are pure, so the turn that drives
//! them (`chat::harness_turn`) stores, decides and streams the same way for either.

pub mod codex;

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
/// call the user allowed be made again (`Start::Approved`). `None` for a call no CLI asks about
/// in Director's terms.
pub fn asked_of(call: &ToolCall) -> Option<Asked> {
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
        _ => None,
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
}
