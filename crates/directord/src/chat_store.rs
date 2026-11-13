//! The Director's persisted transcript: one SQLite table, `chat_entries`, one row per entry.
//! This module owns the schema's meaning (see migration 2 in `db.rs`), what the model is shown
//! of it, and how an interrupted turn is repaired.

use std::error::Error;

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Serialize;
use serde_json::Value;
use ts_rs::TS;

use crate::chat_completions::{Completion, Message, Native, ToolCall};
use crate::money::UsdNanos;
use crate::providers::{self, Dialect, Wire};
use crate::tools::Outcome;

/// Most entries one `GET /api/chat` returns.
pub const PAGE_LIMIT: usize = 500;
/// How many characters of history the model is sent, at most (the current turn aside).
pub const HISTORY_CHAR_BUDGET: usize = 200_000;

/// One transcript entry, as the API shows it. Ids ascend in the order entries happened.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChatEntry {
    User {
        id: i64,
        text: String,
        /// UTC, RFC 3339 with milliseconds, like every timestamp in the API.
        created_at: String,
    },
    /// One model reply: text, tool calls, or both. Both empty when the model said nothing; the
    /// entry then exists only to record what the call cost.
    Assistant {
        id: i64,
        text: Option<String>,
        tool_calls: Vec<ToolCall>,
        /// The model that answered, as the endpoint reported it.
        model: String,
        /// The call's total cost, a BYOK provider's charge included. `None` when the endpoint
        /// didn't report it.
        cost: Option<UsdNanos>,
        prompt_tokens: Option<u32>,
        completion_tokens: Option<u32>,
        created_at: String,
    },
    /// The result of one tool call, matched to it by `tool_call_id`.
    ToolResult {
        id: i64,
        tool_call_id: String,
        tool_name: String,
        output: String,
        is_error: bool,
        created_at: String,
    },
    /// Written by the daemon, never shown to the model: errors, stops, limits, interruptions.
    Notice {
        id: i64,
        text: String,
        created_at: String,
    },
}

/// The columns `entry_from_row` reads. `reasoning_details` is deliberately absent: the UI
/// doesn't need it.
const ENTRY_COLUMNS: &str = "id, kind, text, tool_calls, tool_call_id, tool_name, is_error, \
                             model, cost_nanos, prompt_tokens, completion_tokens, created_at";

fn entry_from_row(row: &Row) -> rusqlite::Result<ChatEntry> {
    let id: i64 = row.get("id")?;
    let created_at: String = row.get("created_at")?;
    let kind: String = row.get("kind")?;
    // The table's CHECK constraints guarantee the columns each kind needs are not NULL.
    match kind.as_str() {
        "user" => Ok(ChatEntry::User {
            id,
            text: row.get("text")?,
            created_at,
        }),
        "assistant" => {
            let tool_calls: String = row.get("tool_calls")?;
            let cost: Option<i64> = row.get("cost_nanos")?;
            Ok(ChatEntry::Assistant {
                id,
                text: row.get("text")?,
                tool_calls: parse_tool_calls(&tool_calls)?,
                model: row.get("model")?,
                cost: cost
                    .map(|nanos| {
                        UsdNanos::from_nanos(nanos).map_err(|err| corrupt("cost_nanos", err))
                    })
                    .transpose()?,
                prompt_tokens: row.get("prompt_tokens")?,
                completion_tokens: row.get("completion_tokens")?,
                created_at,
            })
        }
        "tool_result" => Ok(ChatEntry::ToolResult {
            id,
            tool_call_id: row.get("tool_call_id")?,
            tool_name: row.get("tool_name")?,
            output: row.get("text")?,
            is_error: row.get("is_error")?,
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

/// A stored value that can't be what this build wrote: a bug or a hand-edited database.
fn corrupt(column: &str, why: impl Into<Box<dyn Error + Send + Sync>>) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        0,
        rusqlite::types::Type::Text,
        format!("chat_entries.{column}: {}", why.into()).into(),
    )
}

fn parse_tool_calls(json: &str) -> rusqlite::Result<Vec<ToolCall>> {
    serde_json::from_str(json).map_err(|err| corrupt("tool_calls", err))
}

// Every function below works on one session's entries: `session` is a `chat_sessions.id` that
// the caller has already checked belongs to the signed-in user.

pub fn insert_user(conn: &Connection, session: i64, text: &str) -> rusqlite::Result<ChatEntry> {
    conn.query_row(
        &format!(
            "INSERT INTO chat_entries (session_id, kind, text) VALUES (?1, 'user', ?2)
             RETURNING {ENTRY_COLUMNS}"
        ),
        params![session, text],
        entry_from_row,
    )
}

pub fn insert_notice(conn: &Connection, session: i64, text: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO chat_entries (session_id, kind, text) VALUES (?1, 'notice', ?2)",
        params![session, text],
    )?;
    Ok(())
}

/// Stores a reply from `provider` (a `providers` id). Its native content goes in
/// `reasoning_details`, a name from when OpenRouter's was the only kind; `history` reads it back
/// as the provider's kind.
pub fn insert_assistant(
    conn: &Connection,
    session: i64,
    provider: &str,
    completion: &Completion,
) -> rusqlite::Result<()> {
    let tool_calls = serde_json::to_string(&completion.tool_calls)
        .expect("tool calls are plain strings and always serialize");
    let native = completion.native.as_ref().map(|native| {
        let (Native::OpenRouter(values) | Native::Anthropic(values)) = native;
        serde_json::to_string(values).expect("JSON values always serialize")
    });
    conn.execute(
        "INSERT INTO chat_entries
             (session_id, kind, text, tool_calls, reasoning_details, model, cost_nanos,
              prompt_tokens, completion_tokens, cached_tokens, cache_write_tokens, provider)
         VALUES (?1, 'assistant', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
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
        ],
    )?;
    Ok(())
}

/// The names of the tool calls in a stored `chat_entries.tool_calls` value, in order.
pub fn tool_names(tool_calls_json: &str) -> rusqlite::Result<Vec<String>> {
    Ok(parse_tool_calls(tool_calls_json)?
        .into_iter()
        .map(|call| call.name)
        .collect())
}

pub fn insert_tool_result(
    conn: &Connection,
    session: i64,
    call: &ToolCall,
    outcome: &Outcome,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO chat_entries (session_id, kind, text, tool_call_id, tool_name, is_error)
         VALUES (?1, 'tool_result', ?2, ?3, ?4, ?5)",
        params![
            session,
            outcome.output,
            call.id,
            call.name,
            outcome.is_error
        ],
    )?;
    Ok(())
}

/// Entries with `id > after`, oldest first, at most `PAGE_LIMIT`. Without `after`, the newest
/// `PAGE_LIMIT`, still oldest first.
pub fn entries(
    conn: &Connection,
    session: i64,
    after: Option<i64>,
) -> rusqlite::Result<Vec<ChatEntry>> {
    let limit = PAGE_LIMIT as i64;
    match after {
        Some(after) => conn
            .prepare_cached(&format!(
                "SELECT {ENTRY_COLUMNS} FROM chat_entries
                 WHERE session_id = ?1 AND id > ?2 ORDER BY id LIMIT ?3"
            ))?
            .query_map(params![session, after, limit], entry_from_row)?
            .collect(),
        None => conn
            .prepare_cached(&format!(
                "SELECT * FROM (SELECT {ENTRY_COLUMNS} FROM chat_entries
                                WHERE session_id = ?1 ORDER BY id DESC LIMIT ?2)
                 ORDER BY id"
            ))?
            .query_map(params![session, limit], entry_from_row)?
            .collect(),
    }
}

/// The tool calls of the session's newest assistant entry that has any, and that have no result
/// yet, oldest first, each with its position in that reply. Each turn answers its calls before
/// the next starts, so no older entry can be missing results.
pub fn unanswered_calls(
    conn: &Connection,
    session: i64,
) -> rusqlite::Result<Vec<(usize, ToolCall)>> {
    let newest_with_calls: Option<(i64, String)> = conn
        .query_row(
            "SELECT id, tool_calls FROM chat_entries
             WHERE session_id = ?1 AND kind = 'assistant' AND tool_calls <> '[]'
             ORDER BY id DESC LIMIT 1",
            [session],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((assistant_id, calls_json)) = newest_with_calls else {
        return Ok(Vec::new());
    };
    let answered: Vec<String> = conn
        .prepare_cached(
            "SELECT tool_call_id FROM chat_entries
             WHERE session_id = ?1 AND kind = 'tool_result' AND id > ?2",
        )?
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
/// them. If the session was waiting for the user to approve a call (`awaiting_call_id`), the wait
/// ends, the results say the user didn't approve, and no notice is written: the new message is
/// the answer. Otherwise, if the transcript ends in a user message or a tool result, or anything
/// was repaired, a notice records the interruption.
pub fn repair(conn: &Connection, session: i64) -> rusqlite::Result<()> {
    let was_waiting = conn.execute(
        "UPDATE chat_sessions SET awaiting_call_id = NULL
             WHERE id = ?1 AND awaiting_call_id IS NOT NULL",
        [session],
    )? > 0;
    let reason = if was_waiting {
        "not run: the user sent a message instead of approving it"
    } else {
        "not run: the Director stopped before this ran"
    };
    let mut repaired = false;
    for (_, call) in unanswered_calls(conn, session)? {
        insert_tool_result(conn, session, &call, &Outcome::error(reason))?;
        repaired = true;
    }

    let newest_kind: Option<String> = conn
        .query_row(
            "SELECT kind FROM chat_entries WHERE session_id = ?1 ORDER BY id DESC LIMIT 1",
            [session],
            |row| row.get(0),
        )
        .optional()?;
    // After repairs the newest entry is a tool result, so `repaired` alone covers that case.
    let cut_short = matches!(newest_kind.as_deref(), Some("user" | "tool_result"));
    if !was_waiting && (repaired || cut_short) {
        insert_notice(
            conn,
            session,
            "The previous turn was interrupted before it finished.",
        )?;
    }
    Ok(())
}

/// What the window chooser needs to know about one entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowItem {
    pub id: i64,
    pub is_user: bool,
    /// Characters this entry adds to the request.
    pub chars: usize,
}

/// The id of the first entry the model is sent, given the entries newest first (notices
/// excluded: they are never sent). `None` when there is no user entry.
///
/// The window starts at a user entry, so it never separates an assistant message's tool calls
/// from their results (a turn is a user entry followed by its replies and results). It reaches
/// back as far as `budget` allows, but always includes the newest user entry's turn, however
/// big.
pub fn window_start<E>(
    newest_first: impl Iterator<Item = Result<WindowItem, E>>,
    budget: usize,
) -> Result<Option<i64>, E> {
    let mut total = 0usize;
    let mut start = None;
    for item in newest_first {
        let item = item?;
        total = total.saturating_add(item.chars);
        if item.is_user {
            if start.is_some() && total > budget {
                break;
            }
            start = Some(item.id);
        }
    }
    Ok(start)
}

/// Characters an entry adds to the request, as SQL. What the history window is measured in. A
/// Claude reply counts its text and calls twice, since its native content repeats them: the
/// window errs short.
const ENTRY_CHARS: &str = "length(COALESCE(text, '')) + length(COALESCE(tool_calls, ''))
                           + length(COALESCE(reasoning_details, ''))";

/// Today's UTC date, `YYYY-MM-DD`, for the system prompt.
pub fn today(conn: &Connection) -> rusqlite::Result<String> {
    conn.query_row("SELECT strftime('%Y-%m-%d', 'now')", [], |row| row.get(0))
}

/// The id of the first entry of the session's history window (see `window_start`).
fn window_start_id(
    conn: &Connection,
    session: i64,
    budget: usize,
) -> rusqlite::Result<Option<i64>> {
    let mut sizes = conn.prepare_cached(&format!(
        "SELECT id, kind = 'user', {ENTRY_CHARS}
         FROM chat_entries WHERE session_id = ?1 AND kind <> 'notice' ORDER BY id DESC"
    ))?;
    let items = sizes.query_map([session], |row| {
        Ok(WindowItem {
            id: row.get(0)?,
            is_user: row.get(1)?,
            chars: usize::try_from(row.get::<_, i64>(2)?).unwrap_or(usize::MAX),
        })
    })?;
    window_start(items, budget)
}

/// Characters in the session's history window: what the next model call sends of the
/// conversation, in the unit `budget` is measured in.
pub fn window_chars(conn: &Connection, session: i64, budget: usize) -> rusqlite::Result<usize> {
    let Some(start) = window_start_id(conn, session, budget)? else {
        return Ok(0);
    };
    let chars: i64 = conn.query_row(
        &format!(
            "SELECT COALESCE(SUM({ENTRY_CHARS}), 0) FROM chat_entries
             WHERE session_id = ?1 AND id >= ?2 AND kind <> 'notice'"
        ),
        params![session, start],
        |row| row.get(0),
    )?;
    Ok(usize::try_from(chars).unwrap_or(usize::MAX))
}

/// The session's conversation as the model should see it, and today's UTC date for the system
/// prompt. Notices are left out, and so are replies that said nothing and called nothing.
pub fn history(
    conn: &Connection,
    session: i64,
    budget: usize,
) -> rusqlite::Result<(String, Vec<Message>)> {
    let date = today(conn)?;
    let Some(start) = window_start_id(conn, session, budget)? else {
        return Ok((date, Vec::new()));
    };

    let mut rows = conn.prepare_cached(
        "SELECT kind, text, tool_calls, reasoning_details, tool_call_id, provider
         FROM chat_entries WHERE session_id = ?1 AND id >= ?2 AND kind <> 'notice' ORDER BY id",
    )?;
    let mut messages = Vec::new();
    for message in rows.query_map(params![session, start], message_from_row)? {
        messages.extend(message?);
    }
    Ok((date, messages))
}

fn message_from_row(row: &Row) -> rusqlite::Result<Option<Message>> {
    let kind: String = row.get("kind")?;
    let text: Option<String> = row.get("text")?;
    match kind.as_str() {
        "user" => Ok(text.map(Message::User)),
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
/// returns none, or one this build doesn't know.
fn native(provider: &str, values: Vec<Value>) -> Option<Native> {
    match providers::find(provider)?.wire {
        Wire::ChatCompletions(Dialect::OpenRouter) => Some(Native::OpenRouter(values)),
        Wire::AnthropicMessages => Some(Native::Anthropic(values)),
        Wire::ChatCompletions(Dialect::OpenAi | Dialect::Ollama) => None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::db::Db;

    fn item(id: i64, is_user: bool, chars: usize) -> WindowItem {
        WindowItem { id, is_user, chars }
    }

    /// `items` oldest first, as a transcript reads.
    fn start(items: &[WindowItem], budget: usize) -> Option<i64> {
        let newest_first = items.iter().rev().map(|i| Ok::<_, ()>(*i));
        window_start(newest_first, budget).unwrap()
    }

    #[test]
    fn window_of_nothing_and_of_one_entry() {
        assert_eq!(start(&[], 100), None);
        assert_eq!(start(&[item(7, true, 5)], 100), Some(7));
        // Even a single entry bigger than the budget is sent: it is the current turn.
        assert_eq!(start(&[item(7, true, 500)], 100), Some(7));
        // No user entry at all (not reachable through the API) has no start.
        assert_eq!(start(&[item(1, false, 5)], 100), None);
    }

    #[test]
    fn window_reaches_back_whole_turns_while_the_budget_lasts() {
        let turns = [
            item(1, true, 10),
            item(2, false, 10),
            item(3, true, 10),
            item(4, false, 10),
            item(5, true, 10),
            item(6, false, 10),
        ];
        assert_eq!(start(&turns, 1_000), Some(1));
        assert_eq!(start(&turns, 60), Some(1));
        assert_eq!(start(&turns, 59), Some(3));
        assert_eq!(start(&turns, 40), Some(3));
        assert_eq!(start(&turns, 39), Some(5));
        assert_eq!(start(&turns, 0), Some(5));
    }

    #[test]
    fn window_never_starts_inside_a_tool_call_group() {
        // user, assistant(calls), result, result, assistant(answer), user, assistant.
        let turns = [
            item(1, true, 10),
            item(2, false, 10),
            item(3, false, 10),
            item(4, false, 10),
            item(5, false, 10),
            item(6, true, 10),
            item(7, false, 10),
        ];
        // 30 chars would fit entries 5..7 but not the group's head; the window starts at a user.
        assert_eq!(start(&turns, 30), Some(6));
        assert_eq!(start(&turns, 20), Some(6));
    }

    #[test]
    fn an_oversized_newest_turn_is_kept_whole_and_older_turns_dropped() {
        let turns = [
            item(1, true, 10),
            item(2, false, 10),
            item(3, true, 10),
            item(4, false, 100_000),
            item(5, false, 100_000),
        ];
        assert_eq!(start(&turns, 50), Some(3));
    }

    #[test]
    fn window_surfaces_a_read_error_instead_of_guessing() {
        let items = [Ok(item(2, false, 1)), Err("disk"), Ok(item(1, true, 1))];
        assert_eq!(window_start(items.into_iter(), 100), Err("disk"));
    }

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
            })
            .collect()
    }

    #[tokio::test]
    async fn assistant_cost_and_tokens_round_trip_as_nanodollars() {
        let db = open().await;
        db.call(|conn| {
            insert_user(conn, S, "hi")?;
            insert_assistant(conn, S, "openrouter", &reply(Some("hello"), vec![]))
        })
        .await
        .unwrap();
        let entries = db.call(|conn| entries(conn, S, None)).await.unwrap();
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
        let newest = db.call(|conn| entries(conn, S, None)).await.unwrap();
        assert_eq!(newest.len(), PAGE_LIMIT);
        let ChatEntry::Notice { id, text, .. } = &newest[0] else {
            panic!()
        };
        assert_eq!((*id, text.as_str()), (6, "n5"));
        let last_id = PAGE_LIMIT as i64 + 5;
        let after = db
            .call(move |conn| entries(conn, S, Some(last_id - 2)))
            .await
            .unwrap();
        assert_eq!(after.len(), 2);
        let all_after_zero = db.call(|conn| entries(conn, S, Some(0))).await.unwrap();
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
            insert_user(conn, S, "hi")?;
            insert_notice(conn, S, "boo")?;
            insert_assistant(conn, S, "openrouter", &reply(None, vec![]))?; // said nothing, called nothing
            insert_assistant(conn, S, "openrouter", &reply(None, vec![call("c1")]))?;
            insert_tool_result(conn, S, &call("c1"), &Outcome::ok("[]".into()))?;
            insert_assistant(conn, S, "openrouter", &reply(Some("done"), vec![]))
        })
        .await
        .unwrap();
        let (date, messages) = db.call(|conn| history(conn, S, 1_000_000)).await.unwrap();
        assert_eq!(date.len(), 10);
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

    #[tokio::test]
    async fn native_content_comes_back_as_its_providers_kind() {
        let db = open().await;
        let content = vec![json!({ "type": "thinking", "thinking": "", "signature": "s" })];
        let with = |native: Native| Completion {
            native: Some(native),
            ..reply(Some("a"), vec![])
        };
        let (claude, openai) = (
            with(Native::Anthropic(content.clone())),
            with(Native::OpenRouter(content.clone())),
        );
        db.call(move |conn| {
            insert_user(conn, S, "hi")?;
            insert_assistant(conn, S, "anthropic", &claude)?;
            // OpenAI's API returns no native content; anything stored is never sent back.
            insert_assistant(conn, S, "openai", &openai)?;
            // A provider a later build dropped.
            insert_assistant(conn, S, "gone", &openai)
        })
        .await
        .unwrap();
        let (_, messages) = db.call(|conn| history(conn, S, 1_000_000)).await.unwrap();
        let natives: Vec<Option<Native>> = messages[1..]
            .iter()
            .map(|message| match message {
                Message::Assistant { native, .. } => native.clone(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(natives, [Some(Native::Anthropic(content)), None, None]);
        let providers: Vec<String> = db
            .call(|conn| {
                conn.prepare("SELECT provider FROM chat_entries WHERE kind = 'assistant'")?
                    .query_map([], |row| row.get(0))?
                    .collect()
            })
            .await
            .unwrap();
        assert_eq!(providers, ["anthropic", "openai", "gone"]);
    }

    #[tokio::test]
    async fn history_window_drops_old_turns_but_never_the_newest() {
        let db = open().await;
        db.call(|conn| {
            for turn in 0..3 {
                insert_user(conn, S, &format!("question {turn} {}", "x".repeat(50)))?;
                let answer = "y".repeat(50);
                insert_assistant(conn, S, "openrouter", &reply(Some(&answer), vec![]))?;
            }
            Ok(())
        })
        .await
        .unwrap();
        // Each turn counts about 150 characters (user 61, reply 50 + calls 2 + reasoning 38).
        let (_, messages) = db.call(|conn| history(conn, S, 350)).await.unwrap();
        assert_eq!(messages.len(), 4);
        let (_, messages) = db.call(|conn| history(conn, S, 1)).await.unwrap();
        assert_eq!(messages.len(), 2);
    }

    #[tokio::test]
    async fn repair_answers_dangling_tool_calls_and_says_so() {
        let db = open().await;
        db.call(|conn| {
            insert_user(conn, S, "go")?;
            insert_assistant(
                conn,
                S,
                "openrouter",
                &reply(None, vec![call("a"), call("b"), call("c")]),
            )?;
            insert_tool_result(conn, S, &call("a"), &Outcome::ok("ok".into()))
        })
        .await
        .unwrap();
        db.call(|conn| repair(conn, S)).await.unwrap();
        let entries = db.call(|conn| entries(conn, S, None)).await.unwrap();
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
                ..
            } = entry
            else {
                panic!()
            };
            assert_eq!(tool_call_id, expected);
            assert!(output.starts_with("not run"));
            assert!(is_error);
        }
        // Idempotent: a repaired transcript needs nothing more.
        db.call(|conn| repair(conn, S)).await.unwrap();
        assert_eq!(
            db.call(|conn| super::entries(conn, S, None))
                .await
                .unwrap()
                .len(),
            6
        );
    }

    #[tokio::test]
    async fn unanswered_calls_are_the_newest_replys_calls_without_a_result_with_their_positions() {
        let db = open().await;
        db.call(|conn| {
            assert!(unanswered_calls(conn, S)?.is_empty());
            insert_user(conn, S, "go")?;
            insert_assistant(conn, S, "openrouter", &reply(None, vec![call("old")]))?;
            insert_tool_result(conn, S, &call("old"), &Outcome::ok("ok".into()))?;
            insert_assistant(
                conn,
                S,
                "openrouter",
                &reply(None, vec![call("a"), call("b"), call("c")]),
            )?;
            insert_tool_result(conn, S, &call("a"), &Outcome::ok("ok".into()))?;
            let ids = |conn: &Connection| -> rusqlite::Result<Vec<(usize, String)>> {
                Ok(unanswered_calls(conn, S)?
                    .into_iter()
                    .map(|(index, call)| (index, call.id))
                    .collect())
            };
            assert_eq!(ids(conn)?, [(1, "b".to_owned()), (2, "c".to_owned())]);
            insert_tool_result(conn, S, &call("b"), &Outcome::ok("ok".into()))?;
            insert_tool_result(conn, S, &call("c"), &Outcome::ok("ok".into()))?;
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
            insert_user(conn, S, "go")?;
            insert_assistant(
                conn,
                S,
                "openrouter",
                &reply(None, vec![call("a"), call("b")]),
            )?;
            insert_tool_result(conn, S, &call("a"), &Outcome::ok("ok".into()))?;
            conn.execute("UPDATE chat_sessions SET awaiting_call_id = 'b'", [])?;
            repair(conn, S)
        })
        .await
        .unwrap();
        let entries = db.call(|conn| entries(conn, S, None)).await.unwrap();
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
            insert_user(conn, S, "q")?;
            insert_assistant(conn, S, "openrouter", &reply(Some("a"), vec![]))?;
            repair(conn, S)?;
            insert_user(conn, S, "q2")?;
            insert_notice(conn, S, "stopped")?;
            repair(conn, S)
        })
        .await
        .unwrap();
        assert_eq!(
            db.call(|conn| entries(conn, S, None)).await.unwrap().len(),
            4
        );
        // A user message nobody answered.
        db.call(|conn| {
            insert_user(conn, S, "q3")?;
            repair(conn, S)
        })
        .await
        .unwrap();
        let entries = db.call(|conn| entries(conn, S, None)).await.unwrap();
        assert_eq!(kinds(&entries)[4..], ["user", "notice"]);
    }

    #[tokio::test]
    async fn sessions_never_see_each_others_entries_history_or_repairs() {
        let db = open().await;
        db.call(|conn| {
            conn.execute(
                "INSERT INTO chat_sessions (title, model) VALUES ('other', 'm')",
                [],
            )?;
            insert_user(conn, S, "mine")?;
            insert_assistant(conn, S, "openrouter", &reply(None, vec![call("dangling")]))?;
            insert_user(conn, 2, "theirs")?;
            insert_assistant(conn, 2, "openrouter", &reply(Some("their answer"), vec![]))
        })
        .await
        .unwrap();

        db.call(|conn| {
            // Entries and paging.
            assert_eq!(kinds(&entries(conn, S, None)?), ["user", "assistant"]);
            assert_eq!(kinds(&entries(conn, 2, None)?), ["user", "assistant"]);
            let all_after_zero = entries(conn, 2, Some(0))?;
            assert!(all_after_zero.iter().all(|e| match e {
                ChatEntry::User { text, .. } => text == "theirs",
                ChatEntry::Assistant { text, .. } => text.as_deref() == Some("their answer"),
                _ => false,
            }));

            // History: each window holds only its own session, even a huge budget.
            let (_, mine) = history(conn, S, usize::MAX)?;
            assert_eq!(mine[0], Message::User("mine".into()));
            assert_eq!(mine.len(), 2);
            let (_, theirs) = history(conn, 2, usize::MAX)?;
            assert_eq!(theirs[0], Message::User("theirs".into()));
            assert_eq!(theirs.len(), 2);
            // The window's size counts only the session's own entries.
            let chars = window_chars(conn, S, usize::MAX)?;
            let theirs_chars = window_chars(conn, 2, usize::MAX)?;
            assert!(chars > 4 && theirs_chars > "theirs".len());
            assert_ne!(chars, theirs_chars);

            // Repair answers session 1's dangling call and leaves session 2 alone.
            repair(conn, S)?;
            assert_eq!(
                kinds(&entries(conn, S, None)?),
                ["user", "assistant", "tool_result", "notice"]
            );
            assert_eq!(kinds(&entries(conn, 2, None)?), ["user", "assistant"]);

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
            insert_user(conn, 3, "q")?;
            insert_assistant(conn, 3, "openrouter", &reply(Some("a"), vec![]))?;
            insert_user(conn, 4, "unanswered")?;
            repair(conn, 3)?;
            assert_eq!(kinds(&entries(conn, 3, None)?), ["user", "assistant"]);
            repair(conn, 4)?;
            assert_eq!(kinds(&entries(conn, 4, None)?), ["user", "notice"]);
            Ok(())
        })
        .await
        .unwrap();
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
            "INSERT INTO chat_entries (kind, text) VALUES ('system', 't')",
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
}
