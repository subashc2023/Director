//! Background commands, the `shell_start` tool (`plans/wake-timers.md`): a command that runs past
//! the turn that started it, until it exits, times out or is stopped. It runs as a `shell` call
//! does (`shell::spawn`): in one of the chat's folders, with the same environment, its whole
//! process tree killed when it ends. Starting it answers at once; what became of it stays here
//! until the server takes it (`Jobs::forget`). Each start and end changes what `Jobs::snapshot`
//! says, which the program sends its server as `FromMachine::Jobs`, and the server follows in
//! process for its own disk.
//!
//! - **Limits:** at most 4 run at once on a machine, besides the shell's own 4; at most 32 ended
//!   ones are kept for the server, the oldest dropped past that, with a log line.
//! - **Kills:** Stop (`Op::Cancel`) kills one; locking the machine, turning its shell off and the
//!   serving program's exit kill them all.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::Outcome;
use crate::shell::{self, Ended, Shells};

/// A job's timeout when the model gives none, and the longest it may give, in minutes.
pub const DEFAULT_TIMEOUT_MINUTES: u64 = 60;
pub const MAX_TIMEOUT_MINUTES: u64 = 24 * 60;
/// Most jobs running at once on one machine.
const MAX_RUNNING: usize = 4;
/// Most ended jobs kept until the server forgets them.
const MAX_ENDED: usize = 32;
/// How long `Jobs::stop_all` waits for the jobs it stops: the shell's wait for output after a
/// kill, and a second more.
const STOP_WAIT: Duration = Duration::from_secs(3);

/// A `shell_start` call, checked when parsed.
#[derive(Debug, Clone, PartialEq)]
pub struct StartCall {
    pub command: String,
    /// Where it runs, as the model gave it; "." (the first folder) when it gave none.
    pub cwd: String,
    pub timeout: Duration,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartArguments {
    command: String,
    cwd: Option<String>,
    timeout_minutes: Option<u64>,
}

impl StartCall {
    /// Parses a call to the tool `name` as the model wrote it; `Ok(None)` when `name` isn't
    /// `shell_start`. The error is a message for the model.
    pub fn parse(name: &str, arguments: &str) -> Result<Option<StartCall>, String> {
        if name != "shell_start" {
            return Ok(None);
        }
        let args: StartArguments = serde_json::from_str(arguments)
            .map_err(|err| format!("invalid arguments for shell_start: {err}"))?;
        shell::check_command(&args.command)?;
        let minutes = args.timeout_minutes.unwrap_or(DEFAULT_TIMEOUT_MINUTES);
        if minutes == 0 || minutes > MAX_TIMEOUT_MINUTES {
            return Err(format!(
                "timeout_minutes must be 1 to {MAX_TIMEOUT_MINUTES}"
            ));
        }
        Ok(Some(StartCall {
            command: args.command,
            cwd: args.cwd.unwrap_or_else(|| ".".to_owned()),
            timeout: Duration::from_secs(minutes * 60),
        }))
    }
}

/// A job as its server is told (`FromMachine::Jobs`): its tool call's id, the server's job
/// number (`job-<id>`), and how it ended once it has.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Job {
    pub call_id: String,
    pub ended: Option<JobEnd>,
}

/// How a job ended, after how long, and its output: each stream's start and end, as a `shell`
/// call's result has them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JobEnd {
    pub how: JobExit,
    pub after_ms: u64,
    pub output: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "exit", rename_all = "snake_case")]
pub enum JobExit {
    /// It exited with this code; `None`: killed by a signal, or lost to a failed wait.
    Exited { code: Option<i32> },
    /// Its timeout came: it was killed, with everything it started.
    TimedOut,
    /// Stop, a lock, the shell turned off or the program's exit killed it.
    Stopped,
}

/// The jobs on a machine: running ones by their call's id, so Stop can reach them, and ended
/// ones until the server takes them.
#[derive(Debug)]
pub struct Jobs {
    state: Mutex<JobsState>,
    /// Bumped on every start, end and forget: what `snapshot` says changed.
    changed: watch::Sender<u64>,
}

#[derive(Debug, Default)]
struct JobsState {
    running: BTreeMap<String, Arc<AtomicBool>>,
    /// Oldest first.
    ended: VecDeque<(String, JobEnd)>,
}

impl Default for Jobs {
    fn default() -> Self {
        Self {
            state: Mutex::default(),
            changed: watch::Sender::new(0),
        }
    }
}

impl Jobs {
    fn lock(&self) -> MutexGuard<'_, JobsState> {
        // Nothing that could panic runs while the lock is held.
        self.state.lock().expect("the jobs' lock is never poisoned")
    }

    fn bump(&self) {
        self.changed
            .send_modify(|count| *count = count.wrapping_add(1));
    }

    /// Told each time `snapshot` changes.
    pub fn watch(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// Every running job, then every ended one the server hasn't forgotten, oldest first.
    pub fn snapshot(&self) -> Vec<Job> {
        let state = self.lock();
        let running = state.running.keys().map(|call_id| Job {
            call_id: call_id.clone(),
            ended: None,
        });
        let ended = state.ended.iter().map(|(call_id, end)| Job {
            call_id: call_id.clone(),
            ended: Some(end.clone()),
        });
        running.chain(ended).collect()
    }

    /// Starts `call` in `dir`, a folder `fs_scope` allowed, as job `call_id`, and returns at
    /// once: "started", or why not as an error result. A Stop that came first (`Shells::cancel`,
    /// which `Op::Cancel` tells when no job runs for it) keeps it from starting, as it keeps a
    /// `shell` call; one that comes once its place is held reaches it here.
    pub(crate) fn start<'a>(
        self: &Arc<Self>,
        call: &StartCall,
        at: impl Into<shell::At<'a>>,
        shells: &Shells,
        call_id: &str,
    ) -> Outcome {
        let at = at.into();
        let stopped = Arc::new(AtomicBool::new(false));
        {
            let mut state = self.lock();
            if state.running.len() >= MAX_RUNNING {
                return Outcome::error(format!(
                    "not started: {MAX_RUNNING} background commands are running on this machine \
                     already; stop one with shell_stop, or wait for one to end"
                ));
            }
            let known = state.running.contains_key(call_id)
                || state.ended.iter().any(|(id, _)| id == call_id);
            if known {
                return Outcome::error("not started: this job was started already");
            }
            // Held from here: a fifth start waits for no spawn, and a Stop reaches it.
            state
                .running
                .insert(call_id.to_owned(), Arc::clone(&stopped));
        }
        let spawned = match shells.take_early(call_id) {
            true => Err("not started: stopped by the user before it started".to_owned()),
            false => shell::spawn(&call.command, at, call_id),
        };
        let spawned = match spawned {
            Ok(spawned) => spawned,
            Err(why) => {
                self.lock().running.remove(call_id);
                return Outcome::error(why);
            }
        };
        self.bump();
        let (jobs, call_id, timeout) = (Arc::clone(self), call_id.to_owned(), call.timeout);
        std::thread::spawn(move || {
            let ran = spawned.finish(timeout, &stopped);
            let (how, prefix) = match ran.ended {
                Ended::Exited(status) => (
                    JobExit::Exited {
                        code: status.code(),
                    },
                    String::new(),
                ),
                Ended::Stopped => (JobExit::Stopped, String::new()),
                Ended::TimedOut => (JobExit::TimedOut, String::new()),
                Ended::Lost(err) => (
                    JobExit::Exited { code: None },
                    format!("waiting for it failed ({err}); it was killed\n"),
                ),
            };
            let end = JobEnd {
                how,
                after_ms: u64::try_from(ran.took.as_millis()).unwrap_or(u64::MAX),
                output: format!("{prefix}{}", ran.output),
            };
            jobs.end(call_id, end);
        });
        Outcome::ok("started".to_owned())
    }

    /// Job `call_id` ended: kept until the server forgets it, at most `MAX_ENDED`.
    fn end(&self, call_id: String, end: JobEnd) {
        {
            let mut state = self.lock();
            state.running.remove(&call_id);
            if state.ended.len() == MAX_ENDED
                && let Some((dropped, _)) = state.ended.pop_front()
            {
                eprintln!(
                    "director-machine: dropped how job {dropped} ended: {MAX_ENDED} ended jobs \
                     wait for the server already"
                );
            }
            state.ended.push_back((call_id, end));
        }
        self.bump();
    }

    /// How many jobs are running.
    pub fn running(&self) -> usize {
        self.lock().running.len()
    }

    /// Stops job `call_id` and everything it started, within 50 ms; false when it isn't
    /// running. Its end then says it was stopped.
    pub fn cancel(&self, call_id: &str) -> bool {
        match self.lock().running.get(call_id) {
            Some(stopped) => {
                stopped.store(true, Ordering::SeqCst);
                true
            }
            None => false,
        }
    }

    /// Stops every running job: the machine locked, or its shell was turned off.
    pub fn cancel_all(&self) {
        for stopped in self.lock().running.values() {
            stopped.store(true, Ordering::SeqCst);
        }
    }

    /// The server has taken how these jobs ended: they are no longer kept.
    pub fn forget(&self, call_ids: &[String]) {
        let forgot = {
            let mut state = self.lock();
            let before = state.ended.len();
            state.ended.retain(|(id, _)| !call_ids.contains(id));
            state.ended.len() != before
        };
        if forgot {
            self.bump();
        }
    }

    /// Stops every running job and waits for them to end, at most `STOP_WAIT`: the serving
    /// program is exiting, and on Unix nothing else would kill their process groups.
    pub fn stop_all(&self) {
        self.cancel_all();
        let deadline = Instant::now() + STOP_WAIT;
        while !self.lock().running.is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::shell::tests::alive;

    fn start_call(command: &str, timeout: Duration) -> StartCall {
        StartCall {
            command: command.to_owned(),
            cwd: ".".to_owned(),
            timeout,
        }
    }

    /// How job `call_id` ended, once `jobs` says it has, at most 30 s from now.
    pub(crate) fn ended(jobs: &Jobs, call_id: &str) -> JobEnd {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let found = jobs
                .snapshot()
                .into_iter()
                .find(|job| job.call_id == call_id);
            if let Some(Job {
                ended: Some(end), ..
            }) = found
            {
                return end;
            }
            assert!(
                Instant::now() < deadline,
                "{call_id} didn't end within 30 s"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The process id a command wrote to `path`, once it has, at most 30 s from now.
    fn written_pid(path: PathBuf) -> String {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Ok(pid) = std::fs::read_to_string(&path)
                && !pid.trim().is_empty()
            {
                return pid.trim().to_owned();
            }
            assert!(
                Instant::now() < deadline,
                "{} wasn't written",
                path.display()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// A command that starts a child which would outlive it, writes the child's id to `file`,
    /// and waits a minute.
    fn with_child(file: &str) -> String {
        if cfg!(windows) {
            format!(
                "$p = Start-Process -PassThru -WindowStyle Hidden pwsh -ArgumentList \
                 '-NoProfile','-Command','Start-Sleep 60'; Set-Content {file} $p.Id; Start-Sleep 60"
            )
        } else {
            format!("sleep 60 & echo $! > {file}; sleep 60")
        }
    }

    const SLEEP_60: &str = if cfg!(windows) {
        "Start-Sleep 60"
    } else {
        "sleep 60"
    };

    #[test]
    fn a_start_call_is_checked_when_parsed() {
        assert_eq!(
            StartCall::parse("shell_start", r#"{"command":"cargo build"}"#),
            Ok(Some(StartCall {
                command: "cargo build".to_owned(),
                cwd: ".".to_owned(),
                timeout: Duration::from_secs(60 * 60),
            }))
        );
        assert_eq!(
            StartCall::parse(
                "shell_start",
                r#"{"command":"x","cwd":"app","timeout_minutes":1440}"#
            )
            .unwrap()
            .map(|call| (call.cwd, call.timeout)),
            Some(("app".to_owned(), Duration::from_secs(24 * 60 * 60)))
        );
        assert_eq!(StartCall::parse("shell", "{}"), Ok(None));
        for (arguments, says) in [
            (r#"{"command":" "}"#, "the command is empty"),
            (r#"{"command":"ls","timeout_minutes":0}"#, "1 to 1440"),
            (r#"{"command":"ls","timeout_minutes":1441}"#, "1 to 1440"),
            (r#"{"command":"ls","timeout_seconds":5}"#, "unknown field"),
        ] {
            let err = StartCall::parse("shell_start", arguments).unwrap_err();
            assert!(err.contains(says), "{arguments}: {err}");
        }
    }

    /// Starting a job answers before its command ends; its end is reported, with its exit code
    /// and output, until the server forgets it. Each change is told.
    #[test]
    fn a_job_answers_at_once_and_its_end_is_kept_until_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let jobs = Arc::new(Jobs::default());
        let mut changed = jobs.watch();
        let command = if cfg!(windows) {
            "Start-Sleep 2; 'done'"
        } else {
            "sleep 2; echo done"
        };
        let started = Instant::now();
        let call = start_call(command, Duration::from_secs(60));
        let answer = jobs.start(&call, dir.path(), &Shells::default(), "job-1");
        assert_eq!(answer, Outcome::ok("started".to_owned()));
        assert!(started.elapsed() < Duration::from_secs(2), "it didn't wait");
        assert!(changed.has_changed().unwrap());
        changed.borrow_and_update();
        let running = Job {
            call_id: "job-1".to_owned(),
            ended: None,
        };
        assert_eq!(jobs.snapshot(), [running]);

        let end = ended(&jobs, "job-1");
        assert_eq!(end.how, JobExit::Exited { code: Some(0) });
        assert!(end.after_ms >= 1_500, "{end:?}");
        assert!(end.output.starts_with("stdout:\ndone"), "{end:?}");
        assert!(changed.has_changed().unwrap());
        changed.borrow_and_update();
        assert_eq!(jobs.snapshot().len(), 1, "kept until forgotten");
        let again = jobs.start(&call, dir.path(), &Shells::default(), "job-1");
        assert_eq!(
            again,
            Outcome::error("not started: this job was started already")
        );

        jobs.forget(&["job-1".to_owned(), "job-9".to_owned()]);
        assert!(jobs.snapshot().is_empty());
        assert!(changed.has_changed().unwrap());
    }

    /// Stop, the timeout and the command's own exit each kill the job's whole tree, which its
    /// end says.
    #[test]
    fn stop_the_timeout_and_its_exit_kill_a_job_with_everything_it_started() {
        let dir = tempfile::tempdir().unwrap();
        let jobs = Arc::new(Jobs::default());
        let shells = Shells::default();
        let stopped = start_call(&with_child("stopped.txt"), Duration::from_secs(120));
        let timed = start_call(&with_child("timed.txt"), Duration::from_secs(6));
        // Starts its child and exits at once.
        let left = if cfg!(windows) {
            "$p = Start-Process -PassThru -WindowStyle Hidden pwsh -ArgumentList \
             '-NoProfile','-Command','Start-Sleep 60'; Set-Content left.txt $p.Id"
        } else {
            "sleep 60 & echo $! > left.txt"
        };
        let exits = start_call(left, Duration::from_secs(120));
        assert!(!jobs.start(&stopped, dir.path(), &shells, "job-1").is_error);
        assert!(!jobs.start(&timed, dir.path(), &shells, "job-2").is_error);
        assert!(!jobs.start(&exits, dir.path(), &shells, "job-3").is_error);
        let pids = [
            written_pid(dir.path().join("stopped.txt")),
            written_pid(dir.path().join("timed.txt")),
            written_pid(dir.path().join("left.txt")),
        ];

        assert!(jobs.cancel("job-1"));
        assert_eq!(ended(&jobs, "job-1").how, JobExit::Stopped);
        assert_eq!(ended(&jobs, "job-2").how, JobExit::TimedOut);
        assert_eq!(ended(&jobs, "job-3").how, JobExit::Exited { code: Some(0) });
        // Killed, not yet gone: on Windows `TerminateJobObject` returns before its processes
        // have exited.
        let started = Instant::now();
        for pid in pids {
            while alive(&pid) {
                assert!(
                    started.elapsed() < Duration::from_secs(10),
                    "the child {pid} outlived its job"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        assert!(!jobs.cancel("job-1"), "it isn't running any more");
    }

    /// At most four run at once; `stop_all`, as the program's exit calls it, stops them and
    /// returns once they have ended. A Stop that came before its start keeps it from starting.
    #[test]
    fn four_jobs_run_at_most_and_stop_all_ends_them() {
        let dir = tempfile::tempdir().unwrap();
        let jobs = Arc::new(Jobs::default());
        let shells = Shells::default();
        let long = start_call(SLEEP_60, Duration::from_secs(120));
        for n in 0..MAX_RUNNING {
            let call_id = format!("job-{n}");
            assert!(!jobs.start(&long, dir.path(), &shells, &call_id).is_error);
        }
        let fifth = jobs.start(&long, dir.path(), &shells, "job-9");
        assert!(
            fifth.is_error && fifth.output.contains("4 background commands are running"),
            "{fifth:?}"
        );

        let started = Instant::now();
        jobs.stop_all();
        assert!(started.elapsed() < STOP_WAIT, "{:?}", started.elapsed());
        assert!(jobs.lock().running.is_empty());
        for n in 0..MAX_RUNNING {
            assert_eq!(ended(&jobs, &format!("job-{n}")).how, JobExit::Stopped);
        }

        // `Op::Cancel` tells the shells when no job runs for its call.
        assert!(!shells.cancel("job-7"));
        let late = jobs.start(&long, dir.path(), &shells, "job-7");
        assert_eq!(
            late,
            Outcome::error("not started: stopped by the user before it started")
        );
        assert!(!jobs.snapshot().iter().any(|job| job.call_id == "job-7"));
    }

    #[test]
    fn at_most_32_ended_jobs_are_kept_the_oldest_dropped_first() {
        let jobs = Jobs::default();
        for n in 0..=MAX_ENDED {
            let end = JobEnd {
                how: JobExit::Stopped,
                after_ms: 0,
                output: String::new(),
            };
            jobs.end(format!("job-{n}"), end);
        }
        let kept: Vec<String> = jobs.snapshot().into_iter().map(|job| job.call_id).collect();
        assert_eq!(kept.len(), MAX_ENDED);
        assert_eq!(
            (kept[0].as_str(), kept[MAX_ENDED - 1].as_str()),
            ("job-1", "job-32")
        );
    }
}
