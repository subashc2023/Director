//! The team view's data (`plans/team-view.md`): a tree of agents, from its root, as one answer:
//! who is in it and what each is doing, and what happened in it (messages, model calls, tool
//! runs, reviews) as events on a time axis, with the spend. `GET /api/sessions/:id/team` reads it.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::response::sse::Event;
use axum::{Extension, Json};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::watch;
use ts_rs::TS;

use super::streams::OpenStream;
use crate::agents;
use crate::auth::UserId;
use crate::chat::error::SessionError;
use crate::chat::{Chat, EVENTS_CHECK, SESSIONS_CHECK};
use crate::money::{UsdNanos, money_from_nanos};
use crate::sentinel::{Risk, Stage, Verdict};
use crate::sessions::{self, DOWN};

/// The most events one answer lists: the newest of those it covers.
pub(super) const TEAM_EVENTS: usize = 2_000;
/// Longest `TeamWhat::Message::head` and `TeamWhat::Tool::head`, in characters.
const HEAD_CHARS: usize = 120;
/// Longest `TeamWhat::Notice::text`, in characters.
const NOTICE_CHARS: usize = 500;

/// A tree of agents and what happened in it (`Chat::team`).
#[derive(Clone, Debug, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct Team {
    /// The tree's top: the chat the user started.
    pub root: i64,
    /// The whole tree, depth first, root included, archived agents included and flagged. At most
    /// `agents::BOARD_ROWS`.
    pub agents: Vec<TeamAgent>,
    /// Where the window starts: the user's newest message anywhere in the tree (`run`), or the
    /// root's making (`all`). It moves when the user sends a message.
    pub window_start: String,
    /// The window's events after `after` (all of them without it), oldest first, the newest
    /// `TEAM_EVENTS` (2,000) at most.
    pub events: Vec<TeamEvent>,
    /// Events the window has after `after` (all of them without it) that `events` leaves out for
    /// being past `TEAM_EVENTS`: the oldest ones.
    pub left_out: u32,
    /// The window's spend, left-out events included, and not only what `after` leaves.
    pub totals: TeamTotals,
    /// Pass as `after` to get only what is new since this answer.
    pub cursor: String,
    /// The server's clock when it was read, UTC, RFC 3339: what a live segment grows against.
    pub now: String,
}

/// An agent of a tree, and whether its turn runs.
#[derive(Clone, Debug, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct TeamAgent {
    pub agent: agents::BoardAgent,
    /// Set while a turn of it starts or runs.
    pub live: Option<TeamLive>,
}

/// What an agent's running turn is up to, as far as the server knows before it stores anything.
#[derive(Clone, Debug, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct TeamLive {
    /// When its newest stored entry was made, else the agent was: the live segment starts here.
    /// UTC, RFC 3339.
    pub since: String,
    /// It waits for a slot (`Live::waiting`), and has made no call.
    pub waiting_for_slot: bool,
}

/// Something that happened in a tree.
#[derive(Clone, Debug, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct TeamEvent {
    /// The agent it happened in.
    pub session: i64,
    /// When it ended, or happened, as stored. UTC, RFC 3339.
    pub at: String,
    /// How long it took, in milliseconds; `null` for an instant, or when it isn't known.
    pub ms: Option<u32>,
    /// `ms` was measured. A model call's isn't for one from before `chat_entries.call_ms` or a
    /// harness turn's: then it is the time since the entry before it in its chat, which also
    /// holds what the agent did between.
    pub measured: bool,
    pub what: TeamWhat,
}

/// What a `TeamEvent` is. Each names the stored row it is from, which is what the cursor counts.
#[derive(Clone, Debug, PartialEq, Serialize, TS)]
#[ts(export)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TeamWhat {
    /// A user entry: yours, or one an agent sent.
    Message {
        entry: i64,
        /// The agent that sent it; `null` for yours.
        from: Option<i64>,
        sort: MessageSort,
        /// What it says, in a line cut at `HEAD_CHARS` characters: its first line, and for an
        /// agent's the first past the line that names who sent it (for an ask, the call).
        head: String,
    },
    /// A model call's reply.
    Call {
        entry: i64,
        /// The provider the call went to (a `providers` id).
        provider: String,
        /// The model that answered, as the endpoint reported it.
        model: String,
        /// Every prompt token, cached ones included; `null` when the call didn't report it.
        prompt_tokens: Option<u32>,
        /// Prompt tokens read from the provider's cache.
        cached_tokens: Option<u32>,
        completion_tokens: Option<u32>,
        /// What the call cost; `null` when it wasn't reported.
        cost: Option<UsdNanos>,
        /// The tools it called, in order.
        tools: Vec<String>,
    },
    /// A tool call's result.
    Tool {
        entry: i64,
        /// The call's id: what its review (`Review::call_id`) is matched by.
        call_id: String,
        tool: String,
        /// The first line of its arguments, cut at `HEAD_CHARS` characters; empty when the reply
        /// that made the call is gone.
        head: String,
        is_error: bool,
        /// Why it failed: the first line of its result, cut at `HEAD_CHARS` characters; `null`
        /// for one that worked.
        error: Option<String>,
        /// The paid work the tool did besides the chat's model calls (`tool_spend`).
        spend: Option<UsdNanos>,
    },
    /// The sentinel's review of a tool call.
    Review {
        call_id: String,
        tool: String,
        /// What decided it.
        stage: Stage,
        verdict: Verdict,
        /// The reviewer's estimate; `null` unless it judged the call.
        risk: Option<Risk>,
        /// Jev's rating of the call, when it gave one.
        screen_p: Option<f64>,
        /// The model whose verdict it is; `null` for a rule, an allowance or no review.
        model: Option<String>,
        /// What its model calls cost in all, Jev's and the reviewer's.
        cost: UsdNanos,
        /// Jev's part of `cost`; `null` where it isn't known (`tool_reviews.screen_nanos`).
        screen_cost: Option<UsdNanos>,
    },
    /// A compaction's summary.
    Compaction {
        entry: i64,
        /// The model that wrote it.
        model: String,
        cost: Option<UsdNanos>,
        /// The estimated size of the context that set it off, in tokens.
        tokens_before: u32,
    },
    /// Written by the daemon: errors, stops, limits, retries.
    Notice {
        entry: i64,
        /// Cut at `NOTICE_CHARS` characters.
        text: String,
    },
}

/// Who a message is from and to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum MessageSort {
    /// The user's own.
    Yours,
    /// From the agent itself: a timer it set fired, or a background command it started ended
    /// (`timers`, `jobs`).
    Wake,
    /// From the agent that hired this one, down to it.
    Brief,
    /// From an agent below this one, up to it: its final answer or how it stopped.
    Report,
    /// From an agent below this one, up to it: a tool call waits for a decision
    /// (`agents::ASK`).
    Ask,
}

/// The window's spend (`Team::totals`). Models, the sentinel's two stages and paid tool work are
/// all of it: they add up to what the tree's chats spent in the window.
#[derive(Clone, Debug, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct TeamTotals {
    /// The agents' model calls and compactions' summary calls.
    pub models: UsdNanos,
    /// Jev's screens: how many reviews had one, and what they cost.
    pub screens: u32,
    pub screen_cost: UsdNanos,
    /// Reviews the reasoning reviewer judged: how many, and what the sentinel's calls cost apart
    /// from Jev's (a review whose screen cost isn't known counts all of its cost here).
    pub reviews: u32,
    pub review_cost: UsdNanos,
    /// Paid tool work (`tool_spend`): web searches, `llm_map`.
    pub tools: UsdNanos,
}

/// Which part of a tree's history a `Team` covers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Window {
    /// From the user's newest message anywhere in the tree.
    #[default]
    Run,
    /// From the root's making.
    All,
}

/// How far a reader has read, `Team::cursor`: the newest ids of the three tables a tree's events
/// are from, which only grow. Written `entries.reviews.spend`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Cursor {
    entries: i64,
    reviews: i64,
    spend: i64,
}

impl Cursor {
    pub(super) fn parse(text: &str) -> Option<Cursor> {
        let mut parts = text
            .split('.')
            .map(|part| part.parse::<i64>().ok().filter(|id| *id >= 0));
        let cursor = Cursor {
            entries: parts.next()??,
            reviews: parts.next()??,
            spend: parts.next()??,
        };
        parts.next().is_none().then_some(cursor)
    }
}

impl std::fmt::Display for Cursor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.entries, self.reviews, self.spend)
    }
}

/// The query of `GET /api/sessions/:id/team`.
#[derive(Deserialize)]
pub(super) struct TeamQuery {
    #[serde(default)]
    window: Window,
    /// A `Team::cursor`.
    after: Option<String>,
}

/// The query of `GET /api/sessions/:id/team/events`.
#[derive(Deserialize)]
pub(super) struct TeamStreamQuery {
    #[serde(default)]
    pub(super) window: Window,
}

impl Chat {
    /// The tree session `id` of `user`'s is in, from its root (`read`); `NotFound` for another
    /// account's. `after`: only the events past it.
    pub(super) async fn tree_team(
        &self,
        user: UserId,
        id: i64,
        window: Window,
        after: Option<Cursor>,
    ) -> Result<Team, SessionError> {
        self.owned(user, id).await?;
        let running = self.lock().waiting_for_slot();
        Ok(self
            .db
            .call(move |conn| {
                let root = sessions::root(conn, id)?;
                read(conn, root, window, after, &running)
            })
            .await?)
    }

    /// A team stream (`TeamFollow`) over the tree session `id` of `user`'s is in; `NotFound`
    /// before anything is sent.
    pub(super) async fn follow_team(
        self: &Arc<Self>,
        user: UserId,
        id: i64,
        window: Window,
    ) -> Result<TeamFollow, SessionError> {
        self.owned(user, id).await?;
        Ok(TeamFollow {
            _open: OpenStream::new(&self.streams),
            changed: self.list_changed.subscribe(),
            closed: self.closed.subscribe(),
            chat: Arc::clone(self),
            user,
            session: id,
            window,
            sent: None,
            running: false,
        })
    }

    /// `read_next` for `user`'s session `id`; `NotFound` once it is gone or isn't `user`'s.
    async fn next_team(
        &self,
        user: UserId,
        id: i64,
        window: Window,
        sent: Option<Sent>,
    ) -> Result<Option<(Team, Sent)>, SessionError> {
        self.owned(user, id).await?;
        let running = self.lock().waiting_for_slot();
        Ok(self
            .db
            .call(move |conn| {
                let root = sessions::root(conn, id)?;
                read_next(conn, root, window, sent.as_ref(), &running)
            })
            .await?)
    }
}

/// One team stream (`GET /api/sessions/:id/team/events`): the tree session `session` is in, read
/// again when a turn starts or ends anywhere (`Chat::list_changed`), every `EVENTS_CHECK` while
/// a turn runs in the tree and every `SESSIONS_CHECK` otherwise. It sends a `team` event, a
/// `Team`, only when the read differs from what it sent:
/// - The first is a full `Team`: the window's events (the newest `TEAM_EVENTS`) and its totals.
/// - A later one carries only the events after the cursor of the one before (`Team::events`, to
///   append, and `left_out` for any it skipped), with the agents and the totals whole, to replace
///   what the client has.
/// - When `window_start` has moved (the user sent a message, so the run is a new one), it is a
///   full `Team` again, which replaces everything the client has.
pub(super) struct TeamFollow {
    pub(super) _open: OpenStream,
    chat: Arc<Chat>,
    user: UserId,
    session: i64,
    window: Window,
    changed: watch::Receiver<()>,
    /// `Chat::closed`.
    closed: watch::Receiver<bool>,
    /// What was last sent; `None` before the first event.
    sent: Option<Sent>,
    /// A turn ran in the tree at the last read.
    running: bool,
}

impl TeamFollow {
    /// The next `team` event; `None` when the tree can't be read (deleted, or a database error:
    /// a client reconnects), and once the server has stopped every turn on its way down.
    pub(super) async fn next(&mut self) -> Option<Event> {
        loop {
            if self.sent.is_some() {
                let check = if self.running {
                    EVENTS_CHECK
                } else {
                    SESSIONS_CHECK
                };
                tokio::select! {
                    // The senders live as long as the chat this stream holds.
                    _ = self.changed.changed() => {}
                    () = tokio::time::sleep(check) => {}
                    _ = self.closed.wait_for(|closed| *closed) => return None,
                }
            }
            // Marked seen before the read, so a change during it brings another.
            self.changed.borrow_and_update();
            let read = self
                .chat
                .next_team(self.user, self.session, self.window, self.sent.clone())
                .await;
            match read {
                Ok(Some((team, sent))) => {
                    self.running = team.agents.iter().any(|agent| agent.live.is_some());
                    self.sent = Some(sent);
                    let event = Event::default().event("team").json_data(&team);
                    return Some(event.expect("a team serializes"));
                }
                Ok(None) => {}
                Err(SessionError::NotFound) => return None,
                Err(err) => {
                    tracing::warn!(session = self.session, ?err, "a team stream ended");
                    return None;
                }
            }
        }
    }
}

/// `GET /api/sessions/:id/team?window=run|all&after=<cursor>`: the tree `:id` is in, from its
/// root (`Team`). `:id` is any agent of it, the user's; 404 for another account's, 400 for an
/// `after` that no answer gave.
pub(super) async fn get_team(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
    Path(id): Path<i64>,
    Query(query): Query<TeamQuery>,
) -> Result<Json<Team>, SessionError> {
    let after = query
        .after
        .as_deref()
        .map(|after| {
            Cursor::parse(after)
                .ok_or_else(|| SessionError::Invalid("after must be a cursor from a team".into()))
        })
        .transpose()?;
    Ok(Json(chat.tree_team(user, id, query.window, after).await?))
}

/// The tree below `root` as `Team` tells it. `running`: the sessions whose turn runs, each with
/// whether it waits for a slot, which only the running turns know. One read of one connection,
/// so every part is from the same moment.
fn read(
    conn: &Connection,
    root: i64,
    window: Window,
    after: Option<Cursor>,
    running: &HashMap<i64, bool>,
) -> rusqlite::Result<Team> {
    let cursor = newest(conn, root)?;
    let window_start = window_start(conn, root, window)?;
    let (events, left_out) = events(conn, root, &window_start, after.unwrap_or_default())?;
    Ok(Team {
        root,
        agents: agents_of(conn, root, running)?,
        events,
        left_out,
        totals: totals(conn, root, &window_start)?,
        window_start,
        cursor: cursor.to_string(),
        now: clock(conn)?,
    })
}

/// The server's clock, in the form stored timestamps have.
fn clock(conn: &Connection) -> rusqlite::Result<String> {
    conn.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [], |row| {
        row.get(0)
    })
}

/// What a team stream has sent, which decides what it sends next.
#[derive(Clone, Debug)]
pub(super) struct Sent {
    cursor: Cursor,
    window_start: String,
    /// `Team::agents`, as sent: another goes out when it changes.
    agents: String,
    totals: TeamTotals,
}

/// The next `Team` a stream that has sent `sent` (nothing yet: `None`) is to send, and what it
/// has then sent; `None` when nothing has changed. Reads as `read` does. A window that has moved
/// (the user sent a message) starts over with a full `Team`; else only the events after
/// `sent.cursor` come, with the agents and totals whole, and the totals are summed again only
/// when the cursor moved.
fn read_next(
    conn: &Connection,
    root: i64,
    window: Window,
    sent: Option<&Sent>,
    running: &HashMap<i64, bool>,
) -> rusqlite::Result<Option<(Team, Sent)>> {
    let cursor = newest(conn, root)?;
    let window_start = window_start(conn, root, window)?;
    let agents = agents_of(conn, root, running)?;
    let listed = serde_json::to_string(&agents).expect("agents serialize");
    let known = sent.filter(|sent| sent.window_start == window_start);
    if known.is_some_and(|known| known.cursor == cursor && known.agents == listed) {
        return Ok(None);
    }
    let (events, left_out) = events(
        conn,
        root,
        &window_start,
        known.map_or_else(Cursor::default, |known| known.cursor),
    )?;
    let totals = match known {
        Some(known) if known.cursor == cursor => known.totals.clone(),
        _ => totals(conn, root, &window_start)?,
    };
    let sent = Sent {
        cursor,
        window_start: window_start.clone(),
        agents: listed,
        totals: totals.clone(),
    };
    let team = Team {
        root,
        agents,
        window_start,
        events,
        left_out,
        totals,
        cursor: cursor.to_string(),
        now: clock(conn)?,
    };
    Ok(Some((team, sent)))
}

/// The agents of the tree below `root`, with the live ones marked.
fn agents_of(
    conn: &Connection,
    root: i64,
    running: &HashMap<i64, bool>,
) -> rusqlite::Result<Vec<TeamAgent>> {
    let busy = running.keys().copied().collect();
    let board = agents::board(conn, agents::Scope::Tree(root), &busy)?;
    Ok(board
        .agents
        .into_iter()
        .map(|agent| TeamAgent {
            live: running.get(&agent.id).map(|&waiting| TeamLive {
                since: agent.last_active.clone(),
                waiting_for_slot: waiting,
            }),
            agent,
        })
        .collect())
}

/// The newest ids the tree below `root` has stored.
fn newest(conn: &Connection, root: i64) -> rusqlite::Result<Cursor> {
    conn.query_row(
        &format!(
            "WITH RECURSIVE {DOWN}
             SELECT (SELECT COALESCE(MAX(id), 0) FROM chat_entries
                     WHERE session_id IN (SELECT id FROM down)),
                    (SELECT COALESCE(MAX(id), 0) FROM tool_reviews
                     WHERE session_id IN (SELECT id FROM down)),
                    (SELECT COALESCE(MAX(id), 0) FROM tool_spend
                     WHERE session_id IN (SELECT id FROM down))"
        ),
        [root],
        |row| {
            Ok(Cursor {
                entries: row.get(0)?,
                reviews: row.get(1)?,
                spend: row.get(2)?,
            })
        },
    )
}

/// Where `window` starts in the tree below `root`.
fn window_start(conn: &Connection, root: i64, window: Window) -> rusqlite::Result<String> {
    let made = "(SELECT created_at FROM chat_sessions WHERE id = ?1)";
    let sql = match window {
        Window::All => format!("SELECT {made}"),
        Window::Run => format!(
            "WITH RECURSIVE {DOWN}
             SELECT COALESCE(MAX(created_at), {made}) FROM chat_entries
             WHERE session_id IN (SELECT id FROM down)
               AND kind = 'user' AND from_session_id IS NULL"
        ),
    };
    conn.query_row(&sql, [root], |row| row.get(0))
}

/// The events of the tree below `root` in the window from `start` that are past `after`: the
/// newest `TEAM_EVENTS`, oldest first, and how many more there are.
fn events(
    conn: &Connection,
    root: i64,
    start: &str,
    after: Cursor,
) -> rusqlite::Result<(Vec<TeamEvent>, u32)> {
    // Parameters: ?1 the root, ?2 and ?3 the entries and reviews already read, ?4 the window's
    // start, ?5 the limit. The entries an event is of exclude the system prompt and its changes.
    const ENTRIES_WHERE: &str = "e.session_id IN (SELECT id FROM down) AND e.id > ?2
         AND e.created_at >= ?4
         AND e.kind IN ('user', 'assistant', 'tool_result', 'compaction', 'notice')";
    const REVIEWS_WHERE: &str =
        "r.session_id IN (SELECT id FROM down) AND r.id > ?3 AND r.created_at >= ?4";
    let limit = i64::try_from(TEAM_EVENTS).expect("a small constant");

    // Newest first, so the cap cuts the oldest.
    let mut reviews = conn
        .prepare_cached(&format!(
            "WITH RECURSIVE {DOWN}
             SELECT r.session_id, r.call_id, r.tool_name, r.stage, r.verdict, r.risk, r.screen_p,
                    r.model, r.cost_nanos, r.screen_nanos, r.ms, r.created_at
             FROM tool_reviews r WHERE {REVIEWS_WHERE} ORDER BY r.id DESC LIMIT ?5"
        ))?
        .query_map(
            params![root, after.entries, after.reviews, start, limit],
            review_event,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut entries = conn
        .prepare_cached(&format!(
            "WITH RECURSIVE {DOWN}
             SELECT e.id, e.session_id, e.kind, e.created_at, e.from_session_id,
                    s.parent_id AS hirer,
                    CASE WHEN e.kind IN ('user', 'notice')
                              OR (e.kind = 'tool_result' AND e.is_error)
                         THEN substr(e.text, 1, {NOTICE_CHARS}) END AS text,
                    e.tool_call_id, e.tool_name, e.is_error, e.duration_ms,
                    e.model, e.provider, e.cost_nanos, e.prompt_tokens, e.cached_tokens,
                    e.completion_tokens, e.tokens_before, e.call_ms,
                    CASE WHEN e.kind IN ('assistant', 'compaction') AND e.call_ms IS NULL THEN
                        (SELECT CAST(ROUND((julianday(e.created_at) - julianday(p.created_at))
                                           * 86400000) AS INTEGER)
                         FROM chat_entries p WHERE p.session_id = e.session_id AND p.id < e.id
                         ORDER BY p.id DESC LIMIT 1)
                    END AS inferred_ms,
                    CASE WHEN e.kind = 'assistant' THEN
                        (SELECT json_group_array(json_extract(c.value, '$.name'))
                         FROM json_each(e.tool_calls) c)
                    END AS tool_names,
                    CASE WHEN e.kind = 'tool_result' THEN
                        (SELECT substr(json_extract(c.value, '$.arguments'), 1, {NOTICE_CHARS})
                         FROM json_each((SELECT a.tool_calls FROM chat_entries a
                                         WHERE a.session_id = e.session_id
                                           AND a.kind = 'assistant' AND a.id < e.id
                                         ORDER BY a.id DESC LIMIT 1)) c
                         WHERE json_extract(c.value, '$.id') = e.tool_call_id)
                    END AS arguments,
                    CASE WHEN e.kind = 'tool_result' THEN
                        (SELECT SUM(t.cost_nanos) FROM tool_spend t
                         WHERE t.session_id = e.session_id AND t.call_id = e.tool_call_id)
                    END AS spend
             FROM chat_entries e JOIN chat_sessions s ON s.id = e.session_id
             WHERE {ENTRIES_WHERE} ORDER BY e.id DESC LIMIT ?5"
        ))?
        .query_map(
            params![root, after.entries, after.reviews, start, limit],
            entry_event,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    // A review is stored before its call's result, so at a tie the reviews go first.
    reviews.reverse();
    entries.reverse();
    let mut events = reviews;
    events.append(&mut entries);
    events.sort_by(|a, b| a.at.cmp(&b.at));

    let counted: i64 = conn.query_row(
        &format!(
            "WITH RECURSIVE {DOWN}
             SELECT (SELECT COUNT(*) FROM chat_entries e WHERE {ENTRIES_WHERE})
                    + (SELECT COUNT(*) FROM tool_reviews r WHERE {REVIEWS_WHERE})"
        ),
        params![root, after.entries, after.reviews, start],
        |row| row.get(0),
    )?;
    events.drain(..events.len().saturating_sub(TEAM_EVENTS));
    let left_out = counted - i64::try_from(events.len()).expect("at most TEAM_EVENTS");
    Ok((events, u32::try_from(left_out).unwrap_or(u32::MAX)))
}

/// The event a `tool_reviews` row of `events` is.
fn review_event(row: &rusqlite::Row) -> rusqlite::Result<TeamEvent> {
    let screen: Option<i64> = row.get("screen_nanos")?;
    Ok(TeamEvent {
        session: row.get("session_id")?,
        at: row.get("created_at")?,
        ms: Some(row.get("ms")?),
        measured: true,
        what: TeamWhat::Review {
            call_id: row.get("call_id")?,
            tool: row.get("tool_name")?,
            stage: named(row.get("stage")?)?,
            verdict: named(row.get("verdict")?)?,
            risk: row
                .get::<_, Option<String>>("risk")?
                .map(named)
                .transpose()?,
            screen_p: row.get("screen_p")?,
            model: row.get("model")?,
            cost: money_from_nanos(row.get("cost_nanos")?)?,
            screen_cost: screen.map(money_from_nanos).transpose()?,
        },
    })
}

/// The event a `chat_entries` row of `events` is.
fn entry_event(row: &rusqlite::Row) -> rusqlite::Result<TeamEvent> {
    let entry: i64 = row.get("id")?;
    let kind: String = row.get("kind")?;
    let cost = || -> rusqlite::Result<Option<UsdNanos>> {
        row.get::<_, Option<i64>>("cost_nanos")?
            .map(money_from_nanos)
            .transpose()
    };
    // A call's time: measured, else the time since the entry before it.
    let call_time = || -> rusqlite::Result<(Option<u32>, bool)> {
        let measured: Option<u32> = row.get("call_ms")?;
        let inferred: Option<i64> = row.get("inferred_ms")?;
        let inferred = inferred.map(|ms| u32::try_from(ms.max(0)).unwrap_or(u32::MAX));
        Ok((measured.or(inferred), measured.is_some()))
    };
    let (what, ms, measured) = match kind.as_str() {
        "user" => {
            let text: String = row.get("text")?;
            let (from, hirer): (Option<i64>, Option<i64>) =
                (row.get("from_session_id")?, row.get("hirer")?);
            let sort = message_sort(row.get("session_id")?, from, hirer, &text);
            let head = head(said(sort, &text));
            (
                TeamWhat::Message {
                    entry,
                    from,
                    sort,
                    head,
                },
                None,
                false,
            )
        }
        "assistant" => {
            let (ms, measured) = call_time()?;
            let tools: String = row.get("tool_names")?;
            let what = TeamWhat::Call {
                entry,
                provider: row
                    .get::<_, Option<String>>("provider")?
                    .unwrap_or_default(),
                model: row.get("model")?,
                prompt_tokens: row.get("prompt_tokens")?,
                cached_tokens: row.get("cached_tokens")?,
                completion_tokens: row.get("completion_tokens")?,
                cost: cost()?,
                tools: serde_json::from_str(&tools)
                    .map_err(|err| crate::db::column_error(0, rusqlite::types::Type::Text, err))?,
            };
            (what, ms, measured)
        }
        "compaction" => {
            let (ms, measured) = call_time()?;
            let what = TeamWhat::Compaction {
                entry,
                model: row.get("model")?,
                cost: cost()?,
                tokens_before: row.get("tokens_before")?,
            };
            (what, ms, measured)
        }
        "tool_result" => {
            let ran: Option<u32> = row.get("duration_ms")?;
            let arguments: Option<String> = row.get("arguments")?;
            let spend: Option<i64> = row.get("spend")?;
            let failed: Option<String> = row.get("text")?;
            let what = TeamWhat::Tool {
                entry,
                call_id: row.get("tool_call_id")?,
                tool: row.get("tool_name")?,
                head: head(&arguments.unwrap_or_default()),
                is_error: row.get("is_error")?,
                error: failed.as_deref().map(head),
                spend: spend.map(money_from_nanos).transpose()?,
            };
            (what, ran, ran.is_some())
        }
        "notice" => {
            let what = TeamWhat::Notice {
                entry,
                text: row.get("text")?,
            };
            (what, None, false)
        }
        other => {
            return Err(crate::db::column_error(
                0,
                rusqlite::types::Type::Text,
                format!("chat_entries.kind: {other} is no event"),
            ));
        }
    };
    Ok(TeamEvent {
        session: row.get("session_id")?,
        at: row.get("created_at")?,
        ms,
        measured,
        what,
    })
}

/// Who a user entry of `session` is from and to. A message with no sender is the user's, and one
/// from the session itself is a timer's or a background command's. An agent's goes down when it is
/// from the agent that hired the session (`hirer`) and up otherwise, where an ask (`agents::ASK`)
/// is told from a report by how it starts.
fn message_sort(session: i64, from: Option<i64>, hirer: Option<i64>, text: &str) -> MessageSort {
    match from {
        None => MessageSort::Yours,
        Some(from) if from == session => MessageSort::Wake,
        Some(from) if hirer == Some(from) => MessageSort::Brief,
        Some(_) if text.starts_with(agents::ASK) => MessageSort::Ask,
        Some(_) => MessageSort::Report,
    }
}

/// What a message says, past the words that only name who sent it. An agent's brief or report
/// starts with a line that ends in a colon ("Report from worker #3 (title):"), which the events'
/// row already says; an ask names the asker, then the call it waits on (`agents::ASK_FOR`). A
/// message with no such start, as a report of a turn that stopped, is all its own.
fn said(sort: MessageSort, text: &str) -> &str {
    match sort {
        MessageSort::Yours | MessageSort::Wake => text,
        MessageSort::Ask => text
            .split_once(agents::ASK_FOR)
            .map_or(text, |(_, call)| call),
        MessageSort::Brief | MessageSort::Report => match text.trim_start().split_once('\n') {
            Some((heading, rest))
                if heading.trim_end().ends_with(':') && !rest.trim().is_empty() =>
            {
                rest
            }
            _ => text,
        },
    }
}

/// `text`'s first line, cut at `HEAD_CHARS` characters (then "…").
fn head(text: &str) -> String {
    let line = text
        .trim_start()
        .lines()
        .next()
        .unwrap_or_default()
        .trim_end();
    match line.char_indices().nth(HEAD_CHARS) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.to_owned(),
    }
}

/// A stored name (`sentinel`'s stages, verdicts and risks) as its type.
fn named<T: serde::de::DeserializeOwned>(name: String) -> rusqlite::Result<T> {
    serde_json::from_value(Value::String(name)).map_err(|err| {
        crate::db::column_error(
            0,
            rusqlite::types::Type::Text,
            format!("tool_reviews: {err}"),
        )
    })
}

/// What the tree below `root` spent in the window from `start`.
fn totals(conn: &Connection, root: i64, start: &str) -> rusqlite::Result<TeamTotals> {
    let (models, screens, screen, reviews, sentinel, tools): (i64, u32, i64, u32, i64, i64) = conn
        .query_row(
            &format!(
                "WITH RECURSIVE {DOWN}
                 SELECT
                   (SELECT COALESCE(SUM(cost_nanos), 0) FROM chat_entries
                    WHERE session_id IN (SELECT id FROM down) AND created_at >= ?2
                      AND kind IN ('assistant', 'compaction')),
                   (SELECT COUNT(*) FROM tool_reviews
                    WHERE session_id IN (SELECT id FROM down) AND created_at >= ?2
                      AND screen_p IS NOT NULL),
                   -- A row from before `screen_nanos` has Jev's cost only if Jev decided it.
                   (SELECT COALESCE(SUM(COALESCE(screen_nanos,
                                                 CASE WHEN stage = 'screen' THEN cost_nanos
                                                      ELSE 0 END)), 0)
                    FROM tool_reviews
                    WHERE session_id IN (SELECT id FROM down) AND created_at >= ?2),
                   (SELECT COUNT(*) FROM tool_reviews
                    WHERE session_id IN (SELECT id FROM down) AND created_at >= ?2
                      AND stage = 'review'),
                   (SELECT COALESCE(SUM(cost_nanos), 0) FROM tool_reviews
                    WHERE session_id IN (SELECT id FROM down) AND created_at >= ?2),
                   (SELECT COALESCE(SUM(cost_nanos), 0) FROM tool_spend
                    WHERE session_id IN (SELECT id FROM down) AND created_at >= ?2)"
            ),
            params![root, start],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )?;
    Ok(TeamTotals {
        models: money_from_nanos(models)?,
        screens,
        screen_cost: money_from_nanos(screen)?,
        reviews,
        review_cost: money_from_nanos(sentinel - screen)?,
        tools: money_from_nanos(tools)?,
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode};
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use super::*;
    use crate::chat::test_support::{
        EventStream, Harness, SESSION, app, app_as, call, fill, gated, harness, hire, make_foreman,
        priced_harness, text_reply, vendor_model_prices, waiting,
    };
    use crate::sessions::tests::insert_user;

    /// The ids of the agents of the tree `fixture` makes.
    struct Tree {
        manager: i64,
        worker: i64,
    }

    /// A tree of the Director's chat, a manager it hired and a worker the manager hired, with
    /// what they did in between on 2026-01-01 at 10:00 (stored by hand, so the times are exact):
    ///
    /// | at       | in      | what                                                        |
    /// |----------|---------|-------------------------------------------------------------|
    /// | :00      | root    | your message                                                |
    /// | :03      | root    | a call, 1,000 nanos, no `call_ms`                           |
    /// | :04      | manager | the brief from the root                                     |
    /// | :06      | manager | a call, 2,000 nanos, `call_ms` 1,200, calls `shell_run` c2  |
    /// | :07      | manager | c2's review: Jev .6 (20 nanos), reviewer (250), 300 ms      |
    /// | :08      | manager | c2's result, 450 ms; 5,000 nanos of paid tool work          |
    /// | :09      | worker  | the brief from the manager                                  |
    /// | :09.5    | worker  | a review from before `screen_nanos`: Jev alone, 30 nanos    |
    /// | :10      | worker  | a review: Jev alone .1, 20 nanos                            |
    /// | :10.5    | worker  | a notice                                                    |
    /// | :11      | manager | an ask from the worker                                      |
    /// | :12      | manager | the worker's stop report                                    |
    /// | :12.5    | manager | a review the rules sent to the reviewer: 250 nanos          |
    /// | :13      | manager | a compaction, 3,000 nanos, `call_ms` 900                    |
    /// | :14      | root    | the manager's report                                        |
    async fn fixture(h: &Harness) -> Tree {
        make_foreman(h, SESSION, 10_000_000).await;
        let manager = hire(h, SESSION, "manager", 1_000_000).await;
        let worker = hire(h, manager, "worker", 100_000).await;
        h.db.call(move |conn| {
            conn.execute(
                "UPDATE chat_sessions SET created_at = '2026-01-01T09:00:00.000Z' WHERE id = ?1",
                [SESSION],
            )?;
            let at = |second: &str| format!("2026-01-01T10:00:{second}Z");
            let user = |session: i64, second: &str, from: Option<i64>, text: &str| {
                conn.execute(
                    "INSERT INTO chat_entries (session_id, kind, text, from_session_id, created_at)
                     VALUES (?1, 'user', ?2, ?3, ?4)",
                    params![session, text, from, at(second)],
                )
            };
            let reply =
                |session: i64, second: &str, call_ms: Option<u32>, cost: i64, calls: &str| {
                    conn.execute(
                        "INSERT INTO chat_entries (session_id, kind, model, provider, tool_calls,
                                               cost_nanos, prompt_tokens, cached_tokens,
                                               completion_tokens, call_ms, created_at)
                     VALUES (?1, 'assistant', 'vendor/model', 'openrouter', ?2, ?3, 100, 60, 20,
                             ?4, ?5)",
                        params![session, calls, cost, call_ms, at(second)],
                    )
                };
            let review =
                |session: i64, second: &str, row: (&str, Option<f64>, Option<i64>, i64)| {
                    let (stage, screen_p, screen_nanos, cost) = row;
                    conn.execute(
                    "INSERT INTO tool_reviews (session_id, call_id, tool_name, arguments, stage,
                                               verdict, risk, reason, screen_p, model, cost_nanos,
                                               screen_nanos, ms, created_at)
                     VALUES (?1, ?2, 'shell_run', '{}', ?3, 'allow', 'low', 'fine', ?4, 'm', ?5,
                             ?6, 100, ?7)",
                    params![
                        session,
                        format!("r{second}"),
                        stage,
                        screen_p,
                        cost,
                        screen_nanos,
                        at(second)
                    ],
                )
                };
            let manager_calls = json!([{
                "id": "c2", "name": "shell_run", "arguments": r#"{"command":"ls -la"}"#
            }])
            .to_string();

            user(SESSION, "00.000", None, "Build it\nplease")?;
            reply(SESSION, "03.000", None, 1_000, "[]")?;
            user(
                manager,
                "04.000",
                Some(SESSION),
                "Brief from foreman #1 (t):\n\nDo it",
            )?;
            reply(manager, "06.000", Some(1_200), 2_000, &manager_calls)?;
            conn.execute(
                "INSERT INTO tool_reviews (session_id, call_id, tool_name, arguments, stage,
                                           verdict, risk, reason, screen_p, model, cost_nanos,
                                           screen_nanos, ms, created_at)
                 VALUES (?1, 'c2', 'shell_run', '{}', 'review', 'allow', 'low', 'fine', 0.6,
                         'google/gemini-3.8-flash', 270, 20, 300, ?2)",
                params![manager, at("07.000")],
            )?;
            conn.execute(
                "INSERT INTO chat_entries (session_id, kind, text, tool_call_id, tool_name,
                                           is_error, duration_ms, created_at)
                 VALUES (?1, 'tool_result', 'ok', 'c2', 'shell_run', 0, 450, ?2)",
                params![manager, at("08.000")],
            )?;
            conn.execute(
                "INSERT INTO tool_spend (session_id, call_id, provider, calls, cost_nanos,
                                         created_at)
                 VALUES (?1, 'c2', 'tavily', 1, 5000, ?2)",
                params![manager, at("08.000")],
            )?;
            user(
                worker,
                "09.000",
                Some(manager),
                "Brief from manager #2 (t):\n\nGo",
            )?;
            review(worker, "09.500", ("screen", Some(0.2), None, 30))?;
            review(worker, "10.000", ("screen", Some(0.1), Some(20), 20))?;
            conn.execute(
                "INSERT INTO chat_entries (session_id, kind, text, created_at)
                 VALUES (?1, 'notice', 'Stopped: out of budget', ?2)",
                params![worker, at("10.500")],
            )?;
            user(
                manager,
                "11.000",
                Some(worker),
                &format!(
                    "{}worker #3 (t){}shell_run {{}}.\nWhy it asks: rules.",
                    agents::ASK,
                    agents::ASK_FOR
                ),
            )?;
            user(
                manager,
                "12.000",
                Some(worker),
                "Worker #3 (t) stopped without a final answer: Stopped.",
            )?;
            review(manager, "12.500", ("review", None, None, 250))?;
            let kept: i64 = conn.query_row(
                "SELECT MIN(id) FROM chat_entries WHERE session_id = ?1 AND kind = 'assistant'",
                [manager],
                |row| row.get(0),
            )?;
            conn.execute(
                "INSERT INTO chat_entries (session_id, kind, text, model, provider, first_kept_id,
                                           tokens_before, cost_nanos, call_ms, created_at)
                 VALUES (?1, 'compaction', 'Summary', 'vendor/model', 'openrouter', ?2, 9000, 3000,
                         900, ?3)",
                params![manager, kept, at("13.000")],
            )?;
            user(
                SESSION,
                "14.000",
                Some(manager),
                "Report from manager #2 (t):\n\nDone.",
            )?;
            Ok(())
        })
        .await
        .unwrap();
        Tree { manager, worker }
    }

    async fn team_of_tree(h: &Harness, id: i64, query: &str) -> Value {
        let (status, body) = call(
            &app(h),
            Method::GET,
            &format!("/sessions/{id}/team{query}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    /// Each event as the session it is in and what it is, a message with its sort.
    fn described(team: &Value) -> Vec<(i64, String)> {
        team["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| {
                let what = &event["what"];
                let kind = what["kind"].as_str().unwrap();
                let name = match what.get("sort") {
                    Some(sort) => format!("{kind}/{}", sort.as_str().unwrap()),
                    None => kind.to_owned(),
                };
                (event["session"].as_i64().unwrap(), name)
            })
            .collect()
    }

    #[tokio::test]
    async fn any_agent_gives_its_trees_root_and_another_account_gets_404() {
        let h = harness(vec![]).await;
        let tree = fixture(&h).await;

        for id in [SESSION, tree.manager, tree.worker] {
            let team = team_of_tree(&h, id, "").await;
            assert_eq!(team["root"], SESSION, "asked for {id}");
            let agents: Vec<(i64, i64)> = team["agents"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| {
                    (
                        a["agent"]["id"].as_i64().unwrap(),
                        a["agent"]["level"].as_i64().unwrap(),
                    )
                })
                .collect();
            assert_eq!(agents, [(SESSION, 0), (tree.manager, 1), (tree.worker, 2)]);
        }

        let bob =
            h.db.call(|conn| Ok(insert_user(conn, "bob@example.com")))
                .await
                .unwrap();
        for id in [SESSION, tree.worker, 999] {
            let uri = format!("/sessions/{id}/team");
            let (status, _) = call(&app_as(&h, bob), Method::GET, &uri, None).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
        }
        for query in [
            "?window=lately",
            "?after=1.2",
            "?after=a.b.c",
            "?after=1.2.3.4",
            "?after=-1.0.0",
        ] {
            let uri = format!("/sessions/{SESSION}/team{query}");
            let (status, _) = call(&app(&h), Method::GET, &uri, None).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}");
        }
    }

    #[tokio::test]
    async fn every_kind_of_event_appears_in_time_order_with_messages_sorted() {
        let h = harness(vec![]).await;
        let tree = fixture(&h).await;
        let (m, w) = (tree.manager, tree.worker);

        let team = team_of_tree(&h, SESSION, "?window=all").await;
        let expected = [
            (SESSION, "message/yours"),
            (SESSION, "call"),
            (m, "message/brief"),
            (m, "call"),
            (m, "review"),
            (m, "tool"),
            (w, "message/brief"),
            (w, "review"),
            (w, "review"),
            (w, "notice"),
            (m, "message/ask"),
            (m, "message/report"),
            (m, "review"),
            (m, "compaction"),
            (SESSION, "message/report"),
        ];
        let expected: Vec<(i64, String)> = expected
            .iter()
            .map(|(s, k)| (*s, (*k).to_owned()))
            .collect();
        assert_eq!(described(&team), expected);
        assert_eq!(team["left_out"], 0);

        let at = |n: usize| &team["events"][n];
        // Your message: its first line only. An agent's: what it says, past the line that names
        // its sender, and an ask's call; a report with no such line is all its own.
        assert_eq!(at(0)["what"]["head"], "Build it");
        assert_eq!(
            [2, 6, 10, 11, 14].map(|n| at(n)["what"]["head"].clone()),
            [
                json!("Do it"),
                json!("Go"),
                json!("shell_run {}."),
                json!("Worker #3 (t) stopped without a final answer: Stopped."),
                json!("Done.")
            ]
        );
        assert_eq!(at(0)["what"]["from"], Value::Null);
        // A call with no `call_ms` takes the time since the entry before it, and says so.
        assert_eq!(
            (&at(1)["ms"], &at(1)["measured"], &at(1)["at"]),
            (
                &json!(3_000),
                &json!(false),
                &json!("2026-01-01T10:00:03.000Z")
            )
        );
        // One with it is measured, and says what it was, cost and which tools it called.
        assert_eq!(
            (&at(3)["ms"], &at(3)["measured"]),
            (&json!(1_200), &json!(true))
        );
        let call_what = &at(3)["what"];
        assert_eq!(
            (
                &call_what["model"],
                &call_what["provider"],
                &call_what["cost"],
                &call_what["tools"]
            ),
            (
                &json!("vendor/model"),
                &json!("openrouter"),
                &json!(2_000),
                &json!(["shell_run"])
            )
        );
        assert_eq!(
            (
                &call_what["prompt_tokens"],
                &call_what["cached_tokens"],
                &call_what["completion_tokens"]
            ),
            (&json!(100), &json!(60), &json!(20))
        );
        // The review of that call, and its result with the start of its arguments, how long it
        // ran and its paid work.
        let review = &at(4)["what"];
        assert_eq!(
            (
                &review["call_id"],
                &review["stage"],
                &review["risk"],
                &review["screen_p"]
            ),
            (&json!("c2"), &json!("review"), &json!("low"), &json!(0.6))
        );
        assert_eq!(
            (&review["cost"], &review["screen_cost"], &at(4)["ms"]),
            (&json!(270), &json!(20), &json!(300))
        );
        let tool = &at(5)["what"];
        assert_eq!(
            (
                &tool["call_id"],
                &tool["tool"],
                &tool["head"],
                &tool["is_error"],
                &tool["error"],
                &tool["spend"]
            ),
            (
                &json!("c2"),
                &json!("shell_run"),
                &json!(r#"{"command":"ls -la"}"#),
                &json!(false),
                &Value::Null,
                &json!(5_000)
            )
        );
        assert_eq!(
            (&at(5)["ms"], &at(5)["measured"]),
            (&json!(450), &json!(true))
        );
        // A review from before `screen_nanos` has none to show; a rule-less direct one no rating.
        assert_eq!(
            (&at(7)["what"]["screen_cost"], &at(7)["what"]["stage"]),
            (&Value::Null, &json!("screen"))
        );
        assert_eq!(at(12)["what"]["screen_p"], Value::Null);
        assert_eq!(at(9)["what"]["text"], "Stopped: out of budget");
        // Who sent the briefs, the ask and the reports.
        assert_eq!(
            [
                at(2)["what"]["from"].clone(),
                at(6)["what"]["from"].clone(),
                at(10)["what"]["from"].clone(),
                at(14)["what"]["from"].clone()
            ],
            [json!(SESSION), json!(m), json!(w), json!(m)]
        );
        // The compaction's summary call, measured.
        assert_eq!(
            (
                &at(13)["what"]["tokens_before"],
                &at(13)["ms"],
                &at(13)["measured"]
            ),
            (&json!(9_000), &json!(900), &json!(true))
        );
    }

    /// A message a chat sends itself, a timer's or a background command's end, is neither yours
    /// nor a report: it doesn't start a run either.
    #[tokio::test]
    async fn a_timers_message_is_a_wake() {
        let h = harness(vec![]).await;
        let tree = fixture(&h).await;
        let worker = tree.worker;
        h.db.call(move |conn| {
            conn.execute(
                "INSERT INTO chat_entries (session_id, kind, text, from_session_id, created_at)
                 VALUES (?1, 'user', 'Timer', ?1, '2026-01-01T10:15:00.000Z')",
                [worker],
            )
        })
        .await
        .unwrap();

        let team = team_of_tree(&h, SESSION, "").await;
        assert_eq!(team["window_start"], "2026-01-01T10:00:00.000Z");
        assert_eq!(
            described(&team).last(),
            Some(&(worker, "message/wake".to_owned()))
        );
    }

    /// A failed tool says why in its result, and the event carries its first line.
    #[tokio::test]
    async fn a_failed_tool_says_why_in_a_line() {
        let h = harness(vec![]).await;
        let tree = fixture(&h).await;
        let worker = tree.worker;
        h.db.call(move |conn| {
            conn.execute(
                "INSERT INTO chat_entries (session_id, kind, text, tool_call_id, tool_name,
                                           is_error, duration_ms, created_at)
                 VALUES (?1, 'tool_result', 'shell_run: no such folder\n\nTried /tmp/x.', 'c9',
                         'shell_run', 1, 20, '2026-01-01T10:00:20.000Z')",
                [worker],
            )
        })
        .await
        .unwrap();

        let team = team_of_tree(&h, SESSION, "?window=all").await;
        let what = &team["events"].as_array().unwrap().last().unwrap()["what"];
        assert_eq!(
            (&what["kind"], &what["is_error"], &what["error"]),
            (
                &json!("tool"),
                &json!(true),
                &json!("shell_run: no such folder")
            )
        );
    }

    #[tokio::test]
    async fn the_totals_split_jevs_screens_from_the_reviewers_and_cover_the_window() {
        let h = harness(vec![]).await;
        fixture(&h).await;

        let totals = team_of_tree(&h, SESSION, "?window=all").await["totals"].clone();
        // Calls and the compaction: 1,000 + 2,000 + 3,000. Jev: three reviews saw a screen, 20 +
        // 20 and, for the row from before `screen_nanos`, all of its 30. The reviewer judged two
        // (the one Jev passed on, and the one the rules sent), 570 - 70 of the sentinel's 570.
        assert_eq!(
            totals,
            json!({
                "models": 6_000, "screens": 3, "screen_cost": 70,
                "reviews": 2, "review_cost": 500, "tools": 5_000,
            })
        );
    }

    #[tokio::test]
    async fn the_run_window_starts_at_your_newest_message_anywhere_in_the_tree() {
        let h = harness(vec![]).await;
        let tree = fixture(&h).await;

        // Without a newer message of yours, the run starts at your first one here.
        let team = team_of_tree(&h, SESSION, "").await;
        assert_eq!(team["window_start"], "2026-01-01T10:00:00.000Z");
        assert_eq!(team["events"].as_array().unwrap().len(), 15);
        let all = team_of_tree(&h, SESSION, "?window=all").await;
        assert_eq!(all["window_start"], "2026-01-01T09:00:00.000Z");

        // You write to the manager, below the root: the run starts there, and what was spent
        // before it is no longer in the totals.
        let manager = tree.manager;
        h.db.call(move |conn| {
            conn.execute(
                "INSERT INTO chat_entries (session_id, kind, text, created_at)
                 VALUES (?1, 'user', 'Again', '2026-01-01T10:05:00.000Z')",
                [manager],
            )
        })
        .await
        .unwrap();
        let team = team_of_tree(&h, tree.worker, "?window=run").await;
        assert_eq!(team["window_start"], "2026-01-01T10:05:00.000Z");
        assert_eq!(described(&team), [(manager, "message/yours".to_owned())]);
        assert_eq!(
            team["totals"],
            json!({
                "models": 0, "screens": 0, "screen_cost": 0,
                "reviews": 0, "review_cost": 0, "tools": 0,
            })
        );
        // The whole history is still there under `all`.
        let all = team_of_tree(&h, SESSION, "?window=all").await;
        assert_eq!(all["events"].as_array().unwrap().len(), 16);
        assert_eq!(all["totals"]["models"], 6_000);
    }

    #[tokio::test]
    async fn a_cursor_returns_only_what_is_new_and_the_totals_stay_whole() {
        let h = harness(vec![]).await;
        let tree = fixture(&h).await;
        let first = team_of_tree(&h, SESSION, "?window=all").await;
        let cursor = first["cursor"].as_str().unwrap().to_owned();
        assert!(
            Cursor::parse(&cursor).is_some_and(|c| c.entries > 0 && c.reviews > 0 && c.spend > 0)
        );

        // Nothing new: nothing listed, the same cursor.
        let same = team_of_tree(&h, SESSION, &format!("?window=all&after={cursor}")).await;
        assert_eq!(
            (same["events"].as_array().unwrap().len(), &same["cursor"]),
            (0, &json!(cursor))
        );
        assert_eq!(same["totals"], first["totals"]);

        // A reply, a review of its call and paid work, each from a table of its own.
        let worker = tree.worker;
        h.db.call(move |conn| {
            conn.execute_batch(&format!(
                "INSERT INTO chat_entries (session_id, kind, text, created_at)
                     VALUES ({worker}, 'notice', 'Again', '2026-01-01T10:01:00.000Z');
                 INSERT INTO tool_reviews (session_id, call_id, tool_name, arguments, stage,
                                           verdict, reason, cost_nanos, ms, created_at)
                     VALUES ({worker}, 'x', 'shell_run', '{{}}', 'rule', 'deny', 'no', 0, 1,
                             '2026-01-01T10:01:01.000Z');
                 INSERT INTO tool_spend (session_id, call_id, provider, calls, cost_nanos, created_at)
                     VALUES ({worker}, 'x', 'tavily', 1, 700, '2026-01-01T10:01:02.000Z');"
            ))
        })
        .await
        .unwrap();
        let next = team_of_tree(&h, SESSION, &format!("?window=all&after={cursor}")).await;
        assert_eq!(
            described(&next),
            [(worker, "notice".to_owned()), (worker, "review".to_owned())]
        );
        assert_eq!(next["left_out"], 0);
        assert_ne!(next["cursor"], json!(cursor));
        // The totals are the window's, not the new rows': the paid work is counted again.
        assert_eq!(next["totals"]["tools"], 5_700);
        assert_eq!(next["totals"]["models"], 6_000);
        // A cursor from the answer after that leaves nothing.
        let after = next["cursor"].as_str().unwrap();
        let none = team_of_tree(&h, SESSION, &format!("?window=all&after={after}")).await;
        assert!(none["events"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_answer_lists_the_newest_events_and_counts_the_ones_it_leaves_out() {
        let h = harness(vec![]).await;
        make_foreman(&h, SESSION, 10_000_000).await;
        // 2,000 notices and one more, a millisecond apart.
        h.db.call(|conn| {
            conn.execute_batch(
                "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 2000)
                 INSERT INTO chat_entries (session_id, kind, text, created_at)
                 SELECT 1, 'notice', 'n' || i,
                        strftime('%Y-%m-%dT%H:%M:%fZ', 1767261600 + i / 1000.0, 'unixepoch')
                 FROM n;
                 UPDATE chat_sessions SET created_at = '2026-01-01T09:00:00.000Z' WHERE id = 1;",
            )
        })
        .await
        .unwrap();
        let team = team_of_tree(&h, SESSION, "?window=all").await;
        let events = team["events"].as_array().unwrap();
        assert_eq!((events.len(), &team["left_out"]), (TEAM_EVENTS, &json!(1)));
        // The oldest is the one cut.
        assert_eq!(events[0]["what"]["text"], "n1");
        assert_eq!(events[TEAM_EVENTS - 1]["what"]["text"], "n2000");
    }

    #[tokio::test]
    async fn an_agent_with_a_running_turn_is_live_and_the_others_are_not() {
        let g = gated(vec![text_reply("Done.")]);
        let h = priced_harness(vendor_model_prices(), g.replies).await;
        make_foreman(&h, SESSION, 100_000_000).await;
        let manager = hire(&h, SESSION, "manager", 1_000_000).await;
        let worker = hire(&h, manager, "worker", 100_000).await;

        h.chat
            .send(h.user, SESSION, "go on".into(), None)
            .await
            .unwrap();
        g.arrived.wait(0).await;
        let team = team_of_tree(&h, worker, "").await;
        let lives: Vec<Value> = team["agents"]
            .as_array()
            .unwrap()
            .iter()
            .map(|agent| agent["live"].clone())
            .collect();
        let root = &team["agents"][0];
        assert_eq!(root["agent"]["state"]["kind"], "working");
        // It made no call yet, and its live segment starts at its newest entry.
        assert_eq!(
            lives[0],
            json!({ "since": root["agent"]["last_active"], "waiting_for_slot": false })
        );
        assert_eq!(&lives[1..], [Value::Null, Value::Null]);

        g.gates[0].notify_one();
        h.chat.wait_for_turn(SESSION).await;
        let team = team_of_tree(&h, SESSION, "").await;
        assert!(
            team["agents"]
                .as_array()
                .unwrap()
                .iter()
                .all(|a| a["live"].is_null())
        );
    }

    #[tokio::test]
    async fn a_turn_waiting_for_a_slot_is_live_and_says_so() {
        let g = gated((0..5).map(|n| text_reply(&format!("reply {n}"))).collect());
        let h = priced_harness(vendor_model_prices(), g.replies).await;
        make_foreman(&h, SESSION, 100_000_000).await;
        hire(&h, SESSION, "manager", 1_000_000).await;
        // Four other turns of the team hold its four slots.
        let mut others = Vec::new();
        for _ in 0..4 {
            others.push(h.new_session("vendor/model").await);
        }
        fill(&h, &g.arrived, &others).await;
        h.chat
            .send(h.user, SESSION, "fifth".into(), None)
            .await
            .unwrap();
        waiting(&h, SESSION).await;

        let team = team_of_tree(&h, SESSION, "").await;
        assert_eq!(team["agents"][0]["live"]["waiting_for_slot"], true);
        assert_eq!(team["agents"][1]["live"], Value::Null);

        for gate in &g.gates {
            gate.notify_one();
        }
        h.chat.wait_idle().await;
    }

    /// The next event within 2 s: a change in the tree sends `list_changed`, which wakes the
    /// stream well before its `SESSIONS_CHECK`.
    async fn soon(stream: &mut EventStream) -> Value {
        let next = tokio::time::timeout(Duration::from_secs(2), stream.next());
        let event = next.await.expect("within 2 s").expect("the stream goes on");
        assert_eq!(event.kind, "team");
        event.data
    }

    #[tokio::test]
    async fn the_stream_sends_a_full_team_then_what_is_new_and_starts_over_for_a_new_window() {
        let h = harness(vec![]).await;
        let tree = fixture(&h).await;
        let uri = format!("/sessions/{}/team/events", tree.worker);
        let mut stream = EventStream::open_at(&app(&h), &uri, &[]).await;

        // The first is the whole of the run.
        let first = soon(&mut stream).await;
        assert_eq!(first["events"].as_array().unwrap().len(), 15);
        assert_eq!(first["window_start"], "2026-01-01T10:00:00.000Z");

        // A new entry sends the events after it, with the agents and totals whole.
        let worker = tree.worker;
        h.db.call(move |conn| {
            conn.execute(
                "INSERT INTO chat_entries (session_id, kind, text, created_at)
                 VALUES (?1, 'notice', 'Again', '2026-01-01T10:01:00.000Z')",
                [worker],
            )
        })
        .await
        .unwrap();
        h.chat.list_changed();
        let second = soon(&mut stream).await;
        assert_eq!(described(&second), [(worker, "notice".to_owned())]);
        assert_ne!(second["cursor"], first["cursor"]);
        assert_eq!(second["agents"].as_array().unwrap().len(), 3);
        assert_eq!(second["totals"], first["totals"]);

        // Nothing changed: nothing is sent.
        h.chat.list_changed();
        let quiet = tokio::time::timeout(Duration::from_millis(300), stream.next()).await;
        assert!(quiet.is_err(), "{quiet:?}");

        // Your message below the root moves the window. What the new run holds from before the
        // cursor (stored times that are later than its start) is sent again: a full `Team`.
        let manager = tree.manager;
        h.db.call(move |conn| {
            conn.execute(
                "INSERT INTO chat_entries (session_id, kind, text, created_at)
                 VALUES (?1, 'user', 'Again', '2026-01-01T10:00:12.700Z')",
                [manager],
            )
        })
        .await
        .unwrap();
        h.chat.list_changed();
        let third = soon(&mut stream).await;
        assert_eq!(third["window_start"], "2026-01-01T10:00:12.700Z");
        assert_eq!(
            described(&third),
            [
                (manager, "message/yours".to_owned()),
                (manager, "compaction".to_owned()),
                (SESSION, "message/report".to_owned()),
                (worker, "notice".to_owned()),
            ]
        );

        // Another account can't open it.
        let bob =
            h.db.call(|conn| Ok(insert_user(conn, "bob@example.com")))
                .await
                .unwrap();
        let theirs = Request::builder().uri(&uri).body(Body::empty()).unwrap();
        let response = app_as(&h, bob).oneshot(theirs).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
}
