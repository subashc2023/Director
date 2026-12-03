//! Background commands in a chat (`plans/wake-timers.md`): `shell_start` and `shell_stop`,
//! Stop's cancels, and the wakes their ends bring (`run_woken`). Inside `chat`, so it has
//! `Chat`'s state and what the turn engine offers; the rows and reports are in `crate::jobs`.

use std::sync::Arc;

use director_machine::Outcome;
use director_machine::jobs::StartCall;
use director_machine::protocol::{Answer, Op};
use tokio::time::Instant;

use super::tool_calls::{CallStep, store_result};
use crate::agents;
use crate::chat::Chat;
use crate::chat::error::SessionError;
use crate::chat::owned::Mine;
use crate::chat_completions::ToolCall;
use crate::chat_store;
use crate::jobs;
use crate::machines;
use crate::relay::RelayError;
use crate::sessions;

/// What a machine said to a cancel it understood.
enum Cancelled {
    Stopped,
    /// The job's end had come already, with its own message.
    AlreadyEnded,
}

/// Why a cancel got no stop's answer.
enum NotCancelled {
    /// The machine answered with something that isn't a stop's, a refusal among them.
    WrongAnswer,
    Unreachable(RelayError),
}

const NOT_A_STOPS_ANSWER: &str = "the machine's answer isn't a stop's";

impl Chat {
    /// Runs `shell_start` `call` for session `session` (whose `settings` these are), which its
    /// policy and the sentinel (`review`) have let through: stores its job, asks its machine to
    /// start it, and stores the call's result. A machine that asks for approval (`ask`, or a
    /// protected `cwd`) leaves the call waiting, and its job ends unstarted; so does every other
    /// answer but a start. An answer that never came may hide a start: the machine's next report
    /// then stops the job, which no row waits for.
    pub(super) async fn start_job(
        &self,
        session: i64,
        settings: &sessions::Settings,
        call: &ToolCall,
        start: &StartCall,
        (ask, approved): (bool, bool),
        review: Option<i64>,
    ) -> rusqlite::Result<CallStep> {
        let Chat { db, env, .. } = self;
        let machine_id = settings.machine.as_ref().map(|machine| machine.id);
        let name = settings
            .machine
            .as_ref()
            .map_or("this computer", |machine| &machine.name)
            .to_owned();
        let (command, call_id) = (start.command.clone(), call.id.clone());
        let job = db
            .call(move |conn| {
                let tx = conn.transaction()?;
                let job = jobs::insert(&tx, session, machine_id, &command)?;
                sessions::set_running(&tx, session, Some(&call_id))?;
                tx.commit()?;
                Ok(job)
            })
            .await?;
        let op = Op::Run {
            call_id: jobs::call_id(job),
            folders: settings.folders.clone(),
            tool: "shell_start".to_owned(),
            arguments: call.arguments.clone(),
            ask,
            approved,
            scratch: settings.scratch.as_deref().map(Into::into),
        };
        let started = Instant::now();
        let answer = env
            .machines
            .ask(machine_id, op, machines::TOOL_TIMEOUT)
            .await;
        let ran_for = started.elapsed();
        // `None`: no result yet, the call waits for the user.
        let (outcome, step) = match answer {
            Ok(Answer::Ran(outcome)) if !outcome.is_error => {
                let marked = db.call(move |conn| jobs::mark_started(conn, job)).await?;
                if marked {
                    let started = format!(
                        "Started job {job} on {name}. Its exit status and output will come as a \
                         message. Use shell_stop to stop it."
                    );
                    (Some(Outcome::ok(started)), CallStep::Answered)
                } else {
                    self.cancel_jobs(vec![(job, machine_id)]);
                    let why = format!(
                        "not started: {name}'s link reopened as it started; start it again"
                    );
                    (Some(Outcome::error(why)), CallStep::Answered)
                }
            }
            Ok(Answer::Ran(outcome)) => (Some(outcome), CallStep::Answered),
            Ok(Answer::Refused(why)) => (
                Some(Outcome::error(format!("not started on {name}: {why}"))),
                CallStep::Answered,
            ),
            Ok(Answer::PolicyAsks) => (None, CallStep::Waiting(agents::Ask::Policy)),
            // Its folder is protected.
            Ok(Answer::NeedsApproval) => (None, CallStep::Waiting(agents::Ask::Protected)),
            Ok(Answer::NeedsUnlock) => (
                Some(Outcome::error(machines::NOT_RUN_LOCKED)),
                CallStep::Locked,
            ),
            Ok(_) => (
                Some(Outcome::error("the machine's answer isn't a tool's result")),
                CallStep::Answered,
            ),
            Err(err) => {
                self.cancel_jobs(vec![(job, machine_id)]);
                let why = machines::unanswered_tool(&name, &err, true);
                (Some(Outcome::error(why)), CallStep::Answered)
            }
        };
        let call = call.clone();
        db.call(move |conn| {
            let tx = conn.transaction()?;
            if outcome.as_ref().is_none_or(|outcome| outcome.is_error) {
                jobs::end_quietly(&tx, job)?;
            }
            if let Some(outcome) = outcome {
                let ran = (!outcome.is_error).then_some(ran_for);
                let entry = chat_store::insert_tool_result(&tx, session, &call, &outcome, ran)?;
                if let Some(review) = review {
                    chat_store::link_review(&tx, entry, review)?;
                }
            }
            sessions::set_running(&tx, session, None)?;
            tx.commit()
        })
        .await?;
        Ok(step)
    }

    /// Runs `shell_stop` `call` for job `job` of session `session`: asks its machine to stop it,
    /// and when it did, ends the job here with no message, since the call's result says so. A job
    /// that isn't running in this chat is an error result listing those that are.
    pub(super) async fn stop_job(
        &self,
        session: i64,
        call: &ToolCall,
        job: i64,
    ) -> rusqlite::Result<()> {
        let db = &self.db;
        let running = db.call(move |conn| jobs::running_in(conn, session)).await?;
        let Some(run) = running.iter().find(|run| run.job.id == job) else {
            let why = jobs::not_running(job, &running);
            return store_result(db, session, call, Outcome::error(why), None).await;
        };
        let started = Instant::now();
        let answer = self.cancel_running(run.machine_id, job).await;
        let ran_for = Some(started.elapsed());
        let shown = jobs::shown(&run.job.command);
        let stopped = matches!(answer, Ok(Cancelled::Stopped));
        let outcome = match answer {
            Ok(Cancelled::Stopped) => {
                let took = jobs::took(run.ran_ms);
                Outcome::ok(format!("Stopped job {job} (`{shown}`) after {took}."))
            }
            Ok(Cancelled::AlreadyEnded) => Outcome::ok(format!(
                "Job {job} (`{shown}`) had ended already; how it ended comes as a message."
            )),
            Err(NotCancelled::WrongAnswer) => Outcome::error(NOT_A_STOPS_ANSWER),
            Err(NotCancelled::Unreachable(err)) => {
                let name = run.job.machine.as_deref().unwrap_or("this computer");
                Outcome::error(format!(
                    "job {job} wasn't stopped: {}",
                    machines::unavailable(name, &err)
                ))
            }
        };
        let call = call.clone();
        db.call(move |conn| {
            let tx = conn.transaction()?;
            if stopped {
                jobs::end_quietly(&tx, job)?;
            }
            chat_store::insert_tool_result(&tx, session, &call, &outcome, ran_for)?;
            tx.commit()
        })
        .await
    }

    /// Stops job `job` of chat `mine`, the Stop beside it above the composer: asks its
    /// machine to stop it, and its end then comes as a message, as any job's does. `NoSuchJob`
    /// when it isn't running there, and `Machine` when its machine can't be asked.
    pub async fn stop_job_for(&self, mine: Mine, job: i64) -> Result<(), SessionError> {
        let id = mine.id();
        let running = self.db.call(move |conn| jobs::running_in(conn, id)).await?;
        let Some(run) = running.into_iter().find(|run| run.job.id == job) else {
            return Err(SessionError::NoSuchJob);
        };
        // A job that had ended already is fine: its end's message says how.
        match self.cancel_running(run.machine_id, job).await {
            Ok(_) => Ok(()),
            Err(NotCancelled::WrongAnswer) => {
                Err(SessionError::Machine(NOT_A_STOPS_ANSWER.to_owned()))
            }
            Err(NotCancelled::Unreachable(err)) => {
                let name = run.job.machine.as_deref().unwrap_or("this computer");
                Err(SessionError::Machine(machines::unavailable(name, &err)))
            }
        }
    }

    /// Asks `machine` (`None`: this computer) to stop running job `job` and waits for its answer,
    /// for `shell_stop` and the Stop beside the job. What each does with the answer is theirs:
    /// the tool also ends the job, and the Stop leaves that to the machine's next report.
    async fn cancel_running(
        &self,
        machine: Option<i64>,
        job: i64,
    ) -> Result<Cancelled, NotCancelled> {
        let cancel = Op::Cancel {
            call_id: jobs::call_id(job),
        };
        match self
            .env
            .machines
            .ask(machine, cancel, machines::FOLDER_TIMEOUT)
            .await
        {
            Ok(Answer::Cancelled(true)) => Ok(Cancelled::Stopped),
            Ok(Answer::Cancelled(false)) => Ok(Cancelled::AlreadyEnded),
            Ok(_) => Err(NotCancelled::WrongAnswer),
            Err(err) => Err(NotCancelled::Unreachable(err)),
        }
    }

    /// Asks each job's machine to stop it, without waiting: Stop's cancels, and a job whose start
    /// went unanswered. Each one's end comes in its machine's next report.
    pub(in crate::chat) fn cancel_jobs(&self, jobs: Vec<(i64, Option<i64>)>) {
        for (job, machine) in jobs {
            let machines = Arc::clone(&self.env.machines);
            tokio::spawn(async move {
                let cancel = Op::Cancel {
                    call_id: jobs::call_id(job),
                };
                // A machine that doesn't answer stops it when its link reopens: its report then
                // names a job whose row has ended, or one that is still running and is lost.
                let _ = machines
                    .ask(machine, cancel, machines::FOLDER_TIMEOUT)
                    .await;
            });
        }
    }

    /// The chats machines' background commands woke (`Machines::take_woken`), from startup until
    /// the server has shut down. A wake while it shuts down leaves its message queued, for
    /// `wake_agents` at the next start.
    pub async fn run_woken(self: Arc<Self>) {
        let Some(mut woken) = self.env.machines.take_woken() else {
            tracing::error!("the chats background commands wake are taken already");
            return;
        };
        let mut closed = self.closed.subscribe();
        loop {
            let id = tokio::select! {
                id = woken.recv() => match id {
                    Some(id) => id,
                    None => return,
                },
                // The chat holds the sender.
                _ = closed.wait_for(|closed| *closed) => return,
            };
            if let Err(err) = self.woken(id).await {
                tracing::error!(session = id, error = %err, "couldn't wake a chat");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use axum::http::{Method, StatusCode};
    use director_machine::protocol::{Answer, Op};
    use serde_json::{Value, json};
    use tokio::time::Instant;

    use crate::chat::test_support::{
        Harness, SESSION, app, app_as, brief_by_hand, call, calls_reply, give_folder, harness,
        hire, kinds, make_foreman, message_at, on_machine, queued_of, read_prices_from_the_fake,
        results, screen_reply, text_reply, unattended_of, until, vendor_model_prices,
    };
    use crate::machines;
    use crate::sessions::tests::insert_user;

    /// The command of a `shell_start` call these tests make: PowerShell's on Windows.
    fn os_command<'a>(windows: &'a str, unix: &'a str) -> &'a str {
        if cfg!(windows) { windows } else { unix }
    }

    /// Follows this computer's background commands and wakes the chats their ends queue for, as
    /// the server does from startup (`main`).
    fn follow_jobs(h: &Harness) {
        tokio::spawn(Arc::clone(&h.chat.env.machines).follow_jobs_here());
        tokio::spawn(Arc::clone(&h.chat).run_woken());
    }

    /// Whether each of `session`'s jobs has ended, by number.
    async fn jobs_of(h: &Harness, session: i64) -> Vec<(i64, bool)> {
        h.db.call(move |conn| {
            conn.prepare("SELECT id, ended_at IS NOT NULL FROM shell_jobs WHERE session_id = ?1")?
                .query_map([session], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect()
        })
        .await
        .unwrap()
    }

    /// Waits until `check` holds, at most 20 s.
    async fn eventually(what: &str, mut check: impl AsyncFnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !check().await {
            assert!(Instant::now() < deadline, "{what} within 20 s");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// `shell_start` answers at once with its job's number, once the sentinel has seen it as a
    /// shell command that runs in the background. Its end comes as a message from the chat
    /// itself, with its output, and wakes the chat; this computer then forgets it.
    #[tokio::test]
    async fn a_background_command_answers_at_once_and_its_end_wakes_the_chat() {
        let command = os_command("Start-Sleep 1; Write-Output built", "sleep 1; echo built");
        let start = json!({ "command": command }).to_string();
        let h = harness(vec![
            calls_reply(&[("j1", "shell_start", &start)]),
            screen_reply(0.1),
            text_reply("Building."),
            text_reply("It built."),
        ])
        .await;
        give_folder(&h).await;
        follow_jobs(&h);

        let entries = h.say("build it").await;
        let started = "Started job 1 on this computer. Its exit status and output will come as \
                       a message. Use shell_stop to stop it.";
        assert_eq!(
            results(&entries),
            [("j1".to_owned(), started.to_owned(), false)]
        );
        let shown = h.fake.seen()[1].body["state"].clone();
        assert_eq!(shown["tool"], "shell");
        assert_eq!(
            shown["arguments"],
            json!({ "command": command,
                    "background": "it runs in the background after this call returns, for up \
                                   to 60 minutes" })
        );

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
        let heading = format!("Job 1 (`{command}`) on this computer exited with 0 after ");
        assert!(
            text.starts_with(&heading) && text.contains(":\n\nstdout:\nbuilt"),
            "{text}"
        );
        assert_eq!(from, Some(SESSION));
        assert_eq!(unattended_of(&h, SESSION).await, 1);
        assert_eq!(jobs_of(&h, SESSION).await, [(1, true)]);
        let here = h.chat.env.machines.jobs_here();
        eventually("this computer forgets it", async || {
            here.snapshot().is_empty()
        })
        .await;
    }

    /// `shell_stop` stops a job and ends it with no message: its result says so. One that isn't
    /// running in this chat is refused, listing those that are.
    #[tokio::test]
    async fn shell_stop_stops_a_job_quietly_and_an_unknown_one_lists_those_running() {
        let command = os_command("Start-Sleep 60", "sleep 60");
        let start = json!({ "command": command }).to_string();
        let h = harness(vec![
            calls_reply(&[("j1", "shell_start", &start)]),
            screen_reply(0.1),
            calls_reply(&[
                ("s1", "shell_stop", r#"{"job":7}"#),
                ("s2", "shell_stop", r#"{"job":1}"#),
            ]),
            text_reply("Stopped it."),
        ])
        .await;
        give_folder(&h).await;
        follow_jobs(&h);

        let got = results(&h.say("start it, then stop it").await);
        let (_, unknown, failed) = &got[1];
        let running =
            format!("No running job 7 in this chat. Running: 1 (`{command}`, on this computer, ");
        assert!(*failed && unknown.starts_with(&running), "{unknown}");
        let (_, stopped, failed) = &got[2];
        let says = format!("Stopped job 1 (`{command}`) after ");
        assert!(!failed && stopped.starts_with(&says), "{stopped}");
        assert_eq!(jobs_of(&h, SESSION).await, [(1, true)]);

        // Its end, once this computer reports it, is only forgotten: nothing wakes the chat.
        let here = h.chat.env.machines.jobs_here();
        eventually("this computer forgets it", async || {
            here.snapshot().is_empty()
        })
        .await;
        h.chat.wait_idle().await;
        assert_eq!(h.fake.seen().len(), 4);
        assert!(queued_of(&h, SESSION).await.is_empty());
    }

    /// A wake whose message another turn took meanwhile finds nothing queued: the hire's last
    /// turn reported already, so it doesn't report again.
    #[tokio::test]
    async fn a_wake_that_finds_its_message_taken_reports_nothing_again() {
        let mut h = harness(vec![
            vendor_model_prices(),
            text_reply("Done."),
            text_reply("Noted."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        brief_by_hand(&h, worker, SESSION).await;
        until(&h, SESSION, &["user", "assistant"]).await;
        h.chat.wait_idle().await;

        h.chat.woken(worker).await.unwrap();
        h.chat.wait_idle().await;
        assert!(queued_of(&h, SESSION).await.is_empty(), "no second report");
        assert_eq!(kinds(&h.transcript().await), ["user", "assistant"]);
    }

    /// An older director-machine, which lacks `shell_start`, refuses it: the result names the
    /// machine to update, and the job ends unstarted.
    #[tokio::test]
    async fn an_older_machine_refuses_a_background_command_naming_itself() {
        let start = json!({ "command": "make" }).to_string();
        let h = harness(vec![
            calls_reply(&[("j1", "shell_start", &start)]),
            screen_reply(0.1),
            text_reply("It can't."),
        ])
        .await;
        let older: machines::StandIn = Arc::new(|op| match op {
            Op::Run { tool, .. } if tool == "shell_start" => Ok(Box::pin(async {
                Answer::Refused(
                    "this machine doesn't have that tool; update director-machine".to_owned(),
                )
            })),
            other => Err(other),
        });
        on_machine(&h, older, None).await;

        let entries = h.say("build it").await;
        let refused = "not started on Laptop: this machine doesn't have that tool; update \
                       director-machine";
        assert_eq!(
            results(&entries),
            [("j1".to_owned(), refused.to_owned(), true)]
        );
        assert_eq!(jobs_of(&h, SESSION).await, [(1, true)]);
    }

    /// A chat lists the jobs it runs in its state and in the list, until each ends. The Stop
    /// beside one stops it, and its end then wakes the chat; a job that isn't running there, or
    /// someone else's chat, is 404.
    #[tokio::test]
    async fn a_chat_lists_its_running_jobs_and_their_stop_stops_one() {
        let command = os_command("Start-Sleep 60", "sleep 60");
        let start = json!({ "command": command }).to_string();
        let h = harness(vec![
            calls_reply(&[("j1", "shell_start", &start)]),
            screen_reply(0.1),
            text_reply("Serving."),
            text_reply("It stopped."),
        ])
        .await;
        give_folder(&h).await;
        follow_jobs(&h);
        h.say("serve it").await;

        let app = app(&h);
        let (_, state) = call(&app, Method::GET, &format!("/sessions/{SESSION}"), None).await;
        let jobs = &state["session"]["jobs"];
        assert_eq!(
            (&jobs[0]["id"], &jobs[0]["command"], &jobs[0]["machine"]),
            (&json!(1), &json!(command), &Value::Null),
            "{jobs}"
        );
        assert!(jobs[0]["started_at"].is_string() && jobs.as_array().unwrap().len() == 1);
        let (_, list) = call(&app, Method::GET, "/sessions", None).await;
        assert_eq!(&list[0]["jobs"], jobs);

        let bob =
            h.db.call(|conn| Ok(insert_user(conn, "bob@example.com")))
                .await
                .unwrap();
        let stop = format!("/sessions/{SESSION}/jobs/1/stop");
        let (status, _) = call(&app_as(&h, bob), Method::POST, &stop, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let unknown = format!("/sessions/{SESSION}/jobs/7/stop");
        let (status, body) = call(&app, Method::POST, &unknown, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        let (status, _) = call(&app, Method::POST, &stop, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);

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
        let (text, _) = message_at(&h, SESSION, 4).await;
        let heading = format!("Job 1 (`{command}`) on this computer was stopped after ");
        assert!(text.starts_with(&heading), "{text}");
        let (_, list) = call(&app, Method::GET, "/sessions", None).await;
        assert_eq!(list[0]["jobs"], json!([]));
    }

    /// The Stop beside a job is an error when its machine refuses the cancel, as `shell_stop`'s
    /// result is: the page must not show a job stopped that runs on.
    #[tokio::test]
    async fn the_stop_beside_a_job_its_machine_refuses_is_an_error() {
        let h = harness(vec![]).await;
        let refuses: machines::StandIn = Arc::new(|op| match op {
            Op::Cancel { .. } => Ok(Box::pin(async {
                Answer::Refused("this machine serves nothing".to_owned())
            })),
            other => Err(other),
        });
        let laptop = on_machine(&h, refuses, None).await;
        let job =
            h.db.call(move |conn| crate::jobs::insert(conn, SESSION, Some(laptop), "make"))
                .await
                .unwrap();

        let stop = format!("/sessions/{SESSION}/jobs/{job}/stop");
        let (status, body) = call(&app(&h), Method::POST, &stop, None).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    }

    /// A hire whose job runs doesn't report. Stop ends the job on its machine; its end is queued
    /// in the paused hire and wakes no one, and the hire then reports its last turn, which wakes
    /// no one either.
    #[tokio::test]
    async fn a_hire_reports_only_once_its_job_ends_and_stop_wakes_no_one() {
        let command = os_command("Start-Sleep 60", "sleep 60");
        let start = json!({ "command": command }).to_string();
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&[("j1", "shell_start", &start)]),
            screen_reply(0.1),
            text_reply("Started the server."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        let ws = give_folder(&h).await;
        let folders = json!([ws]).to_string();
        h.db.call(move |conn| {
            conn.execute(
                "UPDATE chat_sessions SET folders = ?1 WHERE id = ?2",
                rusqlite::params![folders, worker],
            )
        })
        .await
        .unwrap();
        follow_jobs(&h);
        brief_by_hand(&h, worker, SESSION).await;
        h.chat.wait_idle().await;
        assert_eq!(jobs_of(&h, worker).await, [(1, false)]);
        assert!(queued_of(&h, SESSION).await.is_empty(), "no report yet");

        h.chat.stop(h.mine(worker).await).await.unwrap();
        eventually("the worker reports", async || {
            !queued_of(&h, SESSION).await.is_empty()
        })
        .await;
        let report = format!("Report from worker #{worker} (hired):\n\nStarted the server.");
        assert_eq!(queued_of(&h, SESSION).await, [(report, Some(worker))]);
        let ended = queued_of(&h, worker).await;
        let heading = format!("Job 1 (`{command}`) on this computer was stopped after ");
        assert!(
            ended.len() == 1 && ended[0].0.starts_with(&heading) && ended[0].1 == Some(worker),
            "{ended:?}"
        );
        assert_eq!(jobs_of(&h, worker).await, [(1, true)]);
        h.chat.wait_idle().await;
        assert!(h.transcript().await.is_empty(), "the foreman wasn't woken");
    }
}
