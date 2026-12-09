//! The running turns: claiming a chat for one, launching, stopping, deleting, settling and shutting
//! down.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use director_machine::protocol::Op;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::live::Live;
use super::turn::{Allowed, run_turn};
use crate::chat::error::SessionError;
use crate::chat::owned::Mine;
use crate::chat::{Chat, DELETE_WAIT, HIRES_GO_WITH, SHUTDOWN_GRACE};
use crate::machines;
use crate::sessions;

#[cfg(test)]
use crate::chat::TEST_TURN_LIMIT;

/// What stopped a turn, which its notices and the calls it skips say.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::chat) enum StopReason {
    /// The user's Stop (`Chat::stop`).
    User,
    /// The server shutting down (`Chat::shutdown`).
    Shutdown,
}

impl StopReason {
    /// How a notice of a turn it stopped begins.
    pub(super) fn stopped(self) -> &'static str {
        match self {
            StopReason::User => "Stopped",
            StopReason::Shutdown => "Stopped as the server shut down",
        }
    }

    /// The notice after a call it cut whose provider reports costs.
    pub(super) fn cut_unpriced(self) -> String {
        format!(
            "{} while the model was replying; the call's cost wasn't reported.",
            self.stopped()
        )
    }

    /// The result of a tool call it kept from running.
    pub(in crate::chat) fn not_run(self) -> &'static str {
        match self {
            StopReason::User => "not run: stopped by the user",
            StopReason::Shutdown => "not run: the server shut down",
        }
    }
}

#[derive(Default)]
pub(in crate::chat) struct Turns {
    /// Sessions with a turn starting or running. A turn takes itself out as it ends; one whose
    /// task panicked is dropped on the next start.
    pub(in crate::chat) sessions: HashMap<i64, TurnState>,
    /// The server is shutting down (`Chat::shutdown`): no turn starts, and one whose start was
    /// already storing its message starts stopped.
    pub(super) closing: bool,
}

/// `again` on either: an agent queued a message for the session meanwhile (`Chat::wake`), which
/// the turn may have passed its last chance to take; when it ends, it wakes the session again.
pub(in crate::chat) enum TurnState {
    /// A start is storing its user message. Held so a second start can't slip in. `stopped`: the
    /// user's Stop came meanwhile, so the turn starts stopped (`Chat::launch`).
    Starting { again: bool, stopped: bool },
    Running {
        task: JoinHandle<()>,
        /// Set to stop the turn, with why; the turn holds the receiver.
        stop: watch::Sender<Option<StopReason>>,
        /// The turn's call in flight; the turn holds the sender.
        live: watch::Receiver<Live>,
        again: bool,
    },
}

impl TurnState {
    pub(in crate::chat) fn is_busy(&self) -> bool {
        match self {
            TurnState::Starting { .. } => true,
            TurnState::Running { task, .. } => !task.is_finished(),
        }
    }
}

impl Turns {
    pub(in crate::chat) fn is_busy(&self, session: i64) -> bool {
        self.sessions.get(&session).is_some_and(TurnState::is_busy)
    }

    /// The sessions whose turn is starting or running now.
    pub(in crate::chat) fn busy(&self) -> HashSet<i64> {
        self.sessions
            .iter()
            .filter(|(_, turn)| turn.is_busy())
            .map(|(&id, _)| id)
            .collect()
    }

    /// The sessions whose turn is starting or running now, each with whether it waits for a slot
    /// (`Live::waiting`) rather than makes calls.
    pub(in crate::chat) fn waiting_for_slot(&self) -> HashMap<i64, bool> {
        self.sessions
            .iter()
            .filter(|(_, turn)| turn.is_busy())
            .map(|(&id, turn)| {
                let waiting = match turn {
                    TurnState::Running { live, .. } => live.borrow().waiting,
                    TurnState::Starting { .. } => false,
                };
                (id, waiting)
            })
            .collect()
    }

    #[cfg(test)]
    pub(super) fn running(&self) -> usize {
        self.sessions.values().filter(|turn| turn.is_busy()).count()
    }
}

impl Chat {
    /// Stops the session's running turn. A model call in flight is cut at once: its request is
    /// dropped and what had streamed is kept as the reply (see `cut_reply`). Otherwise the turn
    /// stops at its next checkpoint, before its next model call or tool call; a tool call already
    /// running runs to its end. A turn still starting starts stopped. Does nothing more when no
    /// turn is running. On an agent, it stops every agent below it the same way, and pauses them
    /// all (`Paused::Stopped`): their reports are queued and wake no one, and none starts a turn
    /// on its own until the user's next word in its chat, or a brief from the agent that hired
    /// it. An `agents_delegate` still running hires and briefs no one (`PAUSED_MEANWHILE`). Every
    /// chat it stops loses its timer (`sessions::stop_tree`), and a hire that waited on one with
    /// no turn running reports now (`settle`). Their background commands are stopped on their
    /// machines; each one's end is queued when its machine says so, and wakes no one.
    pub async fn stop(self: &Arc<Self>, mine: Mine) -> Result<(), SessionError> {
        let id = mine.id();
        // Paused before any turn is told to stop, so each sees it when it ends.
        let stopped = self
            .db
            .call(move |conn| {
                let tx = conn.transaction()?;
                let stopped = sessions::stop_tree(&tx, id)?;
                tx.commit()?;
                Ok(stopped)
            })
            .await?;
        for &session in &stopped.tree {
            self.stop_turn(session);
        }
        self.cancel_jobs(stopped.jobs);
        for session in stopped.timers {
            self.settle(session).await?;
        }
        // A hire stopped with no turn running reports nothing: what its hirer holds from the
        // others no longer waits for it.
        let hirer = self
            .db
            .call(move |conn| Ok(crate::agents::agent(conn, id)?.and_then(|(_, hirer)| hirer)))
            .await?;
        if let Some(hirer) = hirer {
            self.release(hirer, None).await?;
        }
        self.list_changed();
        // A ticket's chat stopped while idle ends its ticket now, not at the next look.
        self.tickets_changed.notify_one();
        Ok(())
    }

    /// Session `id` no longer waits to be woken (`sessions::waiting`), and no turn of its ended
    /// since it began to: a hire reports the turn that set its timer now, as that turn would have
    /// without it (`report`), and wakes the agent that hired it unless it is paused. Nothing while
    /// a turn starts or runs there: its end reports.
    pub(super) async fn settle(self: &Arc<Self>, id: i64) -> rusqlite::Result<()> {
        let reported = {
            let Ok(_claim) = self.reserve(id) else {
                return Ok(());
            };
            let reported = self.report(id).await?;
            if let Some(reported) = reported {
                self.pass_on(reported, id).await?;
            }
            reported
        };
        match reported {
            Some(reported) => self.release(reported.hirer, None).await,
            None => Ok(()),
        }
    }

    /// Deletes chat `mine`, one nobody hired, with the agents it hired (`sessions::delete`,
    /// which keeps what they spent). Stops its tree as `stop` does, then claims each chat in it as
    /// its turn ends, at most `DELETE_WAIT`, so none starts again before it's gone; nothing is
    /// deleted when one is still running by then (`StillStopping`). A following events stream
    /// ends at its next read, as for any chat it can't read.
    pub async fn delete(self: &Arc<Self>, mine: Mine) -> Result<(), SessionError> {
        let (user, id) = (mine.user(), mine.id());
        if mine.parent_id.is_some() {
            return Err(SessionError::Invalid(HIRES_GO_WITH.into()));
        }
        self.stop(mine).await?;
        self.end_sessions(id).await?;
        let tree = self.db.call(move |conn| sessions::tree(conn, id)).await?;
        let deadline = Instant::now() + DELETE_WAIT;
        let mut held = Vec::with_capacity(tree.len());
        for session in tree {
            loop {
                match self.reserve(session) {
                    Ok(reservation) => break held.push(reservation),
                    Err(SessionError::Busy) if Instant::now() < deadline => {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    Err(SessionError::Busy) => return Err(SessionError::StillStopping),
                    Err(err) => return Err(err),
                }
            }
        }
        let deleted = self
            .db
            .call(move |conn| {
                let tx = conn.transaction()?;
                let deleted = sessions::delete(&tx, user, id)?;
                tx.commit()?;
                Ok(deleted)
            })
            .await?;
        // Its chats are gone: a wake that came for one meanwhile has nothing left to wake.
        {
            let mut turns = self.lock();
            for mut reservation in held {
                if let Some(id) = reservation.held.take() {
                    turns.sessions.remove(&id);
                }
            }
        }
        self.list_changed();
        match deleted {
            true => Ok(()),
            false => Err(SessionError::NotFound),
        }
    }

    /// Ends the kernels that session `id` and the agents below it may have on their machines
    /// (`Op::EndSessions`): the chat is being archived or deleted. Sent in the background: a
    /// machine that is offline ends them itself after a day unused.
    pub(in crate::chat) async fn end_sessions(self: &Arc<Self>, id: i64) -> rusqlite::Result<()> {
        let held = self
            .db
            .call(move |conn| sessions::with_folders(conn, &sessions::tree(conn, id)?))
            .await?;
        let machines = Arc::clone(&self.env.machines);
        tokio::spawn(async move {
            for (session, machine) in held {
                let op = Op::EndSessions {
                    owner: sessions::owner_of(session),
                };
                if let Err(err) = machines.ask(machine, op, machines::FOLDER_TIMEOUT).await {
                    tracing::info!(session, error = ?err, "couldn't end a chat's kernel");
                }
            }
        });
        Ok(())
    }

    pub(super) fn stop_turn(&self, id: i64) {
        match self.lock().sessions.get_mut(&id) {
            Some(TurnState::Running { task, stop, .. }) if !task.is_finished() => {
                stop.send_replace(Some(StopReason::User));
            }
            Some(TurnState::Starting { stopped, .. }) => *stopped = true,
            _ => {}
        }
    }

    /// Claims session `id` for a turn that is about to start, or for a quick change to which
    /// branch is on screen: no other turn starts in it until the claim is dropped, or `launch`
    /// takes it over. A turn waits for its slots later, in its own task (`Slots`).
    pub(in crate::chat) fn reserve(self: &Arc<Self>, id: i64) -> Result<Reservation, SessionError> {
        self.reserve_or_mark(id, false)
    }

    /// `reserve`; or, while a turn is starting or running in session `id` and `mark` is set,
    /// marks it to wake the session again when it ends (`TurnState`), in the same lock hold, so
    /// no wake is lost between a turn's last look at the queue and its end. `Busy` then, and
    /// `ShuttingDown` while the server shuts down.
    pub(super) fn reserve_or_mark(
        self: &Arc<Self>,
        id: i64,
        mark: bool,
    ) -> Result<Reservation, SessionError> {
        let mut turns = self.lock();
        if turns.closing {
            return Err(SessionError::ShuttingDown);
        }
        turns.sessions.retain(|_, turn| turn.is_busy());
        match turns.sessions.get_mut(&id) {
            Some(TurnState::Starting { again, .. } | TurnState::Running { again, .. }) => {
                *again |= mark;
                Err(SessionError::Busy)
            }
            None => {
                let starting = TurnState::Starting {
                    again: false,
                    stopped: false,
                };
                turns.sessions.insert(id, starting);
                Ok(Reservation {
                    chat: Arc::clone(self),
                    held: Some(id),
                })
            }
        }
    }

    /// Spawns the turn in the session `reservation` holds a slot for, beginning with `start`. A
    /// call just allowed (`Start::Approved`) runs without asking again.
    pub(in crate::chat) fn launch(
        self: &Arc<Self>,
        mut reservation: Reservation,
        id: i64,
        start: Start,
    ) {
        // Spawning and recording the task happen under one lock hold, with no await between.
        let mut turns = self.lock();
        let (again, stopped) = match turns.sessions.get(&id) {
            Some(&TurnState::Starting { again, stopped }) => (again, stopped),
            _ => (false, false),
        };
        // Reserved before the shutdown began, or stopped while it started, it starts stopped: it
        // stores that, and ends.
        let stopping = match (turns.closing, stopped) {
            (true, _) => Some(StopReason::Shutdown),
            (false, true) => Some(StopReason::User),
            (false, false) => None,
        };
        let (stop, stopped) = watch::channel(stopping);
        let (sender, live) = watch::channel(Live::default());
        let task = tokio::spawn(run_turn(Arc::clone(self), id, stopped, sender, start));
        let running = TurnState::Running {
            task,
            stop,
            live,
            again,
        };
        turns.sessions.insert(id, running);
        reservation.held = None;
        drop(turns);
        self.list_changed();
    }

    /// Whether the server is shutting down (`shutdown`), so no turn starts.
    pub(in crate::chat) fn closing(&self) -> bool {
        self.lock().closing
    }

    /// Refuses new turns (`ShuttingDown`), stops every running turn as `stop` does, and waits up
    /// to `SHUTDOWN_GRACE` in total for them, and for starts still storing their message, to
    /// end; then aborts the rest. An aborted turn is repaired by the next message in its session.
    /// Last, it ends the session list streams. A session's events stream ends by itself, after
    /// its turn's final `state`. Runs before the server waits for its connections, which these
    /// streams would otherwise hold open for good.
    pub async fn shutdown(&self) {
        let mut changed = self.list_changed.subscribe();
        {
            let mut turns = self.lock();
            turns.closing = true;
            for turn in turns.sessions.values() {
                if let TurnState::Running { stop, .. } = turn {
                    stop.send_replace(Some(StopReason::Shutdown));
                }
            }
        }
        let deadline = Instant::now() + SHUTDOWN_GRACE;
        // Each turn says so as it takes itself out (`list_changed`). Marked seen before the
        // look, so an end between the two still wakes the wait.
        loop {
            changed.borrow_and_update();
            if !self.lock().sessions.values().any(TurnState::is_busy) {
                break;
            }
            if let Ok(woke) = tokio::time::timeout_at(deadline, changed.changed()).await {
                woke.expect("the chat holds the sender");
            } else {
                for turn in self.lock().sessions.values() {
                    if let TurnState::Running { task, .. } = turn
                        && !task.is_finished()
                    {
                        tracing::warn!("a running chat turn didn't stop in time; aborting it");
                        task.abort();
                    }
                }
                break;
            }
        }
        self.closed.send_replace(true);
    }

    /// Turns starting or running.
    #[cfg(test)]
    pub(in crate::chat) fn running_turns(&self) -> usize {
        self.lock().running()
    }

    /// Waits for the session's running turn, if any, to finish on its own, at most
    /// `TEST_TURN_LIMIT`. Polls, so that `stop` keeps working while a test waits.
    #[cfg(test)]
    pub async fn wait_for_turn(&self, id: i64) {
        tokio::time::timeout(TEST_TURN_LIMIT, async {
            while self.lock().is_busy(id) {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the turn ends within TEST_TURN_LIMIT");
    }

    /// Waits until no turn is running in any session, at most `TEST_TURN_LIMIT`.
    #[cfg(test)]
    pub async fn wait_idle(&self) {
        tokio::time::timeout(TEST_TURN_LIMIT, async {
            while self.running_turns() > 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("every turn ends within TEST_TURN_LIMIT");
    }
}

/// A claimed session (`Chat::reserve`). Released on drop unless `launch` took it over: a start
/// whose future is dropped while storing (the client went away) must not leave it claimed. A
/// wake that came while it was held (`TurnState::Starting`) is passed on.
pub(in crate::chat) struct Reservation {
    pub(super) chat: Arc<Chat>,
    pub(super) held: Option<i64>,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let Some(id) = self.held.take() else {
            return;
        };
        let released = self.chat.lock().sessions.remove(&id);
        self.chat.list_changed();
        if let Some(TurnState::Starting { again: true, .. }) = released {
            let chat = Arc::clone(&self.chat);
            tokio::spawn(async move {
                if let Err(err) = chat.wake(id).await {
                    tracing::error!(session = id, error = %err, "couldn't wake a chat");
                }
            });
        }
    }
}

/// What a turn begins with.
#[derive(Debug)]
pub(in crate::chat) enum Start {
    /// A message, or a denial's results (`Chat::decide`, `agents_decide`), just stored: call the
    /// model.
    Message,
    /// Messages agents queued, just delivered (`Chat::wake`): call the model, once the turn has
    /// an agent slot (`Slots`).
    Woken,
    /// A call just allowed, by the user (`Chat::decide`) or an agent above (`agents_decide`): run
    /// it and the reply's later calls first.
    Approved(Allowed),
    /// Only a compaction, asked for by hand (`Chat::compact`), with what the user wants its
    /// summary to keep.
    Compact(Option<String>),
}

/// Finishes once the turn is stopped, with why (`stop_reason`).
pub(super) async fn stopped(stop: &watch::Receiver<Option<StopReason>>) -> StopReason {
    let mut stopping = stop.clone();
    // An error means the sender is gone, which `stop_reason` takes as a stop.
    let _ = stopping.wait_for(Option::is_some).await;
    stop_reason(stop)
}

/// Why the turn was stopped, if it was: a copy, so no lock is held across an await after it.
pub(in crate::chat) fn stop_asked(
    stop: &watch::Receiver<Option<StopReason>>,
) -> Option<StopReason> {
    *stop.borrow()
}

/// Why the turn was stopped, once it was. A sender gone without a reason counts as the server
/// stopping; nothing drops a running turn's sender before the turn ends.
pub(super) fn stop_reason(stop: &watch::Receiver<Option<StopReason>>) -> StopReason {
    stop.borrow().unwrap_or(StopReason::Shutdown)
}

#[cfg(test)]
mod tests {
    use axum::http::{Method, StatusCode};
    use serde_json::json;

    use super::*;
    use crate::chat::test_support::{
        SEARCH, SESSION, STOPPED_UNPRICED, app, app_as, brief_by_hand, call, calls_reply,
        dangling_call, delta, gated, harness, hire, kinds, make_foreman, messages_uri, notice_text,
        paused_of, read_prices_from_the_fake, results, streams_then_holds, text_reply,
        vendor_model_prices,
    };
    use crate::chat_store;
    use crate::sessions::Paused;
    use crate::sessions::tests::insert_user;
    use crate::tools;

    #[tokio::test]
    async fn two_sessions_have_separate_histories_and_repairs() {
        let h = harness(vec![text_reply("to beta"), text_reply("to alpha")]).await;
        let other = h.new_session("vendor/model").await;
        h.db.call(|conn| {
            chat_store::insert_user(conn, SESSION, "alpha, interrupted", None)?;
            chat_store::insert_assistant(conn, SESSION, None, "openrouter", None, &dangling_call())
        })
        .await
        .unwrap();

        // A message in the other session sees none of alpha, and doesn't repair it.
        h.say_in(other, "beta").await;
        let sent = h.request_messages(0);
        assert_eq!(sent.len(), 2, "system prompt and beta only: {sent:?}");
        assert_eq!(sent[1]["content"], "beta");
        assert_eq!(kinds(&h.transcript().await), ["user", "assistant"]);

        // A message in alpha repairs alpha and sees none of beta.
        let entries = h.say("alpha again").await;
        assert_eq!(
            kinds(&entries),
            [
                "user",
                "assistant",
                "tool_result",
                "notice",
                "user",
                "assistant"
            ]
        );
        let sent = h.request_messages(1);
        let texts: Vec<&str> = sent.iter().filter_map(|m| m["content"].as_str()).collect();
        assert!(!texts.iter().any(|t| t.contains("beta")), "{texts:?}");
        assert!(texts.contains(&"alpha, interrupted"));
        assert_eq!(kinds(&h.transcript_of(other).await), ["user", "assistant"]);
    }

    #[tokio::test]
    async fn turns_in_two_sessions_overlap_and_each_answers_its_own() {
        let g = gated(vec![text_reply("one done"), text_reply("two done")]);
        let h = harness(g.replies).await;
        let other = h.new_session("vendor/model").await;
        h.chat
            .send(h.user, SESSION, "first".into(), None)
            .await
            .unwrap();
        h.chat
            .send(h.user, other, "second".into(), None)
            .await
            .unwrap();

        // Both model calls reached the endpoint and neither has been answered: the turns are
        // running at the same time.
        g.arrived.wait(0).await;
        g.arrived.wait(1).await;
        assert_eq!(h.chat.running_turns(), 2);
        for gate in &g.gates {
            gate.notify_one();
        }
        h.chat.wait_idle().await;

        let mut asked: Vec<String> = (0..2)
            .map(|n| {
                h.request_messages(n)[1]["content"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        asked.sort();
        assert_eq!(asked, ["first", "second"]);
        for session in [SESSION, other] {
            let entries = h.transcript_of(session).await;
            assert_eq!(kinds(&entries), ["user", "assistant"], "session {session}");
        }
    }

    #[tokio::test]
    async fn stopping_one_session_leaves_another_session_running() {
        let g = gated(vec![
            calls_reply(&[("a", "history_search", SEARCH)]),
            calls_reply(&[("b", "history_search", SEARCH)]),
        ]);
        // The session that runs on makes one more call, which answers.
        let mut script = g.replies;
        script.push(text_reply("done"));
        let h = harness(script).await;
        let other = h.new_session("vendor/model").await;
        h.chat
            .send(h.user, SESSION, "go".into(), None)
            .await
            .unwrap();
        h.chat.send(h.user, other, "go".into(), None).await.unwrap();
        g.arrived.wait(0).await;
        g.arrived.wait(1).await;

        // The stopped session's call is cut while both replies are held back.
        h.chat.stop(h.mine(SESSION).await).await.unwrap();
        h.ended(SESSION).await;
        for gate in &g.gates {
            gate.notify_one();
        }
        h.chat.wait_idle().await;

        // The stopped session's reply never arrived; the other session's tool call ran.
        let stopped = h.transcript().await;
        assert_eq!(kinds(&stopped), ["user", "assistant", "notice"]);
        assert_eq!(notice_text(&stopped[2]), STOPPED_UNPRICED);
        assert_eq!(
            h.fake.seen().len(),
            3,
            "two first calls, and one more from the session that wasn't stopped"
        );
        let others = h.transcript_of(other).await;
        assert_eq!(
            kinds(&others),
            ["user", "assistant", "tool_result", "assistant"]
        );
        // Either reply can be the other session's: the two requests race to the fake.
        let ran: Vec<(String, bool)> = results(&others)
            .into_iter()
            .map(|(_, output, is_error)| (output, is_error))
            .collect();
        assert_eq!(ran, [(tools::NOTHING_COMPACTED.to_owned(), false)]);
    }

    #[tokio::test]
    async fn shutdown_stops_every_running_turn() {
        let g = gated(vec![
            calls_reply(&[("a", "history_search", SEARCH)]),
            calls_reply(&[("b", "history_search", SEARCH)]),
        ]);
        let h = harness(g.replies).await;
        let other = h.new_session("vendor/model").await;
        h.chat
            .send(h.user, SESSION, "go".into(), None)
            .await
            .unwrap();
        h.chat.send(h.user, other, "go".into(), None).await.unwrap();
        g.arrived.wait(0).await;
        g.arrived.wait(1).await;

        // Both calls are cut; their replies are never released.
        tokio::time::timeout(Duration::from_secs(1), h.chat.shutdown())
            .await
            .expect("shutdown cuts the calls instead of waiting for them");

        for session in [SESSION, other] {
            let entries = h.transcript_of(session).await;
            assert_eq!(
                kinds(&entries),
                ["user", "assistant", "notice"],
                "session {session}"
            );
        }
        assert_eq!(h.chat.running_turns(), 0);
    }

    #[tokio::test]
    async fn once_shutdown_begins_a_message_is_a_503_and_stores_nothing() {
        let h = harness(vec![]).await;
        h.chat.shutdown().await;
        let (status, body) = call(
            &app(&h),
            Method::POST,
            &messages_uri(SESSION),
            Some(json!({ "text": "hi" })),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert!(h.transcript().await.is_empty());
        assert!(h.fake.seen().is_empty());
    }

    #[tokio::test]
    async fn a_start_storing_its_message_as_shutdown_begins_starts_stopped_and_is_waited_for() {
        let h = harness(vec![]).await;
        let reservation = h.chat.reserve(SESSION).unwrap();
        let chat = Arc::clone(&h.chat);
        let shutdown = tokio::spawn(async move { chat.shutdown().await });
        // Shutdown waits for the start.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!shutdown.is_finished());

        h.chat.launch(reservation, SESSION, Start::Message);
        tokio::time::timeout(Duration::from_secs(1), shutdown)
            .await
            .expect("shutdown returns once the start's turn has ended")
            .unwrap();
        let entries = h.transcript().await;
        assert_eq!(kinds(&entries), ["notice"]);
        assert_eq!(notice_text(&entries[0]), "Stopped as the server shut down.");
        assert!(h.fake.seen().is_empty(), "no model call");
    }

    /// Stop while a turn is starting (storing its message, or reading its folders' instructions
    /// on a machine) reaches it: it starts stopped, and makes no call.
    #[tokio::test]
    async fn stop_while_a_turn_starts_reaches_it_and_no_call_is_made() {
        let h = harness(vec![]).await;
        let reservation = h.chat.reserve(SESSION).unwrap();
        h.chat.stop(h.mine(SESSION).await).await.unwrap();
        h.chat.launch(reservation, SESSION, Start::Message);
        h.ended(SESSION).await;
        let entries = h.transcript().await;
        assert_eq!(kinds(&entries), ["notice"]);
        assert_eq!(notice_text(&entries[0]), "Stopped.");
        assert!(h.fake.seen().is_empty(), "no model call");
    }

    // Routes.

    #[tokio::test]
    async fn a_session_can_start_again_after_its_turn_ends() {
        let h = harness(vec![text_reply("one"), text_reply("two")]).await;
        h.say("a").await;
        h.say("b").await;
        assert_eq!(h.chat.running_turns(), 0);
        assert_eq!(h.transcript().await.len(), 4);
    }

    /// Stop on the foreman cuts its worker's call and pauses both. The worker's report is queued
    /// and wakes no one; your next message to the foreman resumes it alone, report first.
    #[tokio::test]
    async fn stop_on_the_foreman_pauses_its_tree_and_your_next_message_resumes_the_foreman() {
        let mut h = harness(vec![
            vendor_model_prices(),
            streams_then_holds(&[delta(json!({ "content": "Hel" }))]),
            text_reply("Noted."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        brief_by_hand(&h, worker, SESSION).await;
        h.streamed(worker, "Hel").await;

        h.chat.stop(h.mine(SESSION).await).await.unwrap();
        h.ended(worker).await;
        h.chat.wait_idle().await;
        assert_eq!(paused_of(&h, SESSION).await, Some(Paused::Stopped));
        assert_eq!(paused_of(&h, worker).await, Some(Paused::Stopped));
        let queued =
            h.db.call(|conn| chat_store::queued(conn, SESSION))
                .await
                .unwrap();
        assert_eq!(queued.len(), 1, "{queued:?}");
        let report =
            format!("Worker #{worker} (hired) stopped without a final answer: Stopped while");
        assert!(queued[0].text.starts_with(&report), "{}", queued[0].text);
        assert!(h.transcript().await.is_empty(), "the foreman wasn't woken");
        let (_, state) = call(&app(&h), Method::GET, &format!("/sessions/{SESSION}"), None).await;
        assert_eq!(state["session"]["paused"], "stopped");

        let entries = h.say("go on").await;
        assert_eq!(kinds(&entries), ["user", "user", "assistant"]);
        assert_eq!(paused_of(&h, SESSION).await, None);
        assert_eq!(paused_of(&h, worker).await, Some(Paused::Stopped));
        assert_eq!(
            h.fake.seen().len(),
            3,
            "the price list, the worker's call and yours"
        );
    }

    /// Deleting a chat stops its tree, a call in flight included, and takes its hires with it; a
    /// hire isn't deleted on its own, nor another account's chat.
    #[tokio::test]
    async fn deleting_a_chat_stops_its_tree_and_takes_its_hires() {
        let g = gated(vec![text_reply("Held.")]);
        let mut script = vec![vendor_model_prices()];
        script.extend(g.replies);
        let mut h = harness(script).await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 1_000_000).await;
        brief_by_hand(&h, worker, SESSION).await;
        g.arrived.wait(0).await;

        let uri = |id: i64| format!("/sessions/{id}");
        let (status, body) = call(&app(&h), Method::DELETE, &uri(worker), None).await;
        assert_eq!(
            (status, body["error"].as_str()),
            (StatusCode::BAD_REQUEST, Some(HIRES_GO_WITH))
        );
        let bob =
            h.db.call(|conn| Ok(insert_user(conn, "bob@example.com")))
                .await
                .unwrap();
        let (status, _) = call(&app_as(&h, bob), Method::DELETE, &uri(SESSION), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(h.chat.running_turns(), 1, "the worker's call is still held");

        let (status, _) = call(&app(&h), Method::DELETE, &uri(SESSION), None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(h.chat.running_turns(), 0);
        for id in [SESSION, worker] {
            let (status, _) = call(&app(&h), Method::GET, &uri(id), None).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{id}");
        }
        let left: i64 =
            h.db.call(|conn| {
                conn.query_row(
                    "SELECT (SELECT count(*) FROM chat_sessions)
                            + (SELECT count(*) FROM chat_entries)",
                    [],
                    |row| row.get(0),
                )
            })
            .await
            .unwrap();
        assert_eq!(left, 0);
    }
}
