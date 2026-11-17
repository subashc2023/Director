//! Background commands on the server's side (`plans/wake-timers.md`): which chat started which job
//! on which machine (`shell_jobs`), and how a machine's report of its jobs (`FromMachine::Jobs`,
//! or this computer's own `Jobs`) becomes messages that wake those chats.
//!
//! A job's end is delivered at least once and taken once: the machine repeats it in every report
//! until it is told to forget it (`Op::Forget`), and `reconcile` ends the row, queues the message
//! and asks to forget it in one transaction, so a repeat finds the row ended and only asks again.
//! A job's message is from its chat itself (`chat_store::queue_from`), as a timer's is, so it is
//! never the user's word.

use director_machine::jobs::{Job as Reported, JobEnd, JobExit};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::chat_store;

/// Characters of a job's command shown in its messages and results.
const COMMAND_SHOWN: usize = 80;

/// Why a job is lost when its machine is removed.
pub const MACHINE_REMOVED: &str = "Its machine was removed while it ran.";

/// A running job, as the API shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct Job {
    /// The job's number, which `shell_stop` takes.
    pub id: i64,
    pub command: String,
    /// The machine it runs on; `null`: this computer.
    pub machine: Option<String>,
    /// UTC, RFC 3339 with milliseconds, like every timestamp in the API.
    pub started_at: String,
}

/// Job `id`'s call id, as its machine knows it.
pub fn call_id(id: i64) -> String {
    format!("job-{id}")
}

/// The job a machine's call id names, if it names one.
fn job_of(call_id: &str) -> Option<i64> {
    call_id.strip_prefix("job-")?.parse().ok()
}

/// `command` as messages show it: its first line, cut to `COMMAND_SHOWN` characters, with "…"
/// when anything was left out.
pub fn shown(command: &str) -> String {
    let command = command.trim();
    let line = command.lines().next().unwrap_or_default().trim_end();
    let cut: String = line.chars().take(COMMAND_SHOWN).collect();
    if cut.len() < command.len() {
        format!("{cut}…")
    } else {
        cut
    }
}

/// "5 s", "14 min", "2 h 5 min".
pub fn took(ms: u64) -> String {
    let seconds = ms / 1000;
    match seconds {
        0..60 => format!("{seconds} s"),
        60..3600 => format!("{} min", seconds / 60),
        _ => format!("{} h {} min", seconds / 3600, seconds / 60 % 60),
    }
}

/// What a machine is called in a job's messages: its name, or "this computer".
pub fn machine_label(conn: &Connection, machine: Option<i64>) -> rusqlite::Result<String> {
    let Some(id) = machine else {
        return Ok("this computer".to_owned());
    };
    let name: Option<String> = conn
        .query_row("SELECT name FROM machines WHERE id = ?1", [id], |row| {
            row.get(0)
        })
        .optional()?;
    Ok(name.unwrap_or_else(|| format!("machine {id}")))
}

/// Stores a job session `session` is starting on `machine` (`None`: this computer), before its
/// machine is asked, and returns its number. Call it in the transaction that marks the call
/// running (`sessions::set_running`).
pub fn insert(
    conn: &Connection,
    session: i64,
    machine: Option<i64>,
    command: &str,
) -> rusqlite::Result<i64> {
    conn.query_row(
        "INSERT INTO shell_jobs (session_id, machine_id, command) VALUES (?1, ?2, ?3)
         RETURNING id",
        params![session, machine, command],
        |row| row.get(0),
    )
}

/// The machine said job `id` started. False when its row had ended meanwhile (`reconcile` found
/// it missing from a new link's first report, or the startup ended it): it must be stopped.
pub fn mark_started(conn: &Connection, id: i64) -> rusqlite::Result<bool> {
    let marked = conn.execute(
        "UPDATE shell_jobs SET started = 1 WHERE id = ?1 AND ended_at IS NULL",
        [id],
    )?;
    Ok(marked == 1)
}

/// Ends job `id` with no message: it didn't start, or the chat stopped it itself (`shell_stop`),
/// whose result says so. Its machine's report of it then only asks to forget it.
pub fn end_quietly(conn: &Connection, id: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE shell_jobs SET ended_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
         WHERE id = ?1 AND ended_at IS NULL",
        [id],
    )?;
    Ok(())
}

/// A running job, with how long it has run, in milliseconds, for `shell_stop`.
#[derive(Debug, PartialEq, Eq)]
pub struct Running {
    pub job: Job,
    pub machine_id: Option<i64>,
    pub ran_ms: u64,
}

/// The jobs session `session` has running, oldest first.
pub fn running_in(conn: &Connection, session: i64) -> rusqlite::Result<Vec<Running>> {
    conn.prepare_cached(
        "SELECT j.id, j.command, j.machine_id, m.name, j.created_at,
                CAST((julianday('now') - julianday(j.created_at)) * 86400000 AS INTEGER)
         FROM shell_jobs j LEFT JOIN machines m ON m.id = j.machine_id
         WHERE j.session_id = ?1 AND j.ended_at IS NULL ORDER BY j.id",
    )?
    .query_map([session], |row| {
        Ok(Running {
            job: Job {
                id: row.get(0)?,
                command: row.get(1)?,
                machine: row.get(3)?,
                started_at: row.get(4)?,
            },
            machine_id: row.get(2)?,
            ran_ms: row.get::<_, i64>(5)?.max(0).unsigned_abs(),
        })
    })?
    .collect()
}

/// "No running job 7 in this chat. Running: 12 (`pnpm dev`, on fedora, 14 min)." for a
/// `shell_stop` of a job that isn't running in this chat.
pub fn not_running(job: i64, running: &[Running]) -> String {
    let listed: Vec<String> = running
        .iter()
        .map(|run| {
            let on = run.job.machine.as_deref().unwrap_or("this computer");
            let took = took(run.ran_ms);
            format!(
                "{} (`{}`, on {on}, {took})",
                run.job.id,
                shown(&run.job.command)
            )
        })
        .collect();
    match listed.is_empty() {
        true => format!("No running job {job} in this chat, and none runs."),
        false => format!(
            "No running job {job} in this chat. Running: {}.",
            listed.join("; ")
        ),
    }
}

/// What `reconcile` decided besides the rows it changed: the chats whose messages it queued, to
/// wake, the ended jobs its machine may forget, and the jobs running there that no chat owns, to
/// stop.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Reconciled {
    pub wake: Vec<i64>,
    pub forget: Vec<String>,
    pub cancel: Vec<String>,
}

/// A job row, as `reconcile` reads it.
struct Row {
    session: i64,
    command: String,
    started: bool,
    ended: bool,
}

fn row(conn: &Connection, id: i64, machine: Option<i64>) -> rusqlite::Result<Option<Row>> {
    conn.query_row(
        "SELECT session_id, command, started, ended_at IS NOT NULL FROM shell_jobs
         WHERE id = ?1 AND machine_id IS ?2",
        params![id, machine],
        |row| {
            Ok(Row {
                session: row.get(0)?,
                command: row.get(1)?,
                started: row.get(2)?,
                ended: row.get(3)?,
            })
        },
    )
    .optional()
}

/// Takes machine `machine`'s (`None`: this computer's) report of its jobs, `reported`. In one
/// transaction, which the caller holds:
/// - an ended job whose row runs: the row ends, its message is queued for its chat, from the
///   chat itself, and the chat is to wake; the machine may forget it.
/// - an ended job whose row has ended, or that has none: the machine may forget it. A repeated
///   report so changes nothing.
/// - a running job whose row runs: it is marked started, in case its start's answer was lost.
/// - a running job whose row has ended, or that has none: nobody waits for it, so it is stopped.
/// - with `first`, the first report on a new link: a row the machine had said started (on an
///   earlier link: this link's answers come after this report) that the report doesn't name is
///   lost, since its machine's program restarted. A row that hadn't started yet isn't judged.
pub fn reconcile(
    conn: &Connection,
    machine: Option<i64>,
    reported: &[Reported],
    first: bool,
) -> rusqlite::Result<Reconciled> {
    let name = machine_label(conn, machine)?;
    let mut done = Reconciled::default();
    let mut named = Vec::with_capacity(reported.len());
    for job in reported {
        let id = job_of(&job.call_id);
        named.extend(id);
        let row = match id {
            Some(id) => row(conn, id, machine)?,
            None => None,
        };
        match (&job.ended, row, id) {
            (Some(end), Some(row), Some(id)) if !row.ended => {
                end_row(conn, id)?;
                let text = ended_message(id, &row.command, &name, end);
                chat_store::queue_from(conn, row.session, row.session, &text)?;
                done.wake.push(row.session);
                done.forget.push(job.call_id.clone());
            }
            (Some(_), ..) => done.forget.push(job.call_id.clone()),
            (None, Some(row), Some(id)) if !row.ended => {
                if !row.started {
                    mark_started(conn, id)?;
                }
            }
            (None, ..) => done.cancel.push(job.call_id.clone()),
        }
    }
    if first {
        let started: Vec<(i64, i64, String)> = conn
            .prepare_cached(
                "SELECT id, session_id, command FROM shell_jobs
                 WHERE machine_id IS ?1 AND ended_at IS NULL AND started = 1 ORDER BY id",
            )?
            .query_map(params![machine], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let why = format!(
            "director-machine on {name} restarted while it ran, so how it ended is unknown."
        );
        for (id, session, command) in started {
            if !named.contains(&id) {
                lose(conn, (id, session, &command), &name, &why)?;
                done.wake.push(session);
            }
        }
    }
    done.wake.dedup();
    Ok(done)
}

fn end_row(conn: &Connection, id: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE shell_jobs SET started = 1, ended_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
         WHERE id = ?1",
        [id],
    )?;
    Ok(())
}

/// Ends job `id` of `session` as lost, saying `why`, with its message queued.
fn lose(
    conn: &Connection,
    (id, session, command): (i64, i64, &str),
    name: &str,
    why: &str,
) -> rusqlite::Result<()> {
    end_row(conn, id)?;
    let text = format!(
        "Job {id} (`{}`) on {name} was lost:\n\n{why}",
        shown(command)
    );
    chat_store::queue_from(conn, session, session, &text)
}

/// "Job 12 (`cargo build`) on fedora exited with 0 after 14 min:\n\n{output}".
fn ended_message(id: i64, command: &str, name: &str, end: &JobEnd) -> String {
    let took = took(end.after_ms);
    let how = match end.how {
        JobExit::Exited { code: Some(code) } => format!("exited with {code} after {took}"),
        JobExit::Exited { code: None } => format!("was killed after {took}"),
        JobExit::TimedOut => format!("timed out after {took}"),
        JobExit::Stopped => format!("was stopped after {took}"),
    };
    format!(
        "Job {id} (`{}`) on {name} {how}:\n\n{}",
        shown(command),
        end.output
    )
}

/// Ends every job running on `machine` (`None`: this computer) as lost, saying `why`, with their
/// messages queued: its machine is being removed, or this computer's jobs died with the server.
/// The chats to wake. Call it in a transaction.
pub fn lose_all(conn: &Connection, machine: Option<i64>, why: &str) -> rusqlite::Result<Vec<i64>> {
    let name = machine_label(conn, machine)?;
    let running: Vec<(i64, i64, String)> = conn
        .prepare_cached(
            "SELECT id, session_id, command FROM shell_jobs
             WHERE machine_id IS ?1 AND ended_at IS NULL ORDER BY id",
        )?
        .query_map(params![machine], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut sessions = Vec::with_capacity(running.len());
    for (id, session, command) in running {
        lose(conn, (id, session, &command), &name, why)?;
        sessions.push(session);
    }
    sessions.dedup();
    Ok(sessions)
}

/// At startup, before anything is served: this computer's jobs died with the last process, so
/// each is lost, its message queued for `Chat::wake_agents`; and a job a machine was being asked
/// to start when it died ends with no message, since its call's result says the outcome is
/// unknown (`chat_store::repair`). If that machine did start it, its next report stops it. How
/// many were lost. Call it in a transaction.
pub fn repair_interrupted(conn: &Connection) -> rusqlite::Result<usize> {
    let lost = lose_all(
        conn,
        None,
        "The server restarted while it ran, so how it ended is unknown.",
    )?;
    conn.execute(
        "UPDATE shell_jobs SET ended_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
         WHERE ended_at IS NULL AND started = 0",
        [],
    )?;
    Ok(lost.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use crate::sessions;
    use crate::sessions::tests::{insert_user, owner};

    /// A session of a new account's, and a machine of that account's named fedora.
    fn chat_and_machine(conn: &Connection) -> (i64, i64) {
        let user = insert_user(conn, "ann@example.com");
        let session = sessions::create(
            conn,
            owner(conn, user),
            "test",
            "vendor/model",
            &Default::default(),
            "openrouter",
            Default::default(),
        )
        .unwrap()
        .id;
        let machine = conn
            .query_row(
                "INSERT INTO machines (user_id, name, os, token_hash)
                 VALUES (?1, 'fedora', 'linux', 'x') RETURNING id",
                [user.0],
                |row| row.get(0),
            )
            .unwrap();
        (session, machine)
    }

    fn running(call_id: &str) -> Reported {
        Reported {
            call_id: call_id.to_owned(),
            ended: None,
        }
    }

    fn ended(call_id: &str, how: JobExit, after_ms: u64) -> Reported {
        Reported {
            call_id: call_id.to_owned(),
            ended: Some(JobEnd {
                how,
                after_ms,
                output: "stdout:\nok".to_owned(),
            }),
        }
    }

    /// Whether job `id` has ended, and what is queued for `session`.
    fn state(conn: &Connection, id: i64, session: i64) -> (bool, Vec<(String, Option<i64>)>) {
        let ended: bool = conn
            .query_row(
                "SELECT ended_at IS NOT NULL FROM shell_jobs WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .unwrap();
        let queued = chat_store::queued(conn, session)
            .unwrap()
            .into_iter()
            .map(|queued| (queued.text, queued.from))
            .collect();
        (ended, queued)
    }

    #[tokio::test]
    async fn an_end_is_taken_once_and_a_repeat_only_asks_to_forget() {
        let db = Db::open_in_memory().unwrap();
        db.call(|conn| {
            let (session, machine) = chat_and_machine(conn);
            let job = insert(conn, session, Some(machine), "cargo build --release")?;
            // Its start's answer was lost: the report marks it started.
            reconcile(conn, Some(machine), &[running(&call_id(job))], false)?;
            let started: bool =
                conn.query_row("SELECT started FROM shell_jobs", [], |row| row.get(0))?;
            assert!(started);

            let report = [ended(
                &call_id(job),
                JobExit::Exited { code: Some(0) },
                840_000,
            )];
            let done = reconcile(conn, Some(machine), &report, false)?;
            assert_eq!(
                done,
                Reconciled {
                    wake: vec![session],
                    forget: vec![call_id(job)],
                    cancel: vec![],
                }
            );
            let message = format!(
                "Job {job} (`cargo build --release`) on fedora exited with 0 after 14 min:\n\n\
                 stdout:\nok"
            );
            assert_eq!(
                state(conn, job, session),
                (true, vec![(message, Some(session))])
            );

            let done = reconcile(conn, Some(machine), &report, false)?;
            assert_eq!(
                done,
                Reconciled {
                    forget: vec![call_id(job)],
                    ..Reconciled::default()
                }
            );
            assert_eq!(state(conn, job, session).1.len(), 1, "queued once");
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_job_nobody_waits_for_is_stopped_and_an_unknown_end_forgotten() {
        let db = Db::open_in_memory().unwrap();
        db.call(|conn| {
            let (session, machine) = chat_and_machine(conn);
            let quiet = insert(conn, session, Some(machine), "pnpm dev")?;
            end_quietly(conn, quiet)?;
            // This computer's job of that number isn't the machine's.
            let here = insert(conn, session, None, "pnpm dev")?;
            let report = [
                running(&call_id(quiet)),
                running(&call_id(here)),
                running("c1"),
                ended("job-999", JobExit::Stopped, 0),
            ];
            let done = reconcile(conn, Some(machine), &report, false)?;
            assert_eq!(
                done,
                Reconciled {
                    wake: vec![],
                    forget: vec!["job-999".to_owned()],
                    cancel: vec![call_id(quiet), call_id(here), "c1".to_owned()],
                }
            );
            assert!(chat_store::queued(conn, session)?.is_empty());
            Ok(())
        })
        .await
        .unwrap();
    }

    /// A new link's first report names every job its machine runs, or has ended and not
    /// forgotten: a job it had said started that the report doesn't name is lost. One it hasn't
    /// said started yet isn't judged, nor is anything in a later report.
    #[tokio::test]
    async fn a_new_links_first_report_loses_the_started_jobs_it_doesnt_name() {
        let db = Db::open_in_memory().unwrap();
        db.call(|conn| {
            let (session, machine) = chat_and_machine(conn);
            let named = insert(conn, session, Some(machine), "make")?;
            let missing = insert(conn, session, Some(machine), "make test")?;
            let starting = insert(conn, session, Some(machine), "make docs")?;
            for job in [named, missing] {
                assert!(mark_started(conn, job)?);
            }
            let report = [running(&call_id(named))];
            assert_eq!(
                reconcile(conn, Some(machine), &report, false)?,
                Reconciled::default()
            );
            assert!(chat_store::queued(conn, session)?.is_empty());

            let done = reconcile(conn, Some(machine), &report, true)?;
            assert_eq!(done.wake, [session]);
            let lost = format!(
                "Job {missing} (`make test`) on fedora was lost:\n\ndirector-machine on fedora \
                 restarted while it ran, so how it ended is unknown."
            );
            assert_eq!(
                state(conn, missing, session),
                (true, vec![(lost, Some(session))])
            );
            assert!(!state(conn, named, session).0);
            assert!(!state(conn, starting, session).0);
            // Its start's answer, coming after: the row is running.
            assert!(mark_started(conn, starting)?);
            assert!(!mark_started(conn, missing)?, "it ended");
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_removed_machines_jobs_and_this_computers_after_a_restart_are_lost() {
        let db = Db::open_in_memory().unwrap();
        db.call(|conn| {
            let (session, machine) = chat_and_machine(conn);
            let there = insert(conn, session, Some(machine), "make")?;
            mark_started(conn, there)?;
            let here = insert(conn, session, None, "pnpm dev")?;
            mark_started(conn, here)?;

            assert_eq!(lose_all(conn, Some(machine), MACHINE_REMOVED)?, [session]);
            assert!(state(conn, there, session).0);
            let cut_off = insert(conn, session, Some(machine), "make docs")?;
            assert_eq!(repair_interrupted(conn)?, 1);
            assert!(state(conn, here, session).0);
            assert!(state(conn, cut_off, session).0, "its start was cut off");
            let texts: Vec<String> = state(conn, here, session)
                .1
                .into_iter()
                .map(|(text, _)| text)
                .collect();
            assert_eq!(
                texts,
                [
                    format!("Job {there} (`make`) on fedora was lost:\n\n{MACHINE_REMOVED}"),
                    format!(
                        "Job {here} (`pnpm dev`) on this computer was lost:\n\nThe server \
                         restarted while it ran, so how it ended is unknown."
                    ),
                ]
            );
            Ok(())
        })
        .await
        .unwrap();
    }

    #[test]
    fn a_message_says_how_it_ended_with_its_command_cut_and_how_long_it_ran() {
        let end = |how, after_ms| JobEnd {
            how,
            after_ms,
            output: "(no output)".to_owned(),
        };
        let long = format!("{}\nsecond line", "x".repeat(100));
        let cases = [
            (
                "make",
                JobExit::Exited { code: Some(2) },
                5_400,
                "exited with 2 after 5 s",
            ),
            (
                "make",
                JobExit::Exited { code: None },
                61_000,
                "was killed after 1 min",
            ),
            (
                "make",
                JobExit::TimedOut,
                3_600_000,
                "timed out after 1 h 0 min",
            ),
            (
                "make",
                JobExit::Stopped,
                7_500_000,
                "was stopped after 2 h 5 min",
            ),
        ];
        for (command, how, after_ms, expected) in cases {
            let text = ended_message(7, command, "fedora", &end(how, after_ms));
            assert_eq!(
                text,
                format!("Job 7 (`make`) on fedora {expected}:\n\n(no output)")
            );
        }
        let cut = format!("{}…", "x".repeat(COMMAND_SHOWN));
        assert_eq!(shown(&long), cut);
        assert_eq!(shown("  pnpm dev\n"), "pnpm dev");
    }
}
