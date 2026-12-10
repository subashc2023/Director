//! One model call of a turn: the budget hold, the context estimate, compaction, the call and its
//! retries.

use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use futures_util::FutureExt;
use serde_json::Value;
use tokio::sync::watch;
use tokio::time::Instant;

use super::live::{Live, NEXT_CALL};
use super::prompt::{request_head, tool_chars};
use super::turn::{TurnStats, notice};
use super::turns::{StopReason, stop_asked, stop_reason, stopped};
use crate::agents;
use crate::auth::UserId;
use crate::budget;
use crate::chat::calls::fanout;
use crate::chat::{Chat, MAX_RETRY_WAIT, MODEL_ATTEMPTS, NOT_IN_TEAM};
use crate::chat_completions::{
    Call, CallOptions, ChatError, Completion, Delta, FinishReason, Message,
};
use crate::chat_store::{self, CompactionSource, NewCompaction};
use crate::compaction::{self, Compactor, Made, Transcript};
use crate::db::Db;
use crate::files;
use crate::inference::{Ended, Inference, Route};
use crate::keys::Keys;
use crate::machines::OnMachine;
use crate::money::UsdNanos;
use crate::pool::keys::{self as key_balances, KeyBalance};
use crate::providers::{self, Base, DEFAULT_PROVIDER, ProviderDef};
use crate::sessions::{self, Paused};
use crate::storage;
use crate::teams::Team;
use crate::tiers::{self, Tier};
use crate::tools;

/// What the session's next model call is made from, read as one: its branch's system prompt and
/// tools (`request_head`), its history, and its settings. The turn and `Chat::next_request` both
/// build from it.
pub(in crate::chat) fn read_request(
    conn: &rusqlite::Connection,
    session: i64,
    keys: &Keys,
) -> rusqlite::Result<(chat_store::Frozen, Vec<Message>, sessions::Settings)> {
    let history = chat_store::history(conn, session)?;
    let settings = sessions::settings(conn, session)?;
    let head = request_head(conn, &settings, history.frozen, keys)?;
    Ok((head, history.messages, settings))
}

/// A call's messages: the system prompt, one message per part (`Frozen::segments`), then the
/// history.
pub(in crate::chat) fn request_messages(
    head: &chat_store::Frozen,
    history: Vec<Message>,
) -> Vec<Message> {
    let mut messages: Vec<Message> = head
        .segments()
        .into_iter()
        .map(|part| Message::System(part.to_owned()))
        .collect();
    messages.extend(history);
    messages
}

/// `call`'s messages and options as `route` is sent them. Without files, as they are. With files,
/// those the call can't carry become lines (`files::fit`), the rest are read from the store when
/// `read` (a call; the request view shows them as stored), and OpenRouter is told whether the
/// model reads PDFs itself (`CallOptions::native_pdfs`).
pub(in crate::chat) async fn with_files<'a>(
    chat: &Chat,
    route: &Route,
    call: &Call<'a>,
    read: bool,
) -> Result<(Cow<'a, [Message]>, CallOptions), ChatError> {
    if !files::any(call.messages) {
        return Ok((Cow::Borrowed(call.messages), call.options));
    }
    let reads = chat.inference.reads(route, call.model).await;
    let native_pdfs = chat.inference.native_pdfs(route, call.model).await;
    let mut messages = call.messages.to_vec();
    files::fit(&mut messages, reads);
    if read {
        let store = Arc::clone(&chat.files);
        messages = tokio::task::spawn_blocking(move || {
            files::read_in(&store, &mut messages).map(|()| messages)
        })
        .await
        .expect("reading files never panics")
        .map_err(ChatError::MissingFile)?;
    }
    let options = CallOptions {
        native_pdfs,
        ..call.options
    };
    Ok((Cow::Owned(messages), options))
}

/// The tokens a call's system prompt and tools take, by the estimate compaction uses.
pub(super) fn head_tokens(head: &chat_store::Frozen) -> u32 {
    compaction::tokens(head.system.chars().count())
        .saturating_add(compaction::tokens(tool_chars(&head.tools)))
}

/// A call's options: the session's, with the session as the conversation its provider caches
/// prompts under.
pub(in crate::chat) fn call_options(session: i64, settings: &sessions::Settings) -> CallOptions {
    CallOptions {
        conversation: Some(session),
        ..settings.options
    }
}

/// The shortest a call's reply limit is cut to so that its budget can pay for it
/// (`Turn::reserve`), unless the session's own limit is shorter. Below it, a reply that thinks
/// first often runs out before it says or does anything, and is dropped (`thought_too_long_note`),
/// so the call would more likely be wasted than useful; at it, a reply has room to think and to
/// write a tool call of a page or two.
pub(in crate::chat) const SMALLEST_REPLY_TOKENS: u32 = 4_096;

/// The most tokens a summary call's reply may use, thinking included, where its model takes that
/// many and its window has room (`summary_options`), and a chat's that sets no limit
/// (`default_reply_limit`). 8,192 is too few for a model that thinks first over a long
/// conversation: in the swarm eval's run 10 the fast tier thought through all 8,192 and wrote no
/// summary, and a manager writing five briefs in one reply was cut (run 8).
pub(super) const SUMMARY_REPLY_TOKENS: u32 = 32_768;

/// A summary call's `options`: a reply limit of `SUMMARY_REPLY_TOKENS`, or less where the model
/// takes fewer (`max_output`, its own most) or its `window` is small (an eighth of it), and never
/// less than `options`' own. Unchanged when the model's most isn't known, since a provider refuses
/// a limit its model can't take.
pub(super) fn summary_options(
    options: CallOptions,
    window: u32,
    max_output: Option<u32>,
) -> CallOptions {
    let Some(most) = max_output else {
        return options;
    };
    let limit = SUMMARY_REPLY_TOKENS
        .min(most)
        .min(window / 8)
        .max(options.output_limit());
    with_reply_limit(options, limit)
}

/// A chat's `options` with the reply limit its calls get when it sets none: a summary call's
/// (`summary_options`), so 32,768 tokens or less where its model takes fewer or its `window` is
/// small, and `DEFAULT_MAX_OUTPUT_TOKENS` when the model's most isn't known. A limit it sets is
/// kept.
pub(in crate::chat) fn default_reply_limit(
    options: CallOptions,
    window: u32,
    max_output: Option<u32>,
) -> CallOptions {
    match options.max_output_tokens {
        Some(_) => options,
        None => summary_options(options, window, max_output),
    }
}

/// `settings` with the reply limit its calls get (`default_reply_limit`), from its model's window
/// and most on its route; unchanged when it sets one or can't be called now.
pub(in crate::chat) async fn with_default_reply_limit(
    inference: &Inference,
    mut settings: sessions::Settings,
) -> sessions::Settings {
    if settings.options.max_output_tokens.is_some() {
        return settings;
    }
    let Ok(route) = callable(&settings) else {
        return settings;
    };
    let window = window_of(inference, &route, &settings.model).await;
    let most = inference.max_output(&route, &settings.model).await;
    settings.options = default_reply_limit(settings.options, window, most);
    settings
}

/// `options` with the reply limit `Turn::reserve` gave: unchanged when it is already theirs.
pub(super) fn with_reply_limit(options: CallOptions, limit: u32) -> CallOptions {
    match limit == options.output_limit() {
        true => options,
        false => CallOptions {
            max_output_tokens: Some(limit),
            ..options
        },
    }
}

/// What a turn's model calls work with: where they are stored, made and shown, and when they
/// stop.
pub(super) struct Turn<'a> {
    /// For what the chat's calls need besides `db` and `inference`: the fast tier's model.
    pub(super) chat: &'a Chat,
    pub(super) db: &'a Db,
    pub(super) inference: &'a Arc<Inference>,
    pub(super) session: i64,
    pub(super) stop: &'a watch::Receiver<Option<StopReason>>,
    pub(super) live: &'a watch::Sender<Live>,
    /// `TurnLimits::first_retry_wait`.
    pub(super) first_retry_wait: Duration,
}

/// How a model call, its retries included, ended.
pub(super) enum Called {
    Replied(Completion),
    /// Stop cut it as it streamed: what had streamed is in `live`. `cost` as `Ended::Stopped`'s.
    Cut {
        cost: Option<UsdNanos>,
    },
    /// Stop came during a wait between attempts; a notice says so.
    Stopped,
    /// It failed in a way that doesn't pass, or on its last attempt.
    Failed(ChatError),
}

/// Why a call waits for money: its team's pool, or its team's key (`pool::keys`).
enum Short {
    Pool(budget::Short),
    Key(KeyBalance),
}

/// How a chat waiting on `provider`'s key goes on: OpenRouter's balance is read once a minute
/// while it is empty, where the team has a management key; any other's is entered.
fn topped_up(provider: &str) -> &'static str {
    if provider == DEFAULT_PROVIDER {
        "It goes on within a minute or two of the key having money again, if the team has an \
         OpenRouter management key; otherwise once what it has is entered in Settings."
    } else {
        "It goes on once it is topped up and what it has is entered in Settings."
    }
}

/// How a compaction ended.
pub(super) enum Compacted {
    /// Stored.
    Done,
    /// The branch is no longer than what a compaction keeps (`compaction::first_kept`).
    NothingToDo,
    /// Stop came; a notice says so, and nothing was stored.
    Stopped,
    /// The summary call failed, or gave no summary: why, for a notice.
    Failed(String),
    /// The summary call wasn't made: the session's budget can't hold it (`Turn::reserve`). The
    /// notice to write.
    Refused(String),
}

impl Turn<'_> {
    /// Makes `call` on `route`, trying again after a failure that passes (`retry_wait`) with a
    /// notice each time. Each attempt has its own call number, so a client drops what a failed one
    /// streamed. The reply's `call_ms` runs from the first attempt, so a slot waited for before
    /// the call isn't in it, and the retries and their waits are.
    pub(super) async fn call_model(
        &self,
        route: &Route,
        call: &Call<'_>,
    ) -> rusqlite::Result<Called> {
        // Once for all attempts: the files are read before the first.
        let (messages, options) = match with_files(self.chat, route, call, true).await {
            Ok(prepared) => prepared,
            Err(err) => return Ok(Called::Failed(err)),
        };
        let call = &Call {
            messages: &messages,
            options,
            ..*call
        };
        let next_call = || {
            self.live.send_replace(Live {
                call: NEXT_CALL.fetch_add(1, Ordering::Relaxed),
                ..Live::default()
            })
        };
        // A ticket's call to a machine's model waits for its lane; Stop cuts the wait.
        let _lane = match self.ticket_lane(route).await? {
            Some(lane) => {
                tokio::select! {
                    permit = lane.acquire_owned() => Some(permit.expect("never closed")),
                    reason = stopped(self.stop) => {
                        notice(self.db, self.session, format!("{}.", reason.stopped())).await?;
                        return Ok(Called::Stopped);
                    }
                }
            }
            None => None,
        };
        let started = Instant::now();
        let mut attempt = 1;
        loop {
            next_call();
            let ended = self
                .inference
                .complete(route, call, stopped(self.stop).map(drop))
                .await;
            let err = match ended {
                Ok(Ended::Replied(mut reply)) => {
                    let took = started.elapsed().as_millis();
                    reply.call_ms = Some(u32::try_from(took).unwrap_or(u32::MAX));
                    return Ok(Called::Replied(reply));
                }
                Ok(Ended::Stopped { cost }) => return Ok(Called::Cut { cost }),
                Err(err) => err,
            };
            tracing::warn!(session = self.session, attempt, error = %err, "model call failed");
            let Some(wait) = retry_wait(&err, attempt, self.first_retry_wait) else {
                if let ChatError::PaymentRequired(_) = err {
                    key_balances::refused_for_credit(self.db, route.team.id, route.provider.id)
                        .await;
                }
                return Ok(Called::Failed(err));
            };
            let streamed = {
                let live = self.live.borrow();
                !live.text.is_empty() || !live.thinking.is_empty()
            };
            next_call();
            let why = retry_notice(&err, wait, attempt, streamed);
            notice(self.db, self.session, why).await?;
            tokio::select! {
                () = tokio::time::sleep(wait) => attempt += 1,
                reason = stopped(self.stop) => {
                    notice(self.db, self.session, format!("{}.", reason.stopped())).await?;
                    return Ok(Called::Stopped);
                }
            }
        }
    }

    /// The lanes of `route`'s machine a ticket's calls share (`Chat::ticket_lanes`), when the
    /// call is to a machine's model and the session works for a running ticket.
    async fn ticket_lane(
        &self,
        route: &Route,
    ) -> rusqlite::Result<Option<Arc<tokio::sync::Semaphore>>> {
        let Some(machine) = route.machine.as_ref().map(|machine| machine.id) else {
            return Ok(None);
        };
        let session = self.session;
        let ticket = self
            .db
            .call(move |conn| crate::tickets::in_ticket(conn, session))
            .await?;
        if !ticket {
            return Ok(None);
        }
        let mut lanes = self
            .chat
            .ticket_lanes
            .lock()
            .unwrap_or_else(|_| crate::poison::exit_on_poison("the ticket lanes"));
        let lane = lanes
            .entry(machine)
            .or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(crate::chat::TICKET_LANES)));
        Ok(Some(Arc::clone(lane)))
    }

    /// Holds the most the next model call can cost against the pool of the session's team, when
    /// it is in one (`budget::reserve`): a call to `model` on `route` with a prompt of about
    /// `prompt_tokens` and a reply of up to `most` tokens, or as many as what is left can pay
    /// for (`budget::room`), but not under `least`. With `extends`, the call sends the branch's
    /// conversation as its previous call did, and more: while that call's prompt is in the
    /// provider's cache (`chat_store::warm_prompt`), its part is held at the cache read price. `Ok` with that reply limit, which the call
    /// must use. Storing the call's reply, or the turn's end, lets go of the hold. `Err` with the
    /// notice when the call can't be made: the account's chats are full
    /// (`storage::chats_stopped`; nothing is paused, so each turn an agent's message starts ends
    /// here at once), or what it could cost isn't known, or even a reply of `least` doesn't fit
    /// what is left. The session is then paused (`Paused::Budget`), so no agent's message starts
    /// its next turn, unless only what other calls in flight hold is short: their agents'
    /// reports, once they land, start it again.
    pub(super) async fn reserve(
        &self,
        settings: &sessions::Settings,
        (route, model): (&Route, &str),
        (prompt_tokens, extends): (u32, bool),
        (most, least): (u32, u32),
    ) -> rusqlite::Result<Result<u32, String>> {
        // Every call, a plain chat's and a compaction's included, stops while the account's chats
        // are full: after the step's results are stored, so nothing is left running.
        let (limits, session) = (self.chat.storage, self.session);
        let used = self
            .db
            .call(move |conn| storage::chats_of(conn, limits, session))
            .await?;
        if let Some(why) = storage::chats_stopped(used) {
            return Ok(Err(why));
        }
        if settings.role.is_none() || settings.team.is_none() {
            return Ok(Ok(most));
        }
        let least = least.min(most);
        let session = self.session;
        let cached = match extends {
            true => {
                let key = (route.team.id, route.provider.id, model.to_owned());
                self.db
                    .call(move |conn| {
                        chat_store::warm_prompt(conn, session, (key.0, key.1, &key.2))
                    })
                    .await?
            }
            false => None,
        };
        let prompt = (prompt_tokens, cached.unwrap_or(0));
        let by_reply = match self.inference.worst(route, model, prompt).await {
            Ok(by_reply) => by_reply,
            Err(why) => return self.unpriced(model, &why.to_string()).await.map(Err),
        };
        let (team, provider) = (route.team.id, route.provider.id);
        let held = self
            .db
            .call(move |conn| {
                let tx = conn.transaction()?;
                // In one step with the hold, so the room can't change between them. The team's
                // key, when its balance is known, is room too (`pool::keys`).
                crate::pool::keep_full(&tx, team)?;
                let key = key_balances::get(&tx, team, provider)?;
                let room = match (budget::room(&tx, session)?, key.as_ref()) {
                    (Some(room), Some(key)) => Some(room.min(key.left)),
                    (room, key) => room.or(key.map(|key| key.left)),
                };
                let reply = match room {
                    Some(room) => by_reply.reply_within(room).clamp(least, most),
                    None => most,
                };
                let Some(worst) = by_reply.with_reply(reply) else {
                    return Ok(None);
                };
                let held = match key.filter(|key| worst > key.left) {
                    Some(key) => Err(Short::Key(key)),
                    None => budget::reserve(&tx, session, worst)?.map_err(Short::Pool),
                };
                let waits = match &held {
                    Err(Short::Pool(short)) => !short.held_up,
                    Err(Short::Key(_)) => true,
                    Ok(()) => false,
                };
                if waits {
                    sessions::pause(&tx, session, Paused::Budget)?;
                    crate::pool::wait(&tx, session)?;
                }
                tx.commit()?;
                Ok(Some((reply, worst, held)))
            })
            .await?;
        let Some((reply, worst, held)) = held else {
            let why = "it is past the most a cost can be";
            return self.unpriced(model, why).await.map(Err);
        };
        let label = route.provider.label;
        Ok(held.map(|()| reply).map_err(|short| {
            let short = match short {
                Short::Pool(short) => short,
                Short::Key(key) => {
                    return format!(
                        "Waiting for money: the next call could cost up to ${worst}, and the \
                         team's {label} key has about ${} left. {}",
                        key.left,
                        topped_up(provider)
                    );
                }
            };
            if let Some(hourly) = short.hourly {
                return format!(
                    "Waiting for the next hour: the team's calls have cost ${hourly} this hour, \
                     its most. It goes on at the hour, or now if you say go on in Settings."
                );
            }
            let what_next = match short.held_up {
                true => "while other calls in flight hold the rest. The next report from an \
                         agent goes on once they land, as does your next message."
                    .to_owned(),
                false => match short.topped_out {
                    Some(most) => format!(
                        "left, and this month's top-ups have put in their most of ${most}. It \
                         goes on once money is added in Settings."
                    ),
                    None => "left. It goes on once money is added in Settings.".to_owned(),
                },
            };
            let shortened = match reply < most {
                true => format!(" with its reply cut to {reply} tokens"),
                false => String::new(),
            };
            format!(
                "Waiting for money: the next call could cost up to ${worst}{shortened}, and the \
                 team's pool of ${} has ${} {what_next}",
                short.added, short.left
            )
        }))
    }

    /// A paid provider said the team's key is out of credit (`ChatError::PaymentRequired`), which
    /// `call_model` has already emptied (`pool::keys::out_of_credit`): the session pauses for
    /// money (`Paused::Budget`, `pool::wait`), to go on, its call made again, once the key has
    /// money (`pool::ready`). The notice for it.
    pub(super) async fn out_of_credit(
        &self,
        route: &Route,
        message: &str,
    ) -> rusqlite::Result<String> {
        let session = self.session;
        let provider = route.provider.id;
        self.db
            .call(move |conn| {
                let tx = conn.transaction()?;
                sessions::pause(&tx, session, Paused::Budget)?;
                crate::pool::wait(&tx, session)?;
                tx.commit()
            })
            .await?;
        Ok(format!(
            "Waiting for money: {} says the team's key is out of credit ({message}). {}",
            route.provider.label,
            topped_up(provider)
        ))
    }

    /// Pauses the session (`Paused::Budget`): what a call to `model` could cost isn't known, as
    /// `why` says. The notice for it.
    async fn unpriced(&self, model: &str, why: &str) -> rusqlite::Result<String> {
        let session = self.session;
        self.db
            .call(move |conn| sessions::pause(conn, session, Paused::Budget))
            .await?;
        Ok(format!(
            "Stopped: what a call to {model} could cost isn't known, so the team's pool can't \
             hold it: {why}."
        ))
    }

    /// The branch's context size as the next call would send it (`chat_store::context_estimate`),
    /// for a compaction's `tokens_before`.
    pub(super) async fn estimate(&self) -> rusqlite::Result<u32> {
        let session = self.session;
        let inference = Arc::clone(self.inference);
        self.db
            .call(move |conn| {
                let settings = sessions::settings(conn, session)?;
                let frozen = chat_store::frozen(conn, session)?;
                let head = request_head(conn, &settings, frozen, inference.keys())?;
                chat_store::context_estimate(conn, session, head_tokens(&head))
            })
            .await
    }

    /// Compacts the branch (`compaction`): the session's model summarizes the conversation from
    /// the request its next call would make (`summarize_cached`), or from the transcript of all
    /// but its newest entries when that can't fit (`summarize_transcript`), and the summary is
    /// stored in place of those entries with a fresh system prompt. `window`: the model's, which
    /// each call must fit; `focus`: what the user asked the summary to keep; `tokens_before`: the
    /// estimate that set it off. Every call it makes is counted in `stats` and in the spend,
    /// summary or not.
    pub(super) async fn compact(
        &self,
        settings: &sessions::Settings,
        route: &Route,
        window: u32,
        (focus, tokens_before): (Option<&str>, u32),
        stats: &mut TurnStats,
    ) -> rusqlite::Result<Compacted> {
        let session = self.session;
        let source = self
            .db
            .call(move |conn| chat_store::compaction_source(conn, session))
            .await?;
        let Some(mut source) = source else {
            return Ok(Compacted::NothingToDo);
        };
        let most = self.inference.max_output(route, &settings.model).await;
        let own = Summarizer {
            route: route.clone(),
            model: settings.model.clone(),
            window,
            options: summary_options(call_options(session, settings), window, most),
        };
        let fast = match settings.compactor {
            Compactor::Cached => None,
            Compactor::Fast => match self.fast_tier(settings).await? {
                Ok(fast) => Some(fast),
                Err(why) => {
                    let why = format!("Compacting with this chat's own model: {why}.");
                    notice(self.db, session, why).await?;
                    None
                }
            },
        };
        // What its calls before the summary's cost is a tool's paid work, under this name.
        let paid_as = format!("compaction-{}", source.first_kept);
        let cached = match fast {
            Some(_) => None,
            None => self.summarize_cached(&own, focus, &paid_as, stats).await?,
        };
        let by = fast.as_ref().unwrap_or(&own);
        let summarized = match cached {
            Some(summarized) => summarized,
            None => {
                let source = &mut source;
                self.summarize_transcript(settings, by, (source, focus), &paid_as, stats)
                    .await?
            }
        };
        let (reply, made) = match summarized {
            Ok(summarized) => summarized,
            Err(ended) => return Ok(ended),
        };
        let route = &by.route;
        let (team, provider) = (route.team.id, route.provider.id);
        let machine = route.machine.as_ref().map(|machine| machine.id);
        let summary = written(&reply).filter(|_| reply.tool_calls.is_empty());
        let Some(summary) = summary else {
            let why = match reply.tool_calls.first() {
                Some(call) => format!(
                    "the model called {} instead of writing the summary",
                    call.name
                ),
                None => format!(
                    "the model wrote no summary (finish reason: {:?})",
                    reply.finish_reason
                ),
            };
            // Stored as an empty reply, so its cost counts. No request sends one
            // (`chat_store::history`), and no native content or call goes back to the model.
            let empty = Completion {
                text: None,
                native: None,
                tool_calls: Vec::new(),
                ..reply
            };
            self.db
                .call(move |conn| {
                    let tx = conn.transaction()?;
                    chat_store::insert_assistant(
                        &tx,
                        session,
                        Some(team),
                        provider,
                        machine,
                        &empty,
                    )?;
                    budget::release(&tx, session)?;
                    tx.commit()
                })
                .await?;
            return Ok(Compacted::Failed(why));
        };
        let mut text = compaction::entry_text(summary, &source.transcript, made);
        if reply.finish_reason == FinishReason::Length {
            text.push_str("\n\n(The summary was cut off at the reply's token limit.)");
        }
        // A checkpoint: the fresh prompt takes the prompt data as it is now.
        let (context, unread) = self.chat.settings_context(session, settings).await?;
        let tools = &context.tool_specs;
        if tools.iter().any(|tool| tool.name == "history_search") {
            text.push_str(&compaction::recall_note(source.replaced));
        }
        let new = NewCompaction {
            text,
            first_kept: source.first_kept,
            tokens_before,
            context,
            unread,
        };
        let id = self
            .db
            .call(move |conn| {
                let tx = conn.transaction()?;
                let id = chat_store::insert_compaction(
                    &tx,
                    session,
                    Some(team),
                    provider,
                    machine,
                    &reply,
                    &new,
                )?;
                budget::release(&tx, session)?;
                tx.commit()?;
                Ok(id)
            })
            .await?;
        self.live.send_modify(|live| live.entry = Some(id));
        Ok(Compacted::Done)
    }

    /// Summarizes the branch on `by`, the session's own model, with the call its next turn
    /// would make (`read_request`: the same system prompt, tools, messages and options) and one
    /// more message, `compaction::cached_request`, so the provider reads all but the newest step
    /// from its cache. The tools stay, since changing them would lose it; a reply that calls one
    /// anyway is no summary (`compact`). `None` when the call can't fit: past `threshold` by the
    /// estimate, or refused as too long. Then the transcript takes its place.
    async fn summarize_cached(
        &self,
        by: &Summarizer,
        focus: Option<&str>,
        paid_as: &str,
        stats: &mut TurnStats,
    ) -> rusqlite::Result<Option<Result<(Completion, Made), Compacted>>> {
        let session = self.session;
        let inference = Arc::clone(self.inference);
        let ((head, history, settings), estimate) = self
            .db
            .call(move |conn| {
                let request = read_request(conn, session, inference.keys())?;
                let estimate =
                    chat_store::context_estimate(conn, session, head_tokens(&request.0))?;
                Ok((request, estimate))
            })
            .await?;
        let request = compaction::cached_request(focus);
        let prompt_tokens = estimate.saturating_add(compaction::tokens(request.len()));
        let output_limit = by.options.output_limit();
        if prompt_tokens > compaction::threshold(by.window, output_limit) {
            return Ok(None);
        }
        let least = output_limit.min(SMALLEST_REPLY_TOKENS);
        let held = self
            .reserve(
                &settings,
                (&by.route, &by.model),
                (prompt_tokens, true),
                (output_limit, least),
            )
            .await?;
        let reply_limit = match held {
            Ok(reply_limit) => reply_limit,
            Err(why) => return Ok(Some(Err(Compacted::Refused(why)))),
        };
        let mut messages = request_messages(&head, history);
        messages.push(Message::User(request.into()));
        let on_delta = |delta: Delta<'_>| {
            self.live.send_modify(|live| match delta {
                Delta::Thinking(more) => live.thinking.push_str(more),
                Delta::Text(more) => live.text.push_str(more),
                Delta::Prompt { .. } => {}
            });
        };
        let call = Call {
            model: &by.model,
            options: with_reply_limit(by.options, reply_limit),
            messages: &messages,
            tools: &head.tools,
            on_delta: &on_delta,
        };
        Ok(Some(match self.call_model(&by.route, &call).await? {
            Called::Replied(reply) => {
                stats.count(reply.cost);
                Ok((reply, Made::default()))
            }
            Called::Cut { cost } => {
                stats.count(cost);
                self.pay_for(by, paid_as, Spent::cut(cost)).await?;
                Err(self.stopped_compacting(cost).await?)
            }
            Called::Stopped => Err(Compacted::Stopped),
            Called::Failed(ChatError::Refused { status, message })
                if compaction::is_overflow(status, &message) =>
            {
                return Ok(None);
            }
            Called::Failed(err) => {
                Err(Compacted::Failed(format!("the summary call failed: {err}")))
            }
        }))
    }

    /// The account's fast tier, to summarize a transcript with at its model's default thinking
    /// level and a summary's reply limit (`summary_options`); `Err` with why it can't: none is
    /// set, or its model can't be called now (a harness never can).
    async fn fast_tier(
        &self,
        settings: &sessions::Settings,
    ) -> rusqlite::Result<Result<Summarizer, String>> {
        let (Some(team), Some(user)) = (settings.team, settings.user) else {
            return Ok(Err(NOT_IN_TEAM.to_owned()));
        };
        let (route, model) = match self.chat.fast_route(user, team).await? {
            Ok(fast) => fast,
            Err(why) => return Ok(Err(why)),
        };
        let window = window_of(self.inference, &route, &model).await;
        let most = self.inference.max_output(&route, &model).await;
        let options = CallOptions {
            conversation: Some(self.session),
            ..CallOptions::default()
        };
        Ok(Ok(Summarizer {
            options: summary_options(options, window, most),
            route,
            model,
            window,
        }))
    }

    /// Says Stop came while compacting, after a call it cut that cost `cost`, if reported.
    async fn stopped_compacting(&self, cost: Option<UsdNanos>) -> rusqlite::Result<Compacted> {
        let unreported = match cost {
            Some(_) => "",
            None => ", and the summary call's cost wasn't reported",
        };
        let why = format!(
            "{} while compacting; nothing was compacted{unreported}.",
            stop_reason(self.stop).stopped()
        );
        notice(self.db, self.session, why).await?;
        Ok(Compacted::Stopped)
    }

    /// Summarizes `source`'s transcript on `by`, leaving nothing out: in one call when it fits,
    /// else with its longest tool results shortened first (`shorten`), else in parts, each call
    /// updating the summary of the parts before it. The calls before the last are paid for as
    /// they end, as `paid_as` (`pay_for`); the last one's reply is returned with how it was made,
    /// for the compaction entry. `Err` with how the compaction ended when it couldn't be made.
    async fn summarize_transcript(
        &self,
        settings: &sessions::Settings,
        by: &Summarizer,
        (source, focus): (&mut CompactionSource, Option<&str>),
        paid_as: &str,
        stats: &mut TurnStats,
    ) -> rusqlite::Result<Result<(Completion, Made), Compacted>> {
        let output_limit = by.options.output_limit();
        let previous = source.previous.as_deref();
        let previous_tokens = previous.map_or(0, |text| compaction::tokens(text.len()));
        let whole = compaction::room(by.window, output_limit, previous_tokens, focus);
        let mut made = Made::default();
        let long = (source.transcript).to_shorten(whole, compaction::result_room(by.window));
        if !long.is_empty() {
            let shortened = self
                .shorten(
                    settings,
                    by,
                    (&mut source.transcript, &long),
                    paid_as,
                    stats,
                )
                .await?;
            match shortened {
                Ok(shortened) => made.shortened = shortened,
                Err(ended) => return Ok(Err(ended)),
            }
        }
        let text = source.transcript.text();
        let parts = if compaction::tokens(text.chars().count()) <= whole {
            vec![text]
        } else {
            // Each part's summary to update is the parts' before it, as long as a reply.
            let previous = previous_tokens.max(output_limit);
            let room = compaction::room(by.window, output_limit, previous, focus);
            if room < compaction::MIN_PART_TOKENS {
                return Ok(Err(Compacted::Failed(format!(
                    "{}'s window of {} tokens is too small to summarize this conversation in \
                     parts",
                    by.model, by.window
                ))));
            }
            let room = usize::try_from(room).unwrap_or(usize::MAX);
            source.transcript.parts(room.saturating_mul(4))
        };
        made.parts = parts.len();
        let (last, earlier) = parts
            .split_last()
            .expect("a whole transcript, or one too long for one call, has a part");
        let mut summary = previous.map(str::to_owned);
        for (n, part) in earlier.iter().enumerate() {
            let request = compaction::request(summary.as_deref(), part, focus);
            let reply = match self
                .summary_call(settings, by, request, paid_as, stats)
                .await?
            {
                Ok(reply) => reply,
                Err(ended) => return Ok(Err(ended)),
            };
            self.pay_for(by, paid_as, Spent::of(&reply)).await?;
            let Some(text) = written(&reply) else {
                return Ok(Err(Compacted::Failed(format!(
                    "the model wrote no summary of part {} of {} (finish reason: {:?})",
                    n + 1,
                    parts.len(),
                    reply.finish_reason
                ))));
            };
            summary = Some(text.to_owned());
        }
        let request = compaction::request(summary.as_deref(), last, focus);
        let reply = self
            .summary_call(settings, by, request, paid_as, stats)
            .await?;
        Ok(reply.map(|reply| (reply, made)))
    }

    /// Summarizes the long tool results at `lines` of `transcript` on their own, on `by` at its
    /// lowest thinking level, `fanout::IN_FLIGHT` at a time (`fanout::run_calls`), holding their
    /// worst case together first as `llm_map` does. Each that comes back with a summary is shown
    /// by it from then on; one whose call failed stays whole, for the parts to carry. Paid for
    /// in one row as `paid_as`. Ok with how many were shortened.
    async fn shorten(
        &self,
        settings: &sessions::Settings,
        by: &Summarizer,
        (transcript, lines): (&mut Transcript, &[usize]),
        paid_as: &str,
        stats: &mut TurnStats,
    ) -> rusqlite::Result<Result<usize, Compacted>> {
        let (lines, items): (Vec<usize>, Vec<String>) = lines
            .iter()
            .filter_map(|&line| Some((line, transcript.result_request(line)?)))
            .unzip();
        let prompt = compaction::tokens(compaction::RESULT_PROMPT.len());
        let prompt_tokens = items.iter().fold(0u32, |sum, item| {
            sum.saturating_add(prompt.saturating_add(compaction::tokens(item.len())))
        });
        let calls = u32::try_from(items.len()).unwrap_or(u32::MAX);
        let output_tokens = calls.saturating_mul(compaction::RESULT_SUMMARY_TOKENS);
        let held = self
            .reserve(
                settings,
                (&by.route, &by.model),
                (prompt_tokens, false),
                // One reply per result, none of them shorter.
                (output_tokens, output_tokens),
            )
            .await?;
        if let Err(why) = held {
            return Ok(Err(Compacted::Refused(why)));
        }
        let options = CallOptions {
            effort: self.inference.lowest_effort(&by.route, &by.model).await,
            max_output_tokens: Some(compaction::RESULT_SUMMARY_TOKENS),
            conversation: Some(self.session),
            native_pdfs: false,
        };
        let ran = fanout::run_calls(
            Arc::clone(self.inference),
            (by.route.clone(), by.model.clone(), options),
            (Arc::from(compaction::RESULT_PROMPT), items, false),
            self.stop.clone(),
        )
        .await;
        if ran.out_of_credit {
            key_balances::refused_for_credit(self.db, by.route.team.id, by.route.provider.id).await;
        }
        let spent = Spent {
            calls: ran.calls,
            unpriced: ran.unpriced,
            cost: ran.cost,
            prompt_tokens: ran.prompt_tokens,
            completion_tokens: ran.completion_tokens,
        };
        stats.count_many(spent.calls, spent.unpriced, spent.cost);
        if spent.calls > 0 {
            self.pay_for(by, paid_as, spent).await?;
        }
        if let Some(reason) = stop_asked(self.stop) {
            let why = format!(
                "{} while compacting; nothing was compacted.",
                reason.stopped()
            );
            notice(self.db, self.session, why).await?;
            return Ok(Err(Compacted::Stopped));
        }
        let mut shortened = 0;
        for (line, outcome) in lines.into_iter().zip(ran.outcomes) {
            match outcome {
                crate::fanout::Outcome::Done(Value::String(summary))
                    if !summary.trim().is_empty() =>
                {
                    transcript.shorten(line, &summary);
                    shortened += 1;
                }
                other => {
                    let session = self.session;
                    tracing::warn!(session, ?other, "a long tool result wasn't shortened");
                }
            }
        }
        Ok(Ok(shortened))
    }

    /// A summary call of `request` on `by`, holding its worst case first. Its summary streams
    /// like a reply. `Err` with how the compaction ended when the budget can't hold it, Stop
    /// came (a cut call is paid for as `paid_as`), or it failed.
    async fn summary_call(
        &self,
        settings: &sessions::Settings,
        by: &Summarizer,
        request: String,
        paid_as: &str,
        stats: &mut TurnStats,
    ) -> rusqlite::Result<Result<Completion, Compacted>> {
        let prompt_chars = compaction::SUMMARY_PROMPT.chars().count() + request.chars().count();
        let prompt_tokens = compaction::tokens(prompt_chars);
        let output_limit = by.options.output_limit();
        let least = output_limit.min(SMALLEST_REPLY_TOKENS);
        let held = self
            .reserve(
                settings,
                (&by.route, &by.model),
                (prompt_tokens, false),
                (output_limit, least),
            )
            .await?;
        let reply_limit = match held {
            Ok(reply_limit) => reply_limit,
            Err(why) => return Ok(Err(Compacted::Refused(why))),
        };
        let messages = [
            Message::System(compaction::SUMMARY_PROMPT.to_owned()),
            Message::User(request.into()),
        ];
        let on_delta = |delta: Delta<'_>| {
            self.live.send_modify(|live| match delta {
                Delta::Thinking(more) => live.thinking.push_str(more),
                Delta::Text(more) => live.text.push_str(more),
                Delta::Prompt { .. } => {}
            });
        };
        let call = Call {
            model: &by.model,
            options: with_reply_limit(by.options, reply_limit),
            messages: &messages,
            tools: &[],
            on_delta: &on_delta,
        };
        Ok(match self.call_model(&by.route, &call).await? {
            Called::Replied(reply) => {
                stats.count(reply.cost);
                Ok(reply)
            }
            Called::Cut { cost } => {
                stats.count(cost);
                self.pay_for(by, paid_as, Spent::cut(cost)).await?;
                Err(self.stopped_compacting(cost).await?)
            }
            Called::Stopped => Err(Compacted::Stopped),
            Called::Failed(err) => {
                Err(Compacted::Failed(format!("the summary call failed: {err}")))
            }
        })
    }

    /// Records `spent` on `by`'s calls for a compaction as a tool's paid work, `paid_as`
    /// (`tool_spend`), and lets go of the hold they made.
    async fn pay_for(&self, by: &Summarizer, paid_as: &str, spent: Spent) -> rusqlite::Result<()> {
        let session = self.session;
        let (call_id, model) = (paid_as.to_owned(), by.model.clone());
        let (team, provider) = (by.route.team.id, by.route.provider.id);
        let machine = by.route.machine.as_ref().map(|machine| machine.id);
        self.db
            .call(move |conn| {
                let tx = conn.transaction()?;
                let spend = budget::ToolSpend {
                    call_id: &call_id,
                    team: Some(team),
                    provider,
                    model: Some(&model),
                    machine,
                    calls: spent.calls,
                    unpriced_calls: spent.unpriced,
                    cost: spent.cost,
                    prompt_tokens: Some(spent.prompt_tokens),
                    completion_tokens: Some(spent.completion_tokens),
                };
                budget::record_tool_spend(&tx, session, &spend)?;
                budget::release(&tx, session)?;
                tx.commit()
            })
            .await
    }
}

/// The model a compaction's calls go to, and how they are made.
pub(super) struct Summarizer {
    pub(super) route: Route,
    pub(super) model: String,
    /// Its window, which each call must fit.
    pub(super) window: u32,
    /// The summary calls'; the long results' calls take its lowest thinking level.
    pub(super) options: CallOptions,
}

/// What some of a compaction's calls cost (`Turn::pay_for`).
struct Spent {
    calls: u32,
    /// Of `calls`, those that came with no cost.
    unpriced: u32,
    cost: UsdNanos,
    prompt_tokens: u64,
    completion_tokens: u64,
}

impl Spent {
    fn of(reply: &Completion) -> Spent {
        Spent {
            calls: 1,
            unpriced: u32::from(reply.cost.is_none()),
            cost: reply.cost.unwrap_or(UsdNanos::ZERO),
            prompt_tokens: reply.prompt_tokens.map_or(0, u64::from),
            completion_tokens: reply.completion_tokens.map_or(0, u64::from),
        }
    }

    /// A call Stop cut, which reported no tokens.
    fn cut(cost: Option<UsdNanos>) -> Spent {
        Spent {
            calls: 1,
            unpriced: u32::from(cost.is_none()),
            cost: cost.unwrap_or(UsdNanos::ZERO),
            prompt_tokens: 0,
            completion_tokens: 0,
        }
    }
}

/// A summary call's summary: its text, trimmed; `None` when it wrote none.
fn written(reply: &Completion) -> Option<&str> {
    reply
        .text
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

/// A model choice resolved (`Chat::resolve_choice`).
pub(in crate::chat) struct Resolved {
    pub provider: &'static ProviderDef,
    pub model: String,
    /// For a machine's model, its machine.
    pub machine: Option<OnMachine>,
    /// For a harness, the `on` the choice gave, if any.
    pub harness_on: Option<Option<String>>,
}

impl Chat {
    /// Where `user`'s fast tier is called on `team`'s keys, and its model: for summaries made
    /// apart from a chat's own model (compaction's, memory's). `Err` with why it can't be: none is
    /// set, its model can't be used or called now, or it runs only as a hired worker.
    pub(in crate::chat) async fn fast_route(
        &self,
        user: UserId,
        team: Team,
    ) -> rusqlite::Result<Result<(Route, String), String>> {
        let tiers = self.db.call(move |conn| tiers::load(conn, user)).await?;
        let Some(choice) = tiers.get(Tier::Fast).cloned() else {
            return Ok(Err("no fast tier is set".to_owned()));
        };
        let named = format!("the fast tier, {},", choice.model);
        let resolved = match self.resolve_choice(user, team.id, choice).await? {
            Ok(resolved) => resolved,
            Err(why) => return Ok(Err(format!("{named} can't be used: {why}"))),
        };
        if let Base::Harness(_) = resolved.provider.base {
            return Ok(Err(format!(
                "{named} runs only as a hired worker, on {}",
                resolved.provider.label
            )));
        }
        let route = Route {
            team,
            provider: resolved.provider,
            machine: resolved.machine,
        };
        if let Err(why) = self.inference.ready(&route) {
            return Ok(Err(format!("{named} can't be called now: {why}")));
        }
        Ok(Ok((route, resolved.model)))
    }

    /// What model `choice` (as `agents_overview` lists models) names for `user`'s chats in team
    /// `team`: its provider, its model, and for a machine's model the machine; for a harness, its
    /// `on` as given, which only the hire's machine can check. `Err` with why, for the model.
    pub(in crate::chat) async fn resolve_choice(
        &self,
        user: UserId,
        team: i64,
        choice: tools::ModelChoice,
    ) -> rusqlite::Result<Result<Resolved, String>> {
        let provider = match providers::check_provider(&choice.provider)
            .and_then(|p| providers::check_model(p, &choice.model).map(|()| p))
        {
            Ok(provider) => provider,
            Err(why) => return Ok(Err(why)),
        };
        let (machine, harness_on) = match (provider.base, choice.on) {
            (Base::Harness(_), on) => (None, Some(on)),
            (Base::Machine, Some(name)) => {
                let named = name.clone();
                let found = self
                    .db
                    .call(move |conn| agents::model_machine_named(conn, user, team, &named))
                    .await?;
                match found {
                    Some(machine) => (Some(machine), None),
                    None => {
                        return Ok(Err(format!(
                            "no machine named {name:?}; agents_overview lists them"
                        )));
                    }
                }
            }
            (Base::Machine, None) => {
                return Ok(Err(
                    "a machine's model needs on: its machine, as agents_overview lists it".into(),
                ));
            }
            (_, Some(_)) => {
                return Ok(Err(format!(
                    "on is for a machine's model, not {}'s",
                    provider.label
                )));
            }
            (_, None) => (None, None),
        };
        Ok(Ok(Resolved {
            provider,
            model: choice.model,
            machine,
            harness_on,
        }))
    }
}

/// Where a session's calls go (its team, its provider and its model's machine), or the notice
/// that says why none can be made.
pub(in crate::chat) fn callable(settings: &sessions::Settings) -> Result<Route, String> {
    // Only a hand-edited database, or a provider a later build dropped, gets here: the API
    // refuses providers that aren't in the registry.
    let Some(provider) = providers::find(&settings.provider) else {
        return Err(format!(
            "This session's provider ({}) is no longer available.",
            settings.provider
        ));
    };
    let Some(team) = settings.team else {
        return Err(format!("The model call wasn't made: {NOT_IN_TEAM}."));
    };
    let machine = settings
        .model_machine
        .clone()
        .map_err(|why| format!("{why}."))?;
    Ok(Route {
        team,
        provider,
        machine,
    })
}

/// `model`'s window on `route`, or `compaction::UNKNOWN_WINDOW` when it isn't known.
pub(super) async fn window_of(inference: &Inference, route: &Route, model: &str) -> u32 {
    inference
        .context_window(route, model)
        .await
        .unwrap_or(compaction::UNKNOWN_WINDOW)
}

/// How long to wait before trying failed attempt `attempt` (from 1) of a model call again, or
/// `None` when it isn't tried again: it was the last of `MODEL_ATTEMPTS`, or its error isn't one
/// that passes (a timeout already took up to 30 minutes; a refusal or a missing key would only
/// repeat). A rate limit's own `Retry-After` wins; otherwise the wait doubles from `first`. Never
/// longer than `MAX_RETRY_WAIT`.
pub(super) fn retry_wait(err: &ChatError, attempt: u32, first: Duration) -> Option<Duration> {
    if attempt >= MODEL_ATTEMPTS {
        return None;
    }
    let wait = match err {
        ChatError::RateLimited {
            retry_after: Some(asked),
            ..
        } => *asked,
        ChatError::RateLimited { .. } | ChatError::Unavailable(_) => {
            first.saturating_mul(1 << (attempt - 1))
        }
        _ => return None,
    };
    Some(wait.min(MAX_RETRY_WAIT))
}

/// The notice before a retry. `streamed`: the failed attempt had sent some of its reply, which
/// is dropped; the provider may bill it, and its cost isn't known.
fn retry_notice(err: &ChatError, wait: Duration, attempt: u32, streamed: bool) -> String {
    let seconds = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
    let dropped = if streamed {
        " What it had sent is dropped; the provider may still bill it."
    } else {
        ""
    };
    format!(
        "Trying the model call again in {seconds} s (attempt {} of {MODEL_ATTEMPTS}).{dropped} \
         It failed: {err}",
        attempt + 1
    )
}

/// The reply a call cut by Stop leaves: the text and thinking that had streamed (blank is
/// `None`), which is what the user saw. No tool calls: their arguments may be cut short, and a
/// stored call would need a result. No native content: a thinking block without its signature
/// can't be sent back. No token counts, and the session's `model`, since no reply reported them.
pub(super) fn cut_reply(live: &Live, model: &str, cost: Option<UsdNanos>) -> Completion {
    let kept = |streamed: &str| (!streamed.trim().is_empty()).then(|| streamed.to_owned());
    Completion {
        text: kept(&live.text),
        thinking: kept(&live.thinking),
        tool_calls: Vec::new(),
        native: None,
        model: model.to_owned(),
        cost,
        prompt_tokens: None,
        completion_tokens: None,
        cached_tokens: None,
        cache_write_tokens: None,
        finish_reason: FinishReason::Other,
        call_ms: None,
    }
}

#[cfg(test)]
mod tests {
    use axum::http::{Method, StatusCode};
    use director_machine::Outcome;
    use serde_json::{Value, json};
    use tokio::sync::Notify;

    use super::*;
    use crate::budget::AgentSpend;
    use crate::chat::TurnSlots;
    use crate::chat::test_support::{
        Harness, SEARCH, SESSION, STOPPED_UNPRICED, agent_spend, app, assert_valid, brief_by_hand,
        call, calls_reply, delta, flagged, gated, harness, harness_limited, harness_with_storage,
        hire, kinds, make_foreman, notice_text, paused_of, prices_with_windows,
        read_prices_from_the_fake, results, retrying_after, review_reply, streams_then_holds,
        text_reply, text_reply_with_tokens, until, usd, vendor_model_prices,
    };
    use crate::chat_completions::ToolCall;
    use crate::chat_completions::fake::Reply;
    use crate::chat_store::ChatEntry;
    use crate::openrouter::OpenRouter;
    use crate::pricing::PriceBook;
    use crate::providers::NotReady;
    use crate::tools;

    /// A 4xx/5xx answer with an OpenRouter-shaped error message.
    fn failure(status: u16, message: &str) -> Reply {
        Reply::json(status, json!({ "error": { "message": message } }))
    }

    #[tokio::test]
    async fn a_rate_limited_call_is_tried_again_after_the_wait_it_asks_for() {
        // Retry-After wins over the turn's own wait, which would outlast the test.
        let limited = failure(429, "slow down").header("retry-after", "0");
        let limits = retrying_after(Duration::from_secs(600));
        let h = harness_limited(vec![limited, text_reply("done")], limits).await;
        let entries = h.say("go").await;

        assert_eq!(kinds(&entries), ["user", "notice", "assistant"]);
        assert_eq!(
            notice_text(&entries[1]),
            "Trying the model call again in 0 s (attempt 2 of 4). It failed: the provider is \
             limiting this key's rate: slow down"
        );
        assert_eq!(h.fake.seen().len(), 2);
    }

    #[tokio::test]
    async fn a_call_that_keeps_failing_ends_the_turn_after_four_attempts() {
        let script = vec![
            failure(503, "busy"),
            failure(502, "busy"),
            failure(429, "busy"),
            failure(503, "still busy"),
            text_reply("never sent"),
        ];
        let h = harness_limited(script, retrying_after(Duration::from_millis(1))).await;
        let entries = h.say("go").await;

        assert_eq!(h.fake.seen().len(), MODEL_ATTEMPTS as usize);
        let notices: Vec<&str> = entries[1..].iter().map(notice_text).collect();
        assert_eq!(
            notices,
            [
                "Trying the model call again in 1 s (attempt 2 of 4). It failed: the model is \
                 unavailable: busy",
                "Trying the model call again in 1 s (attempt 3 of 4). It failed: the model is \
                 unavailable: busy",
                "Trying the model call again in 1 s (attempt 4 of 4). It failed: the provider \
                 is limiting this key's rate: busy",
                "The model call failed: the model is unavailable: still busy",
            ]
        );
    }

    #[test]
    fn retries_wait_longer_each_time_up_to_a_minute_and_only_for_errors_that_pass() {
        let first = Duration::from_secs(2);
        let down = ChatError::Unavailable("down".into());
        let waits: Vec<Option<Duration>> = (1..=4).map(|n| retry_wait(&down, n, first)).collect();
        let secs = |s| Some(Duration::from_secs(s));
        assert_eq!(waits, [secs(2), secs(4), secs(8), None]);
        let asked = |s| ChatError::RateLimited {
            message: "slow".into(),
            retry_after: Some(Duration::from_secs(s)),
        };
        assert_eq!(retry_wait(&asked(5), 3, first), secs(5));
        assert_eq!(retry_wait(&asked(3_600), 1, first), Some(MAX_RETRY_WAIT));
        let unasked = ChatError::RateLimited {
            message: "slow".into(),
            retry_after: None,
        };
        assert_eq!(retry_wait(&unasked, 2, first), secs(4));
        for lasting in [
            ChatError::Timeout(Duration::from_secs(120)),
            ChatError::Refused {
                status: 400,
                message: "bad".into(),
            },
            ChatError::BadResponse("junk".into()),
            ChatError::PaymentRequired("broke".into()),
            ChatError::NotConfigured(NotReady::NoKey("KEY")),
        ] {
            assert_eq!(retry_wait(&lasting, 1, first), None, "{lasting:?}");
        }
    }

    #[tokio::test]
    async fn a_refused_call_is_not_tried_again() {
        let script = vec![failure(400, "bad request"), text_reply("never sent")];
        let h = harness_limited(script, retrying_after(Duration::ZERO)).await;
        let entries = h.say("go").await;

        assert_eq!(kinds(&entries), ["user", "notice"]);
        assert_eq!(h.fake.seen().len(), 1);
    }

    #[tokio::test]
    async fn a_reply_that_fails_mid_stream_is_dropped_and_tried_again() {
        let failed = Reply::sse(&[
            delta(json!({ "role": "assistant", "content": "Hal" })),
            json!({ "error": { "code": 502, "message": "Provider disconnected" },
                    "choices": [{ "index": 0, "delta": { "content": "" }, "finish_reason": "error" }] }),
        ]);
        let script = vec![failed, text_reply("Whole.")];
        let h = harness_limited(script, retrying_after(Duration::ZERO)).await;
        let entries = h.say("go").await;

        assert_eq!(kinds(&entries), ["user", "notice", "assistant"]);
        assert_eq!(
            notice_text(&entries[1]),
            "Trying the model call again in 0 s (attempt 2 of 4). What it had sent is dropped; \
             the provider may still bill it. It failed: the model is unavailable: Provider \
             disconnected"
        );
        let ChatEntry::Assistant { text, .. } = &entries[2] else {
            panic!("expected the reply");
        };
        assert_eq!(text.as_deref(), Some("Whole."));
    }

    #[tokio::test]
    async fn stop_during_a_retry_wait_ends_the_turn_without_another_call() {
        let script = vec![failure(503, "busy"), text_reply("never sent")];
        let h = harness_limited(script, retrying_after(Duration::from_secs(600))).await;
        h.chat
            .send(h.user, SESSION, "go".into(), None)
            .await
            .expect("turn starts");
        tokio::time::timeout(Duration::from_secs(10), async {
            while h.transcript().await.len() < 2 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the retry notice comes within 10 s");
        h.chat.stop(h.mine(SESSION).await).await.unwrap();
        h.ended(SESSION).await;

        let entries = h.transcript().await;
        assert_eq!(kinds(&entries), ["user", "notice", "notice"]);
        assert_eq!(notice_text(&entries[2]), "Stopped.");
        assert_eq!(h.fake.seen().len(), 1);
    }

    #[tokio::test]
    async fn stop_during_a_model_call_cuts_it_and_the_next_message_works() {
        let slot: Arc<std::sync::OnceLock<Arc<Chat>>> = Arc::new(std::sync::OnceLock::new());
        let hook_slot = Arc::clone(&slot);
        let h = harness(vec![
            // Stopped as it arrives, and never answered.
            calls_reply(&[
                ("a", "history_search", SEARCH),
                ("b", "history_search", SEARCH),
            ])
            .on_request(move || hook_slot.get().unwrap().stop_turn(SESSION))
            .wait_for(Arc::new(Notify::new())),
            text_reply("back again"),
        ])
        .await;
        slot.set(Arc::clone(&h.chat)).ok().unwrap();

        h.chat
            .send(h.user, SESSION, "start something".into(), None)
            .await
            .unwrap();
        h.ended(SESSION).await;
        let entries = h.transcript().await;
        // Nothing had streamed: an empty reply, which records the call.
        assert_eq!(kinds(&entries), ["user", "assistant", "notice"]);
        let ChatEntry::Assistant {
            text,
            thinking,
            tool_calls,
            cost,
            ..
        } = &entries[1]
        else {
            panic!()
        };
        assert_eq!((text, thinking, cost), (&None, &None, &None));
        assert!(tool_calls.is_empty());
        assert_eq!(notice_text(&entries[2]), STOPPED_UNPRICED);
        let spend = h.chat.context(h.mine(SESSION).await).await.unwrap().spend;
        assert_eq!((spend.model_calls, spend.unpriced_calls), (1, 1));

        let entries = h.say("hello again").await;
        assert_eq!(kinds(&entries)[3..], ["user", "assistant"]);
        assert_valid(&entries);
        // The empty reply isn't sent back.
        let roles: Vec<Value> = h
            .request_messages(1)
            .iter()
            .map(|message| message["role"].clone())
            .collect();
        assert_eq!(roles, ["system", "user", "user"]);
    }

    #[tokio::test]
    async fn stop_during_a_streamed_reply_cuts_the_call_and_keeps_what_streamed() {
        let h = harness(vec![
            streams_then_holds(&[
                delta(json!({ "reasoning": "Greet." })),
                delta(json!({ "content": "Hel" })),
            ]),
            text_reply("lo again."),
        ])
        .await;
        h.chat
            .send(h.user, SESSION, "hi".into(), None)
            .await
            .unwrap();
        h.streamed(SESSION, "Hel").await;
        h.chat.stop(h.mine(SESSION).await).await.unwrap();
        h.ended(SESSION).await;

        let entries = h.transcript().await;
        assert_eq!(kinds(&entries), ["user", "assistant", "notice"]);
        let ChatEntry::Assistant {
            text,
            thinking,
            tool_calls,
            model,
            cost,
            prompt_tokens,
            completion_tokens,
            ..
        } = &entries[1]
        else {
            panic!()
        };
        assert_eq!(
            (text.as_deref(), thinking.as_deref()),
            (Some("Hel"), Some("Greet."))
        );
        assert!(tool_calls.is_empty());
        // No reply reported a model or usage: the session's model, unpriced.
        assert_eq!(
            (model.as_str(), cost, prompt_tokens, completion_tokens),
            ("vendor/model", &None, &None, &None)
        );
        assert_eq!(notice_text(&entries[2]), STOPPED_UNPRICED);
        // The request was dropped: the fake sees its connection close.
        tokio::time::timeout(Duration::from_secs(5), async {
            while h.fake.abandoned() == 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the call's connection was closed");

        // The model sees the cut reply as its own, so it can carry on from it.
        let entries = h.say("go on").await;
        assert_eq!(kinds(&entries)[3..], ["user", "assistant"]);
        assert_eq!(
            h.request_messages(1)[2],
            json!({ "role": "assistant", "content": "Hel" })
        );
    }

    #[tokio::test]
    async fn stop_while_a_tool_call_streams_keeps_the_text_and_no_call() {
        let h = harness(vec![streams_then_holds(&[
            delta(json!({ "content": "Let me check" })),
            delta(json!({ "tool_calls": [{ "index": 0, "id": "c1", "type": "function",
                                           "function": { "name": "history_search", "arguments": "{\"pattern\":" } }] })),
            // Text after the call's first part, so the test knows that part has arrived.
            delta(json!({ "content": "." })),
        ])])
        .await;
        h.chat
            .send(h.user, SESSION, "go".into(), None)
            .await
            .unwrap();
        h.streamed(SESSION, "Let me check.").await;
        h.chat.stop(h.mine(SESSION).await).await.unwrap();
        h.ended(SESSION).await;

        let entries = h.transcript().await;
        assert_eq!(kinds(&entries), ["user", "assistant", "notice"]);
        let ChatEntry::Assistant {
            text, tool_calls, ..
        } = &entries[1]
        else {
            panic!()
        };
        assert_eq!(text.as_deref(), Some("Let me check."));
        assert!(tool_calls.is_empty());
    }

    #[tokio::test]
    async fn a_reply_that_has_arrived_is_kept_whole_when_stop_comes_while_it_is_priced() {
        let slot: Arc<std::sync::OnceLock<Arc<Chat>>> = Arc::new(std::sync::OnceLock::new());
        let hook_slot = Arc::clone(&slot);
        let models = Reply::json(
            200,
            json!({ "data": [{ "id": "claude-haiku-5-5" }], "has_more": false }),
        );
        let claude = Reply::json(
            200,
            json!({
                "type": "message",
                "model": "claude-haiku-5-5-20261007",
                "content": [
                    { "type": "tool_use", "id": "toolu_a", "name": "history_search", "input": { "pattern": "x" } },
                    { "type": "tool_use", "id": "toolu_b", "name": "history_search", "input": { "pattern": "x" } },
                ],
                "stop_reason": "tool_use",
                "usage": { "input_tokens": 30, "output_tokens": 5 },
            }),
        );
        // OpenRouter's catalog, read to price the reply: Stop lands while it is read.
        let catalog = Reply::json(200, json!({ "data": [] }))
            .on_request(move || hook_slot.get().unwrap().stop_turn(SESSION));
        let mut h = harness(vec![models, claude, catalog]).await;
        // Unlike the harness's, this price book reads the fake.
        let keys = Keys::detached(&[(crate::anthropic::KEY_VAR, "sk-ant-test")]);
        let catalog_reader = OpenRouter::new(h.fake.base.clone(), Arc::clone(&keys)).unwrap();
        let base = h.fake.base.clone();
        let inference = Inference::new(
            keys,
            PriceBook::new(Arc::new(catalog_reader)),
            "vendor/model".into(),
            Arc::clone(&h.chat.env.machines),
            move |_| Some(base.clone()),
        );
        h.chat = Arc::new(Chat::new(
            h.db.clone(),
            Arc::new(inference),
            Arc::clone(&h.chat.env.machines),
            Arc::clone(&h.chat.files),
            TurnSlots::DEFAULT,
            crate::storage::Limits::DEFAULT,
        ));
        slot.set(Arc::clone(&h.chat)).ok().unwrap();
        let fields = json!({ "provider": "anthropic", "model": "claude-haiku-5-5" });
        let uri = format!("/sessions/{SESSION}");
        let (status, _) = call(&app(&h), Method::PATCH, &uri, Some(fields)).await;
        assert_eq!(status, StatusCode::OK);

        let entries = h.say("start something").await;
        assert_eq!(
            kinds(&entries),
            ["user", "assistant", "tool_result", "tool_result", "notice"]
        );
        let ChatEntry::Assistant { tool_calls, .. } = &entries[1] else {
            panic!()
        };
        assert_eq!(tool_calls.len(), 2);
        for result in &entries[2..4] {
            let ChatEntry::ToolResult {
                output, is_error, ..
            } = result
            else {
                panic!()
            };
            assert!(*is_error && output.contains("stopped"), "{output}");
        }
        assert_eq!(notice_text(&entries[4]), "Stopped.");
        assert_eq!(h.fake.seen().len(), 3, "no model call after the stop");
    }

    #[tokio::test]
    async fn a_cut_reply_from_a_local_model_costs_nothing() {
        let h = harness(vec![streams_then_holds(&[delta(
            json!({ "content": "Hel" }),
        )])])
        .await;
        let fields = json!({ "provider": "ollama", "model": "llama3.2:3b" });
        let uri = format!("/sessions/{SESSION}");
        let (status, _) = call(&app(&h), Method::PATCH, &uri, Some(fields)).await;
        assert_eq!(status, StatusCode::OK);
        h.chat
            .send(h.user, SESSION, "hi".into(), None)
            .await
            .unwrap();
        h.streamed(SESSION, "Hel").await;
        h.chat.stop(h.mine(SESSION).await).await.unwrap();
        h.ended(SESSION).await;

        let entries = h.transcript().await;
        assert_eq!(kinds(&entries), ["user", "assistant", "notice"]);
        let ChatEntry::Assistant { cost, .. } = &entries[1] else {
            panic!()
        };
        assert_eq!(cost.map(UsdNanos::nanos), Some(0));
        assert_eq!(notice_text(&entries[2]), "Stopped.");
    }

    #[test]
    fn a_cut_reply_keeps_only_streamed_text_that_isnt_blank() {
        // Blank text is dropped, as `anthropic::message_from` drops a whole reply's.
        let live = Live {
            call: 1,
            thinking: "Hm.".into(),
            text: "\n\n ".into(),
            ..Live::default()
        };
        let cut = cut_reply(&live, "vendor/model", None);
        assert_eq!((cut.text, cut.thinking.as_deref()), (None, Some("Hm.")));
    }

    #[tokio::test]
    async fn shutdown_during_a_streamed_reply_cuts_it_and_keeps_what_streamed() {
        let h = harness(vec![streams_then_holds(&[delta(
            json!({ "content": "Hel" }),
        )])])
        .await;
        h.chat
            .send(h.user, SESSION, "go".into(), None)
            .await
            .unwrap();
        h.streamed(SESSION, "Hel").await;

        // Well inside `SHUTDOWN_GRACE`, which a turn waiting for its reply would use up.
        tokio::time::timeout(Duration::from_secs(1), h.chat.shutdown())
            .await
            .expect("shutdown cuts the call instead of waiting for it");
        let entries = h.transcript().await;
        assert_eq!(kinds(&entries), ["user", "assistant", "notice"]);
        let ChatEntry::Assistant { text, .. } = &entries[1] else {
            panic!()
        };
        assert_eq!(text.as_deref(), Some("Hel"));
        assert_eq!(
            notice_text(&entries[2]),
            "Stopped as the server shut down while the model was replying; the call's cost \
             wasn't reported."
        );
        assert_eq!(h.chat.running_turns(), 0);
    }

    #[tokio::test]
    async fn a_model_error_writes_a_notice_and_the_transcript_stays_valid() {
        let h = harness(vec![
            Reply::json(
                402,
                json!({ "error": { "code": 402, "message": "Insufficient credits" } }),
            ),
            text_reply("fine now"),
        ])
        .await;
        let entries = h.say("hi").await;
        assert_eq!(kinds(&entries), ["user", "notice"]);
        let text = notice_text(&entries[1]);
        assert!(
            text.contains("out of credits") && text.contains("Insufficient credits"),
            "{text}"
        );

        let entries = h.say("again").await;
        assert_eq!(kinds(&entries), ["user", "notice", "user", "assistant"]);
        // The failed turn's user message is still part of the conversation the model sees.
        let messages = h.request_messages(1);
        assert_eq!(messages[1]["content"], "hi");
        assert_eq!(messages[2]["content"], "again");
    }

    /// What a compaction leaves in the transcript after "first" (answered at length) and "second".
    const COMPACTED: [&str; 7] = [
        "user",
        "system",
        "assistant",
        "user",
        "compaction",
        "system",
        "assistant",
    ];

    #[tokio::test]
    async fn a_conversation_near_the_window_is_compacted_before_the_call() {
        // 25,000 tokens of answer, reported as 120,000: past the assumed window's threshold.
        let long = "a".repeat(100_000);
        let h = harness(vec![
            text_reply_with_tokens(&long, 120_000, 20),
            text_reply("Summary of it."),
            text_reply("done"),
        ])
        .await;
        h.say("first").await;
        h.say("second").await;

        assert_eq!(kinds(&h.full_transcript_of(SESSION).await), COMPACTED);
        // The summary call: its own instructions, the part before the long answer, no tools.
        let summary_call = h.request_messages(1);
        assert_eq!(summary_call[0]["content"], compaction::SUMMARY_PROMPT);
        assert_eq!(
            summary_call[1]["content"],
            "<conversation>\n#1 [User]: first\n</conversation>"
        );
        assert!(h.fake.seen()[1].body.get("tools").is_none());
        // Then the call it made room for: the summary, the request the cut fell inside of, and
        // what was kept.
        let after = h.request_messages(2);
        // The summary ends saying where the rest can still be found (`compaction::recall_note`).
        let summary = format!("Summary of it.{}", compaction::recall_note(Some((1, 1))));
        assert_eq!(
            after[1]["content"],
            compaction::summary_message(&summary).as_str()
        );
        assert_eq!(after[2]["content"], "first");
        assert_eq!(after[3]["content"], long.as_str());
        assert_eq!(after.last().unwrap()["content"], "second");
        // The summary call counts in the spend and shows among the calls.
        let (_, context) = call(
            &app(&h),
            Method::GET,
            &format!("/sessions/{SESSION}/context"),
            None,
        )
        .await;
        assert_eq!(context["spend"]["model_calls"], 3);
        let summaries: Vec<&Value> = context["calls"]
            .as_array()
            .unwrap()
            .iter()
            .map(|call| &call["summary"])
            .collect();
        // Newest first: the reply, the summary, the first reply.
        assert_eq!(summaries, [&json!(false), &json!(true), &json!(false)]);
        // Every call, the summary's included, has its time.
        let times = call_times(&h).await;
        assert_eq!(times.len(), 3, "{times:?}");
        assert!(times.iter().all(|(_, ms)| ms.is_some()), "{times:?}");
    }

    /// The kind and `call_ms` of every reply and compaction stored, oldest first.
    async fn call_times(h: &Harness) -> Vec<(String, Option<i64>)> {
        h.db.call(|conn| {
            conn.prepare(
                "SELECT kind, call_ms FROM chat_entries
                 WHERE kind IN ('assistant', 'compaction') ORDER BY id",
            )?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect()
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn a_reply_stores_how_long_its_call_took() {
        let g = gated(vec![text_reply("done")]);
        let h = harness(g.replies).await;
        h.chat
            .send(h.user, SESSION, "go".into(), None)
            .await
            .unwrap();
        // Held at the fake for 200 ms.
        g.arrived.wait(0).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        g.gates[0].notify_one();
        h.ended(SESSION).await;

        let times = call_times(&h).await;
        assert_eq!(times.len(), 1);
        let ms = times[0].1.expect("the call's time is stored");
        assert!(ms >= 200, "{ms}");
    }

    #[tokio::test]
    async fn a_retried_calls_time_includes_the_failed_attempt_and_the_wait() {
        let h = harness_limited(
            vec![failure(500, "down"), text_reply("back")],
            retrying_after(Duration::from_millis(300)),
        )
        .await;
        h.say("go").await;

        let times = call_times(&h).await;
        assert_eq!(times.len(), 1);
        let ms = times[0].1.expect("the call's time is stored");
        assert!(ms >= 300, "{ms}");
    }

    /// A summary call that writes nothing still counts in the spend: its empty reply is stored,
    /// where no request sends it, and the turn stops with a notice.
    #[tokio::test]
    async fn a_summary_call_that_writes_nothing_still_counts_in_the_spend() {
        let long = "a".repeat(100_000);
        let h = harness(vec![
            text_reply_with_tokens(&long, 120_000, 20),
            text_reply(" "),
        ])
        .await;
        h.say("first").await;
        h.say("second").await;

        let entries = h.full_transcript_of(SESSION).await;
        assert_eq!(
            kinds(&entries),
            ["user", "system", "assistant", "user", "assistant", "notice"]
        );
        assert_eq!(
            notice_text(entries.last().unwrap()),
            "Stopped: the conversation is too long for vendor/model, and compacting it failed: \
             the model wrote no summary (finish reason: Stop)."
        );
        let (_, context) = call(
            &app(&h),
            Method::GET,
            &format!("/sessions/{SESSION}/context"),
            None,
        )
        .await;
        assert_eq!(context["spend"]["model_calls"], 2);
        let history =
            h.db.call(|conn| chat_store::history(conn, SESSION))
                .await
                .unwrap();
        assert_eq!(history.messages.len(), 3, "first, its answer, second");
    }

    #[tokio::test]
    async fn a_call_refused_as_too_long_is_compacted_and_made_again() {
        let long = "a".repeat(100_000);
        let h = harness(vec![
            text_reply(&long),
            failure(400, "prompt is too long: 210000 tokens > 200000 maximum"),
            text_reply("Summary."),
            text_reply("done"),
        ])
        .await;
        h.say("first").await;
        h.say("second").await;

        assert_eq!(kinds(&h.full_transcript_of(SESSION).await), COMPACTED);
        assert_eq!(h.fake.seen().len(), 4);
        let summary = format!("Summary.{}", compaction::recall_note(Some((1, 1))));
        assert_eq!(
            h.request_messages(3)[1]["content"],
            compaction::summary_message(&summary).as_str()
        );
    }

    /// After a compaction the model finds what only the compacted part held, reads it word for
    /// word, and is told when an id isn't in the conversation. Before one, a search says there
    /// is nothing to search.
    #[tokio::test]
    async fn after_a_compaction_the_history_tools_find_and_read_what_it_took_out() {
        let long = "a".repeat(100_000);
        let early = [("h0", "history_search", r#"{"pattern":"x"}"#)];
        let later = [
            ("h1", "history_search", r#"{"pattern":"code word"}"#),
            ("h2", "history_read", r#"{"from":1,"limit":2}"#),
            ("h3", "history_read", r#"{"from":999}"#),
        ];
        let h = harness(vec![
            calls_reply(&early),
            text_reply("Noted."),
            text_reply_with_tokens(&long, 120_000, 20),
            text_reply("Summary."),
            calls_reply(&later),
            text_reply("It was PLUM."),
        ])
        .await;
        h.say("The code word is PLUM.").await; // 1, and its system entry 2
        h.say("next").await;
        // Compacted: everything before the long reply, which is kept with its request.
        let entries = h.say("What was the code word?").await;

        let got = results(&entries);
        assert_eq!(got.len(), 4, "{got:?}");
        assert_eq!(
            got[0].1,
            "Nothing in this conversation has been compacted: all of it is still in your \
             context."
        );
        let (search, read, missing) = (&got[1].1, &got[2].1, &got[3]);
        assert!(
            search.starts_with("1 entry of what was compacted, newest first:\n#1 user, "),
            "{search}"
        );
        assert!(search.contains(": The code word is PLUM.\n"), "{search}");
        assert!(read.starts_with("#1 user, "), "{read}");
        assert!(
            read.contains("\nThe code word is PLUM.\n\n#3 reply, "),
            "{read}"
        );
        assert!(
            read.ends_with("\n[call] history_search {\"pattern\":\"x\"}\n\n(Read on with from 4.)"),
            "{read}"
        );
        assert!(
            missing.2
                && missing
                    .1
                    .starts_with("there is no entry #999 or later in this conversation"),
            "{missing:?}"
        );
        // The summary the model was sent says the tools are there, and which entries it replaced:
        // from the first to "next".
        let summary = format!("Summary.{}", compaction::recall_note(Some((1, 6))));
        assert_eq!(
            h.request_messages(4)[1]["content"],
            compaction::summary_message(&summary).as_str()
        );
    }

    #[tokio::test]
    async fn a_second_refusal_for_length_in_a_turn_ends_it() {
        let long = "a".repeat(100_000);
        let too_long = || failure(400, "prompt is too long: 210000 tokens > 200000 maximum");
        let h = harness(vec![
            text_reply(&long),
            too_long(),
            text_reply("Summary."),
            too_long(),
            text_reply("never sent"),
        ])
        .await;
        h.say("first").await;
        h.say("second").await;

        let entries = h.full_transcript_of(SESSION).await;
        assert_eq!(kinds(&entries)[4..], ["compaction", "system", "notice"]);
        assert_eq!(
            notice_text(entries.last().unwrap()),
            "The model call failed: the request was refused (400): prompt is too long: 210000 \
             tokens > 200000 maximum"
        );
        assert_eq!(h.fake.seen().len(), 4);
    }

    /// Stores steps of the agent's in `SESSION` by hand: for each of `results`, a reply calling
    /// `shell_run` and its result of that many tokens.
    fn insert_steps(conn: &rusqlite::Connection, results: &[usize]) -> rusqlite::Result<()> {
        for (i, &tokens) in results.iter().enumerate() {
            let call = ToolCall {
                id: format!("s{i}"),
                name: "shell_run".into(),
                arguments: "{}".into(),
            };
            let reply = Completion {
                tool_calls: vec![call.clone()],
                ..cut_reply(&Live::default(), "vendor/model", None)
            };
            chat_store::insert_assistant(conn, SESSION, None, "openrouter", None, &reply)?;
            let output = Outcome::ok("r".repeat(tokens * 4));
            chat_store::insert_tool_result(conn, SESSION, &call, &output, None)?;
        }
        Ok(())
    }

    /// A chat on `vendor/model` with a 40k window, past the 23,616 tokens that leave its reply
    /// room: "Go.", answered; three steps with results of 5,000 tokens and twenty of 1,500, which
    /// a compaction summarizes; then "next" and a reply of 21,000 tokens, which it keeps. Its
    /// summary call fits 27,000 tokens of them, a part 19,000.
    async fn long_steps_on_a_small_window(script: Vec<Reply>) -> Harness {
        let mut replies = vec![
            prices_with_windows(&[("vendor/model", 40_000)]),
            text_reply("On it."),
        ];
        replies.extend(script);
        let mut h = harness(replies).await;
        read_prices_from_the_fake(&mut h);
        h.say("Go.").await;
        h.db.call(|conn| {
            let mut results = vec![5_000; 3];
            results.extend([1_500; 20]);
            insert_steps(conn, &results)?;
            chat_store::insert_user(conn, SESSION, "next", None)?;
            let answer = cut_reply(&Live::default(), "vendor/model", None);
            let answer = Completion {
                text: Some("a".repeat(84_000)),
                ..answer
            };
            chat_store::insert_assistant(conn, SESSION, None, "openrouter", None, &answer)?;
            Ok(())
        })
        .await
        .unwrap();
        h
    }

    /// The `tool_spend` rows of `SESSION`: call id, model, calls, unpriced calls and cost.
    async fn compaction_spend(h: &Harness) -> Vec<(String, String, i64, i64, i64)> {
        h.db.call(|conn| {
            conn.prepare(
                "SELECT call_id, model, calls, unpriced_calls, cost_nanos FROM tool_spend
                 WHERE session_id = ?1 ORDER BY id",
            )?
            .query_map([SESSION], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })?
            .collect()
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn on_a_small_window_long_results_are_shortened_first_then_summarized_in_parts() {
        let h = long_steps_on_a_small_window(vec![
            text_reply("Short."),
            text_reply("Short."),
            text_reply("Short."),
            text_reply("Part one."),
            text_reply("Summary."),
        ])
        .await;
        h.chat.compact(h.mine(SESSION).await, None).await.unwrap();
        h.chat.wait_for_turn(SESSION).await;

        // `seen` holds the fake's lock, which `request_messages` takes too.
        let bodies: Vec<Value> = h.fake.seen().iter().map(|seen| seen.body.clone()).collect();
        assert_eq!(bodies.len(), 7, "the prices, Go., three results, two parts");
        // The three results of 5,000 tokens, each on its own, at the shortened reply's limit.
        for body in &bodies[2..5] {
            let messages = &body["messages"];
            assert_eq!(messages[0]["content"], compaction::RESULT_PROMPT);
            let item = format!(
                "<tool-call>\nshell_run {{}}\n</tool-call>\n<tool-result>\n{}\n</tool-result>",
                "r".repeat(20_000)
            );
            assert_eq!(messages[1]["content"], item.as_str());
            assert_eq!(body["max_completion_tokens"], 1_000);
            assert!(body.get("tools").is_none());
        }
        // Then two parts, the second updating the first's summary, and nothing left out.
        assert_eq!(
            bodies[5]["messages"][0]["content"],
            compaction::SUMMARY_PROMPT
        );
        let first = bodies[5]["messages"][1]["content"].as_str().unwrap();
        assert!(first.starts_with("<conversation>\n#1 [User]: Go.\n#3 [Assistant]: On it.\n"));
        assert_eq!(
            first
                .matches("[Tool result, shortened; the agent saw it whole] shell_run: Short.")
                .count(),
            3
        );
        let second = bodies[6]["messages"][1]["content"].as_str().unwrap();
        assert!(second.starts_with("<previous-summary>\nPart one.\n</previous-summary>\n\n"));
        assert!(second.ends_with("\n#50 [User]: next\n</conversation>"));
        let whole = |part: &str| part.matches(&"r".repeat(6_000)).count();
        assert_eq!(
            whole(first) + whole(second),
            20,
            "every short result, whole"
        );

        let entries = h.full_transcript_of(SESSION).await;
        let ChatEntry::Compaction {
            summary,
            first_kept_id,
            ..
        } = &entries[entries.len() - 2]
        else {
            panic!("expected the compaction");
        };
        assert_eq!(
            summary,
            &format!(
                "Summary.\n\n(Summarized in 2 parts, with 3 long tool results shortened first, so \
                 some detail may be missing.){}",
                compaction::recall_note(Some((1, 50)))
            )
        );
        // The calls before the last are paid for as a tool's work; the last, on the entry.
        let paid_as = format!("compaction-{first_kept_id}");
        assert_eq!(
            compaction_spend(&h).await,
            [
                (paid_as.clone(), "vendor/model".into(), 3, 0, 3 * 12_500),
                (paid_as, "vendor/model".into(), 1, 0, 12_500),
            ]
        );
        let (_, context) = call(
            &app(&h),
            Method::GET,
            &format!("/sessions/{SESSION}/context"),
            None,
        )
        .await;
        assert_eq!(
            context["spend"]["model_calls"], 30,
            "25 replies, the compaction, and the 4 calls before it"
        );
    }

    #[tokio::test]
    async fn stop_while_shortening_stores_nothing_and_pays_for_the_calls_made() {
        let g = gated(vec![
            text_reply("Short."),
            text_reply("Short."),
            text_reply("Short."),
        ]);
        let h = long_steps_on_a_small_window(g.replies).await;
        h.chat.compact(h.mine(SESSION).await, None).await.unwrap();
        for i in 0..3 {
            g.arrived.wait(i).await;
        }
        g.gates[0].notify_one();
        // Time for the released reply to land; the others hold until they are cut.
        tokio::time::sleep(Duration::from_millis(500)).await;
        h.chat.stop(h.mine(SESSION).await).await.unwrap();
        h.ended(SESSION).await;

        let entries = h.full_transcript_of(SESSION).await;
        assert_eq!(
            notice_text(entries.last().unwrap()),
            "Stopped while compacting; nothing was compacted."
        );
        assert!(
            !entries
                .iter()
                .any(|entry| matches!(entry, ChatEntry::Compaction { .. }))
        );
        let spent = compaction_spend(&h).await;
        assert_eq!(
            spent
                .iter()
                .map(|row| (row.2, row.3, row.4))
                .collect::<Vec<_>>(),
            [(3, 2, 12_500)],
            "the finished call, and the two cut, unpriced"
        );
        assert_eq!(h.fake.seen().len(), 5, "no summary call");
    }

    #[tokio::test]
    async fn context_compact_compacts_once_the_step_is_done_and_the_turn_goes_on() {
        let long = "a".repeat(100_000);
        let h = harness(vec![
            text_reply(&long),
            calls_reply(&[
                ("c1", "context_compact", r#"{"focus":"the plan"}"#),
                ("c2", "history_search", SEARCH),
            ]),
            text_reply("Summary."),
            text_reply("done"),
        ])
        .await;
        h.say("first").await;
        let entries = h.say("second").await;

        let got = results(&entries);
        assert_eq!(
            (got[0].1.as_str(), got[0].2),
            (compaction::COMPACT_SCHEDULED, false)
        );
        assert_eq!(
            got[1].1,
            tools::NOTHING_COMPACTED,
            "the step finished first"
        );
        // The step's results, then the summary's ask with the model's focus.
        let summary_request = h.request_messages(2);
        let roles: Vec<&Value> = summary_request
            .iter()
            .rev()
            .take(3)
            .map(|m| &m["role"])
            .collect();
        assert_eq!(roles, ["user", "tool", "tool"]);
        assert_eq!(
            summary_request.last().unwrap()["content"],
            compaction::cached_request(Some("the plan")).as_str()
        );
        let after = h.request_messages(3);
        assert!(
            after[1]["content"]
                .as_str()
                .unwrap()
                .starts_with("The conversation before this point was compacted"),
            "{after:?}"
        );
        let kinds = kinds(&h.full_transcript_of(SESSION).await);
        assert_eq!(
            kinds[kinds.len() - 5..],
            [
                "tool_result",
                "tool_result",
                "compaction",
                "system",
                "assistant"
            ]
        );
        assert_eq!(
            h.fake.seen().len(),
            4,
            "no message from the user was needed"
        );
    }

    #[tokio::test]
    async fn context_compact_in_a_short_chat_answers_that_there_is_nothing_to_compact() {
        let h = harness(vec![
            calls_reply(&[("c1", "context_compact", "{}")]),
            text_reply("ok"),
        ])
        .await;
        let entries = h.say("hello").await;

        assert_eq!(
            results(&entries),
            [("c1".into(), compaction::NOTHING_TO_COMPACT.into(), true)]
        );
        assert_eq!(
            kinds(&entries)[1..],
            ["assistant", "tool_result", "assistant"]
        );
        assert_eq!(h.fake.seen().len(), 2, "no summary call");
    }

    /// A reply that calls `history_search` once per id and reports `prompt` tokens.
    fn searches_at(ids: &[&str], prompt: u32) -> Reply {
        let calls: Vec<Value> = ids
            .iter()
            .map(|id| {
                json!({ "id": id, "type": "function",
                        "function": { "name": "history_search", "arguments": SEARCH } })
            })
            .collect();
        Reply::json(
            200,
            json!({
                "model": "vendor/model-answered",
                "choices": [{ "index": 0, "finish_reason": "tool_calls", "message": {
                    "role": "assistant", "content": null, "tool_calls": calls } }],
                "usage": { "prompt_tokens": prompt, "completion_tokens": 0, "cost": 0.000_012_5 },
            }),
        )
    }

    #[tokio::test]
    async fn each_warning_level_goes_once_on_the_first_result_of_the_step_that_reaches_it() {
        // The window is assumed (128k): warnings at 64k, 76.8k and 89.6k, compacting at 96k.
        let h = harness(vec![
            text_reply_with_tokens("ok", 64_000, 0),
            searches_at(&["c1", "c2"], 70_000),
            searches_at(&["c3"], 77_000),
            searches_at(&["c4"], 80_000),
            text_reply("done"),
        ])
        .await;
        h.say("first").await;
        let got = results(&h.say("second").await);

        let noted = |at: &str, percent: u32| {
            format!(
                "{}\n\n[Context: {at} of a 128k-token window ({percent}%); it compacts by itself \
                 at 96k. Quality drops as it fills: compact at a natural break with \
                 context_compact.]",
                tools::NOTHING_COMPACTED
            )
        };
        let texts: Vec<&str> = got.iter().map(|(_, text, _)| text.as_str()).collect();
        assert_eq!(
            texts,
            [
                noted("64k", 50).as_str(),
                tools::NOTHING_COMPACTED,
                tools::NOTHING_COMPACTED,
                noted("77k", 60).as_str(),
            ],
            "the step at 64k, only its first result; none at 70k, told already; the step at 77k"
        );
    }

    #[tokio::test]
    async fn the_accounts_context_limits_set_the_levels() {
        let h = harness(vec![
            text_reply_with_tokens("ok", 70_000, 0),
            searches_at(&["c1"], 78_000),
            searches_at(&["c2"], 80_000),
            text_reply("done"),
        ])
        .await;
        h.say("first").await;
        // From 60%: 76.8k, then 89.6k, of the assumed 128k.
        let user = h.user.0;
        h.db.call(move |conn| {
            conn.execute(
                "INSERT INTO director_settings (user_id, context_warn_percent) VALUES (?1, 60)",
                [user],
            )
        })
        .await
        .unwrap();
        let got = results(&h.say("second").await);
        assert_eq!(
            got[0].1,
            tools::NOTHING_COMPACTED,
            "70k: under the first level"
        );
        assert!(
            got[1]
                .1
                .contains("[Context: 78k of a 128k-token window (60%)"),
            "{}",
            got[1].1
        );
    }

    #[tokio::test]
    async fn a_chat_whose_context_toolset_is_off_gets_no_note() {
        let h = harness(vec![
            text_reply_with_tokens("ok", 64_000, 0),
            searches_at(&["c1"], 70_000),
            text_reply("done"),
        ])
        .await;
        h.say("first").await;
        // Off after the branch froze its tools: `context_compact` is still sent, but won't run.
        h.db.call(|conn| {
            conn.execute(
                "UPDATE chat_sessions SET hidden_toolsets = '[\"context\"]' WHERE id = ?1",
                [SESSION],
            )
        })
        .await
        .unwrap();
        let got = results(&h.say("second").await);
        assert_eq!(got[0].1, tools::NOTHING_COMPACTED);
    }

    /// A summary reply that read `cached` of its prompt's tokens from the provider's cache.
    fn summary_reading_the_cache(summary: &str, cached: u32) -> Reply {
        Reply::json(
            200,
            json!({
                "model": "vendor/model-answered",
                "choices": [{ "index": 0, "finish_reason": "stop",
                              "message": { "role": "assistant", "content": summary } }],
                "usage": { "prompt_tokens": 100_100, "completion_tokens": 50, "cost": 0.000_012_5,
                           "prompt_tokens_details": { "cached_tokens": cached } },
            }),
        )
    }

    #[tokio::test]
    async fn past_three_quarters_of_the_window_the_conversation_is_compacted_first() {
        // 100,000 of the assumed 128k: past the 96k where it compacts, though the 111,616 that
        // leave the reply room would still fit.
        let long = "a".repeat(100_000);
        let h = harness(vec![
            text_reply_with_tokens(&long, 100_000, 0),
            summary_reading_the_cache("Summary of it.", 100_000),
            text_reply("done"),
        ])
        .await;
        h.say("first").await;
        h.say("second").await;

        assert_eq!(kinds(&h.full_transcript_of(SESSION).await), COMPACTED);
        // The turn's next call and the summary's ask: the same model, system prompt, tools and
        // options, and the conversation so far, so the provider reads it from its cache.
        let (before, compacting) = {
            let seen = h.fake.seen();
            (seen[0].body.clone(), seen[1].body.clone())
        };
        let messages = compacting["messages"].as_array().unwrap();
        let earlier = before["messages"].as_array().unwrap();
        assert_eq!(messages[..earlier.len()], earlier[..]);
        let rest: Vec<&Value> = messages[earlier.len()..]
            .iter()
            .map(|m| &m["content"])
            .collect();
        assert_eq!(
            rest,
            [
                &json!(long),
                &json!("second"),
                &json!(compaction::CACHED_PROMPT)
            ]
        );
        for field in [
            "model",
            "tools",
            "reasoning",
            "session_id",
            "max_completion_tokens",
        ] {
            assert_eq!(compacting[field], before[field], "{field}");
        }
        assert!(
            compacting["tools"]
                .as_array()
                .is_some_and(|t| !t.is_empty())
        );
        // The summary call shows what it read from the cache.
        let (_, context) = call(
            &app(&h),
            Method::GET,
            &format!("/sessions/{SESSION}/context"),
            None,
        )
        .await;
        let summary_call = &context["calls"][1];
        assert_eq!(
            (&summary_call["summary"], &summary_call["cached_tokens"]),
            (&json!(true), &json!(100_000))
        );
    }

    /// Makes the harness's account compact with its fast tier, set to `tier` (JSON) if given.
    async fn compact_with_the_fast_tier(h: &Harness, tier: Option<&'static str>) {
        let user = h.user.0;
        h.db.call(move |conn| {
            conn.execute(
                "INSERT INTO director_settings (user_id, compaction) VALUES (?1, 'fast')",
                [user],
            )?;
            if let Some(tier) = tier {
                conn.execute(
                    "INSERT INTO model_tiers (user_id, tiers) VALUES (?1, ?2)",
                    rusqlite::params![user, format!(r#"{{"fast":{tier}}}"#)],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn the_fast_tier_summarizes_the_whole_transcript_when_it_fits() {
        let h = harness(vec![
            text_reply("ok"),
            text_reply("Summary."),
            text_reply("done"),
        ])
        .await;
        compact_with_the_fast_tier(
            &h,
            Some(r#"{"provider":"openrouter","model":"vendor/fast"}"#),
        )
        .await;
        h.say("first").await;
        // A step with a result of 10,000 characters, then a reply of 100,000 tokens, which a
        // compaction keeps: past the 96k of the assumed 128k where it compacts.
        h.db.call(|conn| {
            insert_steps(conn, &[2_500])?;
            let answer = Completion {
                text: Some("a".repeat(400_000)),
                ..cut_reply(&Live::default(), "vendor/model", None)
            };
            chat_store::insert_assistant(conn, SESSION, None, "openrouter", None, &answer)?;
            Ok(())
        })
        .await
        .unwrap();
        h.say("next").await;

        let entries = h.full_transcript_of(SESSION).await;
        assert_eq!(
            kinds(&entries)[entries.len() - 4..],
            ["user", "compaction", "system", "assistant"]
        );
        let body = h.fake.seen()[1].body.clone();
        assert_eq!(body["model"], "vendor/fast");
        assert_eq!(body["messages"][0]["content"], compaction::SUMMARY_PROMPT);
        let result = format!(" [Tool result] shell_run: {}\n", "r".repeat(10_000));
        let request = body["messages"][1]["content"].as_str().unwrap();
        assert!(request.starts_with("<conversation>\n#1 [User]: first\n#3 [Assistant]: ok\n"));
        assert!(request.contains(&result), "the result, whole");
        assert!(body.get("tools").is_none());
        // The tier's model at its default thinking level and reply limit.
        assert_eq!(
            (&body["reasoning"], &body["max_completion_tokens"]),
            (&json!({ "enabled": true }), &json!(8_192))
        );
        assert_eq!(h.fake.seen().len(), 3, "one summary call");
    }

    #[test]
    fn a_summary_call_has_room_to_think_and_write() {
        let chat = CallOptions::default();
        let limit = |window, most| summary_options(chat, window, most).output_limit();
        assert_eq!(limit(1_000_000, Some(64_000)), SUMMARY_REPLY_TOKENS);
        assert_eq!(
            limit(1_000_000, Some(16_000)),
            16_000,
            "the model's own most"
        );
        assert_eq!(
            limit(128_000, Some(64_000)),
            16_000,
            "an eighth of the window"
        );
        assert_eq!(
            limit(32_000, Some(64_000)),
            8_192,
            "never less than the chat's"
        );
        assert_eq!(limit(1_000_000, None), 8_192, "the model's most unknown");
        let long = CallOptions {
            max_output_tokens: Some(100_000),
            ..chat
        };
        assert_eq!(
            summary_options(long, 1_000_000, Some(128_000)).output_limit(),
            100_000
        );
    }

    #[test]
    fn a_chat_that_sets_no_reply_limit_gets_one_from_its_model() {
        let limit = |set, window, most| {
            let options = CallOptions {
                max_output_tokens: set,
                ..CallOptions::default()
            };
            default_reply_limit(options, window, most).output_limit()
        };
        assert_eq!(limit(None, 1_000_000, Some(128_000)), 32_768, "Sonnet 5.5");
        assert_eq!(
            limit(None, 200_000, Some(64_000)),
            25_000,
            "an eighth of 200K"
        );
        assert_eq!(limit(None, 64_000, None), 8_192, "the model's most unknown");
        assert_eq!(
            limit(None, 32_000, Some(64_000)),
            8_192,
            "never less than 8,192"
        );
        assert_eq!(limit(Some(1_000), 1_000_000, Some(128_000)), 1_000, "set");
        assert_eq!(
            limit(Some(100_000), 1_000_000, Some(128_000)),
            100_000,
            "set"
        );
    }

    /// Run 8 of the swarm eval: a manager writing five briefs in one reply was cut at 8,192.
    #[tokio::test]
    async fn a_turn_sends_its_models_default_reply_limit() {
        let catalog = Reply::json(
            200,
            json!({ "data": [{
                "id": "vendor/model", "name": "Vendor Model", "context_length": 200_000,
                "architecture": { "input_modalities": ["text"], "output_modalities": ["text"] },
                "pricing": { "prompt": "0.000001", "completion": "0.000005" },
                "supported_parameters": ["tools"],
                "top_provider": { "max_completion_tokens": 64_000 },
            }] }),
        );
        let mut h = harness(vec![catalog, text_reply("ok"), text_reply("again")]).await;
        read_prices_from_the_fake(&mut h);
        h.say("first").await;
        let sent = |call: usize| h.fake.seen()[call].body["max_completion_tokens"].clone();
        assert_eq!(sent(1), json!(25_000), "an eighth of its window");

        h.db.call(|conn| {
            conn.execute(
                "UPDATE chat_sessions SET max_output_tokens = 1000 WHERE id = ?1",
                [SESSION],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        h.say("second").await;
        assert_eq!(sent(2), json!(1_000), "the chat's own");
    }

    /// Run 10 of the swarm eval: the fast tier thought through the chat's 8,192 tokens and wrote
    /// nothing. Its model's own most, from the catalog, gives the summary room.
    #[tokio::test]
    async fn the_fast_tier_summarizes_with_a_summarys_reply_limit() {
        let catalog = Reply::json(
            200,
            json!({ "data": [{
                "id": "vendor/fast", "name": "Vendor Fast", "context_length": 1_000_000,
                "architecture": { "input_modalities": ["text"], "output_modalities": ["text"] },
                "pricing": { "prompt": "0.000001", "completion": "0.000005" },
                "supported_parameters": ["tools"],
                "top_provider": { "max_completion_tokens": 64_000 },
            }] }),
        );
        let mut h = harness(vec![
            catalog,
            text_reply("ok"),
            text_reply("Summary."),
            text_reply("done"),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        compact_with_the_fast_tier(
            &h,
            Some(r#"{"provider":"openrouter","model":"vendor/fast"}"#),
        )
        .await;
        h.say("first").await;
        h.db.call(|conn| {
            let answer = Completion {
                text: Some("a".repeat(400_000)),
                ..cut_reply(&Live::default(), "vendor/model", None)
            };
            chat_store::insert_assistant(conn, SESSION, None, "openrouter", None, &answer)?;
            Ok(())
        })
        .await
        .unwrap();
        h.say("next").await;

        let entries = h.full_transcript_of(SESSION).await;
        assert_eq!(
            kinds(&entries)[entries.len() - 4..],
            ["user", "compaction", "system", "assistant"]
        );
        let body = h.fake.seen()[2].body.clone();
        assert_eq!(body["model"], "vendor/fast");
        assert_eq!(
            body["max_completion_tokens"],
            json!(SUMMARY_REPLY_TOKENS),
            "the chat's calls keep 8,192"
        );
        assert_eq!(h.fake.seen()[3].body["max_completion_tokens"], json!(8_192));
    }

    #[tokio::test]
    async fn with_no_fast_tier_it_compacts_cached_and_says_so() {
        let long = "a".repeat(100_000);
        let h = harness(vec![
            text_reply_with_tokens(&long, 100_000, 0),
            text_reply("Summary of it."),
            text_reply("done"),
        ])
        .await;
        compact_with_the_fast_tier(&h, None).await;
        h.say("first").await;
        let entries = h.full_transcript_of(SESSION).await;
        assert_eq!(entries.len(), 3);
        h.say("second").await;

        let entries = h.full_transcript_of(SESSION).await;
        assert_eq!(
            kinds(&entries)[3..],
            ["user", "notice", "compaction", "system", "assistant"]
        );
        assert_eq!(
            notice_text(&entries[4]),
            "Compacting with this chat's own model: no fast tier is set."
        );
        assert_eq!(
            h.request_messages(1).last().unwrap()["content"],
            compaction::CACHED_PROMPT
        );
    }

    /// Run 10 of the swarm eval: after one failed compaction, a turn grew 35K tokens past its
    /// compaction point without another try. It tries again one warning step further on.
    #[tokio::test]
    async fn a_failed_compaction_is_tried_again_one_warning_step_on() {
        // A search whose call reported `prompt` tokens, which the next estimate starts from.
        let search = |id: &str, prompt: u32| {
            Reply::json(
                200,
                json!({
                    "model": "vendor/model-answered",
                    "choices": [{ "index": 0, "finish_reason": "tool_calls", "message": {
                        "role": "assistant", "content": null,
                        "tool_calls": [{ "id": id, "type": "function", "function":
                            { "name": "history_search", "arguments": SEARCH } }],
                    } }],
                    "usage": { "prompt_tokens": prompt, "completion_tokens": 20 },
                }),
            )
        };
        // An unknown window, 128,000: compacting at 50,000, a warning step of 12,800. The first
        // reply is longer than what a compaction keeps.
        let long = "a".repeat(100_000);
        let h = harness(vec![
            text_reply_with_tokens(&long, 60_000, 0),
            calls_reply(&[("c1", "history_search", SEARCH)]),
            search("a", 65_000),
            search("b", 75_000),
            text_reply("Summary of it."),
            text_reply("done"),
        ])
        .await;
        let user = h.user.0;
        h.db.call(move |conn| {
            conn.execute(
                "INSERT INTO director_settings (user_id, context_compact_tokens) \
                 VALUES (?1, 50000)",
                [user],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        h.say("first").await;
        let entries = h.say("second").await;

        let notices: Vec<&str> = entries
            .iter()
            .filter(|entry| matches!(entry, ChatEntry::Notice { .. }))
            .map(notice_text)
            .collect();
        assert_eq!(notices.len(), 1, "{:?}", kinds(&entries));
        assert!(
            notices[0].ends_with("The turn goes on, and tries again at about 73k tokens."),
            "{}",
            notices[0]
        );
        let summary_asked = |call: usize| {
            h.request_messages(call).last().unwrap()["content"] == compaction::CACHED_PROMPT
        };
        assert!(summary_asked(1), "the first try");
        assert!(!summary_asked(3), "at 65K, under the step: no try");
        assert!(summary_asked(4), "at 75K, past it: tried again");
        assert_eq!(kinds(&entries).last(), Some(&"assistant"));
        assert!(kinds(&entries).contains(&"compaction"));
        assert_eq!(h.fake.seen().len(), 6);
        assert_valid(&entries);
    }

    #[tokio::test]
    async fn a_cached_compaction_that_calls_a_tool_stores_no_summary_and_says_so() {
        let long = "a".repeat(100_000);
        let h = harness(vec![
            text_reply_with_tokens(&long, 100_000, 0),
            calls_reply(&[("c1", "history_search", SEARCH)]),
            text_reply("done"),
        ])
        .await;
        h.say("first").await;
        let entries = h.say("second").await;

        assert_eq!(
            kinds(&entries)[2..],
            ["user", "assistant", "notice", "assistant"]
        );
        assert_eq!(
            notice_text(&entries[4]),
            "The conversation wasn't compacted: the model called history_search instead of \
             writing the summary. The turn goes on, and tries again at about 112k tokens."
        );
        // Its cost counts; the call isn't kept, so nothing waits for a result.
        let ChatEntry::Assistant {
            text, tool_calls, ..
        } = &entries[3]
        else {
            panic!("expected the summary call's empty reply");
        };
        assert_eq!((text, tool_calls.is_empty()), (&None, true));
        assert_valid(&entries);
        assert_eq!(h.fake.seen().len(), 3, "the search never ran");
        let (_, context) = call(
            &app(&h),
            Method::GET,
            &format!("/sessions/{SESSION}/context"),
            None,
        )
        .await;
        assert_eq!(context["spend"]["model_calls"], 3);
    }

    #[tokio::test]
    async fn a_cached_compaction_refused_as_too_long_is_made_from_the_transcript() {
        let long = "a".repeat(100_000);
        let h = harness(vec![
            text_reply_with_tokens(&long, 100_000, 0),
            failure(400, "prompt is too long: 130000 tokens > 128000 maximum"),
            text_reply("Summary of it."),
            text_reply("done"),
        ])
        .await;
        h.say("first").await;
        h.say("second").await;

        assert_eq!(kinds(&h.full_transcript_of(SESSION).await), COMPACTED);
        let summary_call = h.request_messages(2);
        assert_eq!(summary_call[0]["content"], compaction::SUMMARY_PROMPT);
        assert_eq!(
            summary_call[1]["content"],
            "<conversation>\n#1 [User]: first\n</conversation>"
        );
    }

    #[tokio::test]
    async fn a_conversation_compacting_cant_bring_under_three_quarters_still_goes() {
        // 100,000 reported, but all of it in the newest part a compaction keeps.
        let h = harness(vec![
            text_reply_with_tokens("ok", 100_000, 0),
            text_reply("done"),
        ])
        .await;
        h.say("first").await;
        let entries = h.say("second").await;

        assert_eq!(kinds(&entries)[2..], ["user", "assistant"], "no notice");
        assert_eq!(h.fake.seen().len(), 2, "no summary call");
    }

    /// A reply that calls `history_search` once and reports costing `cost` dollars.
    fn search_costing(cost: f64) -> Reply {
        Reply::json(
            200,
            json!({
                "model": "vendor/model-answered",
                "choices": [{ "index": 0, "finish_reason": "tool_calls", "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{ "id": "c1", "type": "function",
                                     "function": { "name": "history_search", "arguments": SEARCH } }],
                } }],
                "usage": { "prompt_tokens": 100, "completion_tokens": 20, "cost": cost },
            }),
        )
    }

    /// A reply named as the chat's own model, whose prompt was `prompt_tokens`.
    fn reply_of_its_model(prompt_tokens: u32) -> Reply {
        Reply::json(
            200,
            json!({
                "model": "vendor/model",
                "choices": [{ "index": 0, "finish_reason": "stop",
                              "message": { "role": "assistant", "content": "Done." } }],
                "usage": { "prompt_tokens": prompt_tokens, "completion_tokens": 20,
                           "cost": 0.000_012_5 },
            }),
        )
    }

    #[tokio::test]
    async fn a_call_minutes_after_the_last_holds_its_prompt_at_the_cache_read_price() {
        let prices = Reply::json(
            200,
            json!({ "data": [{
                "id": "vendor/model", "name": "Vendor Model", "context_length": 200_000,
                "architecture": { "input_modalities": ["text"], "output_modalities": ["text"] },
                "pricing": { "prompt": "0.000001", "completion": "0.000005",
                             "input_cache_read": "0.0000001" },
                "supported_parameters": ["tools"],
            }] }),
        );
        let mut h = harness(vec![
            prices,
            reply_of_its_model(100_000),
            reply_of_its_model(100_000),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        // $0.05 a message. The 100,000 tokens of the last call's prompt are $0.10 at the prompt
        // price, and $0.01 read from the cache.
        make_foreman(&h, SESSION, 50_000_000).await;
        let entries = h.say("one").await;
        assert_eq!(kinds(&entries), ["user", "assistant"]);
        let age = |ago: &'static str| {
            h.db.call(move |conn| {
                conn.execute(
                    "UPDATE chat_entries SET created_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?1)
                     WHERE kind = 'assistant'",
                    [ago],
                )
            })
        };

        // Five minutes on, the cache is cold: the whole prompt is held at the prompt price.
        age("-5 minutes").await.unwrap();
        let entries = h.say("two").await;
        assert_eq!(kinds(&entries)[2..], ["user", "notice"]);
        let notice = notice_text(&entries[3]);
        assert!(
            notice.starts_with("Waiting for money: the next call could cost up to $0.10"),
            "{notice}"
        );

        // A minute on, it is warm: the call goes.
        age("-1 minutes").await.unwrap();
        let entries = h.say("three").await;
        assert_eq!(kinds(&entries)[4..], ["user", "assistant"]);
        assert_eq!(h.fake.seen().len(), 3, "the price list and two calls");
    }

    /// A chat stops before a call its team's pool can't hold, and goes on once money is added
    /// (`plans/work-queue.md`). A call can cost about $0.01: the first fits $0.012; the second,
    /// after $0.008 spent, can't.
    #[tokio::test]
    async fn a_chat_stops_before_a_call_its_teams_pool_cant_hold_and_goes_on_once_it_is_added_to() {
        let mut h = harness(vec![
            vendor_model_prices(),
            search_costing(0.008),
            text_reply("Done."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 12_000_000).await;
        let team =
            h.db.call(|conn| Ok(crate::pool::team_of(conn, SESSION)?.expect("the chat's team")))
                .await
                .unwrap();

        let entries = h.say("go").await;
        assert_eq!(
            kinds(&entries),
            ["user", "assistant", "tool_result", "notice"]
        );
        let notice = notice_text(&entries[3]);
        assert!(
            notice.ends_with(
                "and the team's pool of $0.012 has $0.004 left. It goes on once money is added in \
                 Settings."
            ),
            "{notice}"
        );
        assert_eq!(h.fake.seen().len(), 2, "the price list and one call");
        assert_eq!(paused_of(&h, SESSION).await, Some(Paused::Budget));
        assert_eq!(
            agent_spend(&h, SESSION).await,
            Some(AgentSpend {
                spent: usd(8_000_000),
                held: UsdNanos::ZERO,
            })
        );

        let added = UsdNanos::from_nanos(1_000_000_000).unwrap();
        h.db.call(move |conn| crate::pool::add(conn, team, added, None))
            .await
            .unwrap();
        let entries = h.say("go on").await;
        assert_eq!(kinds(&entries)[4..], ["user", "assistant"]);
    }

    #[tokio::test]
    async fn a_model_whose_price_isnt_known_is_refused_to_a_foreman_and_runs_in_a_plain_chat() {
        // The harness's price list can't be read.
        let h = harness(vec![text_reply("Plain.")]).await;
        let plain = h.new_session("vendor/model").await;
        make_foreman(&h, SESSION, 10_000_000).await;

        let entries = h.say("go").await;
        assert_eq!(kinds(&entries), ["user", "notice"]);
        let notice = notice_text(&entries[1]);
        assert!(
            notice.starts_with(
                "Stopped: what a call to vendor/model could cost isn't known, so the team's \
                 pool can't hold it: OpenRouter's price list "
            ),
            "{notice}"
        );
        assert!(h.fake.seen().is_empty());

        let entries = h.say_in(plain, "go").await;
        assert_eq!(kinds(&entries), ["user", "assistant"]);
        assert_eq!(agent_spend(&h, plain).await, None);
    }

    #[tokio::test]
    async fn a_call_in_flight_holds_its_worst_case_until_its_reply_takes_its_place() {
        let g = gated(vec![text_reply("Done.")]);
        let mut script = vec![vendor_model_prices()];
        script.extend(g.replies);
        let mut h = harness(script).await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 12_000_000).await;

        h.chat
            .send(h.user, SESSION, "go".into(), None)
            .await
            .unwrap();
        g.arrived.wait(0).await;
        let held = agent_spend(&h, SESSION).await.unwrap();
        // The prompt's price, with its tools, and the reply limit's: most of the pool.
        assert!(
            (usd(5_000_000)..usd(12_000_000)).contains(&held.held),
            "{held:?}"
        );
        assert_eq!(held.spent, UsdNanos::ZERO);

        g.gates[0].notify_one();
        h.chat.wait_for_turn(SESSION).await;
        // The reply reported $0.0000125.
        assert_eq!(
            agent_spend(&h, SESSION).await,
            Some(AgentSpend {
                spent: usd(12_500),
                held: UsdNanos::ZERO,
            })
        );
    }

    #[tokio::test]
    async fn a_stored_reply_lets_go_of_its_hold_before_its_tool_calls_run() {
        let hello = json!({ "command": "echo hello" }).to_string();
        // The sentinel's first stage, held while the test looks.
        let screen = gated(vec![flagged()]);
        let mut script = vec![
            vendor_model_prices(),
            calls_reply(&[("s1", "shell_run", &hello)]),
        ];
        script.extend(screen.replies);
        script.extend([review_reply("deny", "high"), text_reply("Understood.")]);
        let mut h = harness(script).await;
        read_prices_from_the_fake(&mut h);
        // Room for the Director's prompt and tools at the fake's prices, about $0.005 of it.
        make_foreman(&h, SESSION, 20_000_000).await;
        let ws = h.files.path().join("ws");
        let folders = json!([dunce::canonicalize(&ws).unwrap()]).to_string();
        h.db.call(move |conn| {
            conn.execute(
                "UPDATE chat_sessions SET folders = ?1 WHERE id = ?2",
                rusqlite::params![folders, SESSION],
            )
        })
        .await
        .unwrap();

        h.chat
            .send(h.user, SESSION, "say hello".into(), None)
            .await
            .unwrap();
        screen.arrived.wait(0).await;
        // The reply that asked for the call is stored with its cost, and holds nothing.
        let between = agent_spend(&h, SESSION).await.unwrap();
        assert_eq!((between.spent, between.held), (usd(12_500), UsdNanos::ZERO));

        screen.gates[0].notify_one();
        h.chat.wait_for_turn(SESSION).await;
        assert_eq!(
            kinds(&h.transcript().await),
            ["user", "assistant", "tool_result", "assistant"]
        );
    }

    #[tokio::test]
    async fn a_compaction_whose_call_the_pool_cant_hold_isnt_made() {
        let long = "a".repeat(100_000);
        let mut h = harness(vec![
            vendor_model_prices(),
            text_reply(&long),
            text_reply("ok"),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        h.say("first").await;
        h.say("second").await;
        // Its summary call can cost more than $0.005: its reply limit alone is 1000 tokens at $5
        // per million.
        make_foreman(&h, SESSION, 4_000_000).await;

        let uri = format!("/sessions/{SESSION}/compact");
        let (status, _) = call(&app(&h), Method::POST, &uri, Some(json!({}))).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        h.chat.wait_for_turn(SESSION).await;

        let entries = h.transcript().await;
        let notice = notice_text(entries.last().unwrap());
        assert!(
            notice.starts_with("Waiting for money: the next call could cost up to $0.0"),
            "{notice}"
        );
        // The pool was set after the replies, so nothing of it is spent.
        assert!(
            notice.ends_with(
                "the team's pool of $0.004 has $0.004 left. It goes on once money is added in \
                 Settings."
            ),
            "{notice}"
        );
        assert_eq!(h.fake.seen().len(), 3, "no summary call");
    }

    #[tokio::test]
    async fn a_hire_whose_pool_cant_pay_its_reply_limit_runs_with_the_reply_it_can_pay_for() {
        // Priced as Claude Sonnet 5.5 is: $2 and $10 per million tokens.
        let prices = Reply::json(
            200,
            json!({ "data": [{
                "id": "vendor/model",
                "name": "Vendor Model",
                "context_length": 1_000_000,
                "architecture": { "input_modalities": ["text"], "output_modalities": ["text"] },
                "pricing": { "prompt": "0.000002", "completion": "0.00001" },
                "supported_parameters": ["tools"],
            }] }),
        );
        let mut h = harness(vec![prices, text_reply("Done.")]).await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 1_000_000_000).await;
        // Its hirer's reply limit of 128,000 tokens, which alone could cost $1.28.
        let (paid, short) = (
            hire(&h, SESSION, "worker", 1_000_000_000).await,
            hire(&h, SESSION, "worker", 40_000_000).await,
        );
        h.db.call(|conn| conn.execute("UPDATE chat_sessions SET max_output_tokens = 128000", []))
            .await
            .unwrap();

        brief_by_hand(&h, paid, SESSION).await;
        h.chat.wait_for_turn(paid).await;
        assert_eq!(kinds(&h.transcript_of(paid).await), ["user", "assistant"]);
        // $1 less the prompt's price, at $10 per million: just under 100,000 tokens.
        let limit = h.fake.seen()[1].body["max_completion_tokens"]
            .as_u64()
            .unwrap();
        assert!((90_000..100_000).contains(&limit), "{limit}");
        assert_eq!(agent_spend(&h, paid).await.unwrap().spent, usd(12_500));

        // $0.04 can't pay for the shortest reply a pool cuts to: it stops before its call. The
        // paid worker's report woke the Director, whose call would hold the pool too.
        h.chat.wait_idle().await;
        make_foreman(&h, SESSION, 40_000_000).await;
        brief_by_hand(&h, short, SESSION).await;
        h.chat.wait_for_turn(short).await;
        let entries = h.transcript_of(short).await;
        assert_eq!(kinds(&entries), ["user", "notice"]);
        let notice = notice_text(&entries[1]);
        assert!(
            notice.contains(&format!(
                " with its reply cut to {SMALLEST_REPLY_TOKENS} tokens, and the team's pool of \
                 $0.04 has $0.04 left. It goes on"
            )),
            "{notice}"
        );
    }

    #[tokio::test]
    async fn a_worker_stops_when_its_hirers_calls_spent_the_pool() {
        let mut h = harness(vec![vendor_model_prices()]).await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 10_000_000).await;
        let worker = hire(&h, SESSION, "worker", 50_000_000).await;
        // The foreman's own calls have spent $0.006 of the pool's $0.01.
        h.db.call(|conn| {
            conn.execute_batch(
                "INSERT INTO chat_entries (session_id, kind, text) VALUES (1, 'user', 'hire one');
                 INSERT INTO chat_entries
                     (session_id, team_id, kind, model, provider, tool_calls, cost_nanos)
                 SELECT 1, team_id, 'assistant', 'm', 'openrouter', '[]', 6000000
                 FROM chat_sessions WHERE id = 1;",
            )
        })
        .await
        .unwrap();

        brief_by_hand(&h, worker, SESSION).await;
        h.chat.wait_for_turn(worker).await;
        let entries = h.transcript_of(worker).await;
        assert_eq!(kinds(&entries), ["user", "notice"]);
        let notice = notice_text(&entries[1]);
        assert!(
            notice.ends_with(
                "and the team's pool of $0.01 has $0.004 left. It goes on once money is added in \
                 Settings."
            ),
            "{notice}"
        );
        assert_eq!(h.fake.seen().len(), 1, "only the price list");
    }

    #[tokio::test]
    async fn of_two_workers_that_each_fit_alone_one_call_runs_and_the_other_stops() {
        let g = gated(vec![text_reply("First.")]);
        let mut script = vec![vendor_model_prices()];
        script.extend(g.replies);
        script.push(text_reply("Noted."));
        let mut h = harness(script).await;
        read_prices_from_the_fake(&mut h);
        // A worker's call can cost about $0.008: one fits the pool's $0.012, two don't.
        make_foreman(&h, SESSION, 12_000_000).await;
        let first = hire(&h, SESSION, "worker", 12_000_000).await;
        let second = hire(&h, SESSION, "worker", 12_000_000).await;

        h.chat.send(h.user, first, "go".into(), None).await.unwrap();
        g.arrived.wait(0).await;
        let entries = h.say_in(second, "go too").await;
        assert_eq!(kinds(&entries), ["user", "notice"]);
        let notice = notice_text(&entries[1]);
        assert!(
            notice.contains("and the team's pool of $0.012 has $0.00"),
            "{notice}"
        );
        // Its report wakes the foreman, whose call doesn't fit either while the first holds.
        until(&h, SESSION, &["user", "notice"]).await;

        g.gates[0].notify_one();
        h.chat.wait_for_turn(first).await;
        assert_eq!(kinds(&h.transcript_of(first).await), ["user", "assistant"]);
        // The first's report wakes the foreman again, and now its call fits.
        until(&h, SESSION, &["user", "notice", "user", "assistant"]).await;
        h.chat.wait_idle().await;
        let foreman = agent_spend(&h, SESSION).await.unwrap();
        assert_eq!((foreman.spent, foreman.held), (usd(25_000), UsdNanos::ZERO));
    }

    /// Fails unless `entry` is the notice a turn stops with at a 10 MB limit.
    fn assert_storage_stop(entry: &ChatEntry) {
        let notice = notice_text(entry);
        assert!(
            notice.starts_with("Stopped: your chats hold 10."),
            "{notice}"
        );
        assert!(
            notice.ends_with(
                " MB; this server's limit for an account is 10.0 MB. Delete chats in Settings → \
                 Usage, then send a message to go on."
            ),
            "{notice}"
        );
    }

    /// Whether `session` has a call running, a call waiting for a decision, or a turn marked
    /// running.
    async fn left_running(h: &Harness, session: i64) -> (Option<String>, Option<String>, bool) {
        h.db.call(move |conn| {
            conn.query_row(
                "SELECT running_call_id, awaiting_call_id, turn IS NOT NULL
                 FROM chat_sessions WHERE id = ?1",
                [session],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
        })
        .await
        .unwrap()
    }

    /// Sends "go" to `SESSION` of `h`, whose replies `g` holds back from the `gate`th on, fills
    /// its account past its 10 MB while that reply is held, and waits for the turn to end.
    async fn fill_during_reply(h: &Harness, (gates, arrived): Held<'_>, gate: usize) {
        for earlier in &gates[..gate] {
            earlier.notify_one();
        }
        h.chat
            .send(h.user, SESSION, "go".into(), None)
            .await
            .unwrap();
        arrived.wait(gate).await;
        h.fill_storage(10_000_000);
        gates[gate].notify_one();
        h.chat.wait_for_turn(SESSION).await;
    }

    /// A `Gated`'s gates and arrivals, once its replies went to the harness.
    type Held<'a> = (&'a [Arc<Notify>], &'a crate::chat::test_support::Arrivals);

    #[tokio::test]
    async fn a_turn_stops_before_its_next_call_once_the_accounts_chats_are_full() {
        let g = gated(vec![calls_reply(&[("c1", "history_search", SEARCH)])]);
        let h = harness_with_storage(g.replies, 10_000_000).await;
        fill_during_reply(&h, (&g.gates, &g.arrived), 0).await;

        // The step's result is stored, then the turn ends without a call: nothing runs.
        let entries = h.transcript().await;
        assert_eq!(
            kinds(&entries),
            ["user", "assistant", "tool_result", "notice"]
        );
        assert_storage_stop(&entries[3]);
        assert_eq!(h.fake.seen().len(), 1);
        assert_eq!(left_running(&h, SESSION).await, (None, None, false));
        assert_eq!(
            paused_of(&h, SESSION).await,
            None,
            "a plain chat never pauses"
        );
    }

    #[tokio::test]
    async fn a_compactions_summary_call_stops_too_from_the_cache_or_the_fast_tier() {
        for fast in [false, true] {
            let long = "a".repeat(100_000);
            let g = gated(vec![
                text_reply(&long),
                calls_reply(&[("c1", "context_compact", "{}")]),
            ]);
            let h = harness_with_storage(g.replies, 10_000_000).await;
            if fast {
                compact_with_the_fast_tier(
                    &h,
                    Some(r#"{"provider":"openrouter","model":"vendor/fast"}"#),
                )
                .await;
            }
            g.gates[0].notify_one();
            h.say("first").await;
            fill_during_reply(&h, (&g.gates, &g.arrived), 1).await;

            let entries = h.transcript().await;
            assert_eq!(
                kinds(&entries)[entries.len() - 3..],
                ["assistant", "tool_result", "notice"],
                "fast: {fast}"
            );
            assert_storage_stop(entries.last().unwrap());
            assert_eq!(h.fake.seen().len(), 2, "no summary call; fast: {fast}");
            assert_eq!(left_running(&h, SESSION).await, (None, None, false));
        }
    }

    #[tokio::test]
    async fn a_woken_agent_stops_at_its_first_call_and_its_report_reaches_its_hirer() {
        let h = harness_with_storage(vec![], 10_000_000).await;
        make_foreman(&h, SESSION, 10_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        h.fill_storage(10_000_000);

        brief_by_hand(&h, worker, SESSION).await;
        h.chat.wait_for_turn(worker).await;
        let entries = h.transcript_of(worker).await;
        assert_eq!(kinds(&entries), ["user", "notice"]);
        assert_storage_stop(&entries[1]);
        // Its report wakes the Director, whose turn stops the same way: the tree winds down.
        until(&h, SESSION, &["user", "notice"]).await;
        h.chat.wait_idle().await;
        assert_eq!(h.fake.seen().len(), 0);
        assert_eq!(paused_of(&h, worker).await, None);
    }
}
