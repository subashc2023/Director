//! The turn task: `run_turn` and the loop of model calls and tool calls in `drive_turn`.

use std::sync::Arc;

use tokio::sync::watch;

use super::finished;
use super::harness_turn;
use super::live::Live;
use super::prompt::offered_tools;
use super::slots::Slot;
use super::turn_call::{
    Called, Compacted, SMALLEST_REPLY_TOKENS, Turn, call_options, callable, cut_reply,
    default_reply_limit, head_tokens, read_request, request_messages, window_of, with_reply_limit,
};
use super::turns::{Start, StopReason, TurnState, stop_asked, stop_reason};
use crate::budget;
use crate::chat::calls::tool_calls::answer_pending;
use crate::chat::{Chat, NOT_IN_TEAM};
use crate::chat_completions::{Call, ChatError, Delta, FinishReason, ToolSpec};
use crate::chat_store;
use crate::compaction;
use crate::db::Db;
use crate::money::UsdNanos;
use crate::providers;
use crate::sessions;
use crate::timers;

/// What a turn cost, for the log.
pub(super) struct TurnStats {
    pub(super) session: i64,
    pub(super) model_calls: u32,
    /// Sum of the calls that reported a cost.
    pub(super) cost: UsdNanos,
    pub(super) unpriced_calls: u32,
    /// The sentinel's denials since the last call that wasn't denied (`DENIALS_IN_A_ROW`).
    pub(super) denials_in_a_row: u32,
}

impl TurnStats {
    /// Counts a model call that cost `cost`, when it was reported.
    pub(super) fn count(&mut self, cost: Option<UsdNanos>) {
        self.model_calls += 1;
        match cost {
            // Cannot overflow: each cost is at most $9M, and 200 calls of that is under the
            // $9.2B a `UsdNanos` holds.
            Some(cost) => self.cost = self.cost.checked_add(cost).unwrap_or(self.cost),
            None => self.unpriced_calls += 1,
        }
    }

    /// Counts `calls` model calls, `unpriced` of which reported no cost, that cost `cost`.
    pub(super) fn count_many(&mut self, calls: u32, unpriced: u32, cost: UsdNanos) {
        self.model_calls = self.model_calls.saturating_add(calls);
        self.unpriced_calls = self.unpriced_calls.saturating_add(unpriced);
        self.cost = self.cost.checked_add(cost).unwrap_or(self.cost);
    }
}

/// A call that waited for a decision and was just allowed, and by whom.
#[derive(Debug)]
pub(in crate::chat) struct Allowed {
    pub(in crate::chat) call_id: String,
    /// The agent that allowed it, as `AgentRef` shows it; `None` when the user did.
    pub(in crate::chat) agent: Option<String>,
    /// The agent's note, if it gave one.
    pub(in crate::chat) note: Option<String>,
    /// Whether the call is a hire's. A hire reports to agents that weren't in its chat, so its
    /// call's result says who allowed it; the user's own chat isn't told what the user did.
    pub(in crate::chat) hired: bool,
}

impl Allowed {
    pub(super) fn by(&self) -> &str {
        self.agent.as_deref().unwrap_or("the user")
    }

    /// What the call's agent is told, so it can say so: the call waited, and who allowed it, with
    /// the note as the notice in its chat shows it (`Chat::decide_for`). A note ends a sentence
    /// itself, so nothing follows it.
    pub(super) fn told(&self) -> String {
        let said = self
            .note
            .as_deref()
            .map_or_else(|| ".".to_owned(), |note| format!(": {note}"));
        format!(
            "Your call waited for a decision. Allowed by {}{said}",
            self.by()
        )
    }
}

/// The turn task. Its outcome is in the transcript; the only thing left to do with a database
/// failure is to log it.
pub(super) async fn run_turn(
    chat: Arc<Chat>,
    session: i64,
    stop: watch::Receiver<Option<StopReason>>,
    live: watch::Sender<Live>,
    start: Start,
) {
    let db = &chat.db;
    let mut stats = TurnStats {
        session,
        model_calls: 0,
        cost: UsdNanos::ZERO,
        unpriced_calls: 0,
        denials_in_a_row: 0,
    };
    // A compaction asked for by hand isn't work an agent reports on.
    let reports = !matches!(start, Start::Compact(_));
    // A harness chat's turns run in its CLI, on its machine.
    let provider = db
        .call(move |conn| sessions::settings(conn, session).map(|settings| settings.provider))
        .await;
    let driven = match provider.map(|provider| providers::harness_of(&provider)) {
        Ok(Some(_)) => harness_turn::drive_turn(&chat, &stop, &live, start, &mut stats).await,
        Ok(None) => drive_turn(&chat, &stop, &live, start, &mut stats).await,
        Err(err) => Err(err),
    };
    // However it ended; what is still queued waits for the next message. Left marked, the
    // session's next message still starts a turn (`Chat::send`).
    if let Err(err) = db
        .call(move |conn| chat_store::end_turn(conn, session))
        .await
    {
        tracing::error!(session, error = %err, "couldn't store that the chat turn ended");
    }
    if let Err(err) = driven {
        tracing::error!(session, error = %err, "chat turn aborted by a database error");
        if let Err(err) = notice(db, session, "The turn stopped because of a database error.").await
        {
            tracing::error!(session, error = %err, "couldn't record the database error either");
        }
    }
    let reported = match reports {
        true => chat.report(session).await.unwrap_or_else(|err| {
            tracing::error!(session, error = %err, "couldn't report the agent's turn");
            None
        }),
        false => None,
    };
    // Before the turn takes itself out, so the tree is never idle between a report and the turn
    // it starts.
    if let Some(reported) = reported
        && let Err(err) = chat.pass_on(reported, session).await
    {
        tracing::error!(session, error = %err, "couldn't wake the agent's hirer");
    }
    // The turn takes itself out, so another may start. While the server shuts down, `wake`
    // starts nothing.
    let again = match chat.lock().sessions.remove(&session) {
        Some(TurnState::Running { again, .. }) => Some(again),
        _ => None,
    };
    chat.list_changed();
    // A ticket's chat may be over now: the tickets' task looks at once (`Chat::run_tickets`).
    chat.tickets_changed.notify_one();
    if reports
        && again != Some(true)
        && let Err(err) = chat.tell_if_finished(session).await
    {
        tracing::error!(session, error = %err, "couldn't tell that the chat finished");
    }
    if again == Some(true)
        && let Err(err) = chat.wake(session).await
    {
        tracing::error!(session, error = %err, "couldn't wake a chat");
    }
    // Another hire's turn that ended with this one saw it still running, and held its report.
    if let Some(reported) = reported
        && let Err(err) = chat.release(reported.hirer, None).await
    {
        tracing::error!(session, error = %err, "couldn't wake the agent's hirer");
    }
    tracing::info!(
        session,
        model_calls = stats.model_calls,
        cost_nanodollars = stats.cost.nanos(),
        unpriced_calls = stats.unpriced_calls,
        "chat turn finished"
    );
}

/// Runs a turn from `start`. After a call the user has just allowed (see `Chat::decide`), it
/// first answers the newest reply's calls that have no result yet, which include it, and only
/// then calls the model. Before each call, a conversation past its account's share of the model's
/// window, or that would outgrow it, is compacted (`compaction`), and so is one the provider
/// refuses as too long, once a turn, and
/// one whose model asked for it in the step just answered (`context_compact`). A step's first
/// tool result says how full the context is when it reaches a warning level it hasn't been told
/// (`compaction::context_note`).
pub(super) async fn drive_turn(
    chat: &Arc<Chat>,
    stop: &watch::Receiver<Option<StopReason>>,
    live: &watch::Sender<Live>,
    start: Start,
    stats: &mut TurnStats,
) -> rusqlite::Result<()> {
    let Chat {
        db, inference, env, ..
    } = &**chat;
    let session = stats.session;
    let limits = env.limits;
    let Some(_slot) = take_slot(chat, session, &start, live, stop).await? else {
        return Ok(());
    };
    let turn = Turn {
        chat,
        db,
        inference,
        session,
        stop,
        live,
        first_retry_wait: limits.first_retry_wait,
    };
    if !begin_turn(chat, &turn, start, stats).await? {
        return Ok(());
    }
    // A compaction since the last reply: a second in a row can't help.
    let mut compacted = false;
    // A call refused as too long has been compacted for once already this turn.
    let mut overflowed = false;
    // A compaction for being past `compact_at` failed this turn: the turn goes on without it
    // until its estimate reaches this, one warning step further on (`compaction::retry_at`),
    // rather than paying for a failing summary call on every step.
    let mut retry_at: Option<u32> = None;
    // Model calls since the turn, or its latest round, began.
    let mut calls = 0;
    // A reply ran out of tokens while thinking and was sent the note to go on (`THOUGHT_TOO_LONG`).
    let mut nudged = false;
    let mut timer_told = false;
    'calls: loop {
        // Only a test sets a most.
        if limits.model_calls == Some(calls) {
            let why = format!(
                "Stopped after {calls} model calls without a final answer. Send a message to \
                 continue."
            );
            return notice(db, session, why).await;
        }
        calls += 1;
        if let Some(reason) = stop_asked(stop) {
            return notice(db, session, format!("{}.", reason.stopped())).await;
        }
        if db
            .call(move |conn| chat_store::repeats(conn, session))
            .await?
        {
            let why = format!(
                "Stopped: the last {} steps made the same calls and got the same results. Send a \
                 message to go on.",
                chat_store::REPEATS
            );
            return notice(db, session, why).await;
        }
        if let Some(reason) = give_way(chat, session, stop).await? {
            return notice(db, session, format!("{}.", reason.stopped())).await;
        }
        // A compaction the model asked for (`context_compact`), now that the step's results are
        // in, and before messages sent meanwhile are delivered: they would make the ask stale.
        if !compacted
            && let Some(focus) = db
                .call(move |conn| chat_store::compaction_asked(conn, session))
                .await?
        {
            let settings = db
                .call(move |conn| sessions::settings(conn, session))
                .await?;
            let route = match callable(&settings) {
                Ok(route) => route,
                Err(why) => return notice(db, session, why).await,
            };
            let window = window_of(inference, &route, &settings.model).await;
            let estimate = turn.estimate().await?;
            match turn
                .compact(
                    &settings,
                    &route,
                    window,
                    (focus.as_deref(), estimate),
                    stats,
                )
                .await?
            {
                Compacted::Done => compacted = true,
                Compacted::NothingToDo => {
                    let why = "Nothing to compact yet: the conversation is no longer than what a \
                               compaction keeps.";
                    notice(db, session, why).await?;
                }
                Compacted::Stopped => return Ok(()),
                // Without it, the turn can still go on.
                Compacted::Failed(why) => {
                    let why = format!(
                        "The conversation wasn't compacted: {why}. The turn goes on without it."
                    );
                    notice(db, session, why).await?;
                }
                Compacted::Refused(why) => return notice(db, session, why).await,
            }
        }
        // Messages sent since the last step: the model gets them with this call. Their folders
        // aren't read again: that waits for a message sent when no turn runs.
        let delivered = db
            .call(move |conn| {
                let tx = conn.transaction()?;
                let delivered = chat_store::deliver_queued(&tx, session)?;
                tx.commit()?;
                Ok(delivered)
            })
            .await?;
        if delivered > 0 {
            chat.summaries_due();
        }

        // The session's model and tool settings are read before every call, so a change made
        // during a turn applies from the next call: which tools run, not which are sent. The
        // system prompt and tools are the branch's own, as its system entry froze them; the
        // model learns of a change with the next user message. Past `compact_at` (the account's
        // `ContextLimits`, `Settings::context`) the conversation is compacted first; one that
        // compacting can't bring under it still goes, up to `room`, past which the reply might
        // not fit.
        let (head, history, settings, route, window, (estimate, compact_at)) = loop {
            let reading = Arc::clone(inference);
            let (head, history, mut settings) = db
                .call(move |conn| read_request(conn, session, reading.keys()))
                .await?;
            let route = match callable(&settings) {
                Ok(route) => route,
                Err(why) => return notice(db, session, why).await,
            };
            let window = window_of(inference, &route, &settings.model).await;
            let most = inference.max_output(&route, &settings.model).await;
            settings.options = default_reply_limit(settings.options, window, most);
            let fixed = head_tokens(&head);
            let estimate = db
                .call(move |conn| chat_store::context_estimate(conn, session, fixed))
                .await?;
            let output_limit = settings.options.output_limit();
            let compact_at = settings.context.compact_at(window, output_limit);
            let room = compaction::threshold(window, output_limit);
            let waiting = retry_at.is_some_and(|at| estimate < at);
            if estimate <= compact_at || ((compacted || waiting) && estimate <= room) {
                break (
                    head,
                    history,
                    settings,
                    route,
                    window,
                    (estimate, compact_at),
                );
            }
            if compacted {
                let why = format!(
                    "Stopped: the conversation is still about {estimate} tokens after compacting, \
                     past the {room} that fit {}'s window with room for its reply. Pick a \
                     model with a bigger window, or start a new chat.",
                    settings.model
                );
                return notice(db, session, why).await;
            }
            compacted = true;
            match turn
                .compact(&settings, &route, window, (None, estimate), stats)
                .await?
            {
                Compacted::Done => {}
                // The next pass goes on, under `room`.
                Compacted::NothingToDo if estimate <= room => {}
                Compacted::NothingToDo => {
                    let why = format!(
                        "Stopped: the conversation is about {estimate} tokens, past the {room} \
                         that fit {}'s window with room for its reply, and its newest part alone \
                         is that long. Pick a model with a bigger window.",
                        settings.model
                    );
                    return notice(db, session, why).await;
                }
                Compacted::Stopped => return Ok(()),
                Compacted::Failed(why) if estimate <= room => {
                    let at = settings.context.retry_at(estimate, window);
                    retry_at = Some(at);
                    let why = format!(
                        "The conversation wasn't compacted: {why}. The turn goes on, and tries \
                         again at about {}k tokens.",
                        at.min(room).saturating_add(500) / 1_000
                    );
                    notice(db, session, why).await?;
                }
                Compacted::Failed(why) => {
                    let why = format!(
                        "Stopped: the conversation is too long for {}, and compacting it \
                         failed: {why}.",
                        settings.model
                    );
                    return notice(db, session, why).await;
                }
                Compacted::Refused(why) => return notice(db, session, why).await,
            }
        };
        let messages = request_messages(&head, history);
        let specs = head.tools;
        let on_delta = |delta: Delta<'_>| {
            live.send_modify(|live| match delta {
                Delta::Thinking(more) => live.thinking.push_str(more),
                Delta::Text(more) => live.text.push_str(more),
            });
        };
        let output_limit = settings.options.output_limit();
        let least = output_limit.min(SMALLEST_REPLY_TOKENS);
        let model = (&route, settings.model.as_str());
        let reply_limit = match turn
            .reserve(&settings, model, (estimate, true), (output_limit, least))
            .await?
        {
            Ok(reply_limit) => reply_limit,
            Err(why) => return notice(db, session, why).await,
        };
        let call = Call {
            model: &settings.model,
            options: with_reply_limit(call_options(session, &settings), reply_limit),
            messages: &messages,
            tools: &specs,
            on_delta: &on_delta,
        };
        let (reply, cut) = match turn.call_model(&route, &call).await? {
            Called::Replied(reply) => (reply, false),
            Called::Cut { cost } => (cut_reply(&live.borrow(), &settings.model, cost), true),
            Called::Stopped => return Ok(()),
            Called::Failed(ChatError::Refused { status, message })
                if !overflowed && compaction::is_overflow(status, &message) =>
            {
                // Longer than the estimate said: compact, then make the call again.
                overflowed = true;
                match turn
                    .compact(&settings, &route, window, (None, estimate), stats)
                    .await?
                {
                    Compacted::Done => continue 'calls,
                    Compacted::Stopped => return Ok(()),
                    Compacted::Refused(why) => return notice(db, session, why).await,
                    Compacted::NothingToDo | Compacted::Failed(_) => {
                        let why = format!(
                            "The model call failed: {}. Compacting the conversation didn't \
                             make room.",
                            ChatError::Refused { status, message }
                        );
                        return notice(db, session, why).await;
                    }
                }
            }
            Called::Failed(ChatError::PaymentRequired(message))
                if settings.role.is_some() && settings.team.is_some() =>
            {
                let why = turn.out_of_credit(&route, &message).await?;
                return notice(db, session, why).await;
            }
            Called::Failed(err) => {
                return notice(db, session, format!("The model call failed: {err}")).await;
            }
        };
        compacted = false;

        stats.count(reply.cost);
        // A reply that reached its limit while thinking said and did nothing. It isn't sent back
        // on later calls, so no cut-off thinking block is ever replayed.
        let thought_too_long = reply.finish_reason == FinishReason::Length
            && reply.text.is_none()
            && reply.tool_calls.is_empty();
        let mut stored = reply.clone();
        if thought_too_long {
            stored.native = None;
        }
        let (team, provider) = (route.team.id, route.provider.id);
        let machine = route.machine.as_ref().map(|machine| machine.id);
        // A reply with text that would end the turn may end the work: then the user is shown it,
        // whatever started the turn (`plans/shared-pages.md`, 1).
        // One without text, in reply to an agent's message while the tree still works, is the
        // quiet end the Director is asked for: no notice flags it.
        let ends_turn = !cut && reply.tool_calls.is_empty();
        let busy = ends_turn.then(|| chat.lock().busy());
        let silent = reply.text.is_none() && reply.finish_reason == FinishReason::Stop;
        let (entry, quiet) = db
            .call(move |conn| {
                let tx = conn.transaction()?;
                let entry = chat_store::insert_assistant(
                    &tx,
                    session,
                    Some(team),
                    provider,
                    machine,
                    &stored,
                )?;
                let mut quiet = false;
                if let Some(busy) = &busy {
                    let ends_work = finished::ends_work(&tx, session, busy)?;
                    if ends_work && stored.text.is_some() {
                        chat_store::mark_to_user(&tx, entry)?;
                    }
                    quiet = silent && !ends_work && chat_store::answers_agent(&tx, session)?;
                }
                budget::release(&tx, session)?;
                tx.commit()?;
                Ok((entry, quiet))
            })
            .await?;
        live.send_modify(|live| live.entry = Some(entry));

        if cut {
            let reason = stop_reason(stop);
            let why = if reply.cost.is_some() {
                format!("{}.", reason.stopped())
            } else {
                reason.cut_unpriced()
            };
            return notice(db, session, why).await;
        }
        if reply.finish_reason == FinishReason::Length {
            notice(db, session, chat_store::CUT_AT_LIMIT).await?;
        }
        if reply.tool_calls.is_empty() {
            if reply.text.is_none() && !quiet {
                notice(
                    db,
                    session,
                    format!(
                        "The model sent an empty reply (finish reason: {:?}).",
                        reply.finish_reason
                    ),
                )
                .await?;
            }
            // Once a turn, one that ran out while thinking is told so, as a message from the chat
            // itself, and goes on: in the swarm eval a worker's turn ended there with an empty
            // report.
            let nudge = thought_too_long && !nudged;
            nudged |= nudge;
            // Once a turn, a hire whose report its own timer alone holds is told so, and goes on.
            let held = match timer_told || nudge {
                true => None,
                false => chat.held_by_timer(session).await?,
            };
            timer_told |= held.is_some();
            let limit = reply_limit;
            // Messages sent meanwhile begin the next round, as a new message would: with fresh
            // limits. With none, the turn ends, and nothing more is queued for it.
            let more = db
                .call(move |conn| {
                    let tx = conn.transaction()?;
                    if nudge {
                        chat_store::queue_from(
                            &tx,
                            session,
                            session,
                            &thought_too_long_note(limit),
                        )?;
                    }
                    if let Some(timer) = &held {
                        chat_store::queue_from(
                            &tx,
                            session,
                            session,
                            &timers::holds_report(timer),
                        )?;
                    }
                    let more = chat_store::deliver_or_end(&tx, session)?;
                    tx.commit()?;
                    Ok(more)
                })
                .await?;
            if !more {
                return Ok(());
            }
            chat.summaries_due();
            calls = 0;
            continue;
        }

        // Only a chat that can compact on demand is told how full its context is: one whose
        // calls send `context_compact` (`specs`, as its branch froze them) and may run it (its
        // `context` toolset isn't off now).
        let compacts = |tools: &[ToolSpec]| tools.iter().any(|spec| spec.name == "context_compact");
        let context = if compacts(&specs) && compacts(&offered_tools(&settings, inference.keys())) {
            let told = db
                .call(move |conn| chat_store::context_told(conn, session))
                .await?;
            let levels = settings.context.levels(window, compact_at);
            compaction::context_note(estimate, window, compact_at, &levels, told).map(
                |(text, level)| chat_store::StepNote {
                    text,
                    level: Some(level),
                },
            )
        } else {
            None
        };
        let note = context;
        let denials = &mut stats.denials_in_a_row;
        let replied = (None, note, Some(reply_limit));
        if !answer_pending(chat, session, stop, replied, denials).await? {
            return Ok(());
        }
    }
}

/// How often a ticket's turn looks again whether its machines are free (`give_way`).
const FREE_CHECK: std::time::Duration = std::time::Duration::from_secs(5);

/// For a chat working for a running ticket: waits before its next step while a machine it works
/// or calls its model on isn't free (`Machines::is_free`), telling it once why (`plans/
/// work-queue.md`, 5). What already runs on the machine has finished: this step starts nothing
/// new there until it is free again. `Some` when Stop came meanwhile.
async fn give_way(
    chat: &Arc<Chat>,
    session: i64,
    stop: &watch::Receiver<Option<StopReason>>,
) -> rusqlite::Result<Option<StopReason>> {
    let mut told = false;
    loop {
        let (ticket, machines) = chat
            .db
            .call(move |conn| {
                let machines: Vec<(i64, String)> = conn
                    .prepare(
                        "SELECT m.id, m.name FROM chat_sessions s
                         JOIN machines m ON m.id IN (s.machine_id, s.model_machine_id)
                         WHERE s.id = ?1 ORDER BY m.id",
                    )?
                    .query_map([session], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                Ok((crate::tickets::in_ticket(conn, session)?, machines))
            })
            .await?;
        if !ticket {
            return Ok(None);
        }
        let busy = machines.into_iter().find_map(|(machine, name)| {
            match chat.env.machines.free_why(machine) {
                (true, _) => None,
                (false, why) => Some((name, why)),
            }
        });
        let Some((machine, why)) = busy else {
            return Ok(None);
        };
        if !std::mem::replace(&mut told, true) {
            let why = why.unwrap_or_else(|| "not free".to_owned());
            let said =
                format!("Waiting: {machine} isn't free ({why}). This ticket goes on when it is.");
            notice(&chat.db, session, said).await?;
        }
        tokio::select! {
            () = tokio::time::sleep(FREE_CHECK) => {}
            reason = super::turns::stopped(stop) => return Ok(Some(reason)),
        }
    }
}

/// What a chat whose reply reached its `limit` while thinking is told, to go on.
fn thought_too_long_note(limit: u32) -> String {
    format!(
        "Your last reply reached its {limit}-token limit while you were thinking, before you said \
         or did anything, so it was dropped. Take the next step now, and think less before it."
    )
}

/// Takes the turn's slot (`Slots`), before anything that costs and before the turn's time starts.
/// `None` when the turn ends before it begins, with a notice saying why: its chat's account left
/// the team that pays for it, or a stop came while it waited.
async fn take_slot(
    chat: &Arc<Chat>,
    session: i64,
    start: &Start,
    live: &watch::Sender<Live>,
    stop: &watch::Receiver<Option<StopReason>>,
) -> rusqlite::Result<Option<Slot>> {
    let Chat { db, env, .. } = &**chat;
    let Some(team) = db.call(move |conn| sessions::team(conn, session)).await? else {
        notice(
            db,
            session,
            format!("The turn didn't start: {NOT_IN_TEAM}."),
        )
        .await?;
        return Ok(None);
    };
    let woken = matches!(start, Start::Woken);
    match env.slots.take(team.id, woken, live, stop).await {
        Ok(slot) => Ok(Some(slot)),
        Err(reason) => {
            notice(db, session, format!("{}.", reason.stopped())).await?;
            Ok(None)
        }
    }
}

/// What a turn does before its first model call, by how it started: a call just allowed is answered
/// first (`answer_pending`), and a compaction asked for by hand is the whole turn. False when the
/// turn is over: a call waits, the compaction is made or failed, or a notice said why.
async fn begin_turn(
    chat: &Arc<Chat>,
    turn: &Turn<'_>,
    start: Start,
    stats: &mut TurnStats,
) -> rusqlite::Result<bool> {
    let Chat { db, inference, .. } = &**chat;
    let (session, stop) = (turn.session, turn.stop);
    match start {
        Start::Message | Start::Woken => {}
        Start::Approved(allowed) => {
            let denials = &mut stats.denials_in_a_row;
            // The step's first result was stored before it waited, with its context note; a
            // hire's allowed call's ends with who allowed it.
            let told = allowed.hired.then(|| chat_store::StepNote {
                text: allowed.told(),
                level: None,
            });
            let approved = (Some(allowed.call_id.as_str()), told, None);
            if !answer_pending(chat, session, stop, approved, denials).await? {
                return Ok(false);
            }
        }
        Start::Compact(focus) => {
            let settings = db
                .call(move |conn| sessions::settings(conn, session))
                .await?;
            let route = match callable(&settings) {
                Ok(route) => route,
                Err(why) => {
                    notice(db, session, why).await?;
                    return Ok(false);
                }
            };
            let window = window_of(inference, &route, &settings.model).await;
            let estimate = turn.estimate().await?;
            let compacted = turn
                .compact(
                    &settings,
                    &route,
                    window,
                    (focus.as_deref(), estimate),
                    stats,
                )
                .await?;
            let ended = match compacted {
                Compacted::Done => Ok(()),
                Compacted::NothingToDo => {
                    let why = "Nothing to compact yet: the conversation is no longer than what a \
                               compaction keeps.";
                    notice(db, session, why).await
                }
                Compacted::Stopped => Ok(()),
                Compacted::Failed(why) => {
                    notice(
                        db,
                        session,
                        format!("The conversation wasn't compacted: {why}."),
                    )
                    .await
                }
                Compacted::Refused(why) => notice(db, session, why).await,
            };
            ended?;
            return Ok(false);
        }
    }
    Ok(true)
}

pub(in crate::chat) async fn notice(
    db: &Db,
    session: i64,
    text: impl Into<String>,
) -> rusqlite::Result<()> {
    let text = text.into();
    db.call(move |conn| chat_store::insert_notice(conn, session, &text))
        .await
}

#[cfg(test)]
mod tests {

    use serde_json::json;

    use super::*;
    use crate::chat::test_support::{
        SEARCH, SESSION, assert_valid, calls_reply, harness, kinds, notice_text, reply, results,
        team_of, text_reply, until,
    };

    use crate::chat_store::ChatEntry;
    use crate::context;

    #[tokio::test]
    async fn a_plain_answer_is_stored_with_model_cost_and_tokens() {
        let h = harness(vec![text_reply("Hello!")]).await;
        let entries = h.say("hi").await;

        assert_eq!(kinds(&entries), ["user", "assistant"]);
        let ChatEntry::Assistant {
            text,
            model,
            cost,
            prompt_tokens,
            completion_tokens,
            ..
        } = &entries[1]
        else {
            panic!()
        };
        assert_eq!(text.as_deref(), Some("Hello!"));
        assert_eq!(model, "vendor/model-answered");
        assert_eq!(cost.map(UsdNanos::nanos), Some(12_500));
        assert_eq!((*prompt_tokens, *completion_tokens), (Some(100), Some(20)));
        // Its spend counts toward the team whose key paid: the session's.
        let paid_by: Option<i64> =
            h.db.call(|conn| {
                conn.query_row(
                    "SELECT team_id FROM chat_entries WHERE kind = 'assistant'",
                    [],
                    |r| r.get(0),
                )
            })
            .await
            .unwrap();
        assert_eq!(paid_by, Some(team_of(&h.db, h.user).id));

        let messages = h.request_messages(0);
        assert_eq!(messages[0]["role"], "system");
        // The system prompt is the one the message's system entry froze, sent as it is.
        let prompt = messages[0]["content"].as_str().unwrap();
        assert_eq!(Some(prompt.to_owned()), h.system_prompt().await);
        assert!(prompt.starts_with(context::BASE_PROMPT), "{prompt}");
        assert!(prompt.contains("\n- Folders: none; "), "{prompt}");
        assert_eq!(messages[1], json!({ "role": "user", "content": "hi" }));
        assert_eq!(
            h.request_tools(0).unwrap(),
            [
                "history_search",
                "history_read",
                "wiki_list",
                "wiki_read",
                "wiki_search",
                "wiki_find",
                "wiki_write",
                "wiki_edit",
                "wiki_delete",
                "wake_after",
                "context_compact",
                "web_fetch",
                "llm_map",
                "tasks_update"
            ]
        );
    }

    /// A ticket's turn whose machine isn't free starts no step until it is, saying once why;
    /// Stop ends the wait (`plans/work-queue.md`, 5). Its machine here never links, so it is
    /// offline.
    #[tokio::test]
    async fn a_tickets_turn_waits_while_its_machine_isnt_free_and_stop_ends_it() {
        let h = harness(vec![text_reply("never sent")]).await;
        let user = h.user;
        h.db.call(move |conn| {
            let machine: i64 = conn.query_row(
                "INSERT INTO machines (user_id, name, os, token_hash)
                     VALUES (?1, 'TOWER', 'windows', 'h') RETURNING id",
                [user.0],
                |row| row.get(0),
            )?;
            conn.execute(
                "UPDATE chat_sessions SET machine_id = ?2 WHERE id = ?1",
                rusqlite::params![SESSION, machine],
            )?;
            conn.execute(
                "INSERT INTO tickets (user_id, team_id, title, spec, priority, state, session_id)
                 SELECT user_id, team_id, 't', '{\"text\":\"x\"}', 'soon', 'running', id
                 FROM chat_sessions WHERE id = ?1",
                [SESSION],
            )
        })
        .await
        .unwrap();

        h.chat
            .send(h.user, SESSION, "go".into(), None)
            .await
            .unwrap();
        until(&h, SESSION, &["user", "notice"]).await;
        let entries = h.transcript().await;
        let said = notice_text(&entries[1]);
        assert_eq!(
            said,
            "Waiting: TOWER isn't free (offline). This ticket goes on when it is."
        );
        assert!(h.fake.seen().is_empty(), "no call while it waits");
        h.chat.stop(h.mine(SESSION).await).await.unwrap();
        h.chat.wait_for_turn(SESSION).await;
        assert!(h.fake.seen().is_empty());
    }

    /// A turn has no limit on its calls or its time, but stops when its last three steps made
    /// the same calls and got the same results; a message starts the count again
    /// (`plans/work-queue.md`, 1).
    #[tokio::test]
    async fn a_turn_that_repeats_itself_three_times_stops_and_a_message_goes_on() {
        let script = (0..6)
            .map(|i| calls_reply(&[(&format!("c{i}"), "history_search", SEARCH)]))
            .collect();
        let h = harness(script).await;
        let entries = h.say("loop forever").await;

        assert_eq!(h.fake.seen().len(), 3);
        assert_eq!(entries.len(), 1 + 2 * 3 + 1);
        assert_eq!(
            notice_text(entries.last().unwrap()),
            "Stopped: the last 3 steps made the same calls and got the same results. Send a \
             message to go on."
        );
        assert_valid(&entries);
        h.say("go on").await;
        assert_eq!(h.fake.seen().len(), 6, "three more before it stops again");
    }

    /// An empty reply is kept, with its cost and a notice. One that reached its token limit while
    /// thinking is told so once a turn and goes on; a second one ends the turn.
    #[tokio::test]
    async fn an_empty_reply_is_recorded_with_its_cost_and_flagged() {
        let empty = || reply(json!({ "role": "assistant", "content": "" }), "length");
        let h = harness(vec![empty(), empty(), empty(), text_reply("Done.")]).await;
        let entries = h.say("hi").await;
        assert_eq!(
            kinds(&entries),
            [
                "user",
                "assistant",
                "notice",
                "notice",
                "user",
                "assistant",
                "notice",
                "notice"
            ]
        );
        let ChatEntry::User { text, .. } = &entries[4] else {
            panic!()
        };
        assert_eq!(*text, thought_too_long_note(8192));
        assert_eq!(h.fake.seen().len(), 2, "a second ends the turn");
        // The next turn may be told again.
        let next = h.say("again").await;
        assert_eq!(
            kinds(&next)[..5],
            ["user", "assistant", "notice", "notice", "user"]
        );
        let ChatEntry::Assistant {
            text,
            tool_calls,
            cost,
            ..
        } = &entries[1]
        else {
            panic!()
        };
        assert!(text.is_none() && tool_calls.is_empty());
        assert_eq!(cost.map(UsdNanos::nanos), Some(12_500));
        assert!(notice_text(&entries[2]).contains("token limit"));
        assert!(notice_text(&entries[3]).contains("empty reply"));
    }

    /// A reply cut at its token limit was writing its last call, whose arguments are cut off: it
    /// doesn't run, and its result says why. The calls before it are whole, and run.
    #[tokio::test]
    async fn a_call_cut_off_at_the_token_limit_is_not_run_and_says_why() {
        let calls = json!([
            { "id": "c1", "type": "function",
              "function": { "name": "history_search", "arguments": r#"{"pattern":"x"}"# } },
            { "id": "c2", "type": "function",
              "function": { "name": "history_search", "arguments": "{}" } },
        ]);
        let h = harness(vec![
            reply(
                json!({ "role": "assistant", "content": null, "tool_calls": calls }),
                "length",
            ),
            text_reply("Done."),
        ])
        .await;
        let entries = h.say("go").await;
        let got = results(&entries);
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(
            !got[0].2 && got[0].1.starts_with("Nothing in this conversation"),
            "{got:?}"
        );
        assert_eq!(
            got[1],
            (
                "c2".to_owned(),
                "not run: your reply reached its 8192-token limit while writing this call, so \
                 its arguments were cut off. Send less in one call, such as a long file in parts."
                    .to_owned(),
                true
            )
        );
    }
}
