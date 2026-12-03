//! director-machine: what touches a computer's disk on a Director server's behalf. The file tools
//! (`file_tools`) and the shell (`shell`), the check that holds every path they get to a chat's
//! folders (`fs_scope`), and the checks and listing for choosing those folders (`folders`), all
//! reached through one function, `protocol::serve`.
//!
//! `jobs` runs the shell's background commands, which outlive the call that starts them.
//! `kernels` and `terminal` (over `pty`, both kept in `owned`'s table) keep each chat's Python
//! kernel and terminal between calls. `service_files` names the files `install` writes, which no
//! tool may.
//!
//! `context` reads a chat's instruction files and skills for its system prompt, and `models`
//! forwards a server's model calls to the model server a machine offers. `lock` keeps a machine
//! closed until its owner's passkey opens it. `mcp_servers` runs the MCP servers a machine's
//! owner set up there, and `mcp` talks to each. `harness` offers the coding CLIs (Claude Code,
//! Codex) its owner signed in to there, and `harness_runs` runs them for chats. `update` says which
//! build the program is.
//!
//! The server, `directord`, calls `serve` in process for its own disk. The `director-machine`
//! program calls it for requests from a server elsewhere, so both run the same code.

mod calls;
pub mod context;
pub mod file_tools;
pub mod folders;
mod fs_scope;
pub mod harness;
pub mod harness_runs;
pub mod jobs;
pub mod kernels;
mod lines;
pub mod lock;
pub mod mcp;
pub mod mcp_servers;
pub mod models;
mod owned;
mod process;
pub mod protocol;
pub mod pty;
pub mod scratch;
pub mod service_files;
pub mod shell;
pub mod terminal;
pub mod transcripts;
pub mod update;

/// Whether `path` usually holds secrets: `is_protected_path` without `.git/config`.
pub use fs_scope::holds_secrets;
/// Whether `path` names a file that usually holds secrets, or is inside a directory of them:
/// what Director's own file tools ask before touching, for a harness's file changes too.
pub use fs_scope::is_protected as is_protected_path;

use serde::{Deserialize, Serialize};

/// Longest tool output kept, in characters; the rest is cut with a note.
pub const MAX_OUTPUT_CHARS: usize = 20_000;

/// What a tool call produced. `is_error` tells the model (and the UI) the call did not work.
/// Read from JSON (a machine's answer), the output is cut to `MAX_OUTPUT_CHARS` again.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "OutcomeFields")]
pub struct Outcome {
    pub output: String,
    pub is_error: bool,
}

/// `Outcome` as read, before its output is cut.
#[derive(Deserialize)]
struct OutcomeFields {
    output: String,
    is_error: bool,
}

impl From<OutcomeFields> for Outcome {
    fn from(fields: OutcomeFields) -> Self {
        Self::new(fields.output, fields.is_error)
    }
}

impl Outcome {
    pub fn ok(output: String) -> Self {
        Self::new(output, false)
    }

    pub fn error(message: impl Into<String>) -> Self {
        Self::new(message.into(), true)
    }

    fn new(output: String, is_error: bool) -> Self {
        let output = match output.char_indices().nth(MAX_OUTPUT_CHARS) {
            Some((end, _)) => format!(
                "{}\n[output truncated at {MAX_OUTPUT_CHARS} characters]",
                &output[..end]
            ),
            None => output,
        };
        Self { output, is_error }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_output_is_cut_with_a_note_counting_characters() {
        let exact = "é".repeat(MAX_OUTPUT_CHARS);
        assert_eq!(Outcome::ok(exact.clone()).output, exact);
        let cut = Outcome::ok(format!("{exact}é")).output;
        assert!(cut.starts_with(&exact));
        assert!(cut.ends_with("[output truncated at 20000 characters]"));
        assert!(!cut.starts_with(&format!("{exact}é")));
        // The same cut applies to one read from a machine's answer.
        let sent = serde_json::json!({ "output": format!("{exact}é"), "is_error": true });
        let read: Outcome = serde_json::from_value(sent).unwrap();
        assert_eq!(read, Outcome::error(format!("{exact}é")));
        assert!(
            read.output
                .ends_with("[output truncated at 20000 characters]")
        );
    }
}
