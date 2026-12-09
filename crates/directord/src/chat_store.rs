//! The Director's persisted transcript: one SQLite table, `chat_entries`, one row per entry.
//! This module owns the table's meaning (`chat_entries` in `db/baseline.sql`), what the model is
//! shown of it, and how an interrupted turn is repaired.
//!
//! A session's entries form a tree: a user message can have versions (edits and retries), each
//! the start of its own branch. The session's `head_id` is the newest entry of the branch on
//! screen, and "the transcript" everywhere below is the path from the head back to the first
//! message (`PATH`). Every new entry continues the head, or, for a new version, forks at the
//! versioned message's parent; a trigger makes it the new head.

use std::collections::HashSet;
use std::error::Error;
use std::time::Duration;

use director_machine::Outcome;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Serialize;
use serde_json::Value;
use ts_rs::TS;

use crate::budget;
use crate::chat_completions::{Completion, Message, Native, ToolCall, ToolSpec, UserMessage};
use crate::compaction::{self, Transcript};
use crate::context::{self, ChatContext, ContextSnapshot};
use crate::files::{Attach, Attached, FileInfo, Sha256, StoredFile};
use crate::money::UsdNanos;
use crate::providers::{self, Dialect, Wire};
use crate::sentinel::{self, ToolReview, review_json};
use crate::sessions::{self, QueuedMessage};
use crate::tools;

/// Most entries one `GET /api/chat` returns.
pub const PAGE_LIMIT: usize = 500;
/// The notice after a reply that hit its token limit: a final answer before it may be cut short,
/// but is still the answer (`agents::report`).
pub const CUT_AT_LIMIT: &str = "The model's reply hit the token limit and may be cut off.";
/// The result `repair` gives a call that was running when the turn died (`running_call_id`).
const OUTCOME_UNKNOWN: &str = "outcome unknown: the server stopped while this was running, so \
     it may have run in part or in full; check before trying again";

/// One transcript entry, as the API shows it. Ids ascend in the order entries happened.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChatEntry {
    User {
        id: i64,
        /// May be empty when it has files.
        text: String,
        /// Its files, in the order attached (`GET /api/sessions/:id/files/:file`).
        files: Vec<FileInfo>,
        /// The agent that wrote it, a brief or a report, whose text begins by naming it; `null`
        /// for the user's own message.
        from: Option<i64>,
        /// UTC, RFC 3339 with milliseconds, like every timestamp in the API.
        created_at: String,
        /// The ids of this message's versions (it, its edits and its retries: the user entries
        /// that follow the same entry), oldest first. More than one: `POST
        /// /api/sessions/:id/branch` switches between them.
        versions: Vec<i64>,
    },
    /// One model reply: text, tool calls, or both. Both empty when the model said nothing, or
    /// was stopped before it did; the entry then exists only to record the call. A reply cut by
    /// Stop holds the text and thinking that had streamed, and never tool calls.
    Assistant {
        id: i64,
        text: Option<String>,
        /// The reasoning the reply came with, when the provider returned any (many don't).
        thinking: Option<String>,
        tool_calls: Vec<ToolCall>,
        /// The model that answered, as the endpoint reported it; the session's model for a reply
        /// cut by Stop, which reported none.
        model: String,
        /// The call's total cost, a BYOK provider's charge included. `None` when the endpoint
        /// didn't report it, as for a reply cut by Stop (unless its provider is free).
        cost: Option<UsdNanos>,
        prompt_tokens: Option<u32>,
        completion_tokens: Option<u32>,
        created_at: String,
        /// The reply that ended the work, shown to the user whatever started its turn: in a chat
        /// nobody hired, it ended a turn with nothing in the chat's tree still working or waiting
        /// (`mark_to_user`).
        to_user: bool,
    },
    /// The result of one tool call, matched to it by `tool_call_id`.
    ToolResult {
        id: i64,
        tool_call_id: String,
        tool_name: String,
        output: String,
        is_error: bool,
        /// How long the tool ran, in milliseconds: not the wait for approval or for the database.
        /// `None` when it didn't run (skipped, denied, unknown, not approved, interrupted) or the
        /// result is older than this field.
        duration_ms: Option<u32>,
        /// The sentinel's review of the call, when it had one.
        review: Option<ToolReview>,
        created_at: String,
    },
    /// Written by the daemon, never shown to the model: errors, stops, limits, interruptions.
    Notice {
        id: i64,
        text: String,
        created_at: String,
    },
    /// The system prompt from here on: `text` is sent as it is. Written before a session's first
    /// message and after each compaction.
    System {
        id: i64,
        text: String,
        snapshot: ContextSnapshot,
        created_at: String,
    },
    /// What changed in the chat's context since the system prompt or the last change: `text` is
    /// sent at the start of the user message that follows it.
    Context {
        id: i64,
        text: String,
        snapshot: ContextSnapshot,
        created_at: String,
    },
    /// The entries before `first_kept_id`, summarized: from here on the model is sent `summary`
    /// in their place. The fields after `tokens_before` are the summary call's.
    Compaction {
        id: i64,
        summary: String,
        first_kept_id: i64,
        /// The estimated size of the context that set it off, in tokens.
        tokens_before: u32,
        model: String,
        cost: Option<UsdNanos>,
        prompt_tokens: Option<u32>,
        completion_tokens: Option<u32>,
        created_at: String,
    },
}

impl ChatEntry {
    pub fn id(&self) -> i64 {
        match self {
            ChatEntry::User { id, .. }
            | ChatEntry::Assistant { id, .. }
            | ChatEntry::ToolResult { id, .. }
            | ChatEntry::Notice { id, .. }
            | ChatEntry::System { id, .. }
            | ChatEntry::Context { id, .. }
            | ChatEntry::Compaction { id, .. } => *id,
        }
    }
}

/// The columns `entry_from_row` reads, from `chat_entries` unaliased. `reasoning_details` is
/// deliberately absent: the UI doesn't need it. `versions` is a user entry's siblings of its kind,
/// as a JSON array, and `files` its files, as one (`parse_files`); `review` a tool result's review,
/// as `sentinel::review_json!` reads it.
const ENTRY_COLUMNS: &str = concat!(
    "id, kind, text, thinking, tool_calls, tool_call_id, tool_name, \
    is_error, duration_ms, model, cost_nanos, prompt_tokens, completion_tokens, created_at, \
    context_json, first_kept_id, tokens_before, from_session_id, \
    ifnull(to_user, 0) AS to_user, \
    CASE WHEN kind = 'user' THEN (
        SELECT json_group_array(v.id ORDER BY v.id) FROM chat_entries v
        WHERE v.session_id = chat_entries.session_id AND v.kind = 'user'
          AND v.parent_id IS chat_entries.parent_id
    ) END AS versions, \
    CASE WHEN kind = 'user' THEN (
        SELECT json_group_array(json_object('id', f.id, 'name', f.name, 'kind', f.kind,
                                            'bytes', f.bytes) ORDER BY l.position)
        FROM chat_message_files l JOIN chat_files f ON f.id = l.file_id
        WHERE l.entry_id = chat_entries.id
    ) END AS files, \
    (SELECT ",
    review_json!(),
    " FROM tool_reviews r WHERE r.id = chat_entries.review_id) AS review"
);

/// The session's transcript, as a CTE named `path` over `?1` (the session id): the ids from its
/// head back to its first entry. An entry's id is always above its parent's, so ordering by id
/// orders the path.
pub(crate) const PATH: &str = "WITH RECURSIVE path(id) AS (
        SELECT head_id FROM chat_sessions WHERE id = ?1 AND head_id IS NOT NULL
        UNION ALL
        SELECT e.parent_id FROM chat_entries e JOIN path ON e.id = path.id
        WHERE e.parent_id IS NOT NULL
    )";

fn entry_from_row(row: &Row) -> rusqlite::Result<ChatEntry> {
    let id: i64 = row.get("id")?;
    let created_at: String = row.get("created_at")?;
    let kind: String = row.get("kind")?;
    // The table's CHECK constraints guarantee the columns each kind needs are not NULL.
    match kind.as_str() {
        "user" => {
            let versions: String = row.get("versions")?;
            Ok(ChatEntry::User {
                id,
                text: row.get("text")?,
                files: parse_files(&row.get::<_, String>("files")?)?,
                from: row.get("from_session_id")?,
                created_at,
                versions: serde_json::from_str(&versions)
                    .map_err(|err| corrupt("versions", err))?,
            })
        }
        "assistant" => {
            let tool_calls: String = row.get("tool_calls")?;
            Ok(ChatEntry::Assistant {
                id,
                text: row.get("text")?,
                thinking: row.get("thinking")?,
                tool_calls: parse_tool_calls(&tool_calls)?,
                model: row.get("model")?,
                cost: cost_from_row(row)?,
                prompt_tokens: row.get("prompt_tokens")?,
                completion_tokens: row.get("completion_tokens")?,
                created_at,
                to_user: row.get("to_user")?,
            })
        }
        "system" => Ok(ChatEntry::System {
            id,
            text: row.get("text")?,
            snapshot: snapshot_from_row(row)?,
            created_at,
        }),
        "context" => Ok(ChatEntry::Context {
            id,
            text: row.get("text")?,
            snapshot: snapshot_from_row(row)?,
            created_at,
        }),
        "compaction" => Ok(ChatEntry::Compaction {
            id,
            summary: row.get("text")?,
            first_kept_id: row.get("first_kept_id")?,
            tokens_before: row.get("tokens_before")?,
            model: row.get("model")?,
            cost: cost_from_row(row)?,
            prompt_tokens: row.get("prompt_tokens")?,
            completion_tokens: row.get("completion_tokens")?,
            created_at,
        }),
        "tool_result" => Ok(ChatEntry::ToolResult {
            id,
            tool_call_id: row.get("tool_call_id")?,
            tool_name: row.get("tool_name")?,
            output: row.get("text")?,
            is_error: row.get("is_error")?,
            duration_ms: row.get("duration_ms")?,
            review: sentinel::parse_review(row.get("review")?)?,
            created_at,
        }),
        "notice" => Ok(ChatEntry::Notice {
            id,
            text: row.get("text")?,
            created_at,
        }),
        other => Err(corrupt("kind", format!("unknown kind {other:?}"))),
    }
}

fn cost_from_row(row: &Row) -> rusqlite::Result<Option<UsdNanos>> {
    let cost: Option<i64> = row.get("cost_nanos")?;
    cost.map(|nanos| UsdNanos::from_nanos(nanos).map_err(|err| corrupt("cost_nanos", err)))
        .transpose()
}

fn snapshot_from_row(row: &Row) -> rusqlite::Result<ContextSnapshot> {
    let json: String = row.get("context_json")?;
    serde_json::from_str(&json).map_err(|err| corrupt("context_json", err))
}

/// A stored value that can't be what this build wrote: a bug or a hand-edited database.
fn corrupt(column: &str, why: impl Into<Box<dyn Error + Send + Sync>>) -> rusqlite::Error {
    crate::db::column_error(
        0,
        rusqlite::types::Type::Text,
        format!("chat_entries.{column}: {}", why.into()),
    )
}

fn parse_tool_calls(json: &str) -> rusqlite::Result<Vec<ToolCall>> {
    serde_json::from_str(json).map_err(|err| corrupt("tool_calls", err))
}

// Every function below works on one session's entries: `session` is a `chat_sessions.id` that
// the caller has already checked belongs to the signed-in user. Each insert's parent is the
// session's head (`HEAD`), except a new version's.

/// The session's head, as SQL over `?1` (the session id): the parent of an entry that continues
/// the transcript.
const HEAD: &str = "(SELECT head_id FROM chat_sessions WHERE id = ?1)";

/// Stores a user message without files at the end of the transcript, or, with `version_of` (a
/// user entry of the session: check it with `is_user_entry`), as a new version of that message:
/// it follows the same entry, so the transcript continues from it on a branch of its own. The
/// server stores messages with `begin_message_turn` and `insert_first`; tests use this.
#[cfg(test)]
pub fn insert_user(
    conn: &Connection,
    session: i64,
    text: &str,
    version_of: Option<i64>,
) -> rusqlite::Result<ChatEntry> {
    insert_message(conn, session, text, version_of, None, &[])
}

/// `insert_user` with `files` (`link_files`), or a message agent `from` wrote, a brief or a
/// report (`deliver_queued`).
fn insert_message(
    conn: &Connection,
    session: i64,
    text: &str,
    version_of: Option<i64>,
    from: Option<i64>,
    files: &[Attach],
) -> rusqlite::Result<ChatEntry> {
    conn.execute(
        &format!(
            "INSERT INTO chat_entries (session_id, kind, text, from_session_id, parent_id)
             VALUES (?1, 'user', ?2, ?4, CASE WHEN ?3 IS NULL THEN {HEAD}
                                          ELSE (SELECT parent_id FROM chat_entries WHERE id = ?3)
                                     END)"
        ),
        params![session, text, version_of, from],
    )?;
    let id = conn.last_insert_rowid();
    link_files(conn, session, Linked::Entry(id), files)?;
    conn.query_row(
        &format!("SELECT {ENTRY_COLUMNS} FROM chat_entries WHERE id = ?1"),
        [id],
        entry_from_row,
    )
}

/// The message a file is linked to: a user entry, or a queued message until it's delivered.
#[derive(Clone, Copy, Debug)]
enum Linked {
    Entry(i64),
    Queued(i64),
}

/// Stores `files` as message `message`'s, in order: each new one as a row of the session's
/// (its bytes are already in the file store), each one attached again as the same row. An id
/// of `Attach::Again` must be a file of the session (`kept_bytes`).
fn link_files(
    conn: &Connection,
    session: i64,
    message: Linked,
    files: &[Attach],
) -> rusqlite::Result<()> {
    let (entry, queued) = match message {
        Linked::Entry(id) => (Some(id), None),
        Linked::Queued(id) => (None, Some(id)),
    };
    // A message has at most `files::MAX_FILES` files of at most `files::MAX_PDF_BYTES` each, so
    // the casts below hold.
    for (position, file) in files.iter().enumerate() {
        let position = position as i64;
        let id = match file {
            Attach::New(new) => conn.query_row(
                "INSERT INTO chat_files (session_id, sha256, bytes, kind, name, tokens)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6) RETURNING id",
                params![
                    session,
                    new.sha256,
                    new.bytes as i64,
                    new.kind,
                    new.name,
                    new.tokens
                ],
                |row| row.get::<_, i64>(0),
            )?,
            Attach::Again(id) => *id,
        };
        let linked = conn.execute(
            "INSERT INTO chat_message_files (file_id, entry_id, queued_id, position)
             SELECT id, ?3, ?4, ?5 FROM chat_files WHERE id = ?2 AND session_id = ?1",
            params![session, id, entry, queued, position],
        )?;
        if linked == 0 {
            return Err(corrupt("files", format!("file {id} isn't this chat's")));
        }
    }
    Ok(())
}

/// The bytes of files `ids` together, when every one is a file of the session; `None` when one
/// isn't.
pub fn kept_bytes(conn: &Connection, session: i64, ids: &[i64]) -> rusqlite::Result<Option<u64>> {
    let mut found =
        conn.prepare_cached("SELECT bytes FROM chat_files WHERE id = ?2 AND session_id = ?1")?;
    let mut total = 0u64;
    for &id in ids {
        match found
            .query_row(params![session, id], |row| row.get::<_, i64>(0))
            .optional()?
        {
            Some(bytes) => total += bytes as u64,
            None => return Ok(None),
        }
    }
    Ok(Some(total))
}

/// The files of user entry `entry`, in order, as `history` sends them before they're read.
fn entry_files(conn: &Connection, entry: i64) -> rusqlite::Result<Vec<Attached>> {
    conn.prepare_cached(
        "SELECT f.name, f.kind, f.sha256, f.bytes
         FROM chat_message_files l JOIN chat_files f ON f.id = l.file_id
         WHERE l.entry_id = ?1 ORDER BY l.position",
    )?
    .query_map([entry], |row| {
        Ok(Attached::Stored(StoredFile {
            name: row.get(0)?,
            kind: row.get(1)?,
            sha256: row.get(2)?,
            // At least 1, by its CHECK.
            bytes: row.get::<_, i64>(3)? as u64,
        }))
    })?
    .collect()
}

/// File `file` of the session, with its hash; `None` when it isn't the session's.
pub fn file(
    conn: &Connection,
    session: i64,
    file: i64,
) -> rusqlite::Result<Option<(FileInfo, Sha256)>> {
    conn.query_row(
        "SELECT id, name, kind, bytes, sha256 FROM chat_files WHERE id = ?2 AND session_id = ?1",
        params![session, file],
        |row| {
            let info = FileInfo {
                id: row.get(0)?,
                name: row.get(1)?,
                kind: row.get(2)?,
                bytes: row.get::<_, i64>(3)? as u64,
            };
            Ok((info, row.get(4)?))
        },
    )
    .optional()
}

/// `insert_user` at the end of the transcript with `files`: a new chat's first message.
pub fn insert_first(
    conn: &Connection,
    session: i64,
    text: &str,
    files: &[Attach],
) -> rusqlite::Result<ChatEntry> {
    insert_message(conn, session, text, None, None, files)
}

/// A message's files as `ENTRY_COLUMNS` and `queued` read them: a JSON array of `FileInfo`s.
fn parse_files(json: &str) -> rusqlite::Result<Vec<FileInfo>> {
    serde_json::from_str(json).map_err(|err| corrupt("files", err))
}

/// Every file any chat stores, for the startup sweep (`FileStore::sweep`).
pub fn stored_hashes(conn: &Connection) -> rusqlite::Result<HashSet<Sha256>> {
    conn.prepare("SELECT DISTINCT sha256 FROM chat_files")?
        .query_map([], |row| row.get(0))?
        .collect()
}

/// Whether `id` is a user message of the session, on any branch.
pub fn is_user_entry(conn: &Connection, session: i64, id: i64) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM chat_entries
                        WHERE id = ?2 AND session_id = ?1 AND kind = 'user')",
        params![session, id],
        |row| row.get(0),
    )
}

/// Puts the branch through `entry` (an entry of the session) on screen: the head moves to the
/// newest entry at or below it, the last one written on that branch.
pub fn show_branch(conn: &Connection, session: i64, entry: i64) -> rusqlite::Result<()> {
    conn.execute(
        "WITH RECURSIVE below(id) AS (
             SELECT ?2
             UNION ALL
             SELECT e.id FROM chat_entries e JOIN below ON e.parent_id = below.id
             WHERE e.session_id = ?1
         )
         UPDATE chat_sessions SET head_id = (SELECT MAX(id) FROM below) WHERE id = ?1",
        params![session, entry],
    )?;
    Ok(())
}

/// The context the branch's newest entry of `kinds` (an SQL list) records.
fn newest_context(
    conn: &Connection,
    session: i64,
    kinds: &str,
) -> rusqlite::Result<Option<ChatContext>> {
    let json: Option<String> = conn
        .query_row(
            &format!(
                "{PATH} SELECT context_json FROM chat_entries
                 WHERE id IN path AND kind IN {kinds} ORDER BY id DESC LIMIT 1"
            ),
            [session],
            |row| row.get(0),
        )
        .optional()?;
    json.map(|json| serde_json::from_str(&json))
        .transpose()
        .map_err(|err| corrupt("context_json", err))
}

/// How much of a chat's context was read for `refresh_context`.
#[derive(Debug)]
pub enum Read {
    /// Only what its settings give (`chat::engine::prompt::chat_context`), as between checkpoints
    /// (`is_checkpoint`), where the branch's newest entry gives the rest.
    Settings,
    /// All of it, as at a checkpoint. `unread`: why its folders' instruction files, skills and
    /// types couldn't be read, if they couldn't; then the branch keeps the ones it had
    /// (`ChatContext::keep_files_of`).
    All { unread: Option<String> },
}

/// The branch on screen's newest system or context entry's context, and the tools its newest
/// system entry froze; `None` for a branch with no system entry yet.
fn told(conn: &Connection, session: i64) -> rusqlite::Result<Option<(ChatContext, Vec<ToolSpec>)>> {
    let Some(before) = newest_context(conn, session, "('system', 'context')")? else {
        return Ok(None);
    };
    Ok(newest_context(conn, session, "('system')")?.map(|system| (before, system.tool_specs)))
}

/// Whether the branch on screen's next message is a checkpoint (`checkpoint`), given the chat's
/// context `now` as its settings give it: only then is its prompt data read
/// (`chat::engine::prompt::message_context`). `refresh_context` decides the same way.
pub fn is_checkpoint(conn: &Connection, session: i64, now: &ChatContext) -> rusqlite::Result<bool> {
    Ok(match told(conn, session)? {
        Some((before, frozen)) => checkpoint(&before, &frozen, now),
        None => true,
    })
}

/// Records what the model should know of the chat's context `now` (the date is filled in here;
/// `now.tool_specs` are the tools offered now), right after the transcript's newest entry, the
/// user message it goes with. At a checkpoint (a branch with no system entry yet, or
/// `checkpoint`): a system entry from `now` (`insert_system`). Between checkpoints, the prompt
/// data is the branch's newest entry's whatever was read (`ChatContext::carry_from`), and only a
/// change to the date or to the frozen tools that are off (`ContextSnapshot::tools_off`) is told,
/// as a context entry. Never between a message and its parent, so a message's versions stay
/// siblings.
pub fn refresh_context(
    conn: &Connection,
    session: i64,
    mut now: ChatContext,
    read: Read,
) -> rusqlite::Result<()> {
    now.snapshot.date = today(conn)?;
    match told(conn, session)? {
        Some((before, frozen)) if !checkpoint(&before, &frozen, &now) => {
            now.carry_from(before.clone());
            now.snapshot.tools_off = frozen
                .iter()
                .filter(|old| !now.tool_specs.iter().any(|tool| tool.name == old.name))
                .map(|old| old.name.clone())
                .collect();
            now.tool_specs = Vec::new();
            match context::change_text(&before.snapshot, &now.snapshot) {
                Some(text) => insert_context_entry(conn, session, "context", &text, &now),
                None => Ok(()),
            }
        }
        told => insert_system(conn, session, now, read, told.map(|(before, _)| before)),
    }
}

/// Writes a system entry at a checkpoint: the whole prompt from `now`, the chat's context read as
/// far as `read` says, with its tools frozen. `before`: the branch's newest system or context
/// entry's context, if it has one, whose prompt data stands in for what wasn't read (only the
/// settings: they changed since the caller's `is_checkpoint`, and the next checkpoint reads it;
/// or the folders' files), and against which it names what was reloaded
/// (`ContextSnapshot::reloaded`).
fn insert_system(
    conn: &Connection,
    session: i64,
    mut now: ChatContext,
    read: Read,
    before: Option<ChatContext>,
) -> rusqlite::Result<()> {
    match (read, &before) {
        (Read::Settings, Some(before)) => now.carry_from(before.clone()),
        (Read::All { unread: Some(why) }, Some(before)) => now.keep_files_of(before.clone(), why),
        (Read::All { unread: Some(why) }, None) => now.snapshot.problems.push(why),
        (Read::All { unread: None }, _) | (Read::Settings, None) => {}
    }
    if let Some(before) = &before {
        now.snapshot.reloaded = context::reloaded(&before.snapshot, &now.snapshot);
    }
    let text = now.freeze_prompt();
    insert_context_entry(conn, session, "system", &text, &now)
}

/// Stores a system or context entry (`kind`) of `text`, recording `context`, at the head.
fn insert_context_entry(
    conn: &Connection,
    session: i64,
    kind: &str,
    text: &str,
    context: &ChatContext,
) -> rusqlite::Result<()> {
    let json = serde_json::to_string(context).expect("a context always serializes");
    conn.execute(
        &format!(
            "INSERT INTO chat_entries (session_id, kind, text, context_json, parent_id)
             VALUES (?1, ?2, ?3, ?4, {HEAD})"
        ),
        params![session, kind, text, json],
    )?;
    Ok(())
}

/// Whether a message with the chat's context `now` (as its settings give it) is a checkpoint,
/// where its prompt data is read and a fresh system prompt written, on a branch whose newest
/// system or context entry records `before` and whose newest system entry froze the tools
/// `frozen`: a change the user made to the chat's role (or a plain chat that became the
/// Director's), its computer, its folders or the rules for its tree (`sessions::set_rules`), the
/// wiki pages it follows or their revisions (`sessions::follow`), or a tool offered that
/// `frozen` lacks. A compaction is one too (`insert_compaction`).
fn checkpoint(before: &ChatContext, frozen: &[ToolSpec], now: &ChatContext) -> bool {
    let (was, is) = (&before.snapshot, &now.snapshot);
    (
        &was.role,
        &was.computer,
        &was.os,
        &was.folders,
        &was.rules,
        &was.pages,
    ) != (
        &is.role,
        &is.computer,
        &is.os,
        &is.folders,
        &is.rules,
        &is.pages,
    ) || !now
        .tool_specs
        .iter()
        .all(|tool| frozen.iter().any(|old| old.name == tool.name))
}

/// What a branch's newest system entry froze: the system prompt and the tools its calls send.
#[derive(Debug, PartialEq)]
pub struct Frozen {
    pub system: String,
    /// Where each part of `system` after the first begins (`ChatContext::breaks`); empty for an
    /// entry from before parts.
    pub breaks: Vec<u32>,
    /// Empty when the entry froze none, or is from before tools froze: its calls send the tools
    /// offered now, and its next message freezes them.
    pub tools: Vec<ToolSpec>,
}

impl Frozen {
    /// The system prompt in its parts (`context::SystemParts`), which joined are `system`, for a
    /// call to send as one system message each. Breaks that don't fall in order inside the text
    /// on character boundaries (none is written so) give it whole.
    pub fn segments(&self) -> Vec<&str> {
        let (mut segments, mut start) = (Vec::new(), 0);
        for &at in &self.breaks {
            let at = at as usize;
            if at <= start || at >= self.system.len() || !self.system.is_char_boundary(at) {
                return vec![self.system.as_str()];
            }
            segments.push(&self.system[start..at]);
            start = at;
        }
        segments.push(&self.system[start..]);
        segments
    }
}

/// The branch on screen's newest system entry: its id and what it froze. `None` for a branch
/// from before system entries (its next message writes one).
fn newest_system(conn: &Connection, session: i64) -> rusqlite::Result<Option<(i64, Frozen)>> {
    let row: Option<(i64, String, String)> = conn
        .query_row(
            &format!(
                "{PATH} SELECT id, text, context_json FROM chat_entries
                 WHERE id IN path AND kind = 'system' ORDER BY id DESC LIMIT 1"
            ),
            [session],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    row.map(|(id, system, json)| {
        let context: ChatContext =
            serde_json::from_str(&json).map_err(|err| corrupt("context_json", err))?;
        Ok((
            id,
            Frozen {
                system,
                breaks: context.breaks,
                tools: context.tool_specs,
            },
        ))
    })
    .transpose()
}

/// What the branch on screen's newest system entry froze (`newest_system`).
pub fn frozen(conn: &Connection, session: i64) -> rusqlite::Result<Option<Frozen>> {
    Ok(newest_system(conn, session)?.map(|(_, frozen)| frozen))
}

pub fn insert_notice(conn: &Connection, session: i64, text: &str) -> rusqlite::Result<()> {
    conn.execute(
        &format!(
            "INSERT INTO chat_entries (session_id, kind, text, parent_id)
             VALUES (?1, 'notice', ?2, {HEAD})"
        ),
        params![session, text],
    )?;
    Ok(())
}

/// Stores a reply from `provider` (a `providers` id), paid for by team `team` (its spend counts
/// there; a turn always has one), and returns its entry's id. `machine`: for provider `machine`,
/// the machine whose model server made the call. (A harness's replies name none: the ledger takes
/// its machine from its chat, which a harness worker can't move.) Its native content goes in
/// `reasoning_details`, a name from when OpenRouter's was the only kind; `history` reads it back
/// as the provider's kind.
pub fn insert_assistant(
    conn: &Connection,
    session: i64,
    team: Option<i64>,
    provider: &str,
    machine: Option<i64>,
    completion: &Completion,
) -> rusqlite::Result<i64> {
    let tool_calls = serde_json::to_string(&completion.tool_calls)
        .expect("tool calls are plain strings and always serialize");
    let native = completion.native.as_ref().map(|native| {
        let (Native::OpenRouter(values) | Native::Anthropic(values) | Native::OpenAi(values)) =
            native;
        serde_json::to_string(values).expect("JSON values always serialize")
    });
    conn.execute(
        &format!(
            "INSERT INTO chat_entries
                 (session_id, kind, text, tool_calls, reasoning_details, model, cost_nanos,
                  prompt_tokens, completion_tokens, cached_tokens, cache_write_tokens, provider,
                  thinking, team_id, model_machine_id, call_ms, parent_id)
             VALUES (?1, 'assistant', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                     ?15, {HEAD})"
        ),
        params![
            session,
            completion.text,
            tool_calls,
            native,
            completion.model,
            completion.cost.map(UsdNanos::nanos),
            completion.prompt_tokens,
            completion.completion_tokens,
            completion.cached_tokens,
            completion.cache_write_tokens,
            provider,
            completion.thinking,
            team,
            machine,
            completion.call_ms,
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Marks reply `entry` as the one that ended the work, shown to the user (`ChatEntry::Assistant`'s
/// `to_user`). Call it in the transaction that stores the reply, so the chat is never shown it
/// unmarked.
pub fn mark_to_user(conn: &Connection, entry: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE chat_entries SET to_user = 1 WHERE id = ?1 AND kind = 'assistant'",
        [entry],
    )?;
    Ok(())
}

/// Puts a harness turn's tokens (`harness::Usage`) on reply `entry`, its last: a CLI counts a
/// turn's tokens at its end, across all its model calls.
pub fn set_usage(
    conn: &Connection,
    entry: i64,
    prompt: u32,
    completion: u32,
    cached: u32,
) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE chat_entries SET prompt_tokens = ?2, completion_tokens = ?3, cached_tokens = ?4
         WHERE id = ?1 AND kind = 'assistant'",
        params![entry, prompt, completion, cached],
    )?;
    Ok(())
}

/// Steps in a row that repeat themselves before a turn stops (`repeats`).
pub const REPEATS: usize = 3;

/// Whether the newest `REPEATS` steps on the branch on screen, since its newest message, each
/// asked for the same tool calls, with the same arguments, and each got the same results: an
/// agent in a loop, which a turn stops for rather than for its length (`plans/work-queue.md`, 1).
/// A message, the user's or an agent's, starts the count again.
pub fn repeats(conn: &Connection, session: i64) -> rusqlite::Result<bool> {
    let steps: Vec<(i64, String)> = conn
        .prepare_cached(&format!(
            "{PATH} SELECT id, tool_calls FROM chat_entries
             WHERE id IN path AND kind = 'assistant'
               AND id > (SELECT COALESCE(MAX(id), 0) FROM chat_entries
                         WHERE id IN path AND kind = 'user')
             ORDER BY id DESC LIMIT ?2"
        ))?
        .query_map(params![session, REPEATS as i64], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    if steps.len() < REPEATS {
        return Ok(false);
    }
    let mut seen: Option<Vec<(String, String, Option<String>)>> = None;
    for (_, calls) in steps {
        let calls = parse_tool_calls(&calls)?;
        if calls.is_empty() {
            return Ok(false);
        }
        let mut step = Vec::with_capacity(calls.len());
        for call in calls {
            let result: Option<String> = conn
                .query_row(
                    "SELECT text FROM chat_entries
                     WHERE session_id = ?1 AND kind = 'tool_result' AND tool_call_id = ?2
                     ORDER BY id DESC LIMIT 1",
                    params![session, call.id],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            step.push((call.name, call.arguments, result));
        }
        match &seen {
            Some(first) if *first != step => return Ok(false),
            Some(_) => {}
            None => seen = Some(step),
        }
    }
    Ok(true)
}

/// The names of the tool calls in a stored `chat_entries.tool_calls` value, in order.
pub fn tool_names(tool_calls_json: &str) -> rusqlite::Result<Vec<String>> {
    Ok(parse_tool_calls(tool_calls_json)?
        .into_iter()
        .map(|call| call.name)
        .collect())
}

/// What the first tool result of a step ends with (`set_step_note`).
#[derive(Debug)]
pub struct StepNote {
    pub text: String,
    /// For a context note (`compaction::context_note`), the warning level it reports, kept as the
    /// result's `context_note_tokens` (`context_told`); `None` for any other note.
    pub level: Option<u32>,
}

/// Sets the note the next tool result stored in session `session` ends with, or clears it with
/// `None`: the context note for the first result of the step about to run, or who allowed the
/// call just approved. The step's results are stored in many places, but all of them through
/// `insert_tool_result`, which takes the note. It lives in a temporary table (`Db`), so whoever
/// sets one clears it when the step ends, whether or not a result took it.
pub fn set_step_note(
    conn: &Connection,
    session: i64,
    note: Option<&StepNote>,
) -> rusqlite::Result<()> {
    match note {
        Some(note) => conn.execute(
            "INSERT OR REPLACE INTO temp.step_notes (session_id, note, tokens)
             VALUES (?1, ?2, ?3)",
            params![session, note.text, note.level],
        )?,
        None => conn.execute(
            "DELETE FROM temp.step_notes WHERE session_id = ?1",
            [session],
        )?,
    };
    Ok(())
}

/// The highest warning level a context note told on the branch on screen since its newest
/// compaction (`StepNote::level`), which starts the levels over; `None` when none was told.
pub fn context_told(conn: &Connection, session: i64) -> rusqlite::Result<Option<u32>> {
    conn.query_row(
        &format!(
            "{PATH} SELECT MAX(context_note_tokens) FROM chat_entries
             WHERE id IN path
               AND id > COALESCE((SELECT MAX(id) FROM chat_entries
                                  WHERE id IN path AND kind = 'compaction'), 0)"
        ),
        [session],
        |row| row.get(0),
    )
}

/// Stores `call`'s result and returns its entry's id, ending with the session's step note if one
/// is set (`set_step_note`), which this takes, and its level. `ran_for`: how long the tool ran;
/// `None` when it didn't. It is kept in whole milliseconds, and anything past a `u32`'s (49 days)
/// as that.
pub fn insert_tool_result(
    conn: &Connection,
    session: i64,
    call: &ToolCall,
    outcome: &Outcome,
    ran_for: Option<Duration>,
) -> rusqlite::Result<i64> {
    let note: Option<(String, Option<u32>)> = conn
        .query_row(
            "DELETE FROM temp.step_notes WHERE session_id = ?1 RETURNING note, tokens",
            [session],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let (text, level) = match note {
        Some((note, level)) => (format!("{}\n\n{note}", outcome.output), level),
        None => (outcome.output.clone(), None),
    };
    let duration_ms = ran_for.map(|ran_for| u32::try_from(ran_for.as_millis()).unwrap_or(u32::MAX));
    conn.execute(
        &format!(
            "INSERT INTO chat_entries
                 (session_id, kind, text, tool_call_id, tool_name, is_error, duration_ms,
                  context_note_tokens, parent_id)
             VALUES (?1, 'tool_result', ?2, ?3, ?4, ?5, ?6, ?7, {HEAD})"
        ),
        params![
            session,
            text,
            call.id,
            call.name,
            outcome.is_error,
            duration_ms,
            level
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Whether chat `session` is one the user started whose newest message, on the branch on screen,
/// another chat sent: its Director's turn answers an agent, and the user isn't shown the reply
/// (`plans/shared-pages.md`, 1).
pub fn answers_agent(conn: &Connection, session: i64) -> rusqlite::Result<bool> {
    let from_agent: Option<bool> = conn
        .prepare_cached(&format!(
            "{PATH} SELECT e.from_session_id IS NOT NULL AND e.from_session_id != ?1
                       AND (SELECT parent_id IS NULL FROM chat_sessions WHERE id = ?1)
                    FROM chat_entries e
                    WHERE e.id IN path AND e.kind = 'user' ORDER BY e.id DESC LIMIT 1"
        ))?
        .query_row([session], |row| row.get(0))
        .optional()?;
    Ok(from_agent.unwrap_or(false))
}

/// Whether any of `forms` (one URL's, `web::url_forms`) appears where `web_fetch` may take a URL
/// from without asking (`plans/robust-tools.md`, §3): a message the user wrote, on the branch on
/// screen of this chat or of any chat above it (an agent's hirers), or a `web_search` or
/// `web_fetch` result on this chat's branch. A brief or a report doesn't count, since an agent
/// wrote it (`from_session_id`), and neither does another tool's result, which can echo what the
/// model wrote: a command that prints its input, a file it wrote and read back. A form counts
/// only at a host name's edges (`url_appears`).
pub fn url_seen(conn: &Connection, session: i64, forms: &[String]) -> rusqlite::Result<bool> {
    let chats = crate::sessions::ancestors(conn, session)?;
    let mut users = conn.prepare_cached(&format!(
        "{PATH} SELECT text FROM chat_entries
                WHERE id IN path AND kind = 'user' AND from_session_id IS NULL
                  AND instr(text, ?2) > 0"
    ))?;
    let mut results = conn.prepare_cached(&format!(
        "{PATH} SELECT text FROM chat_entries
                WHERE id IN path AND kind = 'tool_result' AND is_error = 0
                  AND tool_name IN ('web_search', 'web_fetch')
                  AND instr(text, ?2) > 0"
    ))?;
    let appears = |query: &mut rusqlite::CachedStatement, chat: i64, form: &str| {
        let mut rows = query.query(params![chat, form])?;
        while let Some(row) = rows.next()? {
            if url_appears(&row.get::<_, String>(0)?, form) {
                return Ok(true);
            }
        }
        Ok::<_, rusqlite::Error>(false)
    };
    for form in forms {
        if appears(&mut results, session, form)? {
            return Ok(true);
        }
        for &chat in &chats {
            if appears(&mut users, chat, form)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Whether `form`, a URL's (`web::url_forms`), is in `text` where a host name can't go on around
/// it: the character before isn't one a host name holds (a letter, a digit, `.` or `-`), so
/// `afe.com/x` isn't in `safe.com/x`; and when the form ends at its host, nor is the one after,
/// so `evil.co` isn't in `evil.com`. A `.` after it ends a sentence unless a letter or digit
/// follows.
fn url_appears(text: &str, form: &str) -> bool {
    let host_char = |c: char| c.is_alphanumeric() || c == '.' || c == '-';
    let bare = form
        .strip_prefix("https://")
        .or_else(|| form.strip_prefix("http://"))
        .unwrap_or(form);
    let ends_at_host = !bare.contains(['/', '?']);
    text.match_indices(form).any(|(at, _)| {
        if text[..at].chars().next_back().is_some_and(host_char) {
            return false;
        }
        let mut after = text[at + form.len()..].chars();
        !ends_at_host
            || match after.next() {
                Some('.') => !after.next().is_some_and(host_char),
                next => !next.is_some_and(host_char),
            }
    })
}

/// The focus of a compaction the model asked for and hasn't had (`tools::Tool::Compact`): the
/// branch's newest reply called `context_compact`, the call got a result that isn't an error, and
/// neither a compaction nor a user message has come since. A message since makes the ask stale,
/// and so does Stop before the compaction ran, since the next turn starts with one. `Some(None)`
/// asks with no focus; `None`: nothing is asked.
pub fn compaction_asked(
    conn: &Connection,
    session: i64,
) -> rusqlite::Result<Option<Option<String>>> {
    let newest: Option<(i64, String)> = conn
        .query_row(
            &format!(
                "{PATH} SELECT id, tool_calls FROM chat_entries
                 WHERE id IN path AND kind = 'assistant' ORDER BY id DESC LIMIT 1"
            ),
            [session],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((reply, calls_json)) = newest else {
        return Ok(None);
    };
    let ok_results: Vec<String> = conn
        .prepare_cached(&format!(
            "{PATH} SELECT tool_call_id FROM chat_entries
             WHERE id IN path AND id > ?2 AND kind = 'tool_result' AND is_error = 0
               AND NOT EXISTS (SELECT 1 FROM chat_entries
                               WHERE id IN path AND id > ?2 AND kind IN ('user', 'compaction'))"
        ))?
        .query_map(params![session, reply], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let asked = parse_tool_calls(&calls_json)?.into_iter().find(|call| {
        tools::canonical(&call.name) == "context_compact" && ok_results.contains(&call.id)
    });
    // Its arguments parsed when it ran, which its ok result shows.
    Ok(asked.and_then(
        |call| match tools::Tool::parse("context_compact", &call.arguments) {
            Ok(tools::Tool::Compact { focus }) => Some(focus),
            _ => None,
        },
    ))
}

/// Points tool result `entry` at `review`, the sentinel's review of its call.
pub fn link_review(conn: &Connection, entry: i64, review: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE chat_entries SET review_id = ?2 WHERE id = ?1 AND kind = 'tool_result'",
        params![entry, review],
    )?;
    Ok(())
}

/// Points the newest result of call `call_id` in the session at `review`, as `link_review` does:
/// for a tool of the daemon's own, whose result is stored where the tool runs.
pub fn link_call_review(
    conn: &Connection,
    session: i64,
    call_id: &str,
    review: i64,
) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE chat_entries SET review_id = ?3
         WHERE id = (SELECT max(id) FROM chat_entries
                     WHERE session_id = ?1 AND kind = 'tool_result' AND tool_call_id = ?2)",
        params![session, call_id, review],
    )?;
    Ok(())
}

/// Which part of the transcript (the branch on screen) a read takes. Each is at most
/// `PAGE_LIMIT` entries, oldest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    /// The newest entries.
    Newest,
    /// The entries with `id > after`, oldest first: what came since a read.
    After(i64),
    /// The newest entries with `id < before`: the page above what's on screen.
    Before(i64),
}

/// Who reads a transcript (`plans/chat-sharing.md`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reader {
    /// The chat's account: every entry.
    Owner,
    /// An account the chat is shared with: not its system and context entries, which hold the
    /// owner's notes, machines and memory pages.
    Viewer,
}

impl Reader {
    /// Whether `entry` is one this reader is shown.
    pub fn sees(self, entry: &ChatEntry) -> bool {
        self == Reader::Owner
            || !matches!(entry, ChatEntry::System { .. } | ChatEntry::Context { .. })
    }
}

/// The kinds of entry a `Reader::Viewer` isn't shown, as SQL.
const NOT_SHARED: &str = "('system', 'context')";

/// The transcript's entries that `page` names, as its owner reads them (`entries_for`).
#[cfg(test)]
pub fn entries(conn: &Connection, session: i64, page: Page) -> rusqlite::Result<Vec<ChatEntry>> {
    entries_for(conn, session, page, Reader::Owner)
}

/// The transcript's entries that `page` names, of those `reader` is shown, oldest first, at
/// most `PAGE_LIMIT`.
pub fn entries_for(
    conn: &Connection,
    session: i64,
    page: Page,
    reader: Reader,
) -> rusqlite::Result<Vec<ChatEntry>> {
    let limit = PAGE_LIMIT as i64;
    let all = reader == Reader::Owner;
    let newest = |below: i64| {
        conn.prepare_cached(&format!(
            "{PATH} SELECT * FROM (SELECT {ENTRY_COLUMNS} FROM chat_entries
                                   WHERE id IN path AND id < ?2
                                     AND (?4 OR kind NOT IN {NOT_SHARED})
                                   ORDER BY id DESC LIMIT ?3)
             ORDER BY id"
        ))?
        .query_map(params![session, below, limit, all], entry_from_row)?
        .collect()
    };
    match page {
        Page::After(after) => conn
            .prepare_cached(&format!(
                "{PATH} SELECT {ENTRY_COLUMNS} FROM chat_entries
                 WHERE id IN path AND id > ?2 AND (?4 OR kind NOT IN {NOT_SHARED})
                 ORDER BY id LIMIT ?3"
            ))?
            .query_map(params![session, after, limit, all], entry_from_row)?
            .collect(),
        Page::Newest => newest(i64::MAX),
        Page::Before(before) => newest(before),
    }
}

/// Whether the transcript (the branch on screen) has an entry older than `entry` that `reader`
/// is shown.
pub fn has_before(
    conn: &Connection,
    session: i64,
    entry: i64,
    reader: Reader,
) -> rusqlite::Result<bool> {
    conn.prepare_cached(&format!(
        "{PATH} SELECT EXISTS (SELECT 1 FROM chat_entries
                               WHERE id IN path AND id < ?2
                                 AND (?3 OR kind NOT IN {NOT_SHARED}))"
    ))?
    .query_row(params![session, entry, reader == Reader::Owner], |row| {
        row.get(0)
    })
}

/// Every entry of the session, on every branch, oldest first, each with the entry it follows:
/// what an export holds.
pub fn all_entries(
    conn: &Connection,
    session: i64,
) -> rusqlite::Result<Vec<(Option<i64>, ChatEntry)>> {
    conn.prepare(&format!(
        "SELECT parent_id, {ENTRY_COLUMNS} FROM chat_entries WHERE session_id = ?1 ORDER BY id"
    ))?
    .query_map([session], |row| {
        Ok((row.get("parent_id")?, entry_from_row(row)?))
    })?
    .collect()
}

/// The tool calls of the transcript's newest assistant entry that has any, and that have no
/// result yet, oldest first, each with its position in that reply. Each turn answers its calls
/// before the next starts, so no older entry can be missing results. (Another branch can end in
/// unanswered calls; they are repaired if that branch is continued.)
/// The id of the last call of `session`'s newest reply with calls, when that reply hit its token
/// limit (a `CUT_AT_LIMIT` notice follows it): the call it was writing, whose arguments may be
/// cut off.
pub fn cut_call(conn: &Connection, session: i64) -> rusqlite::Result<Option<String>> {
    let newest: Option<(i64, String, bool)> = conn
        .query_row(
            &format!(
                "{PATH} SELECT id, tool_calls,
                        EXISTS (SELECT 1 FROM chat_entries n
                                WHERE n.id IN path AND n.kind = 'notice' AND n.id > a.id
                                  AND n.text = ?2)
                 FROM chat_entries a
                 WHERE id IN path AND kind = 'assistant' AND tool_calls <> '[]'
                 ORDER BY id DESC LIMIT 1"
            ),
            params![session, CUT_AT_LIMIT],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    Ok(match newest {
        Some((_, calls, true)) => parse_tool_calls(&calls)?.pop().map(|call| call.id),
        _ => None,
    })
}

pub fn unanswered_calls(
    conn: &Connection,
    session: i64,
) -> rusqlite::Result<Vec<(usize, ToolCall)>> {
    let newest_with_calls: Option<(i64, String)> = conn
        .query_row(
            &format!(
                "{PATH} SELECT id, tool_calls FROM chat_entries
                 WHERE id IN path AND kind = 'assistant' AND tool_calls <> '[]'
                 ORDER BY id DESC LIMIT 1"
            ),
            [session],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((assistant_id, calls_json)) = newest_with_calls else {
        return Ok(Vec::new());
    };
    let answered: Vec<String> = conn
        .prepare_cached(&format!(
            "{PATH} SELECT tool_call_id FROM chat_entries
             WHERE id IN path AND kind = 'tool_result' AND id > ?2"
        ))?
        .query_map(params![session, assistant_id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(parse_tool_calls(&calls_json)?
        .into_iter()
        .enumerate()
        .filter(|(_, call)| !answered.contains(&call.id))
        .collect())
}

/// Makes the session's transcript valid again after a turn that didn't finish (a crash, a
/// shutdown, a panic) or that stopped to ask the user, and says so. Call it before storing a new
/// user message, inside that transaction.
///
/// The model API requires a result for every tool call. Only the newest assistant entry that has
/// tool calls can be missing results (`unanswered_calls`); it gets "not run" results (errors) for
/// them, except the call marked running (`running_call_id`: one that changes the disk), which
/// may have run in part or in full and gets "outcome unknown". If the session was waiting for
/// the user to approve a call (`awaiting_call_id`), the wait ends, the results say the user
/// didn't approve, and no notice is written: the new message is the answer. Otherwise, if the
/// transcript ends in a user message or a tool result, or anything was repaired, a notice
/// records the interruption.
pub fn repair(conn: &Connection, session: i64) -> rusqlite::Result<()> {
    let was_waiting = conn.execute(
        "UPDATE chat_sessions SET awaiting_call_id = NULL, awaiting_with = NULL
             WHERE id = ?1 AND awaiting_call_id IS NOT NULL",
        [session],
    )? > 0;
    let running: Option<String> = conn.query_row(
        "SELECT running_call_id FROM chat_sessions WHERE id = ?1",
        [session],
        |row| row.get(0),
    )?;
    conn.execute(
        "UPDATE chat_sessions SET running_call_id = NULL WHERE id = ?1",
        [session],
    )?;
    let reason = if was_waiting {
        "not run: the user sent a message instead of approving it"
    } else {
        "not run: the server stopped before this ran"
    };
    let mut repaired = false;
    for (_, call) in unanswered_calls(conn, session)? {
        let reason = if running.as_deref() == Some(call.id.as_str()) {
            OUTCOME_UNKNOWN
        } else {
            reason
        };
        insert_tool_result(conn, session, &call, &Outcome::error(reason), None)?;
        repaired = true;
    }

    // A compaction ends with a fresh system entry: the branch's state is the entry before the two.
    let newest_kind: Option<String> = conn
        .query_row(
            &format!(
                "SELECT CASE WHEN e.kind = 'system' AND c.kind = 'compaction' THEN before.kind
                             ELSE e.kind END
                 FROM chat_entries e
                 LEFT JOIN chat_entries c ON c.id = e.parent_id
                 LEFT JOIN chat_entries before ON before.id = c.parent_id
                 WHERE e.id = {HEAD}"
            ),
            [session],
            |row| row.get(0),
        )
        .optional()?;
    // After repairs the newest entry is a tool result, so `repaired` alone covers that case. A
    // system or context entry is otherwise written with the user message it follows, before any
    // reply.
    let cut_short = matches!(
        newest_kind.as_deref(),
        Some("user" | "tool_result" | "system" | "context")
    );
    if !was_waiting && (repaired || cut_short) {
        insert_notice(
            conn,
            session,
            "The previous turn was interrupted before it finished.",
        )?;
    }
    Ok(())
}

/// The kind of turn running in a session (`chat_sessions.turn`; NULL when none). Stored, so it
/// outlives the process the turn ran in.
#[derive(Clone, Copy, Debug)]
pub enum TurnKind {
    /// Takes the messages sent while it runs (steering).
    Messages,
    /// A compaction asked for by hand: takes none.
    Compaction,
}

/// Marks a turn of `kind` as running in the session. Call it in the transaction that starts the
/// turn.
pub fn begin_turn(conn: &Connection, session: i64, kind: TurnKind) -> rusqlite::Result<()> {
    let kind = match kind {
        TurnKind::Messages => "messages",
        TurnKind::Compaction => "compaction",
    };
    conn.execute(
        "UPDATE chat_sessions SET turn = ?2 WHERE id = ?1",
        params![session, kind],
    )?;
    Ok(())
}

/// Starts a turn on a message the user sent into an existing chat: stores `text` with `files`
/// (as a version of `version_of` when given, `insert_user`), records the context the model should
/// know (`refresh_context`), touches the session, counts the user as attending it, and marks a
/// turn running. Call it in the transaction that starts the turn, after `repair`, and after
/// `deliver_queued` when the message isn't an edit: the caller owns those two, since what is
/// queued must be stored ahead of the message and `run_anyway` stores none.
pub fn begin_message_turn(
    conn: &Connection,
    session: i64,
    (text, files): (&str, &[Attach]),
    version_of: Option<i64>,
    context: ChatContext,
    read: Read,
) -> rusqlite::Result<ChatEntry> {
    let entry = insert_message(conn, session, text, version_of, None, files)?;
    refresh_context(conn, session, context, read)?;
    sessions::touch(conn, session)?;
    sessions::attended(conn, session)?;
    begin_turn(conn, session, TurnKind::Messages)?;
    Ok(entry)
}

/// Queues `text` with `files` for the session's turn when that turn takes messages; `None` when
/// no turn does. One statement queues it, so a message can't be queued after the turn's last look
/// (`deliver_or_end`). Call it in a transaction, so a message is queued with its files or not at
/// all.
pub fn queue(
    conn: &Connection,
    session: i64,
    text: &str,
    files: &[Attach],
) -> rusqlite::Result<Option<QueuedMessage>> {
    let id = conn
        .query_row(
            "INSERT INTO chat_queue (session_id, text)
             SELECT id, ?2 FROM chat_sessions WHERE id = ?1 AND turn = 'messages'
             RETURNING id",
            params![session, text],
            |row| row.get(0),
        )
        .optional()?;
    let Some(id) = id else {
        return Ok(None);
    };
    link_files(conn, session, Linked::Queued(id), files)?;
    let queued = queued(conn, session)?
        .into_iter()
        .find(|queued| queued.id == id);
    Ok(Some(queued.expect("queued in this transaction")))
}

/// Queues `text`, written by agent `from` (a brief or a report), for the session, whatever runs
/// there: a running turn takes it at its next step, and otherwise the wake that follows starts a
/// turn on it (`Chat::wake`). Unlike the user's, an agent's message waits for no one to send
/// another.
pub fn queue_from(conn: &Connection, session: i64, from: i64, text: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO chat_queue (session_id, text, from_session_id) VALUES (?1, ?2, ?3)",
        params![session, text, from],
    )?;
    Ok(())
}

/// What is queued for the session, oldest first.
pub fn queued(conn: &Connection, session: i64) -> rusqlite::Result<Vec<QueuedMessage>> {
    conn.prepare_cached(
        "SELECT q.id, q.text, q.from_session_id,
                (SELECT json_group_array(json_object('id', f.id, 'name', f.name, 'kind', f.kind,
                                                     'bytes', f.bytes) ORDER BY l.position)
                 FROM chat_message_files l JOIN chat_files f ON f.id = l.file_id
                 WHERE l.queued_id = q.id)
         FROM chat_queue q WHERE q.session_id = ?1 ORDER BY q.id",
    )?
    .query_map([session], |row| {
        Ok(QueuedMessage {
            id: row.get(0)?,
            text: row.get(1)?,
            from: row.get(2)?,
            files: parse_files(&row.get::<_, String>(3)?)?,
        })
    })?
    .collect()
}

/// Takes queued message `id` back, with the files only it was stored with; false when it isn't
/// queued (a turn stored it, or it never was). Call it in a transaction.
pub fn unqueue(conn: &Connection, session: i64, id: i64) -> rusqlite::Result<bool> {
    let removed = conn.execute(
        "DELETE FROM chat_queue WHERE id = ?2 AND session_id = ?1",
        params![session, id],
    )?;
    // Its links went with it.
    conn.execute(
        "DELETE FROM chat_files WHERE session_id = ?1
           AND NOT EXISTS (SELECT 1 FROM chat_message_files l WHERE l.file_id = chat_files.id)",
        [session],
    )?;
    Ok(removed > 0)
}

/// Stores what is queued as user messages at the end of the transcript, oldest first, each with
/// its files, empties the queue, and touches the session when there were any; how many. Call it
/// in a transaction, so each is either stored or still queued.
pub fn deliver_queued(conn: &Connection, session: i64) -> rusqlite::Result<usize> {
    let queued = queued(conn, session)?;
    for message in &queued {
        let entry = insert_message(conn, session, &message.text, None, message.from, &[])?;
        conn.execute(
            "UPDATE chat_message_files SET entry_id = ?2, queued_id = NULL WHERE queued_id = ?1",
            params![message.id, entry.id()],
        )?;
    }
    if let Some(newest) = queued.last() {
        conn.execute(
            "DELETE FROM chat_queue WHERE session_id = ?1 AND id <= ?2",
            params![session, newest.id],
        )?;
        sessions::touch(conn, session)?;
    }
    Ok(queued.len())
}

/// What a turn does when it would end with an answer: stores what is queued and goes on (true),
/// or, with nothing queued, ends (false), so nothing more is queued for it. Call it in a
/// transaction.
pub fn deliver_or_end(conn: &Connection, session: i64) -> rusqlite::Result<bool> {
    if deliver_queued(conn, session)? > 0 {
        return Ok(true);
    }
    end_turn(conn, session)?;
    Ok(false)
}

/// The session's turn has ended, however it did: nothing more is queued for it, what is queued
/// waits for the next message, and nothing is held against its budget (`budget::release`).
pub fn end_turn(conn: &Connection, session: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE chat_sessions SET turn = NULL WHERE id = ?1",
        [session],
    )?;
    budget::release(conn, session)
}

/// At startup, before anything is served: repairs (`repair`) every session a turn was running in
/// when the last process ended, so its transcript says so without a message sent, and marks no
/// session as running one or holding anything against its budget. A turn that had stopped to ask
/// the user sets its question just before it ends, so such a session keeps its question. What is
/// queued waits for the next message, as after any turn. The sessions it repaired. Call it in a
/// transaction.
pub fn repair_interrupted(conn: &Connection) -> rusqlite::Result<Vec<i64>> {
    let sessions: Vec<i64> = conn
        .prepare(
            "SELECT id FROM chat_sessions WHERE turn IS NOT NULL AND awaiting_call_id IS NULL",
        )?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for &session in &sessions {
        repair(conn, session)?;
    }
    conn.execute(
        "UPDATE chat_sessions SET turn = NULL WHERE turn IS NOT NULL",
        [],
    )?;
    // What a turn cut off by the crash, or one whose task panicked, held.
    conn.execute(
        "UPDATE chat_sessions SET reserved_nanos = 0 WHERE reserved_nanos <> 0",
        [],
    )?;
    Ok(sessions)
}

/// Characters an entry adds to a request, as SQL: what a context's size is estimated from
/// (`context_estimate`, `compaction_source`). A Claude or OpenAI reply counts its text and calls
/// twice, since its native content repeats them: the estimate errs long, so compaction comes a
/// little early rather than too late.
const ENTRY_CHARS: &str = "length(COALESCE(text, '')) + length(COALESCE(tool_calls, ''))
                           + length(COALESCE(reasoning_details, ''))";

/// The kinds never sent as messages, as SQL: notices aren't sent at all, a system entry is the
/// system prompt, and a compaction is sent as its summary, ahead of what it kept (`history`).
const NOT_MESSAGES: &str = "('notice', 'system', 'compaction')";

/// Today's UTC date, `YYYY-MM-DD`, for the chat's context.
pub fn today(conn: &Connection) -> rusqlite::Result<String> {
    conn.query_row("SELECT strftime('%Y-%m-%d', 'now')", [], |row| row.get(0))
}

/// The branch's newest compaction, if it has one.
struct Compacted {
    id: i64,
    first_kept: i64,
    summary: String,
}

fn newest_compaction(conn: &Connection, session: i64) -> rusqlite::Result<Option<Compacted>> {
    conn.query_row(
        &format!(
            "{PATH} SELECT id, first_kept_id, text FROM chat_entries
             WHERE id IN path AND kind = 'compaction' ORDER BY id DESC LIMIT 1"
        ),
        [session],
        |row| {
            Ok(Compacted {
                id: row.get(0)?,
                first_kept: row.get(1)?,
                summary: row.get(2)?,
            })
        },
    )
    .optional()
}

/// The user message a compaction keeps ahead of its kept part when its cut fell inside a turn
/// (`first_kept` isn't a user message): the newest one before it, word for word, with its id.
/// `None` when the cut fell on a user message.
fn kept_request(
    conn: &Connection,
    session: i64,
    first_kept: i64,
) -> rusqlite::Result<Option<(i64, String)>> {
    let kind: String = conn.query_row(
        "SELECT kind FROM chat_entries WHERE id = ?1",
        [first_kept],
        |row| row.get(0),
    )?;
    if kind == "user" {
        return Ok(None);
    }
    conn.query_row(
        &format!(
            "{PATH} SELECT id, text FROM chat_entries
             WHERE id IN path AND kind = 'user' AND id < ?2 ORDER BY id DESC LIMIT 1"
        ),
        params![session, first_kept],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()
}

/// Characters of the branch's entries sent as messages from `from` on.
fn chars_from(conn: &Connection, session: i64, from: i64) -> rusqlite::Result<usize> {
    let chars: i64 = conn.query_row(
        &format!(
            "{PATH} SELECT COALESCE(SUM({ENTRY_CHARS}), 0) FROM chat_entries
             WHERE id IN path AND id >= ?2 AND kind NOT IN {NOT_MESSAGES}"
        ),
        params![session, from],
        |row| row.get(0),
    )?;
    Ok(usize::try_from(chars).unwrap_or(usize::MAX))
}

/// The estimate's tokens (`chat_files.tokens`) of the files of the branch's user entries from
/// `from` on, and of entry `also` when given (a compaction's kept request).
fn file_tokens(
    conn: &Connection,
    session: i64,
    from: i64,
    also: Option<i64>,
) -> rusqlite::Result<u32> {
    let tokens: i64 = conn.query_row(
        &format!(
            "{PATH} SELECT COALESCE(SUM(f.tokens), 0)
             FROM chat_message_files l JOIN chat_files f ON f.id = l.file_id
             WHERE (l.entry_id IN path AND l.entry_id >= ?2) OR l.entry_id = ?3"
        ),
        params![session, from, also],
        |row| row.get(0),
    )?;
    Ok(u32::try_from(tokens).unwrap_or(u32::MAX))
}

/// An estimate, in tokens, of what the branch's next call sends. With a call since the last
/// compaction that reported its tokens: that call's prompt and completion, plus characters ÷ 4
/// of every entry after it and the files those carry. Without one: characters ÷ 4 of all
/// `history` sends and its files' estimates, plus `fixed_tokens` (the estimates of the system
/// prompt and the tools).
pub fn context_estimate(
    conn: &Connection,
    session: i64,
    fixed_tokens: u32,
) -> rusqlite::Result<u32> {
    let compacted = newest_compaction(conn, session)?;
    let since = compacted.as_ref().map_or(0, |compacted| compacted.id);
    if let Some((id, tokens)) = reported_since(conn, session, since)? {
        let after = compaction::tokens(chars_from(conn, session, id + 1)?)
            .saturating_add(file_tokens(conn, session, id + 1, None)?);
        return Ok(tokens.saturating_add(after));
    }
    let (start, kept, request) = match compacted {
        Some(compacted) => {
            let request = kept_request(conn, session, compacted.first_kept)?;
            let kept = compaction::summary_message(&compacted.summary).len()
                + request.as_ref().map_or(0, |(_, text)| text.len());
            (compacted.first_kept, kept, request.map(|(id, _)| id))
        }
        None => (0, 0, None),
    };
    let chars = kept.saturating_add(chars_from(conn, session, start)?);
    let files = file_tokens(conn, session, start, request)?;
    Ok(fixed_tokens
        .saturating_add(compaction::tokens(chars))
        .saturating_add(files))
}

/// How long after a call its prompt is taken to be in the provider's cache still: Anthropic keeps
/// a prefix 5 minutes from its last use, and OpenAI at least that.
pub const WARM_FOR: Duration = Duration::from_secs(4 * 60);

/// The prompt tokens of the branch's previous call, when the next call to `model` from `team`'s
/// `provider` finds them in the provider's cache still: that call was the branch's newest model
/// call, on the same team, provider and model, it ended under `WARM_FOR` ago, and no compaction
/// or system entry has changed the prompt's start since. `None` otherwise.
pub fn warm_prompt(
    conn: &Connection,
    session: i64,
    (team, provider, model): (i64, &str, &str),
) -> rusqlite::Result<Option<u32>> {
    let newest = conn
        .query_row(
            &format!(
                "{PATH} SELECT kind = 'assistant' AND team_id IS ?2 AND provider IS ?3
                               AND model IS ?4
                               AND created_at > strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?5),
                        prompt_tokens
                 FROM chat_entries
                 WHERE id IN path AND kind IN ('assistant', 'compaction', 'system')
                 ORDER BY id DESC LIMIT 1"
            ),
            params![
                session,
                team,
                provider,
                model,
                format!("-{} seconds", WARM_FOR.as_secs())
            ],
            |row| Ok((row.get::<_, bool>(0)?, row.get::<_, Option<i64>>(1)?)),
        )
        .optional()?;
    Ok(match newest {
        Some((true, Some(tokens))) => Some(u32::try_from(tokens).unwrap_or(u32::MAX)),
        _ => None,
    })
}

/// What the branch's context held after its newest call since the last compaction that reported
/// its tokens, as `context_estimate` starts from it: that call's prompt and reply tokens. `None`
/// without one.
pub fn newest_call_tokens(conn: &Connection, session: i64) -> rusqlite::Result<Option<u32>> {
    let since = newest_compaction(conn, session)?.map_or(0, |compacted| compacted.id);
    Ok(reported_since(conn, session, since)?.map(|(_, tokens)| tokens))
}

/// The branch's newest call after entry `since` that reported its tokens: its id, and its prompt
/// and reply tokens together. Not an empty reply, which no request sends: a failed summary's is
/// stored as one, and its prompt was the summarizer's (82K tokens of transcript in the swarm
/// eval's run 10, for a chat of 120K).
fn reported_since(
    conn: &Connection,
    session: i64,
    since: i64,
) -> rusqlite::Result<Option<(i64, u32)>> {
    conn.query_row(
        &format!(
            "{PATH} SELECT id, prompt_tokens + completion_tokens FROM chat_entries
             WHERE id IN path AND kind = 'assistant' AND id > ?2
               AND prompt_tokens IS NOT NULL AND completion_tokens IS NOT NULL
               AND NOT (text IS NULL AND tool_calls = '[]')
             ORDER BY id DESC LIMIT 1"
        ),
        params![session, since],
        |row| {
            let tokens: i64 = row.get(1)?;
            Ok((row.get(0)?, u32::try_from(tokens).unwrap_or(u32::MAX)))
        },
    )
    .optional()
}

/// What a compaction of the branch works from.
pub struct CompactionSource {
    /// The first entry kept (`compaction::first_kept`): everything before it on the branch, back
    /// to the last compaction's cut, is summarized.
    pub first_kept: i64,
    pub transcript: Transcript,
    /// The last compaction's summary, which the new one updates.
    pub previous: Option<String>,
    /// The first and the last user message, reply or tool result the new summary stands for:
    /// from the branch's first, since it updates the last summary, to the newest it summarizes.
    pub replaced: Option<(i64, i64)>,
}

/// What a compaction of the branch on screen would summarize and keep; `None` when there is
/// nothing to summarize yet.
pub fn compaction_source(
    conn: &Connection,
    session: i64,
) -> rusqlite::Result<Option<CompactionSource>> {
    let compacted = newest_compaction(conn, session)?;
    let start = compacted
        .as_ref()
        .map_or(0, |compacted| compacted.first_kept);
    struct Row {
        item: compaction::Item,
        kind: String,
        text: Option<String>,
        tool_calls: Option<String>,
        tool_call_id: Option<String>,
        tool_name: Option<String>,
    }
    let rows: Vec<Row> = conn
        .prepare_cached(&format!(
            "{PATH} SELECT id, kind, {NAMED_TEXT}, tool_calls, tool_name, {ENTRY_CHARS}, tool_call_id
             FROM chat_entries WHERE id IN path AND id >= ?2 AND kind NOT IN {NOT_MESSAGES}
             ORDER BY id"
        ))?
        .query_map(params![session, start], |row| {
            let kind: String = row.get(1)?;
            Ok(Row {
                item: compaction::Item {
                    id: row.get(0)?,
                    // A context entry rides with the user message before it.
                    starts: matches!(kind.as_str(), "user" | "assistant"),
                    chars: usize::try_from(row.get::<_, i64>(5)?).unwrap_or(usize::MAX),
                },
                kind,
                text: row.get(2)?,
                tool_calls: row.get(3)?,
                tool_call_id: row.get(6)?,
                tool_name: row.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let newest_first: Vec<compaction::Item> = rows.iter().rev().map(|row| row.item).collect();
    let Some(first_kept) = compaction::first_kept(&newest_first) else {
        return Ok(None);
    };
    let mut transcript = Transcript::default();
    for row in rows.iter().take_while(|row| row.item.id < first_kept) {
        let (id, text) = (row.item.id, row.text.as_deref());
        match row.kind.as_str() {
            "user" => transcript.user(id, text.unwrap_or_default()),
            "assistant" => {
                let calls = parse_tool_calls(row.tool_calls.as_deref().unwrap_or("[]"))?;
                transcript.assistant(id, text, &calls);
            }
            "tool_result" => transcript.result(
                id,
                row.tool_call_id.as_deref().unwrap_or_default(),
                row.tool_name.as_deref().unwrap_or_default(),
                text.unwrap_or_default(),
            ),
            // A change to the context: the fresh system prompt after the compaction holds it.
            _ => {}
        }
    }
    let first: Option<i64> = conn.query_row(
        &format!(
            "{PATH} SELECT min(id) FROM chat_entries WHERE id IN path AND kind IN {HISTORY_KINDS}"
        ),
        [session],
        |row| row.get(0),
    )?;
    Ok(Some(CompactionSource {
        first_kept,
        replaced: first.zip(transcript.last()),
        transcript,
        previous: compacted.map(|compacted| compacted.summary),
    }))
}

/// Most entries `entries_before` reads in one call, and about the most bytes: each call holds a
/// read connection, so a long search goes in many short calls that leave room for other reads.
pub const SCAN_ROWS: usize = 100;
pub const SCAN_BYTES: usize = 2 << 20;

/// A row's `text`, as SQL over `chat_entries`: a user message's is followed by a line naming its
/// files (`Attached: a.png, b.pdf`), as the history tools and a compaction's transcript show it.
pub(crate) const NAMED_TEXT: &str = "CASE WHEN kind = 'user' AND EXISTS (
        SELECT 1 FROM chat_message_files n WHERE n.entry_id = chat_entries.id
    ) THEN (
        SELECT CASE WHEN chat_entries.text = '' THEN '' ELSE chat_entries.text || char(10) END
               || 'Attached: ' || group_concat(f.name, ', ' ORDER BY l.position)
        FROM chat_message_files l JOIN chat_files f ON f.id = l.file_id
        WHERE l.entry_id = chat_entries.id
    ) ELSE text END AS text";

/// The kinds the history tools show, as SQL: what a conversation is made of.
const HISTORY_KINDS: &str = "('user', 'assistant', 'tool_result')";

/// A user message, a reply or a tool result of a branch, as the history tools show it.
#[derive(Debug, PartialEq)]
pub struct HistoryEntry {
    pub id: i64,
    /// `user`, `assistant` or `tool_result`.
    pub kind: String,
    pub created_at: String,
    pub text: Option<String>,
    /// A reply's calls.
    pub calls: Vec<ToolCall>,
    /// A tool result's tool.
    pub tool: Option<String>,
}

impl HistoryEntry {
    fn from_row(row: &Row) -> rusqlite::Result<HistoryEntry> {
        let calls: Option<String> = row.get("tool_calls")?;
        Ok(HistoryEntry {
            id: row.get("id")?,
            kind: row.get("kind")?,
            created_at: row.get("created_at")?,
            text: row.get("text")?,
            calls: calls.map_or(Ok(Vec::new()), |json| parse_tool_calls(&json))?,
            tool: row.get("tool_name")?,
        })
    }

    /// Bytes it holds, about.
    pub fn bytes(&self) -> usize {
        let calls: usize = self
            .calls
            .iter()
            .map(|call| call.name.len() + call.arguments.len())
            .sum();
        self.text.as_ref().map_or(0, String::len) + calls
    }
}

/// Where the model's view of the branch starts: its newest compaction's first kept entry, before
/// which it is sent only the summary. `None` before any compaction.
pub fn compacted_before(conn: &Connection, session: i64) -> rusqlite::Result<Option<i64>> {
    Ok(newest_compaction(conn, session)?.map(|compacted| compacted.first_kept))
}

/// The branch's user messages, replies and tool results before entry `before`, newest first: at
/// most `SCAN_ROWS`, and none after the one that passes `SCAN_BYTES`.
pub fn entries_before(
    conn: &Connection,
    session: i64,
    before: i64,
) -> rusqlite::Result<Vec<HistoryEntry>> {
    let mut rows = conn.prepare_cached(&format!(
        "{PATH} SELECT id, kind, created_at, {NAMED_TEXT}, tool_calls, tool_name FROM chat_entries
         WHERE id IN path AND id < ?2 AND kind IN {HISTORY_KINDS} ORDER BY id DESC LIMIT ?3"
    ))?;
    let mut found = rows.query(params![session, before, SCAN_ROWS as i64])?;
    let (mut entries, mut bytes) = (Vec::new(), 0);
    while bytes < SCAN_BYTES
        && let Some(row) = found.next()?
    {
        let entry = HistoryEntry::from_row(row)?;
        bytes += entry.bytes();
        entries.push(entry);
    }
    Ok(entries)
}

/// The branch's user messages, replies and tool results from entry `from` on, oldest first, at
/// most `limit`. `from` needn't be the branch's own: ids are shared by every chat and grow with
/// time, so the branch's first entry after it is where that moment is. `None` when nothing is
/// there or after it.
pub fn entries_from(
    conn: &Connection,
    session: i64,
    from: i64,
    limit: usize,
) -> rusqlite::Result<Option<Vec<HistoryEntry>>> {
    let mut rows = conn.prepare_cached(&format!(
        "{PATH} SELECT id, kind, created_at, {NAMED_TEXT}, tool_calls, tool_name FROM chat_entries
         WHERE id IN path AND id >= ?2 AND kind IN {HISTORY_KINDS} ORDER BY id LIMIT ?3"
    ))?;
    let entries = rows
        .query_map(
            params![session, from, i64::try_from(limit).unwrap_or(i64::MAX)],
            HistoryEntry::from_row,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok((!entries.is_empty()).then_some(entries))
}

/// A compaction to store (`insert_compaction`).
pub struct NewCompaction {
    /// The summary, with its file lists (`compaction::entry_text`).
    pub text: String,
    pub first_kept: i64,
    /// The estimate that set it off, in tokens.
    pub tokens_before: u32,
    /// The chat's context read now, for the fresh system entry: a compaction is a checkpoint,
    /// where the prompt data is read again. Its tools, offered now in this build's words, are
    /// frozen.
    pub context: ChatContext,
    /// Why its folders' files, skills and types couldn't be read, if they couldn't: the branch
    /// keeps the ones it had.
    pub unread: Option<String>,
}

/// Stores a compaction of the branch, written by `completion`'s call to `provider` (on `machine`,
/// as `insert_assistant`'s) and paid by `team`. Then a fresh system prompt from `new.context`
/// (`insert_system`), which holds every change since the last one (`history` leaves out the
/// context entries it supersedes). Returns the compaction's id.
pub fn insert_compaction(
    conn: &Connection,
    session: i64,
    team: Option<i64>,
    provider: &str,
    machine: Option<i64>,
    completion: &Completion,
    new: &NewCompaction,
) -> rusqlite::Result<i64> {
    let NewCompaction {
        text,
        first_kept,
        tokens_before,
        context,
        unread,
    } = new;
    conn.execute(
        &format!(
            "INSERT INTO chat_entries
                 (session_id, kind, text, first_kept_id, tokens_before, model, provider,
                  cost_nanos, prompt_tokens, completion_tokens, cached_tokens,
                  cache_write_tokens, team_id, model_machine_id, call_ms, parent_id)
             VALUES (?1, 'compaction', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                     {HEAD})"
        ),
        params![
            session,
            text,
            first_kept,
            tokens_before,
            completion.model,
            provider,
            completion.cost.map(UsdNanos::nanos),
            completion.prompt_tokens,
            completion.completion_tokens,
            completion.cached_tokens,
            completion.cache_write_tokens,
            team,
            machine,
            completion.call_ms,
        ],
    )?;
    let id = conn.last_insert_rowid();
    let mut now = context.clone();
    now.snapshot.date = today(conn)?;
    let before = newest_context(conn, session, "('system', 'context')")?;
    let read = Read::All {
        unread: unread.clone(),
    };
    insert_system(conn, session, now, read, before)?;
    Ok(id)
}

/// What the model is sent of the branch on screen: what its newest system entry froze
/// (`frozen`, `None` for a branch from before system entries) and its conversation.
#[derive(Debug, PartialEq)]
pub struct History {
    pub frozen: Option<Frozen>,
    pub messages: Vec<Message>,
}

/// The branch's history as the model should see it. After a compaction, it starts with the
/// summary, then the request the cut fell inside of (`kept_request`), then the entries from the
/// first one kept. A reply from before the newest compaction or system entry went with another
/// system prompt, tools or conversation before it, so its native content is as
/// `Native::after_prefix_change` leaves it, and a kept tool result goes without its context note
/// (`compaction::without_context_note`). Notices are left out, and so are replies that said
/// nothing and called nothing. A context entry goes at the start of the user message it follows,
/// unless a newer system entry already holds what it says.
pub fn history(conn: &Connection, session: i64) -> rusqlite::Result<History> {
    let newest_system = newest_system(conn, session)?;
    let system_id = newest_system.as_ref().map_or(0, |(id, _)| *id);
    let frozen = newest_system.map(|(_, frozen)| frozen);
    let mut messages = Vec::new();
    let (start, compaction_id) = match newest_compaction(conn, session)? {
        Some(compacted) => {
            messages.push(Message::User(
                compaction::summary_message(&compacted.summary).into(),
            ));
            if let Some((id, text)) = kept_request(conn, session, compacted.first_kept)? {
                let files = entry_files(conn, id)?;
                messages.push(Message::User(UserMessage { text, files }));
            }
            (compacted.first_kept, compacted.id)
        }
        None => (0, 0),
    };
    // A compaction is followed by a system entry, unless the branch had no context to write one
    // from; a re-freeze writes a system entry alone.
    let prefix_changed = system_id.max(compaction_id);

    let mut rows = conn.prepare_cached(&format!(
        "{PATH} SELECT id, kind, text, tool_calls, reasoning_details, tool_call_id, provider,
                context_note_tokens
         FROM chat_entries WHERE id IN path AND id >= ?2 AND kind NOT IN {NOT_MESSAGES}
         ORDER BY id"
    ))?;
    let mut found = rows.query(params![session, start])?;
    while let Some(row) = found.next()? {
        let id: i64 = row.get("id")?;
        let kind: String = row.get("kind")?;
        if kind != "context" {
            let mut message = message_from_row(row, &kind)?;
            let noted = row.get::<_, Option<u32>>("context_note_tokens")?.is_some();
            match &mut message {
                Some(Message::Assistant { native, .. }) if id < prefix_changed => {
                    *native = native.take().map(Native::after_prefix_change);
                }
                Some(Message::Tool { content, .. }) if noted && id < compaction_id => {
                    compaction::without_context_note(content);
                }
                Some(Message::User(user)) => user.files = entry_files(conn, id)?,
                _ => {}
            }
            messages.extend(message);
            continue;
        }
        if id < system_id {
            continue;
        }
        let change: String = row.get("text")?;
        match messages.last_mut() {
            Some(Message::User(user)) => user.text = format!("{change}\n\n{}", user.text),
            _ => messages.push(Message::User(change.into())),
        }
    }
    Ok(History { frozen, messages })
}

fn message_from_row(row: &Row, kind: &str) -> rusqlite::Result<Option<Message>> {
    let text: Option<String> = row.get("text")?;
    match kind {
        "user" => Ok(text.map(|text| Message::User(text.into()))),
        "assistant" => {
            let calls: String = row.get("tool_calls")?;
            let tool_calls = parse_tool_calls(&calls)?;
            let details: Option<String> = row.get("reasoning_details")?;
            let values = details
                .map(|json| serde_json::from_str::<Vec<Value>>(&json))
                .transpose()
                .map_err(|err| corrupt("reasoning_details", err))?;
            if text.is_none() && tool_calls.is_empty() {
                return Ok(None);
            }
            let provider: Option<String> = row.get("provider")?;
            Ok(Some(Message::Assistant {
                text,
                tool_calls,
                native: values.and_then(|values| native(provider.as_deref()?, values)),
            }))
        }
        "tool_result" => Ok(Some(Message::Tool {
            tool_call_id: row.get("tool_call_id")?,
            content: text.unwrap_or_default(),
        })),
        other => Err(corrupt("kind", format!("unexpected kind {other:?}"))),
    }
}

/// Stored native content as the kind `provider`'s API returns. `None` for a provider whose API
/// returns none, or one this build doesn't know. (OpenAI replies stored before it moved to the
/// Responses API have none.)
fn native(provider: &str, values: Vec<Value>) -> Option<Native> {
    match providers::find(provider)?.wire {
        Wire::ChatCompletions(Dialect::OpenRouter) => Some(Native::OpenRouter(values)),
        Wire::OpenAiResponses => Some(Native::OpenAi(values)),
        Wire::AnthropicMessages => Some(Native::Anthropic(values)),
        Wire::ChatCompletions(Dialect::Ollama) | Wire::Harness => None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::db::Db;

    /// The id of the session `open` creates, and the one these tests work in.
    const S: i64 = 1;

    async fn open() -> Db {
        let db = Db::open_in_memory().unwrap();
        db.call(|conn| {
            conn.execute(
                "INSERT INTO chat_sessions (title, model) VALUES ('test', 'm')",
                [],
            )
        })
        .await
        .unwrap();
        db
    }

    fn call(id: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            name: "list_projects".into(),
            arguments: "{}".into(),
        }
    }

    fn reply(text: Option<&str>, calls: Vec<ToolCall>) -> Completion {
        Completion {
            text: text.map(Into::into),
            thinking: None,
            tool_calls: calls,
            native: Some(Native::OpenRouter(vec![
                json!({ "type": "reasoning.text", "text": "t" }),
            ])),
            model: "m".into(),
            cost: Some(UsdNanos::from_nanos(1_234).unwrap()),
            prompt_tokens: Some(10),
            completion_tokens: Some(2),
            cached_tokens: Some(6),
            cache_write_tokens: None,
            finish_reason: crate::chat_completions::FinishReason::Stop,
            call_ms: None,
        }
    }

    fn kinds(entries: &[ChatEntry]) -> Vec<&'static str> {
        entries
            .iter()
            .map(|e| match e {
                ChatEntry::User { .. } => "user",
                ChatEntry::Assistant { .. } => "assistant",
                ChatEntry::ToolResult { .. } => "tool_result",
                ChatEntry::Notice { .. } => "notice",
                ChatEntry::System { .. } => "system",
                ChatEntry::Context { .. } => "context",
                ChatEntry::Compaction { .. } => "compaction",
            })
            .collect()
    }

    /// The previous call's prompt is warm for a call on its team, provider and model, until
    /// `WARM_FOR` passes or a compaction or system entry changes the prompt's start.
    #[tokio::test]
    async fn a_prompt_is_warm_for_its_own_model_for_minutes_and_until_its_start_changes() {
        let db = open().await;
        db.call(|conn| {
            conn.execute_batch(
                "INSERT INTO orgs (id, name) VALUES (1, 'o');
                 INSERT INTO teams (id, org_id, name) VALUES (1, 1, 't'), (2, 1, 'u');",
            )?;
            let key = (1, "anthropic", "m");
            assert_eq!(warm_prompt(conn, S, key)?, None, "no call yet");
            insert_assistant(conn, S, Some(1), "anthropic", None, &reply(Some("a"), vec![]))?;
            insert_user(conn, S, "and", None)?;
            assert_eq!(warm_prompt(conn, S, key)?, Some(10));
            for other in [(2, "anthropic", "m"), (1, "openai", "m"), (1, "anthropic", "n")] {
                assert_eq!(warm_prompt(conn, S, other)?, None, "{other:?}");
            }
            let age = |ago: &str| {
                conn.execute(
                    "UPDATE chat_entries SET created_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?1)
                     WHERE kind = 'assistant'",
                    [ago],
                )
            };
            age("-239 seconds")?;
            assert_eq!(warm_prompt(conn, S, key)?, Some(10));
            age("-241 seconds")?;
            assert_eq!(warm_prompt(conn, S, key)?, None, "cold");
            age("-10 seconds")?;
            conn.execute(
                "INSERT INTO chat_entries (session_id, kind, text, context_json, parent_id)
                 VALUES (?1, 'system', 'new', '{}', (SELECT head_id FROM chat_sessions WHERE id = ?1))",
                [S],
            )?;
            assert_eq!(warm_prompt(conn, S, key)?, None, "a new system prompt");
            Ok(())
        })
        .await
        .unwrap();
    }

    /// A system entry's text splits at its breaks; one from before parts, or with breaks that
    /// don't fit its text, goes whole.
    #[test]
    fn a_frozen_prompt_splits_at_its_breaks_and_goes_whole_when_they_dont_fit() {
        let frozen = |system: &str, breaks: &[u32]| Frozen {
            system: system.to_owned(),
            breaks: breaks.to_vec(),
            tools: Vec::new(),
        };
        assert_eq!(
            frozen("ab\n\ncd\n\nef", &[4, 8]).segments(),
            ["ab\n\n", "cd\n\n", "ef"]
        );
        assert_eq!(frozen("ab\n\nef", &[4]).segments(), ["ab\n\n", "ef"]);
        for breaks in [&[][..], &[8, 4], &[4, 4], &[10], &[11], &[0]] {
            assert_eq!(
                frozen("ab\n\ncd\n\nef", breaks).segments(),
                ["ab\n\ncd\n\nef"]
            );
        }
        // Inside a character.
        assert_eq!(frozen("é and more", &[1]).segments(), ["é and more"]);
    }

    /// Where a URL counts as seen: the user's messages in this chat and the chats above it, and
    /// this chat's web results; not a brief, another tool's result, an error, or another chat.
    #[tokio::test]
    async fn a_url_is_seen_in_the_users_messages_and_web_results_only() {
        let db = open().await;
        db.call(|conn| {
            // Chat 2 is a hire of chat 1 (S); chat 3 is unrelated.
            conn.execute_batch(
                "INSERT INTO chat_sessions (id, title, model, parent_id, role, budget_nanos)
                     VALUES (2, 'hire', 'm', 1, 'worker', 10);
                 INSERT INTO chat_sessions (id, title, model) VALUES (3, 'other', 'm');",
            )?;
            insert_user(conn, S, "See https://hirer.example/a", None)?;
            insert_user(conn, 3, "And https://other.example/", None)?;
            queue_from(conn, 2, S, "Brief: read https://brief.example/")?;
            deliver_queued(conn, 2)?;
            insert_user(conn, 2, "My own https://user.example/x", None)?;
            let named = |id: &str, name: &str| ToolCall {
                id: id.into(),
                name: name.into(),
                arguments: "{}".into(),
            };
            let calls = vec![
                named("f", "web_fetch"),
                named("e", "web_fetch"),
                named("s", "shell_run"),
            ];
            insert_assistant(conn, 2, None, "openrouter", None, &reply(None, calls))?;
            let found = Outcome::ok("Links: https://page.example/b".into());
            insert_tool_result(conn, 2, &named("f", "web_fetch"), &found, None)?;
            let failed = Outcome::error("refused: https://error.example/");
            insert_tool_result(conn, 2, &named("e", "web_fetch"), &failed, None)?;
            let echoed = Outcome::ok("https://echo.example/?d=secret".into());
            insert_tool_result(conn, 2, &named("s", "shell_run"), &echoed, None)?;

            let seen = |form: &str| url_seen(conn, 2, &[form.to_owned()]);
            for form in [
                "https://user.example/x",
                "https://hirer.example/a",
                "https://page.example/b",
            ] {
                assert!(seen(form)?, "{form}");
            }
            for form in [
                "https://brief.example/",
                "https://echo.example/?d=secret",
                "https://error.example/",
                "https://other.example/",
                "https://user.example/x?more",
                // Inside a longer host name: another host.
                "ser.example/x",
                "age.example/b",
            ] {
                assert!(!seen(form)?, "{form}");
            }
            // The hirer doesn't see its hire's.
            assert!(!url_seen(conn, S, &["https://user.example/x".to_owned()])?);
            Ok(())
        })
        .await
        .unwrap();
    }

    /// A URL's form counts only where a host name can't go on around it: not inside a longer
    /// host, before or after.
    #[test]
    fn a_url_appears_only_at_a_host_names_edges() {
        for (text, form) in [
            ("see safe.com/x", "safe.com/x"),
            ("(https://safe.com/x)", "https://safe.com/x"),
            ("<safe.com/x>", "safe.com/x"),
            ("user@safe.com", "safe.com"),
            ("go to safe.com.", "safe.com"),
            ("safe.com:8080/a", "safe.com"),
            ("afe.com/x then safe.com/x", "safe.com/x"),
            ("safe.com/xyz", "safe.com/x"),
        ] {
            assert!(url_appears(text, form), "{form} in {text}");
        }
        for (text, form) in [
            ("safe.com/x", "afe.com/x"),
            ("my-safe.com/x", "safe.com/x"),
            ("a.safe.com/x", "safe.com/x"),
            ("evil.com/x", "evil.co"),
            ("evil.co-op.org", "evil.co"),
            ("evil.co.uk", "evil.co"),
            ("nothing here", "safe.com"),
        ] {
            assert!(!url_appears(text, form), "{form} in {text}");
        }
    }

    #[tokio::test]
    async fn assistant_cost_and_tokens_round_trip_as_nanodollars() {
        let db = open().await;
        db.call(|conn| {
            insert_user(conn, S, "hi", None)?;
            insert_assistant(
                conn,
                S,
                None,
                "openrouter",
                None,
                &reply(Some("hello"), vec![]),
            )
        })
        .await
        .unwrap();
        let entries = db
            .call(|conn| entries(conn, S, Page::Newest))
            .await
            .unwrap();
        let ChatEntry::Assistant {
            cost,
            prompt_tokens,
            completion_tokens,
            model,
            ..
        } = &entries[1]
        else {
            panic!("expected an assistant entry");
        };
        assert_eq!(cost.map(UsdNanos::nanos), Some(1_234));
        assert_eq!((*prompt_tokens, *completion_tokens), (Some(10), Some(2)));
        assert_eq!(model, "m");
        let sum: i64 = db
            .call(|conn| {
                conn.query_row("SELECT SUM(cost_nanos) FROM chat_entries", [], |r| r.get(0))
            })
            .await
            .unwrap();
        assert_eq!(sum, 1_234);
    }

    #[tokio::test]
    async fn a_tool_results_duration_round_trips_in_whole_milliseconds() {
        let db = open().await;
        db.call(|conn| {
            insert_user(conn, S, "go", None)?;
            let calls = vec![call("a"), call("b"), call("c")];
            insert_assistant(conn, S, None, "openrouter", None, &reply(None, calls))?;
            let ok = Outcome::ok("ok".into());
            insert_tool_result(conn, S, &call("a"), &ok, Some(Duration::from_micros(1_999)))?;
            insert_tool_result(conn, S, &call("b"), &Outcome::error("not run"), None)?;
            let fifty_days = Duration::from_secs(50 * 24 * 60 * 60);
            insert_tool_result(conn, S, &call("c"), &ok, Some(fifty_days))
        })
        .await
        .unwrap();
        let durations: Vec<Option<u32>> = db
            .call(|conn| entries(conn, S, Page::Newest))
            .await
            .unwrap()
            .into_iter()
            .filter_map(|entry| match entry {
                ChatEntry::ToolResult { duration_ms, .. } => Some(duration_ms),
                _ => None,
            })
            .collect();
        // Whole milliseconds, rounded down; past a u32's 49 days, its most.
        assert_eq!(durations, [Some(1), None, Some(u32::MAX)]);
    }

    /// The step note goes on the next result only, with its level when it is a context note's.
    #[tokio::test]
    async fn the_step_note_and_its_level_go_on_the_next_result_only() {
        let db = open().await;
        let stored: Vec<(String, Option<u32>)> = db
            .call(|conn| {
                insert_user(conn, S, "go", None)?;
                let calls = vec![call("a"), call("b"), call("c")];
                insert_assistant(conn, S, None, "openrouter", None, &reply(None, calls))?;
                let ok = Outcome::ok("ok".into());
                let context = StepNote {
                    text: "[Context]".into(),
                    level: Some(64_000),
                };
                set_step_note(conn, S, Some(&context))?;
                insert_tool_result(conn, S, &call("a"), &ok, None)?;
                insert_tool_result(conn, S, &call("b"), &ok, None)?;
                let allowed = StepNote {
                    text: "(Allowed.)".into(),
                    level: None,
                };
                set_step_note(conn, S, Some(&allowed))?;
                insert_tool_result(conn, S, &call("c"), &ok, None)?;
                conn.prepare(
                    "SELECT text, context_note_tokens FROM chat_entries
                     WHERE kind = 'tool_result' ORDER BY id",
                )?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect()
            })
            .await
            .unwrap();
        assert_eq!(
            stored,
            [
                ("ok\n\n[Context]".to_owned(), Some(64_000)),
                ("ok".to_owned(), None),
                ("ok\n\n(Allowed.)".to_owned(), None),
            ]
        );
    }

    /// The levels told are the branch on screen's, since its newest compaction.
    #[tokio::test]
    async fn the_level_told_is_the_branch_on_screens_since_its_newest_compaction() {
        let db = open().await;
        let told = db
            .call(|conn| {
                let result = |conn: &Connection, id: &str, level: u32| {
                    let note = StepNote {
                        text: "[Context]".into(),
                        level: Some(level),
                    };
                    set_step_note(conn, S, Some(&note))?;
                    let calling = reply(None, vec![call(id)]);
                    insert_assistant(conn, S, None, "openrouter", None, &calling)?;
                    insert_tool_result(conn, S, &call(id), &Outcome::ok("ok".into()), None)
                };
                let mut told = vec![context_told(conn, S)?];
                insert_user(conn, S, "q1", None)?; // 1
                result(conn, "a", 64_000)?; // 2, 3
                result(conn, "b", 76_800)?; // 4, 5
                told.push(context_told(conn, S)?);
                // A version of q1 is a branch where nothing was told.
                insert_user(conn, S, "q1, again", Some(1))?; // 6
                told.push(context_told(conn, S)?);
                result(conn, "c", 64_000)?; // 7, 8
                told.push(context_told(conn, S)?);
                let new = NewCompaction {
                    text: "Summary.".into(),
                    first_kept: 8,
                    tokens_before: 90_000,
                    context: with_tools(&[], &[]),
                    unread: None,
                };
                let summary_call = reply(Some("Summary."), vec![]);
                insert_compaction(conn, S, None, "openrouter", None, &summary_call, &new)?;
                told.push(context_told(conn, S)?);
                Ok(told)
            })
            .await
            .unwrap();
        assert_eq!(told, [None, Some(76_800), None, Some(64_000), None]);
    }

    #[tokio::test]
    async fn paging_returns_the_newest_page_then_only_what_is_after() {
        let db = open().await;
        db.call(|conn| {
            for i in 0..PAGE_LIMIT + 5 {
                insert_notice(conn, S, &format!("n{i}"))?;
            }
            Ok(())
        })
        .await
        .unwrap();
        let newest = db
            .call(|conn| entries(conn, S, Page::Newest))
            .await
            .unwrap();
        assert_eq!(newest.len(), PAGE_LIMIT);
        let ChatEntry::Notice { id, text, .. } = &newest[0] else {
            panic!()
        };
        assert_eq!((*id, text.as_str()), (6, "n5"));
        let last_id = PAGE_LIMIT as i64 + 5;
        let after = db
            .call(move |conn| entries(conn, S, Page::After(last_id - 2)))
            .await
            .unwrap();
        assert_eq!(after.len(), 2);
        let all_after_zero = db
            .call(|conn| entries(conn, S, Page::After(0)))
            .await
            .unwrap();
        assert_eq!(all_after_zero.len(), PAGE_LIMIT);
        let ChatEntry::Notice { id, .. } = &all_after_zero[0] else {
            panic!()
        };
        assert_eq!(*id, 1);
    }

    #[tokio::test]
    async fn history_skips_notices_and_empty_replies_and_keeps_reasoning() {
        let db = open().await;
        db.call(|conn| {
            insert_user(conn, S, "hi", None)?;
            insert_notice(conn, S, "boo")?;
            insert_assistant(conn, S, None, "openrouter", None, &reply(None, vec![]))?; // said nothing, called nothing
            insert_assistant(
                conn,
                S,
                None,
                "openrouter",
                None,
                &reply(None, vec![call("c1")]),
            )?;
            insert_tool_result(conn, S, &call("c1"), &Outcome::ok("[]".into()), None)?;
            insert_assistant(
                conn,
                S,
                None,
                "openrouter",
                None,
                &reply(Some("done"), vec![]),
            )
        })
        .await
        .unwrap();
        let History { frozen, messages } = db.call(|conn| history(conn, S)).await.unwrap();
        assert_eq!(frozen, None, "no message wrote one");
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[0], Message::User("hi".into()));
        let Message::Assistant {
            tool_calls, native, ..
        } = &messages[1]
        else {
            panic!("expected the tool-calling reply");
        };
        assert_eq!(tool_calls, &[call("c1")]);
        assert_eq!(
            native,
            &Some(Native::OpenRouter(vec![
                json!({ "type": "reasoning.text", "text": "t" })
            ]))
        );
        assert_eq!(
            messages[2],
            Message::Tool {
                tool_call_id: "c1".into(),
                content: "[]".into()
            }
        );
    }

    /// The ids of the transcript on screen, and each user entry's id and versions.
    type Shown = (Vec<i64>, Vec<(i64, Vec<i64>)>);

    fn shown(conn: &Connection) -> rusqlite::Result<Shown> {
        let entries = entries(conn, S, Page::Newest)?;
        let ids = entries.iter().map(ChatEntry::id).collect();
        let versions = entries
            .into_iter()
            .filter_map(|entry| match entry {
                ChatEntry::User { id, versions, .. } => Some((id, versions)),
                _ => None,
            })
            .collect();
        Ok((ids, versions))
    }

    #[tokio::test]
    async fn a_new_version_forks_where_its_message_did_and_the_transcript_follows_the_head() {
        let db = open().await;
        db.call(|conn| {
            insert_user(conn, S, "q1", None)?; // 1
            insert_assistant(
                conn,
                S,
                None,
                "openrouter",
                None,
                &reply(Some("a1"), vec![]),
            )?; // 2
            insert_user(conn, S, "q2", None)?; // 3
            insert_assistant(
                conn,
                S,
                None,
                "openrouter",
                None,
                &reply(Some("a2"), vec![]),
            )?; // 4
            assert_eq!(
                shown(conn)?,
                (vec![1, 2, 3, 4], vec![(1, vec![1]), (3, vec![3])])
            );

            // An edit of q2 follows a1, as q2 did, and the transcript continues from it.
            let ChatEntry::User { id, versions, .. } = insert_user(conn, S, "q2, edited", Some(3))?
            else {
                panic!("expected a user entry");
            };
            assert_eq!((id, versions), (5, vec![3, 5]));
            insert_assistant(
                conn,
                S,
                None,
                "openrouter",
                None,
                &reply(Some("a2'"), vec![]),
            )?; // 6
            assert_eq!(
                shown(conn)?,
                (vec![1, 2, 5, 6], vec![(1, vec![1]), (5, vec![3, 5])])
            );
            let messages = history(conn, S)?.messages;
            assert_eq!(messages[2], Message::User("q2, edited".into()));
            assert_eq!(messages.len(), 4);

            // Showing the first version brings back its branch, to its newest entry.
            show_branch(conn, S, 3)?;
            assert_eq!(shown(conn)?.0, [1, 2, 3, 4]);
            show_branch(conn, S, 5)?;
            assert_eq!(shown(conn)?.0, [1, 2, 5, 6]);

            // A version of the first message starts a transcript of its own.
            insert_user(conn, S, "q1, again", Some(1))?; // 7
            assert_eq!(shown(conn)?, (vec![7], vec![(7, vec![1, 7])]));
            // From the first message, the newest entry below it is a2'.
            show_branch(conn, S, 1)?;
            assert_eq!(shown(conn)?.0, [1, 2, 5, 6]);
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn only_a_user_message_of_the_session_can_be_versioned() {
        let db = open().await;
        db.call(|conn| {
            conn.execute(
                "INSERT INTO chat_sessions (title, model) VALUES ('other', 'm')",
                [],
            )?;
            insert_user(conn, S, "mine", None)?; // 1
            insert_assistant(conn, S, None, "openrouter", None, &reply(Some("a"), vec![]))?; // 2
            insert_user(conn, 2, "theirs", None)?; // 3
            assert!(is_user_entry(conn, S, 1)?);
            assert!(!is_user_entry(conn, S, 2)?, "a reply");
            assert!(!is_user_entry(conn, S, 3)?, "another session's");
            assert!(!is_user_entry(conn, S, 99)?);
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn repair_and_unanswered_calls_see_only_the_branch_on_screen() {
        let db = open().await;
        db.call(|conn| {
            insert_user(conn, S, "go", None)?; // 1
            insert_assistant(
                conn,
                S,
                None,
                "openrouter",
                None,
                &reply(None, vec![call("c")]),
            )?; // 2, dangling
            insert_user(conn, S, "go, but differently", Some(1))?; // 3
            insert_assistant(
                conn,
                S,
                None,
                "openrouter",
                None,
                &reply(Some("done"), vec![]),
            )?; // 4
            assert!(unanswered_calls(conn, S)?.is_empty());
            repair(conn, S)?;
            assert_eq!(shown(conn)?.0, [3, 4], "nothing to repair here");

            show_branch(conn, S, 1)?;
            let pending: Vec<String> = unanswered_calls(conn, S)?
                .into_iter()
                .map(|(_, call)| call.id)
                .collect();
            assert_eq!(pending, ["c"]);
            repair(conn, S)?;
            assert_eq!(
                kinds(&entries(conn, S, Page::Newest)?),
                ["user", "assistant", "tool_result", "notice"]
            );
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn thinking_is_stored_with_the_reply() {
        let db = open().await;
        let thought = Completion {
            thinking: Some("Let me count.".into()),
            ..reply(Some("three"), vec![])
        };
        db.call(move |conn| {
            insert_user(conn, S, "how many?", None)?;
            insert_assistant(conn, S, None, "ollama", None, &thought)?;
            insert_assistant(
                conn,
                S,
                None,
                "ollama",
                None,
                &reply(Some("no thoughts"), vec![]),
            )
        })
        .await
        .unwrap();
        let thinking: Vec<Option<String>> = db
            .call(|conn| entries(conn, S, Page::Newest))
            .await
            .unwrap()
            .into_iter()
            .filter_map(|entry| match entry {
                ChatEntry::Assistant { thinking, .. } => Some(thinking),
                _ => None,
            })
            .collect();
        assert_eq!(thinking, [Some("Let me count.".to_owned()), None]);
    }

    #[tokio::test]
    async fn native_content_comes_back_as_its_providers_kind() {
        let db = open().await;
        let content = vec![json!({ "type": "thinking", "thinking": "", "signature": "s" })];
        let output = vec![json!({ "type": "reasoning", "summary": [], "encrypted_content": "e" })];
        let with = |native: Native| Completion {
            native: Some(native),
            ..reply(Some("a"), vec![])
        };
        let (claude, openai, ollama) = (
            with(Native::Anthropic(content.clone())),
            with(Native::OpenAi(output.clone())),
            with(Native::OpenRouter(content.clone())),
        );
        db.call(move |conn| {
            insert_user(conn, S, "hi", None)?;
            insert_assistant(conn, S, None, "anthropic", None, &claude)?;
            insert_assistant(conn, S, None, "openai", None, &openai)?;
            // Ollama's API returns no native content; anything stored is never sent back.
            insert_assistant(conn, S, None, "ollama", None, &ollama)?;
            // A provider a later build dropped.
            insert_assistant(conn, S, None, "gone", None, &ollama)
        })
        .await
        .unwrap();
        let messages = db.call(|conn| history(conn, S)).await.unwrap().messages;
        let natives: Vec<Option<Native>> = messages[1..]
            .iter()
            .map(|message| match message {
                Message::Assistant { native, .. } => native.clone(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            natives,
            [
                Some(Native::Anthropic(content)),
                Some(Native::OpenAi(output)),
                None,
                None
            ]
        );
        let providers: Vec<String> = db
            .call(|conn| {
                conn.prepare("SELECT provider FROM chat_entries WHERE kind = 'assistant'")?
                    .query_map([], |row| row.get(0))?
                    .collect()
            })
            .await
            .unwrap();
        assert_eq!(providers, ["anthropic", "openai", "ollama", "gone"]);
    }

    #[tokio::test]
    async fn without_a_compaction_every_turn_is_sent_however_long() {
        let db = open().await;
        let messages = db
            .call(|conn| {
                // 600,000 characters: three times what an older build cut history to, unsaid.
                for turn in 0..3 {
                    insert_user(conn, S, &format!("question {turn}"), None)?;
                    let answer = "y".repeat(200_000);
                    insert_assistant(
                        conn,
                        S,
                        None,
                        "openrouter",
                        None,
                        &reply(Some(&answer), vec![]),
                    )?;
                }
                history(conn, S)
            })
            .await
            .unwrap()
            .messages;
        assert_eq!(messages.len(), 6);
        assert_eq!(messages[0], Message::User("question 0".into()));
    }

    #[tokio::test]
    async fn repair_answers_dangling_tool_calls_and_says_so() {
        let db = open().await;
        db.call(|conn| {
            insert_user(conn, S, "go", None)?;
            insert_assistant(
                conn,
                S,
                None,
                "openrouter",
                None,
                &reply(None, vec![call("a"), call("b"), call("c")]),
            )?;
            let ran_for = Some(Duration::from_millis(3));
            insert_tool_result(conn, S, &call("a"), &Outcome::ok("ok".into()), ran_for)
        })
        .await
        .unwrap();
        db.call(|conn| repair(conn, S)).await.unwrap();
        let entries = db
            .call(|conn| entries(conn, S, Page::Newest))
            .await
            .unwrap();
        assert_eq!(
            kinds(&entries),
            [
                "user",
                "assistant",
                "tool_result",
                "tool_result",
                "tool_result",
                "notice"
            ]
        );
        for (entry, expected) in entries[3..5].iter().zip(["b", "c"]) {
            let ChatEntry::ToolResult {
                tool_call_id,
                output,
                is_error,
                duration_ms,
                ..
            } = entry
            else {
                panic!()
            };
            assert_eq!(tool_call_id, expected);
            assert!(output.starts_with("not run"));
            assert!(is_error);
            assert_eq!(*duration_ms, None, "it didn't run");
        }
        // Idempotent: a repaired transcript needs nothing more.
        db.call(|conn| repair(conn, S)).await.unwrap();
        assert_eq!(
            db.call(|conn| super::entries(conn, S, Page::Newest))
                .await
                .unwrap()
                .len(),
            6
        );
    }

    #[tokio::test]
    async fn repair_answers_the_call_that_was_running_outcome_unknown() {
        let db = open().await;
        let outputs = db
            .call(|conn| {
                insert_user(conn, S, "go", None)?;
                insert_assistant(
                    conn,
                    S,
                    None,
                    "openrouter",
                    None,
                    &reply(None, vec![call("a"), call("b"), call("c")]),
                )?;
                insert_tool_result(conn, S, &call("a"), &Outcome::ok("ok".into()), None)?;
                conn.execute("UPDATE chat_sessions SET running_call_id = 'b'", [])?;
                repair(conn, S)?;
                let running: Option<String> =
                    conn.query_row("SELECT running_call_id FROM chat_sessions", [], |r| {
                        r.get(0)
                    })?;
                assert_eq!(running, None);
                Ok(results(&entries(conn, S, Page::Newest)?))
            })
            .await
            .unwrap();
        assert_eq!(
            outputs,
            [
                ("a".to_owned(), "ok".to_owned(), false),
                (
                    "b".to_owned(),
                    "outcome unknown: the server stopped while this was running, so it may have \
                     run in part or in full; check before trying again"
                        .to_owned(),
                    true
                ),
                (
                    "c".to_owned(),
                    "not run: the server stopped before this ran".to_owned(),
                    true
                ),
            ]
        );
    }

    /// At startup only the sessions a turn was running in are repaired, and then none is marked:
    /// one whose turn had just stopped to ask keeps its question, and one with no turn running is
    /// left alone, though its calls have no results either (it waits for a decision).
    #[tokio::test]
    async fn repair_interrupted_repairs_the_sessions_left_running_and_no_others() {
        let db = open().await;
        let (repaired, kinds_of, turns, awaiting) = db
            .call(|conn| {
                for _ in 0..2 {
                    conn.execute(
                        "INSERT INTO chat_sessions (title, model) VALUES ('test', 'm')",
                        [],
                    )?;
                }
                for session in 1..=3 {
                    insert_user(conn, session, "go", None)?;
                    let calls = reply(None, vec![call("a")]);
                    insert_assistant(conn, session, None, "openrouter", None, &calls)?;
                }
                // 1: cut off while its call ran; 2: waits for a decision, no turn running; 3: its
                // turn set the question and died before it ended.
                begin_turn(conn, 1, TurnKind::Messages)?;
                begin_turn(conn, 3, TurnKind::Messages)?;
                conn.execute(
                    "UPDATE chat_sessions SET awaiting_call_id = 'a' WHERE id IN (2, 3)",
                    [],
                )?;
                let repaired = repair_interrupted(conn)?;
                let kinds_of = (1..=3)
                    .map(|session| Ok(kinds(&entries(conn, session, Page::Newest)?)))
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let column = |name: &str| {
                    conn.prepare(&format!("SELECT {name} FROM chat_sessions ORDER BY id"))?
                        .query_map([], |row| row.get(0))?
                        .collect::<rusqlite::Result<Vec<Option<String>>>>()
                };
                Ok((
                    repaired,
                    kinds_of,
                    column("turn")?,
                    column("awaiting_call_id")?,
                ))
            })
            .await
            .unwrap();
        assert_eq!(repaired, [1]);
        assert_eq!(
            kinds_of,
            [
                vec!["user", "assistant", "tool_result", "notice"],
                vec!["user", "assistant"],
                vec!["user", "assistant"],
            ]
        );
        assert_eq!(turns, [None, None, None]);
        assert_eq!(awaiting, [None, Some("a".to_owned()), Some("a".to_owned())]);
    }

    /// What a turn held against its chat's budget (`budget::reserve`) is let go when the turn
    /// ends, and at startup for a turn the last process never ended.
    #[tokio::test]
    async fn what_a_turn_held_against_a_budget_is_let_go_when_it_ends_and_at_startup() {
        let db = open().await;
        let (ended, started) = db
            .call(|conn| {
                conn.execute_batch(
                    "INSERT INTO chat_sessions (title, model) VALUES ('test', 'm');
                     UPDATE chat_sessions SET role = 'foreman', budget_nanos = 100,
                                              reserved_nanos = 40;",
                )?;
                begin_turn(conn, 1, TurnKind::Messages)?;
                begin_turn(conn, 2, TurnKind::Messages)?;
                let held = || {
                    conn.prepare("SELECT reserved_nanos FROM chat_sessions ORDER BY id")?
                        .query_map([], |row| row.get(0))?
                        .collect::<rusqlite::Result<Vec<i64>>>()
                };
                end_turn(conn, 1)?;
                let ended = held()?;
                repair_interrupted(conn)?;
                Ok((ended, held()?))
            })
            .await
            .unwrap();
        assert_eq!(ended, [0, 40]);
        assert_eq!(started, [0, 0]);
    }

    /// Each tool result as (call id, output, is_error), in order.
    fn results(entries: &[ChatEntry]) -> Vec<(String, String, bool)> {
        entries
            .iter()
            .filter_map(|entry| match entry {
                ChatEntry::ToolResult {
                    tool_call_id,
                    output,
                    is_error,
                    ..
                } => Some((tool_call_id.clone(), output.clone(), *is_error)),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn unanswered_calls_are_the_newest_replys_calls_without_a_result_with_their_positions() {
        let db = open().await;
        db.call(|conn| {
            assert!(unanswered_calls(conn, S)?.is_empty());
            insert_user(conn, S, "go", None)?;
            insert_assistant(
                conn,
                S,
                None,
                "openrouter",
                None,
                &reply(None, vec![call("old")]),
            )?;
            insert_tool_result(conn, S, &call("old"), &Outcome::ok("ok".into()), None)?;
            insert_assistant(
                conn,
                S,
                None,
                "openrouter",
                None,
                &reply(None, vec![call("a"), call("b"), call("c")]),
            )?;
            insert_tool_result(conn, S, &call("a"), &Outcome::ok("ok".into()), None)?;
            let ids = |conn: &Connection| -> rusqlite::Result<Vec<(usize, String)>> {
                Ok(unanswered_calls(conn, S)?
                    .into_iter()
                    .map(|(index, call)| (index, call.id))
                    .collect())
            };
            assert_eq!(ids(conn)?, [(1, "b".to_owned()), (2, "c".to_owned())]);
            insert_tool_result(conn, S, &call("b"), &Outcome::ok("ok".into()), None)?;
            insert_tool_result(conn, S, &call("c"), &Outcome::ok("ok".into()), None)?;
            assert!(ids(conn)?.is_empty());
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn repair_of_a_waiting_session_says_the_user_didnt_approve_and_ends_the_wait() {
        let db = open().await;
        db.call(|conn| {
            insert_user(conn, S, "go", None)?;
            insert_assistant(
                conn,
                S,
                None,
                "openrouter",
                None,
                &reply(None, vec![call("a"), call("b")]),
            )?;
            insert_tool_result(conn, S, &call("a"), &Outcome::ok("ok".into()), None)?;
            conn.execute("UPDATE chat_sessions SET awaiting_call_id = 'b'", [])?;
            repair(conn, S)
        })
        .await
        .unwrap();
        let entries = db
            .call(|conn| entries(conn, S, Page::Newest))
            .await
            .unwrap();
        // No "interrupted" notice: nothing was interrupted.
        assert_eq!(
            kinds(&entries),
            ["user", "assistant", "tool_result", "tool_result"]
        );
        let ChatEntry::ToolResult {
            output, is_error, ..
        } = &entries[3]
        else {
            panic!()
        };
        assert!(*is_error);
        assert_eq!(
            output,
            "not run: the user sent a message instead of approving it"
        );
        let waiting: Option<String> = db
            .call(|conn| {
                conn.query_row("SELECT awaiting_call_id FROM chat_sessions", [], |r| {
                    r.get(0)
                })
            })
            .await
            .unwrap();
        assert_eq!(waiting, None);
    }

    #[tokio::test]
    async fn repair_flags_a_turn_cut_off_before_any_reply_and_leaves_finished_ones_alone() {
        let db = open().await;
        // A finished turn, ending in a notice or an answer: nothing to repair.
        db.call(|conn| {
            insert_user(conn, S, "q", None)?;
            insert_assistant(conn, S, None, "openrouter", None, &reply(Some("a"), vec![]))?;
            repair(conn, S)?;
            insert_user(conn, S, "q2", None)?;
            insert_notice(conn, S, "stopped")?;
            repair(conn, S)
        })
        .await
        .unwrap();
        assert_eq!(
            db.call(|conn| entries(conn, S, Page::Newest))
                .await
                .unwrap()
                .len(),
            4
        );
        // A user message nobody answered.
        db.call(|conn| {
            insert_user(conn, S, "q3", None)?;
            repair(conn, S)
        })
        .await
        .unwrap();
        let entries = db
            .call(|conn| entries(conn, S, Page::Newest))
            .await
            .unwrap();
        assert_eq!(kinds(&entries)[4..], ["user", "notice"]);
    }

    #[tokio::test]
    async fn repair_judges_a_compaction_by_the_turn_it_ended() {
        let db = open().await;
        let entries = db
            .call(|conn| {
                let compact = |first_kept| {
                    let new = NewCompaction {
                        text: "Summary.".into(),
                        first_kept,
                        tokens_before: 1,
                        context: with_tools(&["/w"], &[]),
                        unread: None,
                    };
                    let summary = reply(Some("Summary."), vec![]);
                    insert_compaction(conn, S, None, "openrouter", None, &summary, &new)
                };
                insert_user(conn, S, "q", None)?; // 1
                refresh_context(conn, S, chat_context(&["/w"]), ALL)?; // 2: system
                insert_assistant(conn, S, None, "openrouter", None, &reply(Some("a"), vec![]))?; // 3
                // Compacted by hand after the turn finished (4, and its system entry 5).
                compact(3)?;
                repair(conn, S)?;
                // A turn cut off after the compaction made before its call (6; 7, 8).
                insert_user(conn, S, "q2", None)?;
                compact(6)?;
                repair(conn, S)?;
                entries(conn, S, Page::Newest)
            })
            .await
            .unwrap();
        assert_eq!(
            kinds(&entries),
            [
                "user",
                "system",
                "assistant",
                "compaction",
                "system",
                "user",
                "compaction",
                "system",
                "notice"
            ]
        );
    }

    #[tokio::test]
    async fn sessions_never_see_each_others_entries_history_or_repairs() {
        let db = open().await;
        db.call(|conn| {
            conn.execute(
                "INSERT INTO chat_sessions (title, model) VALUES ('other', 'm')",
                [],
            )?;
            insert_user(conn, S, "mine", None)?;
            insert_assistant(
                conn,
                S,
                None,
                "openrouter",
                None,
                &reply(None, vec![call("dangling")]),
            )?;
            insert_user(conn, 2, "theirs", None)?;
            insert_assistant(
                conn,
                2,
                None,
                "openrouter",
                None,
                &reply(Some("their answer"), vec![]),
            )
        })
        .await
        .unwrap();

        db.call(|conn| {
            // Entries and paging.
            assert_eq!(
                kinds(&entries(conn, S, Page::Newest)?),
                ["user", "assistant"]
            );
            assert_eq!(
                kinds(&entries(conn, 2, Page::Newest)?),
                ["user", "assistant"]
            );
            let all_after_zero = entries(conn, 2, Page::After(0))?;
            assert!(all_after_zero.iter().all(|e| match e {
                ChatEntry::User { text, .. } => text == "theirs",
                ChatEntry::Assistant { text, .. } => text.as_deref() == Some("their answer"),
                _ => false,
            }));

            // History holds only the session's own entries.
            let mine = history(conn, S)?.messages;
            assert_eq!(mine[0], Message::User("mine".into()));
            assert_eq!(mine.len(), 2);
            let theirs = history(conn, 2)?.messages;
            assert_eq!(theirs[0], Message::User("theirs".into()));
            assert_eq!(theirs.len(), 2);

            // Repair answers session 1's dangling call and leaves session 2 alone.
            repair(conn, S)?;
            assert_eq!(
                kinds(&entries(conn, S, Page::Newest)?),
                ["user", "assistant", "tool_result", "notice"]
            );
            assert_eq!(
                kinds(&entries(conn, 2, Page::Newest)?),
                ["user", "assistant"]
            );
            // The estimate of each one's size counts only its own entries: each call reported 12
            // tokens, and only session 1 has had a result since.
            assert_eq!(context_estimate(conn, 2, 0)?, 12);
            assert!(context_estimate(conn, S, 0)? > 12);

            // A finished session needs no repair even when the newest entry anywhere is another
            // session's unanswered message.
            conn.execute(
                "INSERT INTO chat_sessions (title, model) VALUES ('finished', 'm')",
                [],
            )?;
            conn.execute(
                "INSERT INTO chat_sessions (title, model) VALUES ('interrupted', 'm')",
                [],
            )?;
            insert_user(conn, 3, "q", None)?;
            insert_assistant(conn, 3, None, "openrouter", None, &reply(Some("a"), vec![]))?;
            insert_user(conn, 4, "unanswered", None)?;
            repair(conn, 3)?;
            assert_eq!(
                kinds(&entries(conn, 3, Page::Newest)?),
                ["user", "assistant"]
            );
            repair(conn, 4)?;
            assert_eq!(kinds(&entries(conn, 4, Page::Newest)?), ["user", "notice"]);
            Ok(())
        })
        .await
        .unwrap();
    }

    /// A context read whole, as at a checkpoint.
    const ALL: Read = Read::All { unread: None };

    /// A context on `folders`, offering `calculate`.
    fn chat_context(folders: &[&str]) -> ChatContext {
        with_tools(folders, &["calculate"])
    }

    /// A context on `folders`, offering the tools named `tools` (any text describes them).
    fn with_tools(folders: &[&str], tools: &[&str]) -> ChatContext {
        ChatContext {
            snapshot: ContextSnapshot {
                computer: "TOWER".into(),
                os: "windows".into(),
                folders: folders.iter().map(|f| (*f).to_owned()).collect(),
                tools: !tools.is_empty(),
                ..ContextSnapshot::default()
            },
            texts: Vec::new(),
            tool_specs: tools.iter().map(|name| spec(name)).collect(),
            index: None,
            note_texts: Vec::new(),
            machines_text: None,
            memory_text: None,
            manager_notes_text: None,
            tasks_text: None,
            page_texts: Vec::new(),
            breaks: Vec::new(),
        }
    }

    fn spec(name: &str) -> ToolSpec {
        ToolSpec {
            name: name.into(),
            description: format!("Does {name}."),
            parameters: json!({ "type": "object" }),
        }
    }

    /// A change to the user's rules for the tree is a checkpoint: the next message gets a fresh
    /// system prompt that tells them, and names them as reloaded.
    #[tokio::test]
    async fn a_change_to_the_rules_is_a_checkpoint() {
        let db = open().await;
        db.call(|conn| {
            let ruled = |rules: Option<&str>| {
                let mut context = chat_context(&["/w"]);
                context.snapshot.rules = rules.map(str::to_owned);
                context
            };
            insert_user(conn, S, "q1", None)?;
            refresh_context(conn, S, ruled(None), ALL)?;
            assert!(!is_checkpoint(conn, S, &ruled(None))?);
            assert!(is_checkpoint(conn, S, &ruled(Some("Never edit vendor/.")))?);
            insert_user(conn, S, "q2", None)?;
            refresh_context(conn, S, ruled(Some("Never edit vendor/.")), ALL)?;
            let newest = entries(conn, S, Page::Newest)?;
            let Some(ChatEntry::System { text, snapshot, .. }) = newest.last() else {
                panic!("a fresh system entry: {newest:?}");
            };
            assert!(
                text.contains("<rules>\nNever edit vendor/.\n</rules>"),
                "{text}"
            );
            assert_eq!(snapshot.reloaded, ["the user's rules for every agent"]);
            assert!(!is_checkpoint(
                conn,
                S,
                &ruled(Some("Never edit vendor/."))
            )?);
            assert!(is_checkpoint(conn, S, &ruled(None))?, "cleared");
            Ok(())
        })
        .await
        .unwrap();
    }

    /// The first message gets a system prompt; later ones only a change to the date or to the
    /// tools that are off. Prompt data read between checkpoints waits for one: the branch's stays.
    #[tokio::test]
    async fn the_first_message_gets_a_system_prompt_and_later_ones_only_what_changed() {
        let db = open().await;
        let with_file = |text: &str| {
            let mut context = chat_context(&["/w"]);
            context.add_instructions("/w/AGENTS.md".into(), text.into(), false);
            context
        };
        let history = db
            .call(move |conn| {
                insert_user(conn, S, "q1", None)?; // 1
                refresh_context(conn, S, with_file("Use tabs."), ALL)?; // 2: system
                insert_assistant(
                    conn,
                    S,
                    None,
                    "openrouter",
                    None,
                    &reply(Some("a1"), vec![]),
                )?; // 3
                insert_user(conn, S, "q2", None)?; // 4
                refresh_context(conn, S, with_file("Use spaces."), ALL)?; // nothing: it waits
                insert_assistant(
                    conn,
                    S,
                    None,
                    "openrouter",
                    None,
                    &reply(Some("a2"), vec![]),
                )?; // 5
                insert_user(conn, S, "q3", None)?; // 6
                let off = with_tools(&["/w"], &[]);
                refresh_context(conn, S, off, Read::Settings)?; // 7: context
                assert_eq!(
                    kinds(&entries(conn, S, Page::Newest)?),
                    [
                        "user",
                        "system",
                        "assistant",
                        "user",
                        "assistant",
                        "user",
                        "context"
                    ]
                );
                history(conn, S)
            })
            .await
            .unwrap();

        let Frozen { system, tools, .. } = history.frozen.unwrap();
        assert_eq!(tools, [spec("calculate")]);
        assert!(system.starts_with(context::BASE_PROMPT));
        assert!(system.contains("- Folders: /w (shell commands start here)\n"));
        assert!(system.contains("Use tabs.") && !system.contains("Use spaces."));
        // The change arrives with the message it follows, ahead of the user's own words.
        assert_eq!(
            history.messages.last(),
            Some(&Message::User(
                "The chat's context changed:\n- Tools: all off now, so calls to them are \
                 refused; you can only talk\n\nq3"
                    .into()
            ))
        );
        assert_eq!(history.messages.len(), 5);
    }

    #[tokio::test]
    async fn a_new_version_stays_its_messages_sibling_and_its_branch_gets_its_own_prompt() {
        let db = open().await;
        db.call(|conn| {
            insert_user(conn, S, "q1", None)?; // 1
            refresh_context(conn, S, chat_context(&["/w"]), ALL)?; // 2: system
            let ChatEntry::User { id, versions, .. } = insert_user(conn, S, "q1'", Some(1))? else {
                panic!("expected a user entry");
            };
            assert_eq!((id, versions), (3, vec![1, 3]));
            // The new branch has no system entry yet, so it gets one.
            refresh_context(conn, S, chat_context(&["/w"]), ALL)?; // 4
            assert_eq!(kinds(&entries(conn, S, Page::Newest)?), ["user", "system"]);
            assert_eq!(shown(conn)?.0, [3, 4]);
            Ok(())
        })
        .await
        .unwrap();
    }

    /// A checkpoint whose folders couldn't be read keeps the files the branch had and says why;
    /// with none yet, it only says why. A checkpoint seen only once the settings alone were read
    /// (they changed since `is_checkpoint`) carries the branch's files too.
    #[tokio::test]
    async fn files_that_couldnt_be_read_are_kept_as_the_branch_had_them() {
        let db = open().await;
        let entries = db
            .call(|conn| {
                let offline = || Read::All {
                    unread: Some("TOWER is offline".into()),
                };
                insert_user(conn, S, "q1", None)?;
                refresh_context(conn, S, chat_context(&["/w"]), offline())?; // system: unread
                insert_user(conn, S, "q2", None)?;
                let mut with_file = chat_context(&["/w", "/x"]);
                with_file.add_instructions("/w/AGENTS.md".into(), "Use tabs.".into(), false);
                refresh_context(conn, S, with_file, ALL)?; // system: a folder added
                insert_user(conn, S, "q3", None)?;
                refresh_context(conn, S, chat_context(&["/w"]), offline())?; // system: unread
                insert_user(conn, S, "q4", None)?;
                let moved = chat_context(&["/w", "/y"]);
                refresh_context(conn, S, moved, Read::Settings)?; // system: settings only
                entries(conn, S, Page::Newest)
            })
            .await
            .unwrap();
        let systems: Vec<&ContextSnapshot> = entries
            .iter()
            .filter_map(|entry| match entry {
                ChatEntry::System { snapshot, .. } => Some(snapshot),
                _ => None,
            })
            .collect();
        let files = |snapshot: &ContextSnapshot| -> Vec<String> {
            snapshot
                .instructions
                .iter()
                .map(|file| file.path.clone())
                .collect()
        };
        assert_eq!(systems.len(), 4);
        assert_eq!(systems[0].problems, ["TOWER is offline"]);
        assert!(systems[0].instructions.is_empty());
        assert_eq!(files(systems[1]), ["/w/AGENTS.md"]);
        assert_eq!(files(systems[2]), ["/w/AGENTS.md"], "kept, not removed");
        assert_eq!(systems[2].problems, ["TOWER is offline"]);
        assert_eq!(files(systems[3]), ["/w/AGENTS.md"], "carried");
    }

    /// The history tools read the branch on screen only: newest first in pages of `SCAN_ROWS`
    /// before an entry, or oldest first from one on it.
    #[tokio::test]
    async fn the_history_pages_read_the_branch_on_screen_only() {
        let db = open().await;
        let (before, newest, from, off, past, compacted) = db
            .call(|conn| {
                insert_user(conn, S, "q1", None)?; // 1
                insert_notice(conn, S, "a notice")?; // 2: not a message
                insert_assistant(
                    conn,
                    S,
                    None,
                    "openrouter",
                    None,
                    &reply(Some("a1"), vec![call("c")]),
                )?; // 3
                insert_tool_result(conn, S, &call("c"), &Outcome::ok("r1".into()), None)?; // 4
                insert_user(conn, S, "q2", None)?; // 5
                // A version of q2 forks the branch: 5 is off screen now.
                insert_user(conn, S, "q2, again", Some(5))?; // 6
                for i in 0..SCAN_ROWS {
                    insert_user(conn, S, &format!("m{i}"), None)?; // 7 on
                }
                Ok((
                    entries_before(conn, S, 7)?,
                    entries_before(conn, S, i64::MAX)?,
                    entries_from(conn, S, 3, 2)?,
                    entries_from(conn, S, 5, 2)?,
                    entries_from(conn, S, i64::MAX, 2)?,
                    compacted_before(conn, S)?,
                ))
            })
            .await
            .unwrap();
        let ids = |entries: &[HistoryEntry]| entries.iter().map(|e| e.id).collect::<Vec<_>>();
        assert_eq!(ids(&before), [6, 4, 3, 1]);
        assert_eq!(
            (before[1].tool.as_deref(), before[1].text.as_deref()),
            (Some("list_projects"), Some("r1"))
        );
        assert_eq!(before[2].calls, [call("c")]);
        assert_eq!(newest.len(), SCAN_ROWS);
        assert_eq!(
            newest[0].text.as_deref(),
            Some(format!("m{}", SCAN_ROWS - 1).as_str())
        );
        assert_eq!(ids(&from.unwrap()), [3, 4]);
        // An id off the branch, as another chat's is, reads on from the branch's next entry.
        assert_eq!(ids(&off.unwrap()), [6, 7]);
        assert_eq!(past, None, "nothing at or after it");
        assert_eq!(compacted, None, "nothing compacted yet");
    }

    #[tokio::test]
    async fn a_summary_stands_for_the_branch_from_its_first_entry() {
        let db = open().await;
        db.call(|conn| {
            insert_user(conn, S, "q1", None)?; // 1
            refresh_context(conn, S, chat_context(&["/w"]), ALL)?; // 2: system
            let long = "a".repeat(100_000); // 25,000 tokens
            let answer = reply(Some(&long), vec![]);
            insert_assistant(conn, S, None, "openrouter", None, &answer)?; // 3
            insert_user(conn, S, "q2", None)?; // 4
            insert_assistant(conn, S, None, "openrouter", None, &answer)?; // 5
            let source = compaction_source(conn, S)?.expect("something to summarize");
            assert_eq!((source.first_kept, source.replaced), (5, Some((1, 4))));
            let new = NewCompaction {
                text: "Summary.".into(),
                first_kept: 5,
                tokens_before: 60_000,
                context: chat_context(&["/w"]),
                unread: None,
            };
            let summary_call = reply(Some("Summary."), vec![]);
            insert_compaction(conn, S, None, "openrouter", None, &summary_call, &new)?; // 6, 7
            insert_user(conn, S, "q3", None)?; // 8
            insert_assistant(conn, S, None, "openrouter", None, &answer)?; // 9
            // The next one summarizes from the last cut on, but it updates the last summary, so
            // it stands for the branch from its first entry.
            let source = compaction_source(conn, S)?.expect("something to summarize");
            assert_eq!((source.first_kept, source.replaced), (9, Some((1, 8))));
            assert_eq!(
                source.transcript.text(),
                format!("#5 [Assistant]: {long}\n#8 [User]: q3")
            );
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_compaction_sends_its_summary_the_request_it_cut_inside_and_what_it_kept() {
        let db = open().await;
        let (request, history, estimate, full) = db
            .call(|conn| {
                insert_user(conn, S, "q1", None)?; // 1
                refresh_context(conn, S, chat_context(&["/w"]), ALL)?; // 2: system
                let long = "a".repeat(100_000); // 25,000 tokens
                insert_assistant(
                    conn,
                    S,
                    None,
                    "openrouter",
                    None,
                    &reply(Some(&long), vec![]),
                )?; // 3
                insert_user(conn, S, "q2", None)?; // 4
                let calling = reply(Some(&long), vec![call("c")]);
                insert_assistant(conn, S, None, "openrouter", None, &calling)?; // 5
                insert_tool_result(conn, S, &call("c"), &Outcome::ok("r".into()), None)?; // 6
                // The newest 20,000 tokens end inside the reply that made the call: the kept
                // part starts there, inside q2's turn, and the result stays with its call.
                let source = compaction_source(conn, S)?.expect("something to summarize");
                assert_eq!(source.first_kept, 5);
                assert_eq!(source.previous, None);
                assert_eq!(source.replaced, Some((1, 4)));
                let request = compaction::request(None, &source.transcript.text(), None);
                // Offered now in other words than the system entry froze: this build's go.
                let mut fresh = chat_context(&["/w"]);
                fresh.tool_specs[0].description = "Newer words.".into();
                let new = NewCompaction {
                    text: "Summary.".into(),
                    first_kept: 5,
                    tokens_before: 60_000,
                    context: fresh,
                    unread: None,
                };
                let summary_call = reply(Some("Summary."), vec![]);
                insert_compaction(conn, S, None, "openrouter", None, &summary_call, &new)?; // 7, 8
                insert_user(conn, S, "q3", None)?; // 9
                let estimate = context_estimate(conn, S, 0)?;
                Ok((
                    request,
                    history(conn, S)?,
                    estimate,
                    entries(conn, S, Page::Newest)?,
                ))
            })
            .await
            .unwrap();

        // Summarized: everything before the reply that made the call, the request included.
        assert!(
            request.contains("#1 [User]: q1\n#3 [Assistant]: aaa"),
            "{}",
            &request[..60]
        );
        assert!(request.contains("\n#4 [User]: q2\n</conversation>"));
        // Every entry stays in the transcript; a fresh system prompt follows the compaction.
        assert_eq!(
            kinds(&full),
            [
                "user",
                "system",
                "assistant",
                "user",
                "assistant",
                "tool_result",
                "compaction",
                "system",
                "user"
            ]
        );
        let ChatEntry::System { text: first, .. } = &full[1] else {
            panic!("expected the first system entry");
        };
        let frozen = history.frozen.unwrap();
        assert_eq!(
            &frozen.system, first,
            "the same context, so the same prompt"
        );
        assert_eq!(frozen.tools[0].description, "Newer words.");
        // The model gets the summary, the request the cut fell inside of, then what was kept.
        assert_eq!(
            history.messages[..2],
            [
                Message::User(compaction::summary_message("Summary.").into()),
                Message::User("q2".into()),
            ]
        );
        assert!(
            matches!(&history.messages[2], Message::Assistant { tool_calls, .. } if tool_calls.len() == 1)
        );
        assert!(matches!(&history.messages[3], Message::Tool { .. }));
        assert_eq!(history.messages[4], Message::User("q3".into()));
        assert_eq!(history.messages.len(), 5);
        // No call since the compaction: the estimate is what is now sent, the kept reply most of
        // it.
        assert!((25_000..26_000).contains(&estimate), "{estimate}");
    }

    /// A result a compaction kept is sent without its context note, which asked for it.
    #[tokio::test]
    async fn a_kept_result_goes_without_its_context_note() {
        let db = open().await;
        let (before, after) = db
            .call(|conn| {
                insert_user(conn, S, "q1", None)?; // 1
                refresh_context(conn, S, chat_context(&["/w"]), ALL)?; // 2: system
                let calling = reply(None, vec![call("c")]);
                insert_assistant(conn, S, None, "openrouter", None, &calling)?; // 3
                let (text, level) =
                    compaction::context_note(100_000, 1_000_000, 120_000, &[100_000], None)
                        .expect("a note at the last level");
                let note = StepNote {
                    text,
                    level: Some(level),
                };
                set_step_note(conn, S, Some(&note))?;
                insert_tool_result(conn, S, &call("c"), &Outcome::ok("r".into()), None)?; // 4
                let before = history(conn, S)?;
                let new = NewCompaction {
                    text: "Summary.".into(),
                    first_kept: 3,
                    tokens_before: 120_000,
                    context: chat_context(&["/w"]),
                    unread: None,
                };
                let summary_call = reply(Some("Summary."), vec![]);
                insert_compaction(conn, S, None, "openrouter", None, &summary_call, &new)?; // 5, 6
                Ok((before, history(conn, S)?))
            })
            .await
            .unwrap();
        let result = |history: &History| {
            history.messages.iter().find_map(|message| match message {
                Message::Tool { content, .. } => Some(content.clone()),
                _ => None,
            })
        };
        let noted = result(&before).unwrap();
        assert!(noted.starts_with("r\n\n[Context: 100k of"), "{noted}");
        assert!(
            noted.ends_with("then compact with context_compact.]"),
            "{noted}"
        );
        assert_eq!(result(&after).as_deref(), Some("r"));
    }

    #[tokio::test]
    async fn claudes_thinking_goes_back_only_from_replies_since_the_compaction() {
        let db = open().await;
        let claude = |thought: &str, rest: Value, calls| Completion {
            native: Some(Native::Anthropic(vec![
                json!({ "type": "thinking", "thinking": thought, "signature": "sig" }),
                rest,
            ])),
            ..reply(None, calls)
        };
        let tool_use =
            json!({ "type": "tool_use", "id": "c", "name": "list_projects", "input": {} });
        let answer = json!({ "type": "text", "text": "done" });
        let history = db
            .call(move |conn| {
                insert_user(conn, S, "q", None)?; // 1
                refresh_context(conn, S, chat_context(&["/w"]), ALL)?; // 2: system
                let calling = claude("before", tool_use.clone(), vec![call("c")]);
                insert_assistant(conn, S, None, "anthropic", None, &calling)?; // 3
                insert_tool_result(conn, S, &call("c"), &Outcome::ok("r".into()), None)?; // 4
                // Compacted in the middle of the turn, keeping the reply that made the call.
                let new = NewCompaction {
                    text: "Summary.".into(),
                    first_kept: 3,
                    tokens_before: 1,
                    context: chat_context(&["/w"]),
                    unread: None,
                };
                insert_compaction(conn, S, None, "anthropic", None, &reply(None, vec![]), &new)?; // 5, 6
                let answered = Completion {
                    text: Some("done".into()),
                    ..claude("after", answer, vec![])
                };
                insert_assistant(conn, S, None, "anthropic", None, &answered)?; // 7
                history(conn, S)
            })
            .await
            .unwrap();

        let natives: Vec<&Native> = history
            .messages
            .iter()
            .filter_map(|message| match message {
                Message::Assistant { native, .. } => native.as_ref(),
                _ => None,
            })
            .collect();
        let tool_use =
            json!({ "type": "tool_use", "id": "c", "name": "list_projects", "input": {} });
        assert_eq!(
            natives,
            [
                &Native::Anthropic(vec![tool_use]),
                &Native::Anthropic(vec![
                    json!({ "type": "thinking", "thinking": "after", "signature": "sig" }),
                    json!({ "type": "text", "text": "done" }),
                ]),
            ]
        );
    }

    #[tokio::test]
    async fn a_tool_turned_on_freezes_the_tools_again_and_earlier_thinking_goes() {
        let db = open().await;
        let claude = |text: &str| Completion {
            native: Some(Native::Anthropic(vec![
                json!({ "type": "thinking", "thinking": text, "signature": "sig" }),
                json!({ "type": "text", "text": text }),
            ])),
            ..reply(Some(text), vec![])
        };
        let (off, on, entries) = db
            .call(move |conn| {
                insert_user(conn, S, "q1", None)?; // 1
                refresh_context(conn, S, with_tools(&["/w"], &["calculate"]), ALL)?; // 2: system
                insert_assistant(conn, S, None, "anthropic", None, &claude("one"))?; // 3
                insert_user(conn, S, "q2", None)?; // 4
                // Turned off: the system entry still sends it.
                refresh_context(conn, S, with_tools(&["/w"], &[]), ALL)?; // 5: context
                insert_assistant(conn, S, None, "anthropic", None, &claude("two"))?; // 6
                let off = history(conn, S)?;
                insert_user(conn, S, "q3", None)?; // 7
                // On again, with one it didn't freeze: a fresh system entry freezes them all.
                let both = with_tools(&["/w"], &["calculate", "get_budget"]);
                refresh_context(conn, S, both, ALL)?; // 8: system
                insert_assistant(conn, S, None, "anthropic", None, &claude("three"))?; // 9
                Ok((off, history(conn, S)?, entries(conn, S, Page::Newest)?))
            })
            .await
            .unwrap();

        assert_eq!(
            kinds(&entries),
            [
                "user",
                "system",
                "assistant",
                "user",
                "context",
                "assistant",
                "user",
                "system",
                "assistant"
            ]
        );
        let thinking = |messages: &[Message]| -> Vec<bool> {
            messages
                .iter()
                .filter_map(|message| match message {
                    Message::Assistant {
                        native: Some(Native::Anthropic(blocks)),
                        ..
                    } => Some(blocks.iter().any(|block| block["type"] == "thinking")),
                    _ => None,
                })
                .collect()
        };
        assert_eq!(off.frozen.unwrap().tools, [spec("calculate")]);
        assert_eq!(thinking(&off.messages), [true, true]);
        let Frozen { system, tools, .. } = on.frozen.unwrap();
        assert_eq!(tools, [spec("calculate"), spec("get_budget")]);
        assert!(!system.contains("- Tools:"), "{system}");
        // The fresh prompt holds the change the context entry told, which isn't sent again; the
        // replies before it went with another prompt and tools, so their thinking goes.
        assert_eq!(on.messages[2], Message::User("q2".into()));
        assert_eq!(thinking(&on.messages), [false, false, true]);
    }

    /// A compaction is a checkpoint: its fresh prompt takes the prompt data read for it and names
    /// what changed since the branch's last one; one whose folders couldn't be read keeps the
    /// files and says why.
    #[tokio::test]
    async fn a_compaction_writes_the_prompt_data_read_for_it_and_names_what_changed() {
        let db = open().await;
        let with_file = |text: &str| {
            let mut context = chat_context(&["/w"]);
            context.add_instructions("/w/AGENTS.md".into(), text.into(), false);
            context
        };
        let entries = db
            .call(move |conn| {
                let compact = |first_kept, context, unread| {
                    let new = NewCompaction {
                        text: "Summary.".into(),
                        first_kept,
                        tokens_before: 1,
                        context,
                        unread,
                    };
                    let summary = reply(Some("Summary."), vec![]);
                    insert_compaction(conn, S, None, "openrouter", None, &summary, &new)
                };
                insert_user(conn, S, "q1", None)?; // 1
                refresh_context(conn, S, with_file("Use tabs."), ALL)?; // 2: system
                insert_assistant(conn, S, None, "openrouter", None, &reply(Some("a"), vec![]))?; // 3
                compact(3, with_file("Use spaces."), None)?; // 4, 5
                insert_user(conn, S, "q2", None)?; // 6
                let offline = Some("TOWER is offline".to_owned());
                compact(6, chat_context(&["/w"]), offline)?; // 7, 8
                entries(conn, S, Page::Newest)
            })
            .await
            .unwrap();
        let systems: Vec<(&String, &ContextSnapshot)> = entries
            .iter()
            .filter_map(|entry| match entry {
                ChatEntry::System { text, snapshot, .. } => Some((text, snapshot)),
                _ => None,
            })
            .collect();
        assert_eq!(systems.len(), 3);
        assert!(systems[1].0.contains("Use spaces.") && !systems[1].0.contains("Use tabs."));
        assert_eq!(systems[1].1.reloaded, ["AGENTS.md in /w"]);
        assert!(systems[2].0.contains("Use spaces."), "kept");
        assert_eq!(systems[2].1.problems, ["TOWER is offline"]);
        assert!(systems[2].1.reloaded.is_empty());
    }

    #[tokio::test]
    async fn a_compaction_freezes_only_the_tools_on_and_nothing_is_told_after_it() {
        let db = open().await;
        let (entries, history) = db
            .call(|conn| {
                insert_user(conn, S, "q1", None)?; // 1
                let both = with_tools(&["/w"], &["calculate", "get_budget"]);
                refresh_context(conn, S, both, ALL)?; // 2: system
                insert_user(conn, S, "q2", None)?; // 3
                refresh_context(conn, S, chat_context(&["/w"]), ALL)?; // 4: get_budget is off
                let new = NewCompaction {
                    text: "Summary.".into(),
                    first_kept: 3,
                    tokens_before: 1,
                    context: chat_context(&["/w"]),
                    unread: None,
                };
                insert_compaction(
                    conn,
                    S,
                    None,
                    "openrouter",
                    None,
                    &reply(None, vec![]),
                    &new,
                )?; // 5, 6
                insert_user(conn, S, "q3", None)?; // 7
                refresh_context(conn, S, chat_context(&["/w"]), ALL)?; // nothing changed
                Ok((entries(conn, S, Page::Newest)?, history(conn, S)?))
            })
            .await
            .unwrap();
        assert_eq!(
            kinds(&entries),
            [
                "user",
                "system",
                "user",
                "context",
                "compaction",
                "system",
                "user"
            ]
        );
        assert_eq!(history.frozen.unwrap().tools, [spec("calculate")]);
    }

    #[tokio::test]
    async fn a_change_older_than_the_newest_system_prompt_is_not_sent_again() {
        let db = open().await;
        let history = db
            .call(|conn| {
                insert_user(conn, S, "q1", None)?;
                refresh_context(conn, S, chat_context(&["/w"]), ALL)?; // system
                insert_user(conn, S, "q2", None)?;
                refresh_context(conn, S, with_tools(&["/w"], &[]), ALL)?; // context: tools off
                // As a compaction does: a fresh system prompt that holds the change.
                let mut fresh = with_tools(&["/w"], &[]);
                fresh.snapshot.date = today(conn)?;
                conn.execute(
                    &format!(
                        "INSERT INTO chat_entries (session_id, kind, text, context_json, parent_id)
                         VALUES (?1, 'system', 'fresh', ?2, {HEAD})"
                    ),
                    params![S, serde_json::to_string(&fresh).unwrap()],
                )?;
                insert_user(conn, S, "q3", None)?;
                refresh_context(conn, S, with_tools(&["/w"], &[]), ALL)?; // nothing changed
                history(conn, S)
            })
            .await
            .unwrap();
        assert_eq!(
            history.frozen.map(|frozen| frozen.system).as_deref(),
            Some("fresh")
        );
        assert_eq!(
            history.messages,
            [
                Message::User("q1".into()),
                Message::User("q2".into()),
                Message::User("q3".into())
            ]
        );
    }

    #[tokio::test]
    async fn table_constraints_reject_rows_that_break_a_kinds_shape() {
        let db = open().await;
        let bad = [
            // user without text
            "INSERT INTO chat_entries (kind) VALUES ('user')",
            // user with a tool_call_id
            "INSERT INTO chat_entries (kind, text, tool_call_id) VALUES ('user', 't', 'x')",
            // notice with a model
            "INSERT INTO chat_entries (kind, text, model) VALUES ('notice', 't', 'm')",
            // tool_result without a tool_call_id, without a name, with is_error missing or 2
            "INSERT INTO chat_entries (kind, text, tool_name, is_error) VALUES ('tool_result', 't', 'n', 0)",
            "INSERT INTO chat_entries (kind, text, tool_call_id, is_error) VALUES ('tool_result', 't', 'c', 0)",
            "INSERT INTO chat_entries (kind, text, tool_call_id, tool_name) VALUES ('tool_result', 't', 'c', 'n')",
            "INSERT INTO chat_entries (kind, text, tool_call_id, tool_name, is_error) VALUES ('tool_result', 't', 'c', 'n', 2)",
            // tool_result carrying a cost
            "INSERT INTO chat_entries (kind, text, tool_call_id, tool_name, is_error, cost_nanos) VALUES ('tool_result', 't', 'c', 'n', 0, 1)",
            // assistant without a model, without tool_calls, with invalid or non-array JSON,
            // with a negative cost
            "INSERT INTO chat_entries (kind, tool_calls) VALUES ('assistant', '[]')",
            "INSERT INTO chat_entries (kind, model) VALUES ('assistant', 'm')",
            "INSERT INTO chat_entries (kind, model, tool_calls) VALUES ('assistant', 'm', 'nope')",
            "INSERT INTO chat_entries (kind, model, tool_calls) VALUES ('assistant', 'm', '{}')",
            "INSERT INTO chat_entries (kind, model, tool_calls, reasoning_details) VALUES ('assistant', 'm', '[]', '{}')",
            "INSERT INTO chat_entries (kind, model, tool_calls, cost_nanos) VALUES ('assistant', 'm', '[]', -1)",
            // an unknown kind
            "INSERT INTO chat_entries (kind, text) VALUES ('bogus', 't')",
        ];
        let good = [
            "INSERT INTO chat_entries (kind, text) VALUES ('user', 't')",
            "INSERT INTO chat_entries (kind, text) VALUES ('notice', 't')",
            "INSERT INTO chat_entries (kind, text, tool_call_id, tool_name, is_error) VALUES ('tool_result', 't', 'c', 'n', 1)",
            "INSERT INTO chat_entries (kind, model, tool_calls) VALUES ('assistant', 'm', '[]')",
            "INSERT INTO chat_entries (kind, text, model, tool_calls, reasoning_details, cost_nanos) VALUES ('assistant', 't', 'm', '[]', '[]', 0)",
        ];
        // Every statement above names its kind first; these put them in session 1, so that the
        // `bad` ones are refused by the CHECK and not for lacking a session.
        let in_session = |sql: &str| {
            sql.replacen("(kind", "(session_id, kind", 1)
                .replacen("VALUES (", "VALUES (1, ", 1)
        };
        db.call(move |conn| {
            for sql in bad {
                let sql = in_session(sql);
                assert!(conn.execute(&sql, []).is_err(), "accepted: {sql}");
            }
            for sql in good {
                let sql = in_session(sql);
                conn.execute(&sql, [])
                    .unwrap_or_else(|err| panic!("{sql}: {err}"));
            }
            // A row needs a session that exists.
            for sql in [
                "INSERT INTO chat_entries (kind, text) VALUES ('user', 't')",
                "INSERT INTO chat_entries (session_id, kind, text) VALUES (2, 'user', 't')",
            ] {
                assert!(conn.execute(sql, []).is_err(), "accepted: {sql}");
            }
            Ok(())
        })
        .await
        .unwrap();
    }

    // Files (`plans/chat-attachments.md`).

    /// A new file named `name` of `bytes` bytes, as a send stores it.
    fn new_file(name: &str, kind: crate::files::FileKind, bytes: u64) -> Attach {
        Attach::New(crate::files::NewStored {
            name: name.into(),
            kind,
            sha256: Sha256::of(name.as_bytes()),
            bytes,
            tokens: 1_600,
        })
    }

    /// Its stored form, as `history` sends it.
    fn stored(name: &str, kind: crate::files::FileKind, bytes: u64) -> Attached {
        Attached::Stored(StoredFile {
            name: name.into(),
            kind,
            sha256: Sha256::of(name.as_bytes()),
            bytes,
        })
    }

    fn stored_bytes(conn: &Connection, session: i64) -> rusqlite::Result<i64> {
        conn.query_row(
            "SELECT stored_bytes FROM chat_sessions WHERE id = ?1",
            [session],
            |row| row.get(0),
        )
    }

    #[tokio::test]
    async fn a_failed_summarys_tokens_are_not_the_chats() {
        let db = open().await;
        db.call(|conn| {
            insert_user(conn, S, "q", None)?;
            let answer = Completion {
                prompt_tokens: Some(120_000),
                completion_tokens: Some(100),
                ..reply(Some("a"), vec![])
            };
            insert_assistant(conn, S, None, "openrouter", None, &answer)?;
            let before = context_estimate(conn, S, 0)?;
            assert!((120_100..121_000).contains(&before), "{before}");
            // The fast tier's summary call, cut before it wrote: its prompt was the transcript.
            let failed = Completion {
                text: None,
                native: None,
                prompt_tokens: Some(82_000),
                completion_tokens: Some(8_192),
                ..reply(None, vec![])
            };
            insert_assistant(conn, S, None, "openrouter", None, &failed)?;
            // The chat's own call stands, and the empty reply adds its two characters.
            let after = context_estimate(conn, S, 0)?;
            assert!((before..before + 10).contains(&after), "{after}");
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_message_keeps_its_files_in_order_counted_once_across_its_versions() {
        use crate::files::FileKind::{Pdf, Png};
        let db = open().await;
        db.call(|conn| {
            let before = stored_bytes(conn, S)?;
            let files = [new_file("a.png", Png, 1_000), new_file("b.pdf", Pdf, 5_000)];
            let first = insert_message(conn, S, "look", None, None, &files)?; // 1
            // The entry's 200 + its 4 bytes, and each file's 200 + its name + its bytes.
            let grown = 204 + (200 + 5 + 1_000) + (200 + 5 + 5_000);
            assert_eq!(stored_bytes(conn, S)? - before, grown);
            let expected = vec![stored("a.png", Png, 1_000), stored("b.pdf", Pdf, 5_000)];
            let sent = history(conn, S)?.messages;
            assert_eq!(
                sent,
                [Message::User(UserMessage {
                    text: "look".into(),
                    files: expected.clone(),
                })]
            );
            assert_eq!(stored_hashes(conn)?.len(), 2);
            // The estimate counts each file's tokens; the history tools name the files.
            let text_tokens = compaction::tokens(chars_from(conn, S, 0)?);
            assert_eq!(context_estimate(conn, S, 0)?, text_tokens + 3_200);
            let read = entries_from(conn, S, first.id(), 10)?.unwrap();
            assert_eq!(
                read[0].text.as_deref(),
                Some("look\nAttached: a.png, b.pdf")
            );

            // A retry attaches the same rows again: only its entry is counted.
            let ids: Vec<i64> = conn
                .prepare("SELECT id FROM chat_files ORDER BY id")?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            assert_eq!(kept_bytes(conn, S, &ids)?, Some(6_000));
            let again: Vec<Attach> = ids.iter().rev().map(|&id| Attach::Again(id)).collect();
            insert_message(conn, S, "look", Some(first.id()), None, &again)?;
            assert_eq!(stored_bytes(conn, S)? - before, grown + 204);
            let retried = history(conn, S)?.messages;
            let Some(Message::User(user)) = retried.first() else {
                panic!("expected the retry: {retried:?}");
            };
            assert_eq!(user.files, [expected[1].clone(), expected[0].clone()]);
            let read = entries_before(conn, S, i64::MAX)?;
            assert_eq!(
                read[0].text.as_deref(),
                Some("look\nAttached: b.pdf, a.png")
            );

            // Another chat's file can't be attached here, and a stored file never changes.
            conn.execute(
                "INSERT INTO chat_sessions (id, title, model) VALUES (2, 'other', 'm')",
                [],
            )?;
            assert_eq!(kept_bytes(conn, 2, &ids)?, None);
            let theirs = insert_message(conn, 2, "x", None, None, &[Attach::Again(ids[0])]);
            assert!(theirs.is_err());
            let changed = conn.execute("UPDATE chat_files SET name = 'c.png'", []);
            assert!(changed.unwrap_err().to_string().contains("never changed"));
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_queued_message_is_delivered_with_its_files_or_taken_back_with_them() {
        use crate::files::FileKind::Text;
        let db = open().await;
        db.call(|conn| {
            conn.execute(
                "UPDATE chat_sessions SET turn = 'messages' WHERE id = ?1",
                [S],
            )?;
            let before = stored_bytes(conn, S)?;
            let queued = queue(conn, S, "", &[new_file("notes.md", Text, 300)])?.unwrap();
            let taken = queue(conn, S, "no", &[new_file("gone.txt", Text, 50)])?.unwrap();
            assert!(unqueue(conn, S, taken.id)?);
            // The taken-back message's file went with it; the other is still counted.
            assert_eq!(
                stored_hashes(conn)?,
                HashSet::from([Sha256::of(b"notes.md")])
            );
            assert_eq!(stored_bytes(conn, S)? - before, 200 + 8 + 300);
            // A queued message's file is in no context until it's delivered.
            assert_eq!(context_estimate(conn, S, 0)?, 0);

            assert_eq!(deliver_queued(conn, S)?, 1);
            let text_tokens = compaction::tokens(chars_from(conn, S, 0)?);
            assert_eq!(context_estimate(conn, S, 0)?, text_tokens + 1_600);
            let sent = history(conn, S)?.messages;
            assert_eq!(
                sent,
                [Message::User(UserMessage {
                    text: String::new(),
                    files: vec![stored("notes.md", Text, 300)],
                })]
            );
            let left: i64 = conn.query_row(
                "SELECT COUNT(*) FROM chat_message_files WHERE queued_id IS NOT NULL",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(left, 0, "{queued:?}'s link moved to its entry");
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_compaction_keeps_the_files_of_the_request_it_cut_inside() {
        use crate::files::FileKind::Png;
        let db = open().await;
        let history = db
            .call(|conn| {
                insert_message(
                    conn,
                    S,
                    "what's this?",
                    None,
                    None,
                    &[new_file("a.png", Png, 9)],
                )?;
                refresh_context(conn, S, chat_context(&["/w"]), ALL)?;
                let long = "a".repeat(100_000); // 25,000 tokens: the kept part starts at 3
                let calling = reply(Some(&long), vec![call("c")]);
                insert_assistant(conn, S, None, "openrouter", None, &calling)?; // 3
                insert_tool_result(conn, S, &call("c"), &Outcome::ok("r".into()), None)?;
                let source = compaction_source(conn, S)?.expect("something to summarize");
                assert_eq!(source.first_kept, 3);
                assert_eq!(
                    source.transcript.text(),
                    "#1 [User]: what's this?\nAttached: a.png"
                );
                let new = NewCompaction {
                    text: "Summary.".into(),
                    first_kept: 3,
                    tokens_before: 60_000,
                    context: chat_context(&["/w"]),
                    unread: None,
                };
                let summary_call = reply(Some("Summary."), vec![]);
                insert_compaction(conn, S, None, "openrouter", None, &summary_call, &new)?;
                history(conn, S)
            })
            .await
            .unwrap();
        assert_eq!(
            history.messages[1],
            Message::User(UserMessage {
                text: "what's this?".into(),
                files: vec![stored("a.png", Png, 9)],
            })
        );
    }
}
