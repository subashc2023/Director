//! The turn slots: how many turns run at once, per team and across the server.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use futures_util::FutureExt;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};

use super::live::Live;
use super::turns::{StopReason, stopped};
use crate::chat::TurnSlots;
use crate::poison::exit_on_poison;

/// Turn slots: at most `TurnSlots::team` turns of one team run at once, at most
/// `TurnSlots::agents` of them agents', and at most `TurnSlots::server` across all teams. An agent's turn takes one of
/// its team's agent slots first; then every turn takes its team's slot, then the server's, always
/// in that order, and holds them all until it ends. A waiting agent's turn holds no team slot, so
/// it never stands in the queue ahead of the user's own. Tokio's semaphores are fair, so turns
/// start in the order they asked, and one team's backlog never takes the slots another team asks
/// for after it.
pub(in crate::chat) struct Slots {
    pub(super) server: Arc<Semaphore>,
    /// Each team's slots, and its agents'.
    team: usize,
    agents: usize,
    /// One per team that has run a turn since startup, kept until the process ends: a few dozen
    /// bytes each.
    pub(super) teams: Mutex<HashMap<i64, TeamSlots>>,
}

#[derive(Clone)]
pub(super) struct TeamSlots {
    pub(super) turns: Arc<Semaphore>,
    pub(super) agents: Arc<Semaphore>,
}

/// A turn's slots, released when dropped.
pub(super) struct Slot {
    _agent: Option<OwnedSemaphorePermit>,
    _team: OwnedSemaphorePermit,
    _server: OwnedSemaphorePermit,
}

impl Slots {
    pub(in crate::chat) fn new(slots: TurnSlots) -> Self {
        Slots {
            server: Arc::new(Semaphore::new(slots.server)),
            team: slots.team,
            agents: slots.agents,
            teams: Mutex::default(),
        }
    }

    /// Waits for `team`'s slot and the server's, and first an agent slot for an agent's turn,
    /// showing `waiting` on the call in flight while it does. Why, when `stop` comes first.
    pub(super) async fn take(
        &self,
        team: i64,
        agents: bool,
        live: &watch::Sender<Live>,
        stop: &watch::Receiver<Option<StopReason>>,
    ) -> Result<Slot, StopReason> {
        let team = self
            .teams
            .lock()
            .unwrap_or_else(|_| exit_on_poison("the slots lock"))
            .entry(team)
            .or_insert_with(|| TeamSlots {
                turns: Arc::new(Semaphore::new(self.team)),
                agents: Arc::new(Semaphore::new(self.agents)),
            })
            .clone();
        let server = Arc::clone(&self.server);
        let all = async move {
            // Never closed: closing is the only way acquiring fails.
            let agent = match agents {
                true => Some(
                    team.agents
                        .acquire_owned()
                        .await
                        .expect("slots are never closed"),
                ),
                false => None,
            };
            let team = team
                .turns
                .acquire_owned()
                .await
                .expect("slots are never closed");
            let server = server
                .acquire_owned()
                .await
                .expect("slots are never closed");
            Slot {
                _agent: agent,
                _team: team,
                _server: server,
            }
        };
        let mut all = std::pin::pin!(all);
        // A first poll takes free slots at once, or joins the queue for them.
        if let Some(slot) = (&mut all).now_or_never() {
            return Ok(slot);
        }
        live.send_modify(|live| live.waiting = true);
        let slot = tokio::select! {
            slot = all => Ok(slot),
            reason = stopped(stop) => Err(reason),
        };
        live.send_modify(|live| live.waiting = false);
        slot
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use axum::http::{Method, StatusCode};
    use serde_json::json;

    use crate::chat::test_support::{
        EventStream, SESSION, app, brief_by_hand, call, fill, gated, harness, harness_with, hire,
        kinds, make_foreman, messages_uri, notice_text, read_prices_from_the_fake, retrying_after,
        text_reply, texts, until, vendor_model_prices, waiting,
    };
    use crate::chat_completions::CallOptions;
    use crate::sessions;
    use crate::teams;

    use super::{Live, Slots, TurnSlots};
    use futures_util::FutureExt;
    use tokio::sync::watch;

    /// A team gets the turn slots the operator set: here 2, of which 1 is agents'. A second
    /// agent's turn waits while the user's still starts; a third turn waits for either.
    #[tokio::test]
    async fn a_team_gets_the_slots_the_operator_set() {
        let slots = Slots::new(TurnSlots {
            server: 16,
            team: 2,
            agents: 1,
        });
        let live = watch::channel(Live::default()).0;
        let (_stop, stop) = watch::channel(None);
        let agent = slots.take(1, true, &live, &stop).now_or_never();
        assert!(matches!(agent, Some(Ok(_))), "the one agent slot");
        let second = slots.take(1, true, &live, &stop).now_or_never();
        assert!(second.is_none(), "a second agent's turn waits");
        let user = slots.take(1, false, &live, &stop).now_or_never();
        assert!(matches!(user, Some(Ok(_))), "the user's own starts");
        let third = slots.take(1, false, &live, &stop).now_or_never();
        assert!(third.is_none(), "the team's two are taken");
        let other_team = slots.take(2, false, &live, &stop).now_or_never();
        assert!(
            matches!(other_team, Some(Ok(_))),
            "another team has its own"
        );
    }

    #[tokio::test]
    async fn a_teams_fifth_turn_waits_for_a_slot_says_so_and_starts_when_one_ends() {
        // The sixth answers the queued message.
        let g = gated((0..6).map(|n| text_reply(&format!("reply {n}"))).collect());
        let h = harness(g.replies).await;
        let app = app(&h);
        let mut team = Vec::new();
        for _ in 0..4 {
            team.push(h.new_session("vendor/model").await);
        }
        fill(&h, &g.arrived, &team).await;

        // A fifth turn in the same team is taken, and waits for a slot without a call.
        let (status, body) = call(
            &app,
            Method::POST,
            &messages_uri(SESSION),
            Some(json!({ "text": "fifth" })),
        )
        .await;
        assert_eq!(
            (status, &body["kind"]),
            (StatusCode::ACCEPTED, &json!("started"))
        );
        let mut stream = EventStream::open(&app, "?after=0", &[]).await;
        assert_eq!(stream.next().await.unwrap().kind, "state");
        let live = stream.next().await.unwrap();
        assert_eq!(
            (live.kind.as_str(), &live.data["waiting"]),
            ("live", &json!(true))
        );
        // A message to a session whose turn runs needs no slot: it is queued for it.
        let (status, body) = call(
            &app,
            Method::POST,
            &messages_uri(team[0]),
            Some(json!({ "text": "again" })),
        )
        .await;
        assert_eq!(
            (status, body["kind"].clone()),
            (StatusCode::ACCEPTED, json!("queued"))
        );
        assert_eq!(h.fake.seen().len(), 4);

        // One of the team's turns ending frees its slot, and the fifth's call starts.
        g.gates[1].notify_one();
        g.arrived.wait(4).await;
        let live = loop {
            let event = stream.next().await.unwrap();
            if event.kind == "live" {
                break event;
            }
        };
        assert_eq!(live.data["waiting"], false, "{live:?}");
        assert_ne!(live.data["call"], 0, "{live:?}");
        assert!(
            h.request_messages(4)
                .iter()
                .any(|m| m["content"] == "fifth"),
            "the fifth's request came last"
        );
        for gate in &g.gates {
            gate.notify_one();
        }
        drop(stream);
        h.chat.wait_idle().await;
        let texts = texts(&h.transcript_of(team[0]).await);
        assert_eq!(texts[2], "again", "{texts:?}");
    }

    #[tokio::test]
    async fn stop_while_waiting_for_a_slot_ends_the_turn_without_a_model_call() {
        let g = gated((0..4).map(|n| text_reply(&format!("reply {n}"))).collect());
        let h = harness(g.replies).await;
        let mut team = Vec::new();
        for _ in 0..4 {
            team.push(h.new_session("vendor/model").await);
        }
        fill(&h, &g.arrived, &team).await;

        h.chat
            .send(h.user, SESSION, "fifth".into(), None)
            .await
            .unwrap();
        waiting(&h, SESSION).await;
        h.chat.stop(h.mine(SESSION).await).await.unwrap();
        h.ended(SESSION).await;
        let entries = h.transcript().await;
        assert_eq!(kinds(&entries), ["user", "notice"]);
        assert_eq!(notice_text(&entries[1]), "Stopped.");
        assert_eq!(h.fake.seen().len(), 4, "no model call for the stopped turn");

        for gate in &g.gates {
            gate.notify_one();
        }
        h.chat.wait_idle().await;
    }

    #[tokio::test]
    async fn another_teams_turn_runs_past_a_full_team_but_not_past_the_servers_limit() {
        let g = gated((0..6).map(|n| text_reply(&format!("reply {n}"))).collect());
        // Five server-wide: one more than a team takes.
        let h = harness_with(g.replies, retrying_after(Duration::ZERO), 5).await;
        let mut first = vec![SESSION];
        for _ in 0..3 {
            first.push(h.new_session("vendor/model").await);
        }
        let user = h.user;
        let second: Vec<i64> =
            h.db.call(move |conn| {
                let personal = teams::personal(conn, user)?.expect("a personal team");
                let org: i64 = conn.query_row(
                    "SELECT org_id FROM teams WHERE id = ?1",
                    [personal.id],
                    |row| row.get(0),
                )?;
                let team: i64 = conn.query_row(
                    "INSERT INTO teams (org_id, name) VALUES (?1, 'Second') RETURNING id",
                    [org],
                    |row| row.get(0),
                )?;
                conn.execute(
                    "INSERT INTO team_members (team_id, user_id) VALUES (?1, ?2)",
                    [team, user.0],
                )?;
                let team = teams::usable(conn, user, team)?.expect("its member may use it");
                (0..2)
                    .map(|_| {
                        let owner = sessions::Owner { user, team };
                        let options = CallOptions::default();
                        let session = sessions::create(
                            conn,
                            owner,
                            "second",
                            "vendor/model",
                            &Default::default(),
                            "openrouter",
                            options,
                        )?;
                        Ok(session.id)
                    })
                    .collect()
            })
            .await
            .unwrap();
        fill(&h, &g.arrived, &first).await;

        // The first team is full; the second team's turn doesn't wait for it.
        h.chat
            .send(h.user, second[0], "next team".into(), None)
            .await
            .unwrap();
        g.arrived.wait(4).await;
        // Five run, the server's limit: the second team's next turn waits, though its team has
        // room.
        h.chat
            .send(h.user, second[1], "one too many".into(), None)
            .await
            .unwrap();
        waiting(&h, second[1]).await;
        assert_eq!(h.fake.seen().len(), 5);
        assert_eq!(h.chat.turns_now(), (6, 1), "one of six waits for a slot");
        g.gates[0].notify_one();
        g.arrived.wait(5).await;

        for gate in &g.gates {
            gate.notify_one();
        }
        h.chat.wait_idle().await;
    }

    /// Agents' turns take at most 3 of a team's 4 slots: with 3 running, your own turn starts at
    /// once, a 4th agent's waits without holding a team slot, and it starts when one of the
    /// three ends. Agents' turns count in the team's 4 too.
    #[tokio::test]
    async fn three_agent_turns_leave_your_own_turn_a_slot_and_a_fourth_agent_waits() {
        // Three workers' calls and your own are held; whatever comes after is answered at once,
        // whichever chat asks (the workers' reports wake the foreman).
        let g = gated((0..4).map(|n| text_reply(&format!("held {n}"))).collect());
        let mut script = vec![vendor_model_prices()];
        script.extend(g.replies);
        script.extend((0..8).map(|_| text_reply("Done.")));
        let mut h = harness(script).await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let mut workers = Vec::new();
        for _ in 0..4 {
            workers.push(hire(&h, SESSION, "worker", 10_000_000).await);
        }
        for (i, &worker) in workers[..3].iter().enumerate() {
            brief_by_hand(&h, worker, SESSION).await;
            g.arrived.wait(i).await;
        }

        brief_by_hand(&h, workers[3], SESSION).await;
        waiting(&h, workers[3]).await;
        let own = h.new_session("vendor/model").await;
        h.chat.send(h.user, own, "mine".into(), None).await.unwrap();
        g.arrived.wait(3).await;
        // The team's 4 slots are full: another turn of yours waits too, and is stopped.
        let second = h.new_session("vendor/model").await;
        h.chat
            .send(h.user, second, "also mine".into(), None)
            .await
            .unwrap();
        waiting(&h, second).await;
        h.chat.stop(h.mine(second).await).await.unwrap();
        h.ended(second).await;
        // Price list, three workers, yours.
        assert_eq!(h.fake.seen().len(), 5);

        g.gates[0].notify_one();
        until(&h, workers[3], &["user", "assistant"]).await;
        for gate in &g.gates {
            gate.notify_one();
        }
        h.chat.wait_idle().await;
    }
}
