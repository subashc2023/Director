//! Background commands in a chat (`plans/wake-timers.md`): `shell_start` and `shell_stop`,
//! Stop's cancels, and the wakes their ends bring (`run_woken`). A child of `chat`, so it shares
//! the turn engine's private state; the rows and reports are in `crate::jobs`.

use director_machine::jobs::StartCall;

use super::*;
use crate::jobs;
use crate::relay::RelayError;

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
            // Its folder is protected, or an older machine didn't tell a policy ask apart.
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

    /// Stops job `job` of `user`'s session `id`, the Stop beside it above the composer: asks its
    /// machine to stop it, and its end then comes as a message, as any job's does. `NoSuchJob`
    /// when it isn't running there, and `Machine` when its machine can't be asked.
    pub async fn stop_job_for(&self, user: UserId, id: i64, job: i64) -> Result<(), SessionError> {
        self.owned(user, id).await?;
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
    pub(super) fn cancel_jobs(&self, jobs: Vec<(i64, Option<i64>)>) {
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
