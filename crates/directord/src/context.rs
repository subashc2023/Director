//! What a chat's model is told about where it works: the system prompt and the changes to it,
//! kept as transcript entries (`chat_store::ChatEntry::System` and `Context`) so the prompt never
//! changes under the cache and the user sees what the model saw (`plans/harness-core.md`).

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// What a `system` or `context` entry describes: the chat's computer, folders, date, instruction
/// files and skills as they were when it was written. Stored as JSON on the entry
/// (`chat_entries.context_json`), which is how the next change is told; the entry's text holds
/// what the model was sent, file contents included.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ContextSnapshot {
    /// Where the chat's tools run: a machine's name, or the Director's own server.
    pub computer: String,
    /// That computer's OS, as Rust names it (`windows`, `linux`, `macos`).
    pub os: String,
    /// The chat's folders, as stored; shell commands start in the first.
    pub folders: Vec<String>,
    /// Whether any tool is offered.
    pub tools: bool,
    /// UTC, `YYYY-MM-DD`.
    pub date: String,
    /// The folders' `AGENTS.md` or `CLAUDE.md` files, outermost first.
    pub instructions: Vec<InstructionFile>,
    pub skills: Vec<Skill>,
    /// What couldn't be read, and why: shown to the user, never sent to the model.
    pub problems: Vec<String>,
}

/// An instruction file the model was given, without its text (the entry has it).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct InstructionFile {
    pub path: String,
    /// Its length in characters, after any cut.
    pub chars: u32,
    /// The hex SHA-256 of what was sent, which tells a changed file.
    pub sha256: String,
    /// Cut to fit the limits; the text sent says so.
    pub cut: bool,
}

/// A skill the model was offered: it reads `path` when a task matches `description`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct Skill {
    pub name: String,
    pub description: String,
    /// The skill's `SKILL.md`.
    pub path: String,
}
