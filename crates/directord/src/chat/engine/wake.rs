//! Waking a chat: agents' messages, timers and the reports a finished turn sends its hirer.

use std::sync::Arc;
use std::time::Duration;

use super::turns::Start;
use crate::agents;
use crate::chat::error::SessionError;
use crate::chat::owned::Mine;
use crate::chat::{Chat, TIMER_CHECK};
use crate::chat_store::{self, TurnKind};
use crate::sessions::{self, Paused};
use crate::timers;

/// A report just queued for `hirer` (`Chat::report`), and whether it wakes it whatever its other
/// hires do (`Chat::pass_on`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::chat) struct Reported {
    pub hirer: i64,
    pub at_once: bool,
}

impl Chat {
    /// Cancels the timer of chat `mine`, the timer line's ×. A hire that waited on it
    /// with no turn running reports its last turn now (`settle`), which wakes its hirer.
    pub async fn cancel_timer(self: &Arc<Self>, mine: Mine) -> Result<(), SessionError> {
        let id = mine.id();
        let cancelled = self.db.call(move |conn| timers::cancel(conn, id)).await?;
        if cancelled {
            self.settle(id).await?;
        }
        self.list_changed();
        Ok(())
    }

    /// Starts a turn in session `id` on what agents queued for it (`chat_store::queue_from`), in
    /// an agent slot (`Start::Woken`), or, while a turn starts or runs there, marks it to wake
    /// the session again when it ends. Starts nothing while the session is paused, or waits for
    /// the user's decision on a tool call (which resumes a turn that takes the queue), or when
    /// nothing is queued: a wake the running turn already answered costs no model call. Whether a
    /// turn started,
    /// or the running one will take what is queued.
    pub(crate) async fn wake(self: &Arc<Self>, id: i64) -> rusqlite::Result<bool> {
        // Busy: the turn takes it, or wakes the session again when it ends. Shutting down: what
        // is queued waits for the next start (`wake_agents`).
        let reservation = match self.reserve_or_mark(id, true) {
            Ok(reservation) => reservation,
            Err(SessionError::Busy) => return Ok(true),
            Err(_) => return Ok(false),
        };
        let due = self
            .db
            .call(move |conn| {
                let awaiting: Option<String> = conn.query_row(
                    "SELECT awaiting_call_id FROM chat_sessions WHERE id = ?1",
                    [id],
                    |row| row.get(0),
                )?;
                Ok(awaiting.is_none()
                    && sessions::paused(conn, id)?.is_none()
                    && !chat_store::queued(conn, id)?.is_empty())
            })
            .await?;
        if !due {
            return Ok(false);
        }
        let (context, read) = self.message_context(id).await?;
        let started = self
            .db
            .call(move |conn| {
                let tx = conn.transaction()?;
                chat_store::repair(&tx, id)?;
                chat_store::deliver_queued(&tx, id)?;
                chat_store::refresh_context(&tx, id, context, read)?;
                chat_store::begin_turn(&tx, id, TurnKind::Messages)?;
                tx.commit()?;
                Ok(true)
            })
            .await?;
        match started {
            true => {
                self.summaries_due();
                self.launch(reservation, id, Start::Woken);
            }
            false => self.list_changed(),
        }
        Ok(started)
    }

    /// Wakes session `id` for a message its timer or a background command queued (`wake`).
    /// When that starts no turn and the message still waits (the chat is paused, or waits for
    /// the user's decision), a hire that no longer waits for anything reports now (`settle`), as
    /// that turn would have. A message another turn took meanwhile was reported with that turn.
    pub(in crate::chat) async fn woken(self: &Arc<Self>, id: i64) -> rusqlite::Result<()> {
        if self.wake(id).await? {
            return Ok(());
        }
        let waits = self
            .db
            .call(move |conn| Ok(!chat_store::queued(conn, id)?.is_empty()))
            .await?;
        if waits {
            self.settle(id).await?;
        }
        Ok(())
    }

    /// The chats' timers (`timers`), from startup until the server has shut down: fires each one
    /// due and wakes its chat (`wake`), as a report wakes the agent it's for. It sleeps until the
    /// soonest is due, at most `TIMER_CHECK` at a time, and looks again at once when one is set
    /// (`timer_set`). A timer that came due while the server was down fires at the first look,
    /// saying how late it is. A wake while the server shuts down leaves its message queued, for
    /// `wake_agents` at the next start, as for a report.
    pub async fn run_timers(self: Arc<Self>) {
        let mut closed = self.closed.subscribe();
        loop {
            let wait = self.fire_timers().await.unwrap_or_else(|err| {
                tracing::error!(error = %err, "couldn't fire the chats' timers");
                TIMER_CHECK
            });
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = self.timer_set.notified() => {}
                // The chat holds the sender.
                _ = closed.wait_for(|closed| *closed) => return,
            }
        }
    }

    /// Fires the timers due now and wakes their chats, tops up the pools due their weekly top-up
    /// (`pool::refill_due`), and wakes the chats paused for their team's pool that may go on
    /// (`pool::ready`): money was added, the hour turned, or someone said go on. Each is told so as a message from itself. How long until the next timer is due, at
    /// most `TIMER_CHECK`.
    async fn fire_timers(self: &Arc<Self>) -> rusqlite::Result<Duration> {
        let (mut fired, next) = self
            .db
            .call(|conn| {
                let tx = conn.transaction()?;
                let mut fired = timers::fire_due(&tx)?;
                crate::pool::refill_due(&tx)?;
                crate::pool::keep_full_due(&tx)?;
                for (id, pool) in crate::pool::ready(&tx)? {
                    sessions::unpause(&tx, id)?;
                    let text = format!(
                        "[The team's pool has room again, with ${} left. Go on where you \
                         stopped.]",
                        pool.left
                    );
                    chat_store::queue_from(&tx, id, id, &text)?;
                    fired.push(id);
                }
                let next = timers::next_due_in(&tx)?;
                tx.commit()?;
                Ok((fired, next))
            })
            .await?;
        fired.dedup();
        if !fired.is_empty() {
            tracing::info!(chats = fired.len(), "timers fired");
        }
        for id in fired {
            if let Err(err) = self.woken(id).await {
                tracing::error!(session = id, error = %err, "couldn't wake a chat");
            }
        }
        Ok(next.map_or(TIMER_CHECK, |seconds| {
            Duration::from_secs_f64(seconds.clamp(0.0, TIMER_CHECK.as_secs_f64()))
        }))
    }

    /// At startup, once the server listens: wakes every chat an agent's message waits in, such as
    /// a report `agents::repair_interrupted` or the last shutdown queued. As any wake, it starts
    /// nothing in a paused chat or one waiting for the user's decision.
    pub async fn wake_agents(self: &Arc<Self>) -> rusqlite::Result<()> {
        let waiting: Vec<i64> = self
            .db
            .call(|conn| {
                conn.prepare(
                    "SELECT DISTINCT session_id FROM chat_queue
                     WHERE from_session_id IS NOT NULL ORDER BY session_id",
                )?
                .query_map([], |row| row.get(0))?
                .collect()
            })
            .await?;
        for id in waiting {
            self.wake(id).await?;
        }
        Ok(())
    }

    /// When session `id` is a hired agent whose own agents have all stopped working: queues the
    /// report of its turn that just ended for the agent that hired it (`agents::take_report`), and
    /// returns that agent, to pass the report on to (`pass_on`). While one of its agents works,
    /// it doesn't report: that agent's report wakes it, and it reports when that turn ends. An
    /// agent that waits to be woken (`sessions::waiting`) counts as working, so it doesn't report
    /// either: it does when the turn its wake starts ends with nothing to wait for. So does one
    /// whose ask is held above this agent (`agents::waits_above`): it reports once that is
    /// decided. An agent paused for money (`Paused::Budget`) reports at once, waiting or
    /// not: no wake or report starts its next turn, so only its hirer can let it go on. A session
    /// that waits on an ask an agent holds returns that agent instead, whose chat its ask was
    /// queued in when the wait began (`agents::wait`).
    ///
    /// The report can't wait (`Reported::at_once`) when it is an ask, a stop for money, or
    /// anything but a final answer in full (`agents::plain_report`: one that begins with the
    /// hire's question, `hirer_ask`, isn't). One the user stopped
    /// (`Paused::Stopped`) never wakes its hirer by itself.
    pub(in crate::chat) async fn report(&self, id: i64) -> rusqlite::Result<Option<Reported>> {
        let holder = self
            .db
            .call(move |conn| agents::ask_holder(conn, id))
            .await?;
        if let Some(hirer) = holder {
            return Ok(Some(Reported {
                hirer,
                at_once: true,
            }));
        }
        let found = self
            .db
            .call(move |conn| match agents::agent(conn, id)? {
                Some((agent, Some(parent))) => {
                    // In the swarm eval a manager out of budget, its check-in timer set, reached
                    // its hirer 14 minutes late, when the timer fired.
                    if sessions::paused(conn, id)? == Some(Paused::Budget) {
                        return Ok(Some((agent, parent, Vec::new(), false)));
                    }
                    let hired = agents::hired_by(conn, id)?;
                    let mut waiting = sessions::waiting(conn, id)?;
                    for child in &hired {
                        waiting = waiting
                            || sessions::waiting(conn, child.id)?
                            || agents::waits_above(conn, child.id, id)?;
                    }
                    Ok(Some((agent, parent, hired, waiting)))
                }
                _ => Ok(None),
            })
            .await?;
        let Some((agent, parent, hired, waiting)) = found else {
            return Ok(None);
        };
        {
            let turns = self.lock();
            if waiting || hired.iter().any(|child| turns.is_busy(child.id)) {
                return Ok(None);
            }
        }
        let at_once = self
            .db
            .call(move |conn| {
                let Some(mut text) = agents::take_report(conn, &agent)? else {
                    return Ok(None);
                };
                let plain = agents::plain_report(&text);
                if let Some(timer) = timers::pending(conn, parent)? {
                    text.push_str(&timers::still_set(&timer));
                }
                chat_store::queue_from(conn, parent, agent.id, &text)?;
                Ok(Some(match sessions::paused(conn, agent.id)? {
                    Some(Paused::Stopped) => false,
                    Some(Paused::Budget) => true,
                    _ => !plain,
                }))
            })
            .await?;
        Ok(at_once.map(|at_once| Reported {
            hirer: parent,
            at_once,
        }))
    }

    /// Wakes the hirer a report was queued for (`report`): at once when the report can't wait,
    /// else when none of the hirer's hires is still at work (`release`), so the reports of hires
    /// at work together start one turn of the hirer's, not one each. In the company eval's second
    /// run 23 of the 48 turns reports started in the Director's chat came while another hire
    /// worked, and 16 of those did nothing (`plans/reports-together.md`). `from`, the session
    /// that reported, may still hold its turn or claim: the caller calls `release` again once
    /// that is given up, for two hires that end at once and each see the other's turn.
    pub(in crate::chat) async fn pass_on(
        self: &Arc<Self>,
        reported: Reported,
        from: i64,
    ) -> rusqlite::Result<()> {
        match reported.at_once {
            true => self.wake(reported.hirer).await.map(drop),
            false => self.release(reported.hirer, Some(from)).await,
        }
    }

    /// Wakes `hirer` for the reports held in its queue (`agents::holds_report`) when no agent
    /// below it is at work: none has a turn starting or running, `ending`'s aside, and none will
    /// go on by itself (`agents::below`). Called whenever a hire may have stopped being at work,
    /// with a report or without one (Stop, Archive), so no report is left held with no one to
    /// wake its reader.
    pub(in crate::chat) async fn release(
        self: &Arc<Self>,
        hirer: i64,
        ending: Option<i64>,
    ) -> rusqlite::Result<()> {
        let below = self
            .db
            .call(move |conn| match agents::holds_report(conn, hirer)? {
                true => agents::below(conn, hirer).map(Some),
                false => Ok(None),
            })
            .await?;
        let Some(below) = below else {
            return Ok(());
        };
        let at_work = {
            let turns = self.lock();
            below
                .iter()
                .any(|&(id, goes_on)| goes_on || (Some(id) != ending && turns.is_busy(id)))
        };
        if !at_work {
            self.wake(hirer).await?;
        }
        Ok(())
    }

    /// Session `id`'s timer, when it alone holds the report the session's turn would send
    /// (`report`): the session is a hire, runs no command in the background, and none of its own
    /// hires is working or waiting.
    pub(in crate::chat) async fn held_by_timer(
        &self,
        id: i64,
    ) -> rusqlite::Result<Option<timers::Timer>> {
        let found = self
            .db
            .call(move |conn| {
                let Some(timer) = timers::pending(conn, id)? else {
                    return Ok(None);
                };
                if !matches!(agents::agent(conn, id)?, Some((_, Some(_))))
                    || sessions::running_job(conn, id)?
                {
                    return Ok(None);
                }
                let hired = agents::hired_by(conn, id)?;
                for child in &hired {
                    if sessions::waiting(conn, child.id)?
                        || agents::waits_above(conn, child.id, id)?
                    {
                        return Ok(None);
                    }
                }
                Ok(Some((timer, hired)))
            })
            .await?;
        let Some((timer, hired)) = found else {
            return Ok(None);
        };
        let turns = self.lock();
        Ok((!hired.iter().any(|child| turns.is_busy(child.id))).then_some(timer))
    }
}

#[cfg(test)]
mod tests {
    use axum::http::{Method, StatusCode};
    use serde_json::{Value, json};
    use tokio::time::Instant;

    use super::*;
    use crate::budget;
    use crate::chat::api::messages::Decision;
    use crate::chat::test_support::{
        Gated, Harness, SEARCH, SESSION, app, app_as, asks_go_to_the_user, brief_by_hand, call,
        calls_reply, delta, gated, harness, hire, kinds, make_foreman, message_at, notice_text,
        patch_tools, paused_of, queued_of, read_prices_from_the_fake, reply, results,
        streams_then_holds, text_reply, until, vendor_model_prices,
    };
    use crate::chat_completions::fake::{FakeEndpoint, Reply};
    use crate::chat_store::ChatEntry;

    use crate::money::UsdNanos;
    use crate::sessions::tests::insert_user;

    /// A worker that stopped to ask about a tool call goes on once the user denies the call, as
    /// after an agent's denial: whoever denied it isn't in its chat to say what next. The call and
    /// the reply's later ones get errors, and the turn's report wakes the agent that hired it.
    #[tokio::test]
    async fn a_worker_whose_waiting_call_is_denied_reports_and_wakes_its_foreman() {
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&[("a", "history_search", SEARCH), ("b", "wiki_list", "{}")]),
            text_reply("Searched another way."),
            text_reply("Noted."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        asks_go_to_the_user(&h).await;
        let worker = hire(&h, SESSION, "worker", 50_000_000).await;
        patch_tools(
            &h,
            worker,
            json!({ "tool_policies": { "history_search": "ask" } }),
        )
        .await;
        brief_by_hand(&h, worker, SESSION).await;
        h.chat.wait_for_turn(worker).await;
        assert_eq!(kinds(&h.transcript_of(worker).await), ["user", "assistant"]);

        let deny = Decision {
            call_id: "a".into(),
            allow: false,
        };
        h.chat.decide(h.mine(worker).await, deny).await.unwrap();
        until(&h, SESSION, &["user", "assistant"]).await;
        h.chat.wait_idle().await;
        let worked = h.transcript_of(worker).await;
        assert_eq!(
            kinds(&worked),
            [
                "user",
                "assistant",
                "tool_result",
                "tool_result",
                "assistant"
            ]
        );
        assert_eq!(
            results(&worked),
            [
                (
                    "a".into(),
                    "Denied by the user. Don't work around this: take another approach, or say \
                     why in your report."
                        .into(),
                    true
                ),
                (
                    "b".into(),
                    "not run: an earlier call was denied".into(),
                    true
                ),
            ]
        );
        let entries = h.transcript().await;
        let ChatEntry::User { text, from, .. } = &entries[0] else {
            panic!("{entries:?}")
        };
        assert_eq!(
            (text.as_str(), *from),
            (
                &*format!("Report from worker #{worker} (hired):\n\nSearched another way."),
                Some(worker)
            )
        );
    }

    /// A worker the server stops says so in its report, which waits for its foreman: nothing is
    /// woken while the server stops.
    #[tokio::test]
    async fn a_worker_the_server_stops_reports_that_and_wakes_no_one() {
        let mut h = harness(vec![
            vendor_model_prices(),
            streams_then_holds(&[delta(json!({ "content": "Hel" }))]),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        brief_by_hand(&h, worker, SESSION).await;
        h.streamed(worker, "Hel").await;

        tokio::time::timeout(Duration::from_secs(1), h.chat.shutdown())
            .await
            .expect("shutdown cuts the call");
        let queued =
            h.db.call(|conn| chat_store::queued(conn, SESSION))
                .await
                .unwrap();
        assert_eq!(queued.len(), 1, "{queued:?}");
        assert_eq!(
            queued[0].text,
            format!(
                "Worker #{worker} (hired) stopped without a final answer: Stopped as the server \
                 shut down while the model was replying; the call's cost wasn't reported."
            )
        );
        assert_eq!(queued[0].from, Some(worker));
        assert_eq!(h.chat.running_turns(), 0);
        assert_eq!(
            h.fake.seen().len(),
            2,
            "the price list and the worker's call"
        );
    }

    /// After a restart, the worker turn the crash cut off is repaired and its foreman gets the
    /// report, whose turn starts once the server runs; the worker waits for a brief.
    #[tokio::test]
    async fn after_a_restart_an_interrupted_workers_foreman_gets_its_report_and_runs() {
        let mut h = harness(vec![vendor_model_prices(), text_reply("Noted.")]).await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        // As a crash leaves it: the worker's brief stored, its turn still marked running.
        h.db.call(move |conn| {
            chat_store::queue_from(conn, worker, SESSION, "Go.")?;
            chat_store::deliver_queued(conn, worker)?;
            chat_store::begin_turn(conn, worker, TurnKind::Messages)
        })
        .await
        .unwrap();

        let repaired =
            h.db.call(|conn| {
                let tx = conn.transaction()?;
                let repaired = agents::repair_interrupted(&tx)?;
                tx.commit()?;
                Ok(repaired)
            })
            .await
            .unwrap();
        assert_eq!(repaired, 1);
        h.chat.wake_agents().await.unwrap();
        until(&h, SESSION, &["user", "assistant"]).await;
        let ChatEntry::User { text, from, .. } = &h.transcript().await[0] else {
            panic!()
        };
        let report = format!(
            "Worker #{worker} (hired) stopped without a final answer: The previous turn was \
             interrupted before it finished."
        );
        assert_eq!((text, *from), (&report, Some(worker)));
        assert_eq!(kinds(&h.transcript_of(worker).await), ["user", "notice"]);
        h.chat.wait_idle().await;
    }

    /// Stop on a worker pauses it alone, and its report wakes no one, not even its foreman, which
    /// isn't paused. A brief from the foreman resumes it.
    #[tokio::test]
    async fn a_stopped_workers_report_wakes_no_one_and_a_brief_from_its_foreman_resumes_it() {
        let mut h = harness(vec![]).await;
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        let again = json!({ "brief": "Again.", "agent": worker });
        // After the brief, the foreman's and the worker's calls race to the fake.
        h.fake = FakeEndpoint::start(vec![
            vendor_model_prices(),
            streams_then_holds(&[delta(json!({ "content": "Hel" }))]),
            calls_reply(&[("a", "agents_delegate", &again.to_string())]),
            text_reply("Done."),
            text_reply("Done."),
            text_reply("Done."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        brief_by_hand(&h, worker, SESSION).await;
        h.streamed(worker, "Hel").await;

        h.chat.stop(h.mine(worker).await).await.unwrap();
        h.ended(worker).await;
        h.chat.wait_idle().await;
        assert_eq!(paused_of(&h, worker).await, Some(Paused::Stopped));
        assert_eq!(paused_of(&h, SESSION).await, None);
        assert!(h.transcript().await.is_empty(), "the foreman wasn't woken");
        // A wake alone starts nothing in a paused chat.
        brief_by_hand(&h, worker, SESSION).await;
        assert_eq!(
            kinds(&h.transcript_of(worker).await),
            ["user", "assistant", "notice"]
        );

        // The foreman takes the report with your message, and briefs the worker again.
        let entries = h.say("brief it again").await;
        assert_eq!(&kinds(&entries)[..2], ["user", "user"]);
        until(
            &h,
            worker,
            &["user", "assistant", "notice", "user", "user", "assistant"],
        )
        .await;
        assert_eq!(paused_of(&h, worker).await, None);
        h.chat.wait_idle().await;
    }

    /// A call past what the team's pool holds pauses the chat; one short only for what another
    /// call in flight holds doesn't (`of_two_workers_that_each_fit_alone…`).
    #[tokio::test]
    async fn a_foreman_whose_pool_runs_short_pauses_and_a_report_doesnt_wake_it() {
        let mut h = harness(vec![vendor_model_prices(), text_reply("Done.")]).await;
        read_prices_from_the_fake(&mut h);
        // Less than one call's worst case ($0.005 for its 1,000 reply tokens).
        make_foreman(&h, SESSION, 1_000_000).await;
        let worker = hire(&h, SESSION, "worker", 1_000_000).await;

        let entries = h.say("go").await;
        assert!(
            notice_text(entries.last().unwrap())
                .ends_with("left. It goes on once money is added in Settings."),
            "{entries:?}"
        );
        assert_eq!(paused_of(&h, SESSION).await, Some(Paused::Budget));
        h.db.call(move |conn| chat_store::queue_from(conn, SESSION, worker, "Report."))
            .await
            .unwrap();
        h.chat.wake(SESSION).await.unwrap();
        assert_eq!(kinds(&h.transcript().await), ["user", "notice"]);
    }

    /// A chat paused for its team's pool goes on by itself once money is added, told so as a
    /// message from itself, as a timer wakes it (`plans/work-queue.md`, 3).
    #[tokio::test]
    async fn a_chat_waiting_for_money_goes_on_by_itself_once_it_is_added() {
        let mut h = harness(vec![vendor_model_prices(), text_reply("Done.")]).await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 1_000_000).await;
        h.say("go").await;
        assert_eq!(paused_of(&h, SESSION).await, Some(Paused::Budget));

        let firing = tokio::spawn(Arc::clone(&h.chat).run_timers());
        h.db.call(|conn| {
            let team = crate::pool::team_of(conn, SESSION)?.unwrap();
            let dollar = crate::money::UsdNanos::from_nanos(1_000_000_000).unwrap();
            crate::pool::add(conn, team, dollar, None)
        })
        .await
        .unwrap();
        h.chat.timer_set.notify_one();
        until(&h, SESSION, &["user", "notice", "user", "assistant"]).await;
        h.chat.wait_idle().await;
        let (text, from) = message_at(&h, SESSION, 2).await;
        assert!(
            text.starts_with("[The team's pool has room again"),
            "{text}"
        );
        assert_eq!(from, Some(SESSION));
        assert_eq!(paused_of(&h, SESSION).await, None);
        firing.abort();
    }

    /// A provider that says the team's key is out of credit pauses the chat for money in place
    /// of ending its work, and the key reads empty; once the key has money, the chat goes on by
    /// itself and makes its call again. A key known to be empty makes a call wait before it is
    /// made.
    #[tokio::test]
    async fn a_chat_out_of_credit_waits_and_goes_on_once_its_key_has_money() {
        let out = Reply::json(
            402,
            json!({ "error": { "code": 402, "message": "Insufficient credits" } }),
        );
        let mut h = harness(vec![vendor_model_prices(), out, text_reply("Done.")]).await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 10_000_000_000).await;
        let entries = h.say("go").await;
        assert_eq!(kinds(&entries), ["user", "notice"]);
        assert_eq!(
            notice_text(&entries[1]),
            "Waiting for money: OpenRouter says the team's key is out of credit (Insufficient \
             credits). It goes on within a minute or two of the key having money again, if the \
             team has an OpenRouter management key; otherwise once what it has is entered in \
             Settings."
        );
        assert_eq!(paused_of(&h, SESSION).await, Some(Paused::Budget));
        let key =
            h.db.call(|conn| {
                let team = crate::pool::team_of(conn, SESSION)?.unwrap();
                crate::pool::keys::get(conn, team, "openrouter")
            })
            .await
            .unwrap();
        assert_eq!(key.unwrap().left, UsdNanos::ZERO);

        let firing = tokio::spawn(Arc::clone(&h.chat).run_timers());
        let db = h.db.clone();
        let enter = move |nanos: i64| {
            let db = db.clone();
            async move {
                db.call(move |conn| {
                    let team = crate::pool::team_of(conn, SESSION)?.unwrap();
                    let balance = UsdNanos::from_nanos(nanos).unwrap();
                    crate::pool::keys::enter(conn, team, "openrouter", balance, None)
                })
                .await
                .unwrap()
            }
        };
        enter(1_000_000_000).await;
        h.chat.timer_set.notify_one();
        until(&h, SESSION, &["user", "notice", "user", "assistant"]).await;
        h.chat.wait_idle().await;
        let (text, from) = message_at(&h, SESSION, 2).await;
        assert!(
            text.starts_with("[The team's pool has room again"),
            "{text}"
        );
        assert_eq!(from, Some(SESSION));
        firing.abort();

        // Known to be empty: the call waits before it is made (the fake has no more replies).
        enter(0).await;
        let entries = h.say("again").await;
        let last = entries.last().unwrap();
        assert!(
            notice_text(last).starts_with("Waiting for money: the next call could cost up to $")
                && notice_text(last)
                    .contains("and the team's OpenRouter key has about $0.00 left."),
            "{}",
            notice_text(last)
        );
        assert_eq!(paused_of(&h, SESSION).await, Some(Paused::Budget));
    }

    #[tokio::test]
    async fn a_manager_out_of_money_reports_at_once_though_it_and_its_worker_wait_on_timers() {
        let mut h = harness(vec![vendor_model_prices()]).await;
        read_prices_from_the_fake(&mut h);
        // Less than one call's worst case.
        make_foreman(&h, SESSION, 1_000_000).await;
        let manager = hire(&h, SESSION, "manager", 1_000_000).await;
        let worker = hire(&h, manager, "worker", 1_000_000).await;
        h.db.call(move |conn| {
            timers::set(conn, manager, 15, "Check on the worker.", None)?;
            timers::set(conn, worker, 5, "Check CI.", None)
        })
        .await
        .unwrap();

        brief_by_hand(&h, manager, SESSION).await;
        h.chat.wait_idle().await;
        assert_eq!(paused_of(&h, manager).await, Some(Paused::Budget));
        let (report, from) = message_at(&h, SESSION, 0).await;
        assert!(
            report.starts_with(&format!(
                "Manager #{manager} (hired) stopped without a final answer: Waiting for money: \
                 the next call could cost up to $"
            )),
            "{report}"
        );
        assert_eq!(from, Some(manager));
        // The report woke the Director at once, whose own call doesn't fit the pool either.
        assert_eq!(kinds(&h.transcript().await), ["user", "notice"]);
    }

    #[tokio::test]
    async fn an_agents_message_queued_while_a_compaction_runs_starts_a_turn_after_it() {
        let long = "a".repeat(100_000);
        let g = gated(vec![text_reply("Summary.")]);
        let mut script = vec![text_reply(&long), text_reply("ok")];
        script.extend(g.replies);
        script.push(text_reply("On it."));
        let h = harness(script).await;
        h.say("first").await;
        h.say("second").await;
        let sender = h.new_session("vendor/model").await;
        let uri = format!("/sessions/{SESSION}/compact");
        let (status, _) = call(&app(&h), Method::POST, &uri, Some(json!({}))).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        g.arrived.wait(0).await;

        // A compaction takes no messages: this one waits for its end.
        h.db.call(move |conn| chat_store::queue_from(conn, SESSION, sender, "Report: done."))
            .await
            .unwrap();
        h.chat.wake(SESSION).await.unwrap();
        g.gates[0].notify_one();

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let entries = h.transcript().await;
            if kinds(&entries).ends_with(&["compaction", "user", "assistant"]) {
                let ChatEntry::User { text, from, .. } = &entries[entries.len() - 2] else {
                    panic!()
                };
                assert_eq!((text.as_str(), *from), ("Report: done.", Some(sender)));
                break;
            }
            assert!(Instant::now() < deadline, "{:?}", kinds(&entries));
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        h.chat.wait_idle().await;
        assert_eq!(
            h.fake.seen().len(),
            4,
            "two messages, the summary, and the report's turn"
        );
    }

    #[tokio::test]
    async fn a_wake_the_running_turn_already_answered_makes_no_model_call() {
        let g = gated(vec![calls_reply(&[("c", "history_search", SEARCH)])]);
        let mut script = g.replies;
        script.push(text_reply("Both."));
        let h = harness(script).await;
        let sender = h.new_session("vendor/model").await;
        h.chat
            .send(h.user, SESSION, "go".into(), None)
            .await
            .unwrap();
        g.arrived.wait(0).await;
        h.db.call(move |conn| chat_store::queue_from(conn, SESSION, sender, "Report: done."))
            .await
            .unwrap();
        h.chat.wake(SESSION).await.unwrap();
        g.gates[0].notify_one();

        h.chat.wait_for_turn(SESSION).await;
        h.chat.wait_idle().await;
        // The turn took the report at its next step; the wake it left found nothing queued.
        assert_eq!(
            kinds(&h.transcript().await),
            ["user", "assistant", "tool_result", "user", "assistant"]
        );
        assert_eq!(h.fake.seen().len(), 2);
    }

    #[tokio::test]
    async fn a_wake_while_a_session_is_claimed_is_passed_on_when_the_claim_is_dropped() {
        let h = harness(vec![text_reply("On it.")]).await;
        let sender = h.new_session("vendor/model").await;
        let held = h.chat.reserve(SESSION).unwrap();
        h.db.call(move |conn| chat_store::queue_from(conn, SESSION, sender, "Report: done."))
            .await
            .unwrap();
        h.chat.wake(SESSION).await.unwrap();
        assert!(h.transcript().await.is_empty(), "the claim holds it off");

        drop(held);
        until(&h, SESSION, &["user", "assistant"]).await;
        h.chat.wait_idle().await;
    }

    #[tokio::test]
    async fn a_wake_while_a_turn_starts_wakes_the_session_again_when_that_turn_ends() {
        let h = harness(vec![text_reply("On it.")]).await;
        let sender = h.new_session("vendor/model").await;
        let held = h.chat.reserve(SESSION).unwrap();
        h.db.call(move |conn| chat_store::queue_from(conn, SESSION, sender, "Report: done."))
            .await
            .unwrap();
        h.chat.wake(SESSION).await.unwrap();
        // A turn that takes no messages: a compaction, with nothing to compact.
        h.chat.launch(held, SESSION, Start::Compact(None));

        until(&h, SESSION, &["notice", "user", "assistant"]).await;
        h.chat.wait_idle().await;
    }

    #[tokio::test]
    async fn a_manager_reports_only_once_its_workers_are_done() {
        let g = gated(vec![text_reply("Worked.")]);
        let mut script = vec![vendor_model_prices()];
        script.extend(g.replies);
        script.extend([
            text_reply("Waiting for my worker."),
            text_reply("Managed."),
            text_reply("Thanks."),
        ]);
        let mut h = harness(script).await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let manager = hire(&h, SESSION, "manager", 50_000_000).await;
        let worker = hire(&h, manager, "worker", 10_000_000).await;

        h.chat
            .send(h.user, worker, "work".into(), None)
            .await
            .unwrap();
        g.arrived.wait(0).await;
        h.say_in(manager, "manage").await;
        // Its worker still works: no report, so the foreman isn't woken.
        assert!(h.transcript().await.is_empty());

        g.gates[0].notify_one();
        // The worker's report wakes the manager, whose turn then reports to the foreman.
        until(&h, manager, &["user", "assistant", "user", "assistant"]).await;
        until(&h, SESSION, &["user", "assistant"]).await;
        let ChatEntry::User { text, from, .. } = &h.transcript().await[0] else {
            panic!()
        };
        assert_eq!(
            (text.as_str(), *from),
            (
                format!("Report from manager #{manager} (hired):\n\nManaged.").as_str(),
                Some(manager)
            )
        );
        h.chat.wait_idle().await;
    }

    /// A reply calling `wake_after` with call id `id`.
    fn wake_call(id: &str, minutes: u32, note: &str) -> Reply {
        let arguments = json!({ "minutes": minutes, "note": note }).to_string();
        calls_reply(&[(id, "wake_after", &arguments)])
    }

    /// Session `session`'s timer, if it has one.
    async fn timer_of(h: &Harness, session: i64) -> Option<timers::Timer> {
        h.db.call(move |conn| timers::pending(conn, session))
            .await
            .unwrap()
    }

    /// Makes session `session`'s timer due `seconds` ago.
    async fn due_ago(h: &Harness, session: i64, seconds: i64) {
        h.db.call(move |conn| {
            conn.execute(
                "UPDATE chat_timers
                 SET due_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-' || ?2 || ' seconds')
                 WHERE session_id = ?1",
                rusqlite::params![session, seconds],
            )
        })
        .await
        .unwrap();
    }

    /// `wake_after` sets the chat's timer and says when it fires. The firing task, told a timer
    /// changed, wakes the chat once it's due: a turn starts by itself on the note, a message from
    /// the chat itself. The task ends once the chat has shut down.
    #[tokio::test]
    async fn a_timer_wakes_its_chat_with_its_note_as_a_message_from_itself() {
        let h = harness(vec![
            wake_call("w", 10, "Check CI run 4821."),
            text_reply("Waiting for CI."),
            text_reply("CI is green."),
        ])
        .await;
        let entries = h.say("watch CI").await;
        assert_eq!(
            kinds(&entries),
            ["user", "assistant", "tool_result", "assistant"]
        );
        // The call told the firing task, which would otherwise look again only after
        // `TIMER_CHECK`: what it told waits for the task.
        tokio::time::timeout(Duration::from_secs(1), h.chat.timer_set.notified())
            .await
            .expect("setting a timer tells the firing task");
        let firing = tokio::spawn(Arc::clone(&h.chat).run_timers());
        let timer = timer_of(&h, SESSION).await.expect("the timer is set");
        assert_eq!(timer.note, "Check CI run 4821.");
        let set = format!(
            "Timer set: you'll be woken at {} UTC (in 10 minutes). End your turn now rather than \
             wait in it: a message, such as a hire's report, wakes you before the timer does.",
            &timer.due_at[11..16]
        );
        assert_eq!(results(&entries), [("w".to_owned(), set, false)]);

        due_ago(&h, SESSION, 0).await;
        h.chat.timer_set.notify_one();
        let woken = [
            "user",
            "assistant",
            "tool_result",
            "assistant",
            "user",
            "assistant",
        ];
        until(&h, SESSION, &woken).await;
        h.chat.wait_idle().await;
        let (text, from) = message_at(&h, SESSION, 4).await;
        assert!(
            text.starts_with("Timer set at ") && text.ends_with(" UTC:\n\nCheck CI run 4821."),
            "{text}"
        );
        assert_eq!(from, Some(SESSION));
        assert_eq!(h.request_messages(2).last().unwrap()["content"], text);
        assert_eq!(timer_of(&h, SESSION).await, None);

        h.chat.shutdown().await;
        tokio::time::timeout(Duration::from_secs(5), firing)
            .await
            .expect("the firing task ends with the chat")
            .unwrap();
    }

    /// A timer that came due while the server was down fires as soon as the firing task starts,
    /// and says how late it is.
    #[tokio::test]
    async fn a_timer_due_while_the_server_was_down_fires_at_start_and_says_how_late() {
        let h = harness(vec![text_reply("Late, but on it.")]).await;
        h.db.call(|conn| timers::set(conn, SESSION, 5, "Check the deploy.", None))
            .await
            .unwrap();
        due_ago(&h, SESSION, 150).await;

        let firing = tokio::spawn(Arc::clone(&h.chat).run_timers());
        until(&h, SESSION, &["user", "assistant"]).await;
        h.chat.wait_idle().await;
        let (text, from) = message_at(&h, SESSION, 0).await;
        assert!(
            text.ends_with(" UTC, 2 min late:\n\nCheck the deploy."),
            "{text}"
        );
        assert_eq!(from, Some(SESSION));
        h.chat.shutdown().await;
        firing.await.unwrap();
    }

    /// "Check the deploy in 30 minutes" survives your talking about something else meanwhile;
    /// Stop cancels it.
    #[tokio::test]
    async fn your_message_leaves_the_timer_and_stop_cancels_it() {
        let h = harness(vec![
            wake_call("w", 30, "Check the deploy."),
            text_reply("I'll check in 30 minutes."),
            text_reply("Sure."),
        ])
        .await;
        h.say("deploy, then check it").await;
        let timer = timer_of(&h, SESSION).await;
        assert!(timer.is_some());
        h.say("something else meanwhile").await;
        assert_eq!(timer_of(&h, SESSION).await, timer);

        h.chat.stop(h.mine(SESSION).await).await.unwrap();
        assert_eq!(timer_of(&h, SESSION).await, None);
    }

    /// A wake isn't the user's word: the allowance still counts from the user's message before
    /// it, so the wake's turn spends from the same allowance.
    #[tokio::test]
    async fn a_wake_spends_from_the_pool() {
        let mut h = harness(vec![
            vendor_model_prices(),
            wake_call("w", 5, "Check CI."),
            text_reply("Waiting."),
            text_reply("Green."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        h.say("watch CI").await;
        due_ago(&h, SESSION, 0).await;
        h.chat.fire_timers().await.unwrap();
        let woken = [
            "user",
            "assistant",
            "tool_result",
            "assistant",
            "user",
            "assistant",
        ];
        until(&h, SESSION, &woken).await;
        h.chat.wait_idle().await;

        let spent =
            h.db.call(|conn| budget::of(conn, SESSION))
                .await
                .unwrap()
                .expect("a chat with the Director is an agent")
                .spent;
        // Three calls at $0.0000125 each: the wake's too.
        assert_eq!(spent, UsdNanos::from_nanos(37_500).unwrap());
    }

    /// A worker that ends its turn with a timer set doesn't report yet, and neither does the
    /// manager it works for: both count as working. When the wake's turn ends with no timer, the
    /// worker reports, which wakes the manager, whose report wakes the foreman.
    #[tokio::test]
    async fn a_hire_waiting_on_its_timer_and_its_manager_report_only_after_the_wakes_turn() {
        let mut h = harness(vec![
            vendor_model_prices(),
            wake_call("w", 5, "Check CI."),
            text_reply("Waiting for CI."),
            text_reply("I'll check CI then."),
            text_reply("Waiting on my worker."),
            text_reply("CI is green."),
            text_reply("All green."),
            text_reply("Noted."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let manager = hire(&h, SESSION, "manager", 50_000_000).await;
        let worker = hire(&h, manager, "worker", 10_000_000).await;
        brief_by_hand(&h, worker, manager).await;
        h.chat.wait_idle().await;
        assert_eq!(
            kinds(&h.transcript_of(worker).await),
            [
                "user",
                "assistant",
                "tool_result",
                "assistant",
                "user",
                "assistant"
            ],
            "told its timer holds its report, it leaves it set"
        );
        brief_by_hand(&h, manager, SESSION).await;
        h.chat.wait_idle().await;
        assert_eq!(
            kinds(&h.transcript_of(manager).await),
            ["user", "assistant"],
            "no report from the worker"
        );
        assert!(
            queued_of(&h, SESSION).await.is_empty(),
            "no report from the manager"
        );
        assert!(h.transcript().await.is_empty());

        due_ago(&h, worker, 0).await;
        h.chat.fire_timers().await.unwrap();
        until(&h, SESSION, &["user", "assistant"]).await;
        h.chat.wait_idle().await;
        let report = format!("Report from worker #{worker} (hired):\n\nCI is green.");
        assert_eq!(message_at(&h, manager, 2).await, (report, Some(worker)));
        let report = format!("Report from manager #{manager} (hired):\n\nAll green.");
        assert_eq!(message_at(&h, SESSION, 0).await, (report, Some(manager)));
    }

    /// A report that reaches an agent whose own timer is still set ends by saying so, and how to
    /// cancel it: a timer set to check on a hire is stale once the hire's report is in.
    #[tokio::test]
    async fn a_report_to_an_agent_whose_timer_is_set_says_so() {
        let mut h = harness(vec![
            vendor_model_prices(),
            text_reply("All tests pass."),
            text_reply("Noted."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let set =
            h.db.call(|conn| timers::set(conn, SESSION, 30, "Check on my worker.", None))
                .await
                .unwrap();
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        brief_by_hand(&h, worker, SESSION).await;
        until(&h, SESSION, &["user", "assistant"]).await;
        h.chat.wait_idle().await;
        let report = format!(
            "Report from worker #{worker} (hired):\n\nAll tests pass.\n\nYour timer for {} UTC \
             is still set. If it was for this report, cancel it with wake_after 0.",
            &set.due_at[11..16]
        );
        assert_eq!(message_at(&h, SESSION, 0).await, (report, Some(worker)));
    }

    /// A chat shows its timer, in its state and in the list; `DELETE …/timer` cancels it, and
    /// again is still 204. Someone else's chat is 404.
    #[tokio::test]
    async fn a_chat_shows_its_timer_and_delete_cancels_it() {
        let h = harness(vec![]).await;
        let set =
            h.db.call(|conn| timers::set(conn, SESSION, 5, "Check CI.", None))
                .await
                .unwrap();
        let expected = json!({ "due_at": set.due_at, "note": "Check CI." });
        let app = app(&h);
        let (_, state) = call(&app, Method::GET, &format!("/sessions/{SESSION}"), None).await;
        assert_eq!(state["session"]["timer"], expected);
        let (_, list) = call(&app, Method::GET, "/sessions", None).await;
        assert_eq!(list[0]["timer"], expected);

        let uri = format!("/sessions/{SESSION}/timer");
        let bob =
            h.db.call(|conn| Ok(insert_user(conn, "bob@example.com")))
                .await
                .unwrap();
        let (status, _) = call(&app_as(&h, bob), Method::DELETE, &uri, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(timer_of(&h, SESSION).await.is_some());
        for _ in 0..2 {
            let (status, _) = call(&app, Method::DELETE, &uri, None).await;
            assert_eq!(status, StatusCode::NO_CONTENT);
        }
        assert_eq!(timer_of(&h, SESSION).await, None);
        let (_, list) = call(&app, Method::GET, "/sessions", None).await;
        assert_eq!(list[0]["timer"], Value::Null);
    }

    /// A hire told that its timer holds its report cancels it with `wake_after` 0 when it finishes
    /// first: its turn then reports, as one without a timer does, and wakes its foreman.
    #[tokio::test]
    async fn a_hire_that_cancels_its_timer_reports_when_its_turn_ends() {
        let mut h = harness(vec![
            vendor_model_prices(),
            wake_call("w", 30, "Check on my worker."),
            wake_call("c", 0, ""),
            text_reply("All tests pass."),
            text_reply("Noted."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        brief_by_hand(&h, worker, SESSION).await;
        until(&h, SESSION, &["user", "assistant"]).await;
        h.chat.wait_idle().await;
        let results: Vec<String> = h
            .transcript_of(worker)
            .await
            .into_iter()
            .filter_map(|entry| match entry {
                ChatEntry::ToolResult { output, .. } => Some(output),
                _ => None,
            })
            .collect();
        assert!(
            results[0].contains("your report reaches the agent that hired you only after it fires, so cancel it (minutes 0) if you finish first."),
            "{results:?}"
        );
        assert_eq!(results[1], "Timer cancelled.");
        assert_eq!(timer_of(&h, worker).await, None);
        let report = format!("Report from worker #{worker} (hired):\n\nAll tests pass.");
        assert_eq!(message_at(&h, SESSION, 0).await, (report, Some(worker)));
    }

    /// A hire that ends its turn with its report held by its own timer alone is told so, once, as
    /// a message from itself: one that is done cancels the timer, and its report goes at once.
    #[tokio::test]
    async fn a_hire_whose_timer_alone_holds_its_report_is_told_and_cancels_it() {
        let mut h = harness(vec![
            vendor_model_prices(),
            wake_call("w", 20, "Check on workers."),
            text_reply("All tests pass."),
            wake_call("c", 0, ""),
            text_reply("Done: all tests pass."),
            text_reply("Noted."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        brief_by_hand(&h, worker, SESSION).await;
        until(&h, SESSION, &["user", "assistant"]).await;
        h.chat.wait_idle().await;
        let (note, from) = message_at(&h, worker, 4).await;
        assert!(
            note.starts_with("Your timer for ")
                && note.contains(
                    "UTC (\"Check on workers.\") is still set, so your report waits until it fires."
                ),
            "{note}"
        );
        assert_eq!(from, Some(worker), "a message from itself");
        assert_eq!(timer_of(&h, worker).await, None);
        let report = format!("Report from worker #{worker} (hired):\n\nDone: all tests pass.");
        assert_eq!(message_at(&h, SESSION, 0).await, (report, Some(worker)));
    }

    /// The × on a hire's timer, while no turn runs there, has it report its last turn now, which
    /// wakes its foreman: it no longer waits for anything.
    #[tokio::test]
    async fn cancelling_a_waiting_hires_timer_reports_it_and_wakes_its_foreman() {
        let mut h = harness(vec![
            vendor_model_prices(),
            wake_call("w", 5, "Check CI."),
            text_reply("Waiting for CI."),
            text_reply("I'll check CI then."),
            text_reply("Noted."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        brief_by_hand(&h, worker, SESSION).await;
        h.chat.wait_idle().await;
        assert!(h.transcript().await.is_empty());

        let uri = format!("/sessions/{worker}/timer");
        let (status, _) = call(&app(&h), Method::DELETE, &uri, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        until(&h, SESSION, &["user", "assistant"]).await;
        h.chat.wait_idle().await;
        let report = format!("Report from worker #{worker} (hired):\n\nI'll check CI then.");
        assert_eq!(message_at(&h, SESSION, 0).await, (report, Some(worker)));
    }

    /// Stop on a hire that waits on its timer with no turn running cancels the timer, and the
    /// hire reports the turn that set it now: queued for its foreman, whom it doesn't wake.
    #[tokio::test]
    async fn stopping_a_hire_that_waits_on_its_timer_cancels_it_and_queues_its_report() {
        let mut h = harness(vec![
            vendor_model_prices(),
            wake_call("w", 5, "Check CI."),
            text_reply("Waiting for CI."),
            text_reply("I'll check CI then."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        brief_by_hand(&h, worker, SESSION).await;
        h.chat.wait_idle().await;
        assert!(timer_of(&h, worker).await.is_some());
        assert!(queued_of(&h, SESSION).await.is_empty());

        h.chat.stop(h.mine(worker).await).await.unwrap();
        h.chat.wait_idle().await;
        assert_eq!(timer_of(&h, worker).await, None);
        let report = format!("Report from worker #{worker} (hired):\n\nI'll check CI then.");
        assert_eq!(queued_of(&h, SESSION).await, [(report, Some(worker))]);
        assert!(h.transcript().await.is_empty(), "the foreman wasn't woken");
    }

    /// A foreman with two workers, each in a model call the test holds: the workers, in the
    /// order they were briefed.
    async fn two_at_work(h: &mut Harness, held: Vec<Reply>, then: Vec<Reply>) -> ([i64; 2], Gated) {
        let mut g = gated(held);
        let mut script = vec![vendor_model_prices()];
        script.append(&mut g.replies);
        script.extend(then);
        h.fake = FakeEndpoint::start(script).await;
        read_prices_from_the_fake(h);
        make_foreman(h, SESSION, 100_000_000).await;
        let mut workers = [0; 2];
        for (i, worker) in workers.iter_mut().enumerate() {
            *worker = hire(h, SESSION, "worker", 10_000_000).await;
            brief_by_hand(h, *worker, SESSION).await;
            g.arrived.wait(i).await;
        }
        (workers, g)
    }

    /// The reports of two workers at work together start one turn of their foreman's: the first
    /// is held in its queue, and the work isn't finished meanwhile.
    #[tokio::test]
    async fn a_report_waits_for_the_hirers_other_hires_and_one_turn_reads_them_all() {
        let mut h = harness(vec![]).await;
        let held = vec![text_reply("First done."), text_reply("Second done.")];
        let ([first, second], g) = two_at_work(&mut h, held, vec![text_reply("Both read.")]).await;

        g.gates[0].notify_one();
        h.ended(first).await;
        let report = format!("Report from worker #{first} (hired):\n\nFirst done.");
        assert_eq!(queued_of(&h, SESSION).await, [(report, Some(first))]);
        assert!(h.transcript().await.is_empty(), "the foreman wasn't woken");
        assert!(h.chat.still_going(SESSION).await.unwrap());

        g.gates[1].notify_one();
        until(&h, SESSION, &["user", "user", "assistant"]).await;
        h.chat.wait_idle().await;
        let from: Vec<Option<i64>> = h
            .transcript()
            .await
            .iter()
            .filter_map(|entry| match entry {
                ChatEntry::User { from, .. } => Some(*from),
                _ => None,
            })
            .collect();
        assert_eq!(from, [Some(first), Some(second)]);
    }

    /// A reply cut off at its token limit isn't a plain end: its report wakes the foreman while
    /// the other worker is still at work.
    #[tokio::test]
    async fn a_report_that_isnt_a_final_answer_in_full_wakes_the_hirer_at_once() {
        let mut h = harness(vec![]).await;
        let cut = reply(json!({ "role": "assistant", "content": "Half" }), "length");
        let held = vec![cut, text_reply("Second done.")];
        let then = vec![text_reply("Noted."), text_reply("Thanks.")];
        let ([first, _], g) = two_at_work(&mut h, held, then).await;

        g.gates[0].notify_one();
        until(&h, SESSION, &["user", "assistant"]).await;
        let ChatEntry::User { text, from, .. } = &h.transcript().await[0] else {
            panic!()
        };
        assert!(text.contains("may be cut off"), "{text}");
        assert_eq!(*from, Some(first));

        g.gates[1].notify_one();
        until(&h, SESSION, &["user", "assistant", "user", "assistant"]).await;
        h.chat.wait_idle().await;
    }

    /// A hire that asks its hirer with `hirer_ask` wakes it by its next report, which begins
    /// with the question, while the other worker is still at work. Its report after that is
    /// plain again, and waits.
    #[tokio::test]
    async fn a_hires_question_wakes_its_hirer_at_once_and_its_next_report_waits_again() {
        let mut h = harness(vec![]).await;
        let ask = json!({ "question": "Which branch?" }).to_string();
        let held = vec![
            calls_reply(&[("q", "hirer_ask", &ask)]),
            text_reply("Second done."),
        ];
        let then = vec![
            text_reply("Stuck."),
            text_reply("Answering."),
            text_reply("Now done."),
            text_reply("Thanks."),
        ];
        let ([first, _], g) = two_at_work(&mut h, held, then).await;

        g.gates[0].notify_one();
        until(&h, SESSION, &["user", "assistant"]).await;
        let ChatEntry::User { text, from, .. } = &h.transcript().await[0] else {
            panic!()
        };
        let asked = format!(
            "Report from worker #{first} (hired), with a question for you:\n\nWhich \
             branch?\n\nStuck."
        );
        assert_eq!((text.as_str(), *from), (asked.as_str(), Some(first)));
        assert!(
            results(&h.transcript_of(first).await)[0]
                .1
                .starts_with("Noted")
        );
        h.chat.wait_for_turn(SESSION).await;

        brief_by_hand(&h, first, SESSION).await;
        h.ended(first).await;
        let plain = format!("Report from worker #{first} (hired):\n\nNow done.");
        assert_eq!(queued_of(&h, SESSION).await, [(plain, Some(first))]);

        g.gates[1].notify_one();
        let all = ["user", "assistant", "user", "user", "assistant"];
        until(&h, SESSION, &all).await;
        h.chat.wait_idle().await;
    }

    /// The last hire at work is stopped, so it reports nothing that wakes: the foreman is woken
    /// for the report it held from the other.
    #[tokio::test]
    async fn stopping_the_last_hire_at_work_wakes_the_hirer_for_the_reports_it_holds() {
        let mut h = harness(vec![]).await;
        let held = vec![text_reply("First done."), text_reply("Never sent.")];
        let ([first, second], g) = two_at_work(&mut h, held, vec![text_reply("Read.")]).await;
        g.gates[0].notify_one();
        h.ended(first).await;
        assert!(h.transcript().await.is_empty(), "the foreman wasn't woken");

        h.chat.stop(h.mine(second).await).await.unwrap();
        until(&h, SESSION, &["user", "user", "assistant"]).await;
        h.chat.wait_idle().await;
        assert_eq!(paused_of(&h, second).await, Some(Paused::Stopped));
        assert_eq!(paused_of(&h, SESSION).await, None);
    }

    /// Your message in the foreman's chat takes a held report with it.
    #[tokio::test]
    async fn your_message_delivers_a_held_report_with_it() {
        let mut h = harness(vec![]).await;
        let held = vec![text_reply("First done."), text_reply("Second done.")];
        let then = vec![text_reply("One is in."), text_reply("Both are.")];
        let ([first, _], g) = two_at_work(&mut h, held, then).await;
        g.gates[0].notify_one();
        h.ended(first).await;

        let said = h.say("How is it going?").await;
        assert_eq!(kinds(&said), ["user", "user", "assistant"]);
        let ChatEntry::User { from, .. } = &said[0] else {
            panic!()
        };
        assert_eq!(*from, Some(first));
        assert!(queued_of(&h, SESSION).await.is_empty());

        g.gates[1].notify_one();
        until(
            &h,
            SESSION,
            &["user", "user", "assistant", "user", "assistant"],
        )
        .await;
        h.chat.wait_idle().await;
    }

    // Background commands (`jobs`), on this computer, which runs them in process.
}
