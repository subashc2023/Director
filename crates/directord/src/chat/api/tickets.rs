//! Tickets' runs and routes (`plans/work-queue.md`, 2; the store is `tickets`).
//!
//! The tickets' task (`Chat::run_tickets`) looks once a minute, and at once when a ticket is
//! added, dropped or ends: it ends each running ticket whose chat no longer works or waits, done
//! with its answer or failed, then starts each waiting ticket whose machines are free, in order
//! (`tickets::takeable`): online and free by its own rules (`director-machine free`); a machine
//! runs one ticket at a time, and one that needs a GPU takes a free machine with one. A
//! ticket runs as a new chat with the Director from its account, its brief the first message.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get};
use axum::{Extension, Json, Router};

use super::schedules::{Scheduled, api_error};
use crate::auth::{Caller, UserId};
use crate::chat::error::SessionError;
use crate::chat::{Chat, TIMER_CHECK};
use crate::http::ApiError;
use crate::tickets::{self, NewTicket, Place, State as TicketState, Ticket};

/// What a ticket's chat is told above its brief: an agent's ticket says so, as its brief isn't
/// the user's word.
pub(crate) fn first_line(id: i64, title: &str, added_by: Option<i64>) -> String {
    let by = match added_by {
        Some(agent) => format!(", added by agent #{agent}, not by the user"),
        None => String::new(),
    };
    format!(
        "Ticket #{id}: {title}{by}. Nobody watched it start: end with a short report of what you \
         did and what needs the user."
    )
}

impl Chat {
    /// The tickets, from startup until the server has shut down (`tickets`): ends the running
    /// ones that are over and starts the waiting ones that fit.
    pub async fn run_tickets(self: Arc<Self>) {
        let mut closed = self.closed.subscribe();
        loop {
            if let Err(err) = self.take_tickets().await {
                tracing::error!(error = %err, "couldn't run the tickets");
            }
            tokio::select! {
                () = tokio::time::sleep(TIMER_CHECK) => {}
                () = self.tickets_changed.notified() => {}
                () = self.env.machines.free_changed.notified() => {}
                _ = closed.wait_for(|closed| *closed) => return,
            }
        }
    }

    /// One look: ends the running tickets whose chats are over, then starts what fits.
    pub(in crate::chat) async fn take_tickets(self: &Arc<Self>) -> rusqlite::Result<()> {
        if self.closing() {
            return Ok(());
        }
        let running = self.db.call(|conn| tickets::running(conn)).await?;
        let mut busy = Vec::new();
        for (_, ticket) in running {
            let going = match ticket.session_id {
                Some(session) => self.still_going(session).await?,
                None => false,
            };
            if going {
                let needs = ticket.needs();
                match needs.is_empty() {
                    true => busy.push(None),
                    false => busy.extend(needs.into_iter().map(Some)),
                }
                continue;
            }
            let (id, session) = (ticket.id, ticket.session_id);
            self.db
                .call(move |conn| {
                    let answer = match session {
                        Some(session) => tickets::answer(conn, session)?,
                        None => None,
                    };
                    match answer {
                        Some(answer) => tickets::end(conn, id, TicketState::Done, &answer),
                        None => tickets::end(
                            conn,
                            id,
                            TicketState::Failed,
                            "its chat ended without an answer",
                        ),
                    }
                })
                .await?;
            self.list_changed();
        }
        let (waiting, all) = self
            .db
            .call(|conn| Ok((tickets::waiting(conn)?, tickets::machines(conn)?)))
            .await?;
        let machines = &self.env.machines;
        let places: Vec<Place> = all
            .into_iter()
            .map(|(id, user)| Place {
                id,
                user,
                free: machines.is_free(id),
                gpu_bytes: machines
                    .hardware(id)
                    .and_then(|hardware| hardware.gpus.iter().map(|gpu| gpu.memory_bytes).max())
                    .unwrap_or(0),
            })
            .collect();
        for ((user, ticket), chosen) in tickets::takeable(&waiting, &busy, &places) {
            if let Err(err) = self.start_ticket(*user, ticket, chosen).await {
                tracing::error!(ticket = ticket.id, error = %err, "couldn't start a ticket");
            }
        }
        Ok(())
    }

    /// Starts `ticket`'s chat for `user`, on `chosen` when the queue chose a machine for its GPU,
    /// and marks it running; one that can't start fails, saying why.
    async fn start_ticket(
        self: &Arc<Self>,
        user: UserId,
        ticket: &Ticket,
        chosen: Option<i64>,
    ) -> rusqlite::Result<()> {
        let id = ticket.id;
        let text = format!(
            "{}\n\n{}",
            first_line(id, &ticket.title, ticket.added_by),
            ticket.spec.text
        );
        let mut spec = ticket.spec.clone();
        if chosen.is_some() {
            spec.machine_id = chosen;
        }
        let input = spec.into_new_session(ticket.team_id, text);
        let run = Scheduled {
            schedule: None,
            title: ticket.title.clone(),
        };
        match self.create_as(user, input, Some(run)).await {
            Ok(reply) => {
                let session = reply.session.id;
                self.db
                    .call(move |conn| tickets::start(conn, id, session, chosen))
                    .await?;
                tracing::info!(ticket = id, session, "ticket started");
            }
            Err(SessionError::ShuttingDown) => {}
            Err(SessionError::Db(err)) => return Err(err),
            Err(err) => {
                let why = crate::chat::error::told(err)?;
                self.db
                    .call(move |conn| tickets::end(conn, id, TicketState::Failed, &why))
                    .await?;
            }
        }
        self.list_changed();
        Ok(())
    }

    /// Adds `user`'s ticket, by agent `by` when one did, after checking its request as a
    /// schedule's is checked; the queue looks again at once.
    pub(in crate::chat) async fn add_ticket(
        self: &Arc<Self>,
        user: UserId,
        new: NewTicket,
        by: Option<i64>,
    ) -> Result<Ticket, SessionError> {
        let title = tickets::check(&new).map_err(SessionError::Invalid)?;
        let team = self.check_request(user, new.team_id, &new.spec).await?;
        let added = self
            .db
            .call(move |conn| tickets::insert(conn, user, team, (&title, &new, by)))
            .await?
            .ok_or_else(|| {
                SessionError::Invalid(format!(
                    "{} tickets wait already, the most; drop one first",
                    tickets::MAX_WAITING
                ))
            })?;
        self.tickets_changed.notify_one();
        Ok(added)
    }
}

pub(super) fn routes() -> Router<Arc<Chat>> {
    Router::new()
        .route("/tickets", get(list).post(create))
        .route("/tickets/{id}", delete(drop_ticket))
}

/// The account's tickets (`tickets::list`).
async fn list(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
) -> Result<Json<Vec<Ticket>>, ApiError> {
    Ok(Json(
        chat.db.call(move |conn| tickets::list(conn, user)).await?,
    ))
}

/// 201 with the new ticket. 403 from a limited login: a ticket speaks as the account when it
/// runs, as a schedule does.
async fn create(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
    Extension(caller): Extension<Caller>,
    Json(input): Json<NewTicket>,
) -> Result<(StatusCode, Json<Ticket>), ApiError> {
    caller.require_full()?;
    let added = chat
        .add_ticket(user, input, None)
        .await
        .map_err(api_error)?;
    Ok((StatusCode::CREATED, Json(added)))
}

/// Takes a waiting ticket off the queue; 409 once it runs or ended: stop its chat instead.
async fn drop_ticket(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let dropped = chat
        .db
        .call(move |conn| tickets::drop_waiting(conn, user, id))
        .await?;
    if !dropped {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "only a waiting ticket can be dropped; stop its chat instead",
        ));
    }
    chat.tickets_changed.notify_one();
    chat.list_changed();
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use axum::http::Method;
    use serde_json::{Value, json};

    use super::*;
    use crate::auth::LoginRef;
    use crate::chat::test_support::{
        Harness, SESSION, app_as, call, calls_reply, harness, make_foreman,
        read_prices_from_the_fake, results, text_reply, texts, vendor_model_prices,
    };

    /// The chat routes for the harness's user, from a full login.
    fn app(h: &Harness) -> Router {
        let login = LoginRef {
            id: 1,
            user_id: h.user.0,
            limited: false,
        };
        app_as(h, h.user).layer(Extension(Caller(Some(login))))
    }

    async fn listed(h: &Harness) -> Vec<Value> {
        let (_, body) = call(&app(h), Method::GET, "/tickets", None).await;
        body.as_array().unwrap().clone()
    }

    /// A ticket that needs no machine waits, runs as a chat with its brief once the queue looks,
    /// and is done with that chat's answer; one dropped before then never runs.
    #[tokio::test]
    async fn a_ticket_runs_as_a_chat_and_is_done_with_its_answer() {
        let mut h = harness(vec![
            vendor_model_prices(),
            text_reply("Linted: all clean."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        let app = app(&h);
        let new = |title: &str| {
            Some(json!({ "title": title, "priority": "now", "spec": { "text": "Lint the wiki." } }))
        };
        let (status, first) = call(&app, Method::POST, "/tickets", new("Lint")).await;
        assert_eq!(status, StatusCode::CREATED, "{first}");
        assert_eq!(first["state"], "waiting");
        let (_, second) = call(&app, Method::POST, "/tickets", new("Twice")).await;
        let uri = format!("/tickets/{}", second["id"]);
        let (status, _) = call(&app, Method::DELETE, &uri, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = call(
            &app,
            Method::POST,
            "/tickets",
            Some(json!({ "title": "x" })),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

        h.chat.take_tickets().await.unwrap();
        let running = listed(&h).await;
        let session = running[0]["session_id"].as_i64().expect("its chat");
        assert_eq!(running[0]["state"], "running");
        h.chat.wait_for_turn(session).await;
        let said = texts(&h.transcript_of(session).await);
        assert!(
            said[0].starts_with("Ticket #1: Lint. Nobody watched"),
            "{said:?}"
        );
        assert!(said[0].ends_with("\n\nLint the wiki."), "{said:?}");

        h.chat.take_tickets().await.unwrap();
        let ended = listed(&h).await;
        let state = |t: &Value| (t["title"].clone(), t["state"].clone(), t["result"].clone());
        assert_eq!(
            ended.iter().map(state).collect::<Vec<_>>(),
            [
                (json!("Twice"), json!("dropped"), Value::Null),
                (json!("Lint"), json!("done"), json!("Linted: all clean.")),
            ]
        );
    }

    /// With the tickets' task running, a ticket added starts at once and ends as its chat's turn
    /// does, well before the task's next timed look (`TIMER_CHECK`).
    #[tokio::test]
    async fn a_tickets_chat_ending_ends_it_without_waiting_for_the_next_look() {
        let mut h = harness(vec![vendor_model_prices(), text_reply("Done.")]).await;
        read_prices_from_the_fake(&mut h);
        tokio::spawn(Arc::clone(&h.chat).run_tickets());
        let new = json!({ "title": "Lint", "spec": { "text": "Lint the wiki." } });
        let (status, _) = call(&app(&h), Method::POST, "/tickets", Some(new)).await;
        assert_eq!(status, StatusCode::CREATED);
        let ended = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let ticket = listed(&h).await[0].clone();
                if ticket["state"] == "done" {
                    return ticket;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the ticket ends as its chat does");
        assert_eq!(ended["result"], "Done.");
        h.chat.shutdown().await;
    }

    /// `tickets_add` names its chat's model as a hire's is named: a model from agents_overview,
    /// or a tier; a harness runs only as a hired worker, so it's refused.
    #[tokio::test]
    async fn an_agents_ticket_names_its_model() {
        let named = json!({
            "title": "Bench", "brief": "Run it.",
            "model": { "provider": "openrouter", "model": "vendor/other" }
        });
        let on_a_harness = json!({
            "title": "Port", "brief": "Port it.",
            "model": { "provider": "claude-code", "model": "opus" }
        });
        let both = json!({
            "title": "Both", "brief": "x.", "tier": "fast",
            "model": { "provider": "openrouter", "model": "vendor/other" }
        });
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&[
                ("a", "tickets_add", &named.to_string()),
                ("b", "tickets_add", &on_a_harness.to_string()),
                ("c", "tickets_add", &both.to_string()),
            ]),
            text_reply("Queued."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 1_000_000_000).await;
        let got = results(&h.say("queue them").await);
        assert!(got[0].1.starts_with("Added ticket #1"), "{got:?}");
        assert_eq!(
            (got[1].1.as_str(), got[1].2),
            (
                "Claude Code runs only as a hired worker; pick another model or a tier",
                true
            )
        );
        assert!(got[2].1.contains("give model or tier, not both"), "{got:?}");
        let tickets = listed(&h).await;
        assert_eq!(tickets.len(), 1);
        let spec = &tickets[0]["spec"];
        assert_eq!(
            (&spec["provider"], &spec["model"]),
            (&json!("openrouter"), &json!("vendor/other"))
        );
    }

    /// The Director adds a ticket with `tickets_add`: one naming a machine the account hasn't is
    /// refused; the other waits, and its chat, once it runs, is told an agent added it.
    #[tokio::test]
    async fn an_agent_adds_a_ticket_and_its_chat_is_told_so() {
        let nowhere = json!({ "title": "Bench", "brief": "Run it.", "machine": "nowhere" });
        let fine =
            json!({ "title": "Flaky test", "brief": "Fix test_login.", "priority": "whenever" });
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&[
                ("a", "tickets_add", &nowhere.to_string()),
                ("b", "tickets_add", &fine.to_string()),
            ]),
            text_reply("Queued."),
            text_reply("Fixed."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 1_000_000_000).await;
        let got = results(&h.say("note the flaky test for later").await);
        assert_eq!(
            got[0],
            (
                "a".to_owned(),
                "no machine named \"nowhere\"; agents_overview lists them".to_owned(),
                true
            )
        );
        assert!(
            got[1].1.starts_with("Added ticket #1: it runs as soon as"),
            "{got:?}"
        );
        let ticket = listed(&h).await[0].clone();
        assert_eq!(
            (&ticket["added_by"], &ticket["priority"], &ticket["state"]),
            (&json!(SESSION), &json!("whenever"), &json!("waiting"))
        );

        h.chat.take_tickets().await.unwrap();
        let session = listed(&h).await[0]["session_id"].as_i64().unwrap();
        h.chat.wait_for_turn(session).await;
        let said = texts(&h.transcript_of(session).await);
        assert!(
            said[0].starts_with(&format!(
                "Ticket #1: Flaky test, added by agent #{SESSION}, not by the user."
            )),
            "{said:?}"
        );
    }
}
