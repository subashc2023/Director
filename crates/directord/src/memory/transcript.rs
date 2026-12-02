//! What a memory run reads of a chat (`plans/memory-from-chats.md`, step 10): its branch on
//! screen past the run's watermark, as lines a model reads. The user's messages, agents' reports,
//! the replies' text and a line per tool call, under a line per day; no tool results, thinking,
//! system or context entries, nor compactions, whose summaries say again what the store still
//! holds. In parts that each fit a call.

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::Value;

use director_machine::transcripts::Said;

use super::distil;
use crate::chat_completions::ToolCall;
use crate::chat_store::{NAMED_TEXT, PATH};
use crate::compaction;

/// Most of a user message read, in characters.
pub const USER_CHARS: usize = 8_000;
/// Most of an agent's report or a timer's note read: its first paragraphs say what it found.
pub const REPORT_CHARS: usize = 2_000;
/// Most of a reply's text read.
pub const REPLY_CHARS: usize = 8_000;
/// Most of a tool call's argument named on its line.
const ARGUMENT_CHARS: usize = 100;
/// Most of a part, in tokens (`compaction::tokens`): one extract call's transcript.
pub const PART_TOKENS: u32 = 60_000;

/// A tool call's arguments that say what it was about, the first found named on its line: the
/// file, the command, the search, the page, the hire.
const ARGUMENTS: [&str; 7] = [
    "path", "command", "query", "url", "title", "name", "pattern",
];

/// What a run reads of one chat.
#[derive(Debug, PartialEq)]
pub struct Transcript {
    pub title: String,
    /// The branch's head as it was read: the run's next watermark.
    pub head: i64,
    /// The lines past the watermark, oldest first, in parts of at most `PART_TOKENS`. Empty when
    /// none of them came from the user or an agent: nothing was said to remember.
    pub parts: Vec<String>,
}

/// One entry as read.
struct Read {
    kind: String,
    day: String,
    text: Option<String>,
    calls: Option<String>,
    /// For a message from an agent, or the chat's own timer: the chat it came from and its title.
    from: Option<(i64, String)>,
}

impl Read {
    fn from_row(row: &Row) -> rusqlite::Result<Read> {
        let created_at: String = row.get("created_at")?;
        let from: Option<i64> = row.get("from_session_id")?;
        let title: Option<String> = row.get("from_title")?;
        Ok(Read {
            kind: row.get("kind")?,
            day: created_at.chars().take(10).collect(),
            text: row.get("text")?,
            calls: row.get("tool_calls")?,
            from: from.map(|from| (from, title.unwrap_or_default())),
        })
    }
}

/// Chat `session`'s branch on screen past entry `after` (from its start with `None`). `None` when
/// the chat has no entries or doesn't exist.
pub fn read(
    conn: &Connection,
    session: i64,
    after: Option<i64>,
) -> rusqlite::Result<Option<Transcript>> {
    let chat: Option<(String, Option<i64>)> = conn
        .query_row(
            "SELECT title, head_id FROM chat_sessions WHERE id = ?1",
            [session],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((title, Some(head))) = chat else {
        return Ok(None);
    };
    let mut rows = conn.prepare_cached(&format!(
        "{PATH} SELECT chat_entries.id, kind, chat_entries.created_at, {NAMED_TEXT}, tool_calls,
                       from_session_id, f.title AS from_title
         FROM chat_entries LEFT JOIN chat_sessions f ON f.id = chat_entries.from_session_id
         WHERE chat_entries.id IN path AND chat_entries.id > ?2
           AND kind IN ('user', 'assistant')
         ORDER BY chat_entries.id"
    ))?;
    let entries = rows
        .query_map(params![session, after.unwrap_or(0)], Read::from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let heard = entries.iter().any(|entry| {
        entry.kind == "user" && entry.from.as_ref().is_none_or(|(from, _)| *from != session)
    });
    let parts = match heard {
        true => parts(&lines(session, &entries)),
        false => Vec::new(),
    };
    Ok(Some(Transcript { title, head, parts }))
}

/// What a run reads of a Claude Code or Codex session (`director_machine::transcripts`), as a
/// chat's is read: its messages under a line per day, in parts. Empty when the user said nothing.
pub fn machine_parts(said: &[Said]) -> Vec<String> {
    if !said.iter().any(|said| said.user) {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let mut day = String::new();
    for said in said {
        let today: String = said.at.chars().take(10).collect();
        if distil::is_day(&today) && today != day {
            lines.push(format!("## {today}"));
            day = today;
        }
        lines.push(match said.user {
            true => format!("User: {}", cut(said.text.trim(), USER_CHARS)),
            false => format!("Assistant: {}", cut(said.text.trim(), REPLY_CHARS)),
        });
    }
    parts(&lines)
}

/// The entries as lines, under a line naming each day.
fn lines(session: i64, entries: &[Read]) -> Vec<String> {
    let mut lines = Vec::new();
    let mut day = "";
    for entry in entries {
        if entry.day != day {
            day = &entry.day;
            lines.push(format!("## {day}"));
        }
        let text = entry.text.as_deref().unwrap_or("").trim();
        match (entry.kind.as_str(), &entry.from) {
            ("user", None) => lines.push(format!("User: {}", cut(text, USER_CHARS))),
            ("user", Some((from, _))) if *from == session => {
                lines.push(format!("Timer: {}", cut(text, REPORT_CHARS)));
            }
            ("user", Some((_, title))) => {
                lines.push(format!("Agent \"{title}\": {}", cut(text, REPORT_CHARS)))
            }
            _ => {
                if !text.is_empty() {
                    lines.push(format!("Assistant: {}", cut(text, REPLY_CHARS)));
                }
                let calls: Vec<ToolCall> = entry
                    .calls
                    .as_deref()
                    .and_then(|json| serde_json::from_str(json).ok())
                    .unwrap_or_default();
                lines.extend(calls.iter().map(call_line));
            }
        }
    }
    lines
}

/// A tool call as a line: its tool and what it was about (`ARGUMENTS`).
fn call_line(call: &ToolCall) -> String {
    let arguments: Option<Value> = serde_json::from_str(&call.arguments).ok();
    let about = arguments.as_ref().and_then(|arguments| {
        ARGUMENTS
            .iter()
            .find_map(|name| arguments.get(name).and_then(Value::as_str))
    });
    match about {
        Some(about) => {
            let about = cut(&about.replace('\n', " "), ARGUMENT_CHARS);
            format!("[{} {about}]", call.name)
        }
        None => format!("[{}]", call.name),
    }
}

/// `text`'s first `max` characters, marked when cut.
fn cut(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{} [cut]", &text[..end]),
        None => text.to_owned(),
    }
}

/// `lines` joined into parts of at most `PART_TOKENS`, never parting a line; a part that starts
/// within a day starts with its day's line.
fn parts(lines: &[String]) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut part = String::new();
    let mut day = "";
    for line in lines {
        if !part.is_empty() && compaction::tokens(part.len() + line.len() + 1) > PART_TOKENS {
            parts.push(std::mem::take(&mut part));
            if !line.starts_with("## ") && !day.is_empty() {
                part.push_str(day);
            }
        }
        if line.starts_with("## ") {
            day = line;
        }
        if !part.is_empty() {
            part.push('\n');
        }
        part.push_str(line);
    }
    if !part.is_empty() {
        parts.push(part);
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;

    /// An entry: its kind, text, tool calls, the chat it came from, and its day.
    type Entry<'a> = (&'a str, &'a str, Option<&'a str>, Option<i64>, &'a str);

    /// Chat 1 ("Plans") with `entries`, each the next's parent; chat 2 ("Builder") is a hire it
    /// can hear from.
    fn chat(conn: &Connection, entries: &[Entry]) {
        conn.execute_batch(
            "INSERT INTO chat_sessions (id, title, model) VALUES (1, 'Plans', 'a/b'),
                                                                 (2, 'Builder', 'a/b');",
        )
        .unwrap();
        for (kind, text, calls, from, day) in entries {
            let (model, calls) = match *kind {
                "assistant" => (Some("a/b"), Some(calls.unwrap_or("[]"))),
                _ => (None, None),
            };
            let (call_id, tool, is_error) = match *kind {
                "tool_result" => (Some("c1"), Some("shell_run"), Some(0)),
                _ => (None, None, None),
            };
            conn.execute(
                "INSERT INTO chat_entries (session_id, kind, text, model, tool_calls,
                                           tool_call_id, tool_name, is_error, from_session_id,
                                           parent_id, created_at)
                 VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                         (SELECT head_id FROM chat_sessions WHERE id = 1), ?9 || 'T10:00:00.000Z')",
                params![kind, text, model, calls, call_id, tool, is_error, from, day],
            )
            .unwrap();
        }
    }

    #[test]
    fn a_transcript_is_what_was_said_and_what_was_done_by_day() {
        let db = Db::open_in_memory().unwrap();
        let transcript = db
            .call_now(|conn| {
                chat(
                    conn,
                    &[
                        ("user", "Ship the release.", None, None, "2026-12-01"),
                        (
                            "assistant",
                            "On it.",
                            Some(
                                r#"[{"id":"c1","name":"shell_run","arguments":"{\"timeout\":60,\"command\":\"gh workflow run release.yml\"}"}]"#,
                            ),
                            None,
                            "2026-12-01",
                        ),
                        ("tool_result", "Queued run 7.", None, None, "2026-12-01"),
                        ("assistant", "", Some(r#"[{"id":"c2","name":"tasks_update","arguments":"{}"}]"#), None, "2026-12-02"),
                        ("user", "Released, after CI passed.", None, Some(2), "2026-12-02"),
                        ("user", "Look again in an hour.", None, Some(1), "2026-12-02"),
                    ],
                );
                read(conn, 1, None)
            })
            .unwrap()
            .unwrap();
        assert_eq!(transcript.title, "Plans");
        assert_eq!(
            transcript.parts,
            [[
                "## 2026-12-01",
                "User: Ship the release.",
                "Assistant: On it.",
                "[shell_run gh workflow run release.yml]",
                "## 2026-12-02",
                "[tasks_update]",
                "Agent \"Builder\": Released, after CI passed.",
                "Timer: Look again in an hour.",
            ]
            .join("\n")]
        );
    }

    #[test]
    fn a_run_reads_past_its_watermark_on_the_branch_on_screen() {
        let db = Db::open_in_memory().unwrap();
        let (later, branch, timers) = db
            .call_now(|conn| {
                chat(
                    conn,
                    &[
                        ("user", "First.", None, None, "2026-12-01"),
                        ("assistant", "One.", None, None, "2026-12-01"),
                        ("user", "Second.", None, None, "2026-12-01"),
                        ("assistant", "Two.", None, None, "2026-12-01"),
                    ],
                );
                let later = read(conn, 1, Some(2))?.unwrap();
                // A retry of the second message: a new version beside it, now on screen.
                conn.execute_batch(
                    "INSERT INTO chat_entries (session_id, kind, text, parent_id, created_at)
                     VALUES (1, 'user', 'Second, again.', 2, '2026-12-01T11:00:00.000Z');",
                )?;
                let branch = read(conn, 1, Some(4))?.unwrap();
                conn.execute_batch(
                    "INSERT INTO chat_entries (session_id, kind, text, from_session_id, parent_id,
                                               created_at)
                     VALUES (1, 'user', 'Wake up.', 1, 5, '2026-12-01T12:00:00.000Z');",
                )?;
                let timers = read(conn, 1, Some(5))?.unwrap();
                Ok((later, branch, timers))
            })
            .unwrap();
        assert_eq!(
            later.parts,
            ["## 2026-12-01\nUser: Second.\nAssistant: Two."]
        );
        assert_eq!(
            (branch.head, branch.parts),
            (5, vec!["## 2026-12-01\nUser: Second, again.".to_owned()])
        );
        assert_eq!(
            (timers.head, timers.parts),
            (6, Vec::<String>::new()),
            "only a timer spoke: nothing to remember"
        );
    }

    #[test]
    fn long_messages_are_cut_and_a_long_chat_goes_in_parts() {
        let long = "x".repeat(USER_CHARS + 10);
        let mut lines = vec!["## 2026-12-01".to_owned()];
        lines.extend((0..40).map(|n| format!("User: {n} {}", "y".repeat(8_000))));
        let split = parts(&lines);
        assert_eq!(split.len(), 2);
        assert!(
            split
                .iter()
                .all(|part| compaction::tokens(part.len()) <= PART_TOKENS)
        );
        let second = split[1]
            .strip_prefix("## 2026-12-01\n")
            .expect("it starts with its day");
        assert_eq!(
            format!("{}\n{second}", split[0]),
            lines.join("\n"),
            "nothing lost or parted"
        );
        assert_eq!(
            cut(&long, USER_CHARS),
            format!("{} [cut]", "x".repeat(USER_CHARS))
        );
        assert_eq!(cut("é".repeat(3).as_str(), 3), "ééé");
        let call = ToolCall {
            id: "c".into(),
            name: "files_edit".into(),
            arguments: format!(r#"{{"new_text":"b","path":"{}"}}"#, "p".repeat(200)),
        };
        assert_eq!(
            call_line(&call),
            format!("[files_edit {} [cut]]", "p".repeat(ARGUMENT_CHARS))
        );
    }

    /// A Claude Code or Codex session reads as a chat does, under a line per day; one where the
    /// user said nothing gives nothing to remember.
    #[test]
    fn a_machine_transcript_reads_as_a_chat_does() {
        let said = |at: &str, user: bool, text: &str| Said {
            at: at.to_owned(),
            user,
            text: text.to_owned(),
        };
        let session = [
            said("2026-11-20T10:00:00Z", true, "Fix the build. "),
            said("2026-11-20T10:01:00Z", false, "Fixed.\n[Bash cargo build]"),
            said("", false, "Anything else?"),
            said("2026-11-21T09:00:00Z", true, &"x".repeat(USER_CHARS + 1)),
        ];
        assert_eq!(
            machine_parts(&session),
            [format!(
                "## 2026-11-20\nUser: Fix the build.\nAssistant: Fixed.\n[Bash cargo build]\n\
                 Assistant: Anything else?\n## 2026-11-21\nUser: {} [cut]",
                "x".repeat(USER_CHARS)
            )]
        );
        assert!(machine_parts(&session[1..3]).is_empty());
    }
}
