//! Scheduled agents' runs and routes (`plans/scheduled-agents.md`; the store is `schedules`).
//!
//! A run is a new chat with the Director from the schedule's account, as if it had sent the
//! saved message then, with the schedule's budget as that chat's allowance (`Chat::create_as`).
//! Its first message starts with a line saying it's a scheduled run (`schedules::run_line`). The
//! schedules' task (`Chat::run_schedules`) starts each run as it comes due, and Run now starts
//! one at once. One run of a schedule goes at a time: while its newest run still works or waits
//! (`Chat::still_going`), the next is skipped. A run that can't start is recorded on the
//! schedule, and the notifications sweep tells it once (`schedules::untold_failures`).

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, patch, post};
use axum::{Extension, Json, Router};

use crate::auth::{Caller, UserId};
use crate::chat::error::{SessionError, told};
use crate::chat::{Chat, TIMER_CHECK};
use crate::director;
use crate::http::ApiError;
use crate::inference::Route;
use crate::money::UsdNanos;
use crate::poison::exit_on_poison;
use crate::schedules::{self, Due, Fields, NewSchedule, Outcome, Schedule, ScheduleUpdate, Spec};
use crate::sessions::{self, NewSessionReply};

/// Why a run was skipped: its schedule's last run still works or waits.
const STILL_GOING: &str = "the last run was still going";
/// Why a run was skipped: another run of its schedule was starting at that moment.
const STARTING: &str = "another run was starting";

/// What a run's chat starts with besides its request (`Chat::create_as`).
pub(super) struct Scheduled {
    pub(super) schedule: i64,
    pub(super) budget: UsdNanos,
    /// The schedule's name and the date (`schedules::run_title`).
    pub(super) title: String,
}

/// Why a run didn't start.
enum Refused {
    /// Another run of the schedule was starting.
    Starting,
    /// Its last run still works or waits.
    StillGoing,
    /// The server is shutting down: it starts at the next start.
    ShuttingDown,
    /// `create` refused it.
    Failed(SessionError),
}

/// Holds schedule `id` as starting (`Chat::starting`) until dropped.
struct Claim<'a> {
    chat: &'a Chat,
    id: i64,
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        self.chat.starting_now().remove(&self.id);
    }
}

impl Chat {
    fn starting_now(&self) -> std::sync::MutexGuard<'_, std::collections::HashSet<i64>> {
        self.starting
            .lock()
            .unwrap_or_else(|_| exit_on_poison("the schedules starting"))
    }

    /// The schedules, from startup until the server has shut down: starts each run as it comes
    /// due. It sleeps until the soonest is due, at most `TIMER_CHECK` at a time, and looks again
    /// at once when a schedule is saved (`schedules_changed`). A run that came due while the
    /// server was down starts at the first look, once however many were missed, saying how late
    /// it is.
    pub async fn run_schedules(self: Arc<Self>) {
        let mut closed = self.closed.subscribe();
        loop {
            let wait = self.start_due().await.unwrap_or_else(|err| {
                tracing::error!(error = %err, "couldn't start the schedules' runs");
                TIMER_CHECK
            });
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = self.schedules_changed.notified() => {}
                // The chat holds the sender.
                _ = closed.wait_for(|closed| *closed) => return,
            }
        }
    }

    /// Starts the runs due now and records how each went; how long until the next is due, at
    /// most `TIMER_CHECK`.
    async fn start_due(self: &Arc<Self>) -> rusqlite::Result<Duration> {
        // A due run stays due for the next start; until `closed`, look again only now and then.
        if self.closing() {
            return Ok(TIMER_CHECK);
        }
        {
            let due = self
                .db
                .call(|conn| {
                    let tx = conn.transaction()?;
                    let due = schedules::take_due(&tx)?;
                    tx.commit()?;
                    Ok(due)
                })
                .await?;
            // Each run on its own: the others were taken too, so one's error mustn't drop them.
            for run in due {
                let id = run.id;
                if let Err(err) = self.start_due_run(run).await {
                    tracing::error!(schedule = id, error = %err, "couldn't start a scheduled run");
                }
            }
        }
        let next = self.db.call(|conn| schedules::next_due_in(conn)).await?;
        Ok(next.map_or(TIMER_CHECK, |seconds| {
            Duration::from_secs_f64(seconds.clamp(0.0, TIMER_CHECK.as_secs_f64()))
        }))
    }

    /// Starts due `run` and records how it went.
    async fn start_due_run(self: &Arc<Self>, run: Due) -> rusqlite::Result<()> {
        let (id, due_at, taken) = (run.id, run.due_at.clone(), run.taken_next.clone());
        let (outcome, reason) = match self.start_run(run).await? {
            Ok(_) => (Outcome::Started, None),
            Err(Refused::Starting) => (Outcome::Skipped, Some(STARTING.to_owned())),
            Err(Refused::StillGoing) => (Outcome::Skipped, Some(STILL_GOING.to_owned())),
            Err(Refused::ShuttingDown) => {
                if let Some(taken) = taken {
                    self.db
                        .call(move |conn| schedules::put_back(conn, id, &due_at, &taken))
                        .await?;
                }
                return Ok(());
            }
            Err(Refused::Failed(err)) => (Outcome::Failed, Some(told(err)?)),
        };
        let off = self
            .db
            .call(move |conn| schedules::record(conn, id, outcome, reason.as_deref()))
            .await?;
        if outcome == Outcome::Failed {
            tracing::info!(schedule = id, switched_off = off, "a scheduled run failed");
            // The notifications sweep looks again soon after.
            self.list_changed();
        }
        Ok(())
    }

    /// Starts `run`'s chat, unless another run of its schedule is starting or its last run still
    /// works or waits.
    async fn start_run(
        self: &Arc<Self>,
        run: Due,
    ) -> rusqlite::Result<Result<NewSessionReply, Refused>> {
        if !self.starting_now().insert(run.id) {
            return Ok(Err(Refused::Starting));
        }
        let _claim = Claim {
            chat: self,
            id: run.id,
        };
        let id = run.id;
        let latest: Option<i64> = self
            .db
            .call(move |conn| {
                conn.query_row(
                    "SELECT max(id) FROM chat_sessions WHERE schedule_id = ?1",
                    [id],
                    |row| row.get(0),
                )
            })
            .await?;
        if let Some(latest) = latest
            && self.still_going(latest).await?
        {
            return Ok(Err(Refused::StillGoing));
        }
        if self.closing() {
            return Ok(Err(Refused::ShuttingDown));
        }
        let spec = match run.spec {
            Ok(spec) => spec,
            Err(why) => return Ok(Err(Refused::Failed(SessionError::Invalid(why)))),
        };
        let text = format!(
            "{}\n\n{}",
            schedules::run_line(&run.name, run.due, run.late_minutes),
            spec.text
        );
        let scheduled = Scheduled {
            schedule: run.id,
            budget: run.budget,
            title: schedules::run_title(&run.name, run.due),
        };
        let input = spec.into_new_session(run.team, text);
        Ok(
            match self.create_as(run.user, input, Some(scheduled)).await {
                Ok(reply) => Ok(reply),
                Err(SessionError::ShuttingDown) => Err(Refused::ShuttingDown),
                Err(SessionError::Db(err)) => return Err(err),
                Err(err) => Err(Refused::Failed(err)),
            },
        )
    }

    /// Checks what a schedule of `user`'s would start, as far as can be told before a run: the
    /// provider and model, the reply limit, the team, the model's machine, the key and the
    /// folders' machine. Not whether that machine is online or unlocked, nor storage. The team.
    async fn check_request(
        &self,
        user: UserId,
        team: Option<i64>,
        spec: &Spec,
    ) -> Result<i64, SessionError> {
        let (provider, _) =
            self.provider_and_model(spec.provider.as_deref(), spec.model.clone())?;
        if let Some(tokens) = spec.max_output_tokens {
            sessions::check_max_output_tokens(tokens).map_err(SessionError::Invalid)?;
        }
        let team = self.team(user, team).await?;
        let machine = self
            .model_machine(user, team.id, provider, spec.model_machine_id)
            .await?;
        let route = Route {
            team,
            provider,
            machine,
        };
        self.inference
            .ready(&route)
            .map_err(SessionError::NotConfigured)?;
        if spec.machine_id.is_none() && spec.folders.is_empty() {
            return Ok(team.id);
        }
        self.machine(user, spec.machine_id).await?;
        Ok(team.id)
    }

    /// Checks `fields`, with its team as `team` names it, and its request.
    async fn check_fields(
        &self,
        user: UserId,
        team: Option<i64>,
        mut fields: Fields,
    ) -> Result<Fields, ApiError> {
        fields.name = schedules::check_name(&fields.name).map_err(ApiError::bad_request)?;
        schedules::check(&fields).map_err(ApiError::bad_request)?;
        fields.team = self
            .check_request(user, team, &fields.spec)
            .await
            .map_err(api_error)?;
        Ok(fields)
    }
}

/// What a client is told for `err`.
fn api_error(err: SessionError) -> ApiError {
    match err.status_and_message() {
        Ok((status, message)) => ApiError::new(status, message),
        Err(err) => ApiError::from(err),
    }
}

fn not_found() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "no such schedule")
}

pub(super) fn routes() -> Router<Arc<Chat>> {
    Router::new()
        .route("/schedules", get(list).post(create))
        .route("/schedules/{id}", patch(update).delete(delete))
        .route("/schedules/{id}/run", post(run_now))
}

/// The caller's schedules, oldest first.
async fn list(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
) -> Result<Json<Vec<Schedule>>, ApiError> {
    Ok(Json(
        chat.db
            .call(move |conn| schedules::list(conn, user))
            .await?,
    ))
}

/// 201 with the new schedule. 403 from a limited login: a schedule speaks as the account long
/// after that login ends. 409 at 20 schedules.
async fn create(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
    Extension(caller): Extension<Caller>,
    Json(input): Json<NewSchedule>,
) -> Result<(StatusCode, Json<Schedule>), ApiError> {
    caller.require_full()?;
    let budget = match input.budget {
        Some(budget) => budget,
        None => {
            chat.db
                .call(move |conn| Ok(director::load(conn, user)?.allowance))
                .await?
        }
    };
    let fields = Fields {
        name: input.name,
        team: 0,
        days: input.days,
        minute: input.minute,
        budget,
        enabled: input.enabled,
        spec: input.spec,
    };
    let fields = chat.check_fields(user, input.team_id, fields).await?;
    let saved = chat
        .db
        .call(move |conn| schedules::insert(conn, user, &fields))
        .await?
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::CONFLICT,
                format!(
                    "you have {} schedules, the most; delete one first",
                    schedules::MAX_SCHEDULES
                ),
            )
        })?;
    chat.schedules_changed.notify_one();
    Ok((StatusCode::CREATED, Json(saved)))
}

/// Changes what the request names. A limited login may only switch a schedule off.
async fn update(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    Json(input): Json<ScheduleUpdate>,
) -> Result<Json<Schedule>, ApiError> {
    let saved = match input.only_switches_off() {
        true => {
            let found = chat
                .db
                .call(move |conn| {
                    Ok(schedules::switch_off(conn, user, id)?
                        .then(|| schedules::get(conn, user, id))
                        .transpose()?
                        .flatten())
                })
                .await?;
            found.ok_or_else(not_found)?
        }
        false => {
            caller.require_full()?;
            let old = chat
                .db
                .call(move |conn| schedules::get(conn, user, id))
                .await?
                .ok_or_else(not_found)?;
            let fields = Fields {
                name: input.name.unwrap_or(old.name),
                team: old.team_id,
                days: input.days.unwrap_or(old.days),
                minute: input.minute.unwrap_or(old.minute),
                budget: input.budget.unwrap_or(old.budget),
                enabled: input.enabled.unwrap_or(old.enabled),
                spec: input.spec.unwrap_or(old.spec),
            };
            let team = Some(input.team_id.unwrap_or(old.team_id));
            let fields = chat.check_fields(user, team, fields).await?;
            chat.db
                .call(move |conn| schedules::update(conn, user, id, &fields))
                .await?
                .ok_or_else(not_found)?
        }
    };
    chat.schedules_changed.notify_one();
    Ok(Json(saved))
}

/// 204; its runs' chats stay.
async fn delete(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    match chat
        .db
        .call(move |conn| schedules::delete(conn, user, id))
        .await?
    {
        true => Ok(StatusCode::NO_CONTENT),
        false => Err(not_found()),
    }
}

/// Run now: 202 with the run's chat, started as a due run would be, whether the schedule is on or
/// off, and without moving its next run. 409 while its last run still works or waits.
async fn run_now(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
    Path(id): Path<i64>,
) -> Result<(StatusCode, Json<NewSessionReply>), ApiError> {
    let run = chat
        .db
        .call(move |conn| schedules::due_now(conn, user, id))
        .await?
        .ok_or_else(not_found)?;
    let reply = match chat.start_run(run).await? {
        Ok(reply) => reply,
        Err(Refused::Starting | Refused::StillGoing) => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "its last run is still going; stop it or wait",
            ));
        }
        Err(Refused::ShuttingDown) => return Err(api_error(SessionError::ShuttingDown)),
        Err(Refused::Failed(err)) => return Err(api_error(err)),
    };
    chat.db
        .call(move |conn| schedules::record(conn, id, Outcome::Started, None))
        .await?;
    Ok((StatusCode::ACCEPTED, Json(reply)))
}

#[cfg(test)]
mod tests {
    use axum::http::Method;
    use rusqlite::params;
    use serde_json::{Value, json};

    use super::*;
    use crate::auth::LoginRef;
    use crate::chat::test_support::{
        Harness, app_as, call, harness, read_prices_from_the_fake, text_reply, texts,
        vendor_model_prices,
    };

    /// The chat routes for the harness's user, from a full login or a limited one.
    fn app(h: &Harness, limited: bool) -> Router {
        let login = LoginRef {
            id: 1,
            user_id: h.user.0,
            limited,
        };
        app_as(h, h.user).layer(Extension(Caller(Some(login))))
    }

    fn wiki_lint() -> Value {
        json!({
            "name": " Wiki lint ", "days": 127, "minute": 120, "budget": 1_000_000_000,
            "spec": {"text": "Lint the team wiki."}
        })
    }

    async fn saved(h: &Harness) -> Vec<Schedule> {
        let user = h.user;
        h.db.call(move |conn| schedules::list(conn, user))
            .await
            .unwrap()
    }

    /// Makes schedule `id` due `minutes` ago.
    async fn due_ago(h: &Harness, id: i64, minutes: i64) {
        h.db.call(move |conn| {
            conn.execute(
                "UPDATE schedules SET enabled = 1,
                     next_run_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-' || ?2 || ' minutes')
                 WHERE id = ?1",
                params![id, minutes],
            )
        })
        .await
        .unwrap();
    }

    /// Gives chat `id` a timer, so it still waits.
    async fn set_timer(h: &Harness, id: i64) {
        h.db.call(move |conn| crate::timers::set(conn, id, 60, "later", None))
            .await
            .unwrap();
    }

    async fn first_message(h: &Harness, id: i64) -> String {
        texts(&h.transcript_of(id).await).remove(0)
    }

    #[tokio::test]
    async fn schedules_are_saved_changed_and_deleted_and_a_limited_login_only_switches_one_off() {
        let h = harness(vec![]).await;
        let (full, limited) = (app(&h, false), app(&h, true));
        let (status, _) = call(&limited, Method::POST, "/schedules", Some(wiki_lint())).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, schedule) = call(&full, Method::POST, "/schedules", Some(wiki_lint())).await;
        assert_eq!(status, StatusCode::CREATED, "{schedule}");
        assert_eq!(schedule["name"], "Wiki lint");
        assert_eq!(schedule["budget"], 1_000_000_000);
        assert!(
            schedule["next_run_at"]
                .as_str()
                .unwrap()
                .ends_with("T02:00:00.000Z")
        );
        let id = schedule["id"].as_i64().unwrap();

        // Each check that needs no machine online.
        for (change, says) in [
            (json!({"days": 0}), "days"),
            (json!({"name": ""}), "name"),
            (json!({"spec": {"text": " "}}), "blank"),
            (json!({"spec": {"text": "go", "provider": "nope"}}), "nope"),
            (
                json!({"spec": {"text": "go", "max_output_tokens": 0}}),
                "max_output_tokens",
            ),
            (json!({"team_id": 999}), "team"),
            (
                json!({"spec": {"text": "go", "machine_id": 999}}),
                "machine",
            ),
        ] {
            let mut body = wiki_lint();
            for (key, value) in change.as_object().unwrap() {
                body[key] = value.clone();
            }
            let (status, error) = call(&full, Method::POST, "/schedules", Some(body)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{change}: {error}");
            assert!(error["error"].as_str().unwrap().contains(says), "{error}");
        }
        // Without a budget it takes the account's allowance.
        let mut body = wiki_lint();
        body.as_object_mut().unwrap().remove("budget");
        let (_, other) = call(&full, Method::POST, "/schedules", Some(body)).await;
        assert_eq!(other["budget"], 5_000_000_000_i64);

        let uri = format!("/schedules/{id}");
        let (status, _) = call(&limited, Method::PATCH, &uri, Some(json!({"minute": 60}))).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let off = json!({"enabled": false});
        let (status, changed) = call(&limited, Method::PATCH, &uri, Some(off)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            (&changed["enabled"], &changed["next_run_at"]),
            (&json!(false), &Value::Null)
        );
        let on = json!({"enabled": true, "minute": 180});
        let (_, changed) = call(&full, Method::PATCH, &uri, Some(on)).await;
        assert!(
            changed["next_run_at"]
                .as_str()
                .unwrap()
                .ends_with("T03:00:00.000Z")
        );
        assert_eq!(changed["spec"]["text"], "Lint the team wiki.", "kept");

        let (status, listed) = call(&full, Method::GET, "/schedules", None).await;
        assert_eq!(
            (status, listed.as_array().unwrap().len()),
            (StatusCode::OK, 2)
        );
        let (status, _) = call(&limited, Method::DELETE, &uri, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = call(&full, Method::DELETE, &uri, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = call(&full, Method::POST, &format!("{uri}/run"), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn run_now_starts_a_chat_with_the_schedules_message_budget_and_title_once_at_a_time() {
        let mut h = harness(vec![
            vendor_model_prices(),
            text_reply("Linted."),
            text_reply("Linted again."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        let full = app(&h, false);
        let (_, schedule) = call(&full, Method::POST, "/schedules", Some(wiki_lint())).await;
        let id = schedule["id"].as_i64().unwrap();
        let run = format!("/schedules/{id}/run");
        let (status, reply) = call(&full, Method::POST, &run, None).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{reply}");
        let session = &reply["session"];
        let chat = session["id"].as_i64().unwrap();
        assert_eq!(session["schedule_id"], id);
        assert_eq!(session["budget"], 1_000_000_000);
        assert!(
            session["title"]
                .as_str()
                .unwrap()
                .starts_with("Wiki lint, ")
        );
        h.chat.wait_for_turn(chat).await;
        let said = texts(&h.transcript_of(chat).await);
        assert_eq!(said[1], "Linted.");
        let first = first_message(&h, chat).await;
        assert!(first.starts_with("Scheduled run: Wiki lint, "), "{first}");
        assert!(first.ends_with(" UTC.\n\nLint the team wiki."), "{first}");
        let schedule = &saved(&h).await[0];
        assert_eq!(schedule.last_session_id, Some(chat));
        assert_eq!(schedule.last_outcome, Some(Outcome::Started));

        // While that run still waits (a timer), another is refused.
        set_timer(&h, chat).await;
        let (status, error) = call(&full, Method::POST, &run, None).await;
        assert_eq!(status, StatusCode::CONFLICT, "{error}");
        h.db.call(move |conn| crate::timers::cancel(conn, chat))
            .await
            .unwrap();
        let (status, reply) = call(&full, Method::POST, &run, None).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        h.chat
            .wait_for_turn(reply["session"]["id"].as_i64().unwrap())
            .await;
    }

    #[tokio::test]
    async fn a_due_run_starts_once_late_is_skipped_while_the_last_goes_and_three_failures_stop_it()
    {
        let mut h = harness(vec![vendor_model_prices(), text_reply("Linted.")]).await;
        read_prices_from_the_fake(&mut h);
        let full = app(&h, false);
        let (_, schedule) = call(&full, Method::POST, "/schedules", Some(wiki_lint())).await;
        let id = schedule["id"].as_i64().unwrap();

        // Missed for 95 minutes: one run, which says how late it is.
        due_ago(&h, id, 95).await;
        let wait = h.chat.start_due().await.unwrap();
        assert!(wait <= TIMER_CHECK);
        let schedule = saved(&h).await.remove(0);
        let chat = schedule.last_session_id.expect("a run started");
        h.chat.wait_for_turn(chat).await;
        let first = first_message(&h, chat).await;
        assert!(first.contains(", 95 min late."), "{first}");
        assert!(schedule.next_run_at.unwrap() > schedule.last_run_at.unwrap());
        h.chat.start_due().await.unwrap();
        assert_eq!(saved(&h).await[0].last_session_id, Some(chat), "once");

        // Due again while that run waits: skipped.
        set_timer(&h, chat).await;
        due_ago(&h, id, 0).await;
        h.chat.start_due().await.unwrap();
        let schedule = saved(&h).await.remove(0);
        assert_eq!(schedule.last_outcome, Some(Outcome::Skipped));
        assert_eq!(schedule.last_reason.as_deref(), Some(STILL_GOING));
        assert_eq!(schedule.last_session_id, Some(chat));

        // A request that no longer starts (its provider is gone): failed, three times, then off.
        h.db.call(move |conn| {
            conn.execute(
                "UPDATE schedules SET spec = json_set(spec, '$.provider', 'gone') WHERE id = ?1",
                [id],
            )
        })
        .await
        .unwrap();
        h.db.call(move |conn| crate::timers::cancel(conn, chat))
            .await
            .unwrap();
        for round in 1..=3 {
            due_ago(&h, id, 0).await;
            h.chat.start_due().await.unwrap();
            let schedule = saved(&h).await.remove(0);
            assert_eq!(schedule.last_outcome, Some(Outcome::Failed));
            assert!(schedule.last_reason.unwrap().contains("gone"));
            assert_eq!(schedule.enabled, round < 3, "round {round}");
        }
        let user = h.user;
        let failures =
            h.db.call(move |conn| schedules::untold_failures(conn, user))
                .await
                .unwrap();
        assert!(failures[0].switched_off);
    }

    /// Stop leaves an ask unanswered and hires' reports queued; the run is over all the same.
    #[tokio::test]
    async fn a_run_that_waits_on_an_ask_blocks_the_next_until_its_stopped() {
        let mut h = harness(vec![
            vendor_model_prices(),
            text_reply("Asked."),
            text_reply("Next."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        let full = app(&h, false);
        let (_, schedule) = call(&full, Method::POST, "/schedules", Some(wiki_lint())).await;
        let run = format!("/schedules/{}/run", schedule["id"]);
        let (_, reply) = call(&full, Method::POST, &run, None).await;
        let chat = reply["session"]["id"].as_i64().unwrap();
        h.chat.wait_for_turn(chat).await;
        h.db.call(move |conn| {
            conn.execute(
                "UPDATE chat_sessions SET awaiting_call_id = 'call' WHERE id = ?1",
                [chat],
            )?;
            crate::chat_store::queue_from(conn, chat, chat, "a hire's report")
        })
        .await
        .unwrap();
        let (status, _) = call(&full, Method::POST, &run, None).await;
        assert_eq!(status, StatusCode::CONFLICT, "the ask waits");
        let stop = format!("/sessions/{chat}/stop");
        let (status, _) = call(&full, Method::POST, &stop, Some(json!({}))).await;
        assert!(status.is_success(), "{status}");
        let (status, reply) = call(&full, Method::POST, &run, None).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{reply}");
        h.chat
            .wait_for_turn(reply["session"]["id"].as_i64().unwrap())
            .await;
    }

    #[tokio::test]
    async fn a_shutting_down_server_starts_no_run_and_keeps_it_due() {
        let h = harness(vec![]).await;
        let full = app(&h, false);
        let (_, schedule) = call(&full, Method::POST, "/schedules", Some(wiki_lint())).await;
        let id = schedule["id"].as_i64().unwrap();
        due_ago(&h, id, 1).await;
        h.chat.shutdown().await;
        h.chat.start_due().await.unwrap();
        let schedule = saved(&h).await.remove(0);
        assert_eq!(
            (schedule.last_run_at, schedule.last_session_id),
            (None, None)
        );
        let (status, _) = call(&full, Method::POST, &format!("/schedules/{id}/run"), None).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        let due = h.db.call(|conn| schedules::take_due(conn)).await.unwrap();
        assert_eq!(due.len(), 1, "still due, for the next start");
    }
}
