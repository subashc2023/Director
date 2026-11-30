//! Running a harness (`harness`) for a chat: `Op::Harness` starts its CLI in the chat's folders
//! with a command line the machine builds from a closed set of fields (`Launch`, `command_line`),
//! then passes its lines both ways unchanged: its output to the server as body frames, and what
//! the server writes (`Op::HarnessWrite`) to its input. The server speaks the CLI's protocol; the
//! machine decides which program runs, where, with which flags, and whether it may run at all
//! (the shell switch, the lock, the folders, `MAX_RUNNING`). Its whole process tree is killed when
//! the server aborts it, when its link ends, when the machine locks, and when the shell is turned
//! off.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{Notify, mpsc};

use crate::folders;
use crate::fs_scope::{self, PROTECTED_DIRS, PROTECTED_NAMES, PROTECTED_PATHS};
use crate::harness::{self, HarnessKind, Harnesses, Runnable};
use crate::process::{KillOnDrop, Tree};
use crate::protocol::{Answer, FromMachine, Reply, SHELL_OFF, Sent, Shared};

/// Most harnesses running on one machine at once.
pub const MAX_RUNNING: usize = 4;
/// Longest prompt appended to Claude Code's, in characters: it goes on a command line, which
/// Windows limits to 32,767 characters in all. The server cuts what it sends to fit.
pub const MAX_PROMPT_CHARS: usize = 16_000;
/// How much of a CLI's error output an `End` carries when it fails: its last bytes.
const ERROR_TAIL_BYTES: usize = 2_000;
/// Lines written to a harness's input that it hasn't taken yet: more are refused.
const MAX_QUEUED_LINES: usize = 64;
/// Claude Code's tools for a worker: its file tools and its command tools, which `--restricted`
/// drops unless named. Not its question, plan-mode, worktree, scheduling or web tools: a worker
/// reports through its final message, and asks through Director.
const CLAUDE_TOOLS: &str = if cfg!(windows) {
    "Task,Bash,Edit,Glob,Grep,NotebookEdit,PowerShell,Read,Write"
} else {
    "Task,Bash,Edit,Glob,Grep,NotebookEdit,Read,Write"
};

/// How to start a harness. The machine builds the command line from this alone.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Launch {
    Claude {
        /// What `--model` takes: one of the models the harness reported.
        model: String,
        effort: Option<String>,
        session: ClaudeSession,
        /// Appended to Claude Code's own system prompt: the role, who hired it, the report.
        prompt: String,
    },
    /// `codex app-server`: the thread's settings go over its input.
    Codex,
}

/// A Claude Code conversation: a new one under this uuid, or the one it names.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaudeSession {
    New(String),
    Resume(String),
}

impl Launch {
    pub fn kind(&self) -> HarnessKind {
        match self {
            Launch::Claude { .. } => HarnessKind::Claude,
            Launch::Codex => HarnessKind::Codex,
        }
    }

    /// Why the machine won't start it: what goes on its command line is held to plain values.
    fn check(&self) -> Result<(), String> {
        let Launch::Claude {
            model,
            effort,
            session,
            prompt,
            ..
        } = self
        else {
            return Ok(());
        };
        let plain = |text: &str, most: usize| {
            (1..=most).contains(&text.len())
                && text
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-._:[]".contains(&byte))
        };
        if !plain(model, 100) {
            return Err("the model isn't a name Claude Code takes".to_owned());
        }
        if effort.as_deref().is_some_and(|effort| !plain(effort, 20)) {
            return Err("the effort isn't a level Claude Code takes".to_owned());
        }
        let (ClaudeSession::New(id) | ClaudeSession::Resume(id)) = session;
        if !is_uuid(id) {
            return Err("the session isn't a uuid".to_owned());
        }
        if prompt.chars().count() > MAX_PROMPT_CHARS || prompt.contains('\0') {
            return Err(format!(
                "the prompt is longer than {MAX_PROMPT_CHARS} characters, or holds a NUL"
            ));
        }
        Ok(())
    }
}

/// Whether `id` is a uuid's text: 8-4-4-4-12 hex digits.
fn is_uuid(id: &str) -> bool {
    let groups: Vec<&str> = id.split('-').collect();
    groups.len() == 5
        && groups
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(group, len)| group.len() == len && group.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The arguments `runnable` runs with for `launch` in `folders` (the first is where it runs;
/// the others Claude Code is given with `--add-dir`). Pure, so it's tested whole.
pub fn command_line(runnable: &Runnable, folders: &[PathBuf], launch: &Launch) -> Vec<String> {
    let Launch::Claude {
        model,
        effort,
        session,
        prompt,
    } = launch
    else {
        return harness::codex_arguments(&runnable.mcp_off);
    };
    let mut arguments: Vec<String> = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--permission-prompt-tool",
        "stdio",
        "--permission-prompts",
        "host",
        "--restricted",
        "--strict-mcp-config",
        "--tools",
        CLAUDE_TOOLS,
        // It asks about every edit and every command but read-only ones, and Director decides.
        // Not `acceptEdits`: that also runs file commands (`mkdir`, `rm`) unasked, past the
        // sentinel.
        "--permission-mode",
        "default",
        "--settings",
    ]
    .map(str::to_owned)
    .into();
    arguments.push(claude_settings());
    for folder in folders.iter().skip(1) {
        arguments.push("--add-dir".to_owned());
        arguments.push(folder.display().to_string());
    }
    arguments.extend(["--model".to_owned(), model.clone()]);
    if let Some(effort) = effort {
        arguments.extend(["--effort".to_owned(), effort.clone()]);
    }
    match session {
        ClaudeSession::New(id) => arguments.extend(["--session-id".to_owned(), id.clone()]),
        ClaudeSession::Resume(id) => arguments.extend(["--resume".to_owned(), id.clone()]),
    }
    arguments.extend(["--append-system-prompt".to_owned(), prompt.clone()]);
    arguments
}

/// Claude Code's `--settings`: its file tools ask before touching what `fs_scope` protects
/// (files that usually hold secrets, the directories that hold keys, and writes inside `.git`),
/// as Director's own file tools do.
fn claude_settings() -> String {
    let mut ask = Vec::new();
    for name in PROTECTED_NAMES {
        ask.push(format!("Read(**/{name})"));
        ask.push(format!("Edit(**/{name})"));
    }
    for dir in PROTECTED_DIRS {
        ask.push(format!("Read(**/{dir}/**)"));
        ask.push(format!("Edit(**/{dir}/**)"));
    }
    // A file, or a directory of them: both forms.
    for path in PROTECTED_PATHS {
        for rule in ["Read", "Edit"] {
            ask.push(format!("{rule}(**/{path})"));
            ask.push(format!("{rule}(**/{path}/**)"));
        }
    }
    ask.push("Edit(**/.git/**)".to_owned());
    serde_json::json!({ "permissions": { "ask": ask } }).to_string()
}

/// The harnesses running here, by the id of the request that started each, so a write reaches
/// one and the lock stops them all.
#[derive(Debug, Default)]
pub struct Runs {
    running: Mutex<HashMap<u64, Run>>,
}

#[derive(Debug)]
struct Run {
    /// Lines for its input; `None` closes it.
    input: mpsc::Sender<Option<String>>,
    stop: Arc<Notify>,
}

impl Runs {
    fn lock(&self) -> MutexGuard<'_, HashMap<u64, Run>> {
        // Nothing that could panic runs while it is held.
        self.running
            .lock()
            .expect("the harness runs' lock is never poisoned")
    }

    /// Answers `Op::HarnessWrite`: queues `line` (`None`: closes its input) for harness `id`.
    /// False when it isn't running here, or has `MAX_QUEUED_LINES` it hasn't taken.
    pub fn write(&self, id: u64, line: Option<String>) -> bool {
        if line
            .as_deref()
            .is_some_and(|line| line.contains(['\n', '\r']) || line.len() > harness::MAX_LINE_BYTES)
        {
            return false;
        }
        self.lock()
            .get(&id)
            .is_some_and(|run| run.input.try_send(line).is_ok())
    }

    /// How many harnesses are running here.
    pub fn running(&self) -> usize {
        self.lock().len()
    }

    /// Stops every harness running here: the machine locked, its shell was turned off, or the
    /// program is stopping.
    pub fn cancel_all(&self) {
        for run in self.lock().values() {
            run.stop.notify_one();
        }
    }

    /// Notes harness `id` as running; why not when `MAX_RUNNING` are.
    fn admit(&self, id: u64) -> Result<Admitted<'_>, String> {
        let mut running = self.lock();
        if running.len() >= MAX_RUNNING {
            return Err(format!(
                "{MAX_RUNNING} harnesses run on this machine already; one must end first"
            ));
        }
        let (input, lines) = mpsc::channel(MAX_QUEUED_LINES);
        let stop = Arc::new(Notify::new());
        running.insert(
            id,
            Run {
                input,
                stop: Arc::clone(&stop),
            },
        );
        Ok(Admitted {
            runs: self,
            id,
            lines,
            stop,
        })
    }
}

/// A harness noted as running: dropping it, however its task ends, forgets it.
struct Admitted<'a> {
    runs: &'a Runs,
    id: u64,
    lines: mpsc::Receiver<Option<String>>,
    stop: Arc<Notify>,
}

impl Drop for Admitted<'_> {
    fn drop(&mut self) {
        self.runs.lock().remove(&self.id);
    }
}

/// Answers `Op::Harness` `id`, writing to `out`: a `Reply` refusing it (the harness isn't offered
/// here, the shell is off, a folder isn't shared, `MAX_RUNNING` run, the launch isn't plain) or
/// `NeedsUnlock`; else `Started`, its output in body frames, whole lines, and `End` once it
/// exits. Dropped meanwhile (an `Abort`, the link's end), its process tree is killed and nothing
/// more is written.
pub async fn serve_run(
    shared: &Shared,
    harnesses: &Harnesses,
    id: u64,
    folders: Vec<String>,
    launch: Launch,
    out: &mpsc::Sender<Sent>,
) {
    let refuse = |answer: Answer| {
        let reply = FromMachine::Reply(Reply { id, answer });
        async move {
            // An error means the link dropped: the server reports the harness as failed.
            let _ = out.send(Sent::Message(reply)).await;
        }
    };
    let started = match start(shared, harnesses, id, &folders, &launch) {
        Ok(started) => started,
        Err(Refusal::Locked) => return refuse(Answer::NeedsUnlock).await,
        Err(Refusal::Refused(why)) => return refuse(Answer::Refused(why)).await,
    };
    let Started {
        mut child,
        tree,
        mut admitted,
    } = started;
    let (Some(input), Some(output), Some(mut errors)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        unreachable!("all three were piped");
    };
    // Killed whole, however this ends.
    let tree = KillOnDrop(tree);
    let tail = tokio::spawn(async move {
        let mut tail = Vec::new();
        let mut buffer = [0; 8192];
        while let Ok(read) = errors.read(&mut buffer).await {
            if read == 0 {
                break;
            }
            tail.extend_from_slice(&buffer[..read]);
            let excess = tail.len().saturating_sub(ERROR_TAIL_BYTES);
            tail.drain(..excess);
        }
        tail
    });
    if out
        .send(Sent::Message(FromMachine::Started { id }))
        .await
        .is_err()
    {
        return;
    }
    let mut output = BufReader::new(output);
    // Dropped to close it: that's how a CLI is told it's done.
    let mut input = Some(input);
    let mut broke: Option<String> = None;
    loop {
        tokio::select! {
            line = harness::read_line(&mut output) => match line {
                Ok(Some(mut line)) => {
                    line.push(b'\n');
                    if out.send(Sent::Body { id, bytes: line }).await.is_err() {
                        return;
                    }
                }
                Ok(None) => break,
                Err(why) => {
                    broke = Some(why);
                    tree.kill();
                    break;
                }
            },
            line = admitted.lines.recv(), if input.is_some() => match (line, input.as_mut()) {
                (Some(Some(line)), Some(open)) => {
                    let written = async {
                        open.write_all(line.as_bytes()).await?;
                        open.write_all(b"\n").await?;
                        open.flush().await
                    };
                    // A CLI that closed its input ends soon; its end says why.
                    if written.await.is_err() {
                        input = None;
                    }
                }
                _ => input = None,
            },
            () = admitted.stop.notified() => {
                broke = Some("stopped: the machine locked, or its shell was turned off".to_owned());
                tree.kill();
                break;
            }
        }
    }
    let status = child.wait().await;
    let tail = tail.await.unwrap_or_default();
    let error = match (broke, status) {
        (Some(why), _) => Some(why),
        (None, Ok(status)) if status.success() => None,
        (None, status) => {
            let status = status.map_or_else(|err| err.to_string(), |status| status.to_string());
            let said = String::from_utf8_lossy(&tail);
            Some(format!("it exited ({status}): {}", said.trim()))
        }
    };
    drop(admitted);
    let _ = out
        .send(Sent::Message(FromMachine::End { id, error }))
        .await;
}

struct Started<'a> {
    child: tokio::process::Child,
    tree: Tree,
    admitted: Admitted<'a>,
}

/// Why `start` didn't: the machine is locked, or this.
enum Refusal {
    Locked,
    Refused(String),
}

/// The checks `Op::Harness` passes before its CLI starts, and the start.
fn start<'a>(
    shared: &'a Shared,
    harnesses: &Harnesses,
    id: u64,
    folders: &[String],
    launch: &Launch,
) -> Result<Started<'a>, Refusal> {
    let serving = shared.serving().map_err(Refusal::Refused)?;
    if serving
        .limits
        .lock
        .as_ref()
        .is_some_and(|lock| !lock.is_open(Instant::now()))
    {
        return Err(Refusal::Locked);
    }
    if !serving.limits.shell {
        return Err(Refusal::Refused(SHELL_OFF.to_owned()));
    }
    let kind = launch.kind();
    let runnable = harnesses.runnable(kind).ok_or_else(|| {
        Refusal::Refused(format!(
            "{} isn't offered on this machine, or is still being asked what it offers; its \
             owner adds it with `director-machine harness add {}`",
            kind.label(),
            kind.name()
        ))
    })?;
    launch.check().map_err(Refusal::Refused)?;
    if folders.is_empty() {
        return Err(Refusal::Refused(
            "a harness runs in its chat's folders, and this chat has none".to_owned(),
        ));
    }
    if let Some(folder) = folders
        .iter()
        .find(|folder| !serving.roots.allows(Path::new(folder)))
    {
        return Err(Refusal::Refused(folders::not_shared(folder)));
    }
    let resolved = folders
        .iter()
        .map(|folder| {
            let scoped = fs_scope::resolve(folders, &shared.data_dir, folder)?;
            match scoped.path().is_dir() {
                true => Ok(scoped.path().to_owned()),
                false => Err(format!("{folder} is not a folder")),
            }
        })
        .collect::<Result<Vec<PathBuf>, String>>()
        .map_err(Refusal::Refused)?;
    let admitted = shared.harness_runs.admit(id).map_err(Refusal::Refused)?;
    let arguments = command_line(&runnable, &resolved, launch);
    let mut command = harness::spawnable(&runnable.program, &arguments, &resolved[0]);
    let mut child = command.spawn().map_err(|err| {
        Refusal::Refused(format!(
            "couldn't start {}: {err}",
            runnable.program.display()
        ))
    })?;
    let tree = match Tree::of_async(&child) {
        Ok(tree) => tree,
        Err(err) => {
            // Without its tree it couldn't be stopped: don't let it run.
            let _ = child.start_kill();
            return Err(Refusal::Refused(format!(
                "couldn't start it stoppably: {err}"
            )));
        }
    };
    eprintln!(
        "director-machine: started {} in {}",
        kind.label(),
        resolved[0].display()
    );
    Ok(Started {
        child,
        tree,
        admitted,
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::folders::Roots;
    use crate::protocol::Limits;

    const LONG: Duration = Duration::from_secs(30);

    fn claude(session: ClaudeSession) -> Launch {
        Launch::Claude {
            model: "haiku".to_owned(),
            effort: Some("low".to_owned()),
            session,
            prompt: "You are a worker; report when done.".to_owned(),
        }
    }

    const UUID: &str = "0f8b6c1e-3a2d-4b5c-9d7e-123456789abc";

    #[test]
    fn claude_code_runs_restricted_asking_through_its_input() {
        let runnable = Runnable {
            program: PathBuf::from("claude"),
            mcp_off: Vec::new(),
        };
        let folders = [PathBuf::from("/work/app"), PathBuf::from("/work/lib")];
        let line = command_line(
            &runnable,
            &folders,
            &claude(ClaudeSession::New(UUID.to_owned())),
        );
        let after = |flag: &str| {
            let at = line.iter().position(|arg| arg == flag).unwrap();
            line[at + 1].as_str()
        };
        for flag in ["-p", "--restricted", "--strict-mcp-config", "--verbose"] {
            assert!(line.iter().any(|arg| arg == flag), "{flag}: {line:?}");
        }
        assert_eq!(after("--input-format"), "stream-json");
        assert_eq!(after("--output-format"), "stream-json");
        assert_eq!(after("--permission-prompt-tool"), "stdio");
        assert_eq!(after("--permission-prompts"), "host");
        assert_eq!(after("--tools"), CLAUDE_TOOLS);
        // Each edit and command asks, so Director decides it.
        assert_eq!(after("--permission-mode"), "default");
        assert_eq!(
            after("--add-dir"),
            PathBuf::from("/work/lib").display().to_string()
        );
        assert_eq!(after("--model"), "haiku");
        assert_eq!(after("--effort"), "low");
        assert_eq!(after("--session-id"), UUID);
        assert_eq!(
            after("--append-system-prompt"),
            "You are a worker; report when done."
        );
        // The first folder is where it runs, not a directory it adds.
        assert_eq!(line.iter().filter(|arg| *arg == "--add-dir").count(), 1);
        let settings: serde_json::Value = serde_json::from_str(after("--settings")).unwrap();
        let ask: Vec<&str> = settings["permissions"]["ask"]
            .as_array()
            .unwrap()
            .iter()
            .map(|rule| rule.as_str().unwrap())
            .collect();
        for rule in [
            "Read(**/.env*)",
            "Edit(**/*.pem)",
            "Read(**/.ssh/**)",
            "Edit(**/.git/**)",
            "Read(**/.kube/**)",
            "Read(**/.codex/auth.json)",
            "Read(**/.config/gh/**)",
            "Edit(**/.claude/.credentials.json)",
        ] {
            assert!(ask.contains(&rule), "{rule}: {ask:?}");
        }
        // Resuming.
        let resumed = command_line(
            &runnable,
            &folders[..1],
            &claude(ClaudeSession::Resume(UUID.to_owned())),
        );
        let at = resumed
            .iter()
            .position(|arg| arg == "--permission-mode")
            .unwrap();
        assert_eq!(resumed[at + 1], "default");
        let at = resumed.iter().position(|arg| arg == "--resume").unwrap();
        assert_eq!(resumed[at + 1], UUID);
        assert!(
            !resumed
                .iter()
                .any(|arg| arg == "--session-id" || arg == "--add-dir")
        );
        // Codex: the overrides, and its own MCP servers off by name.
        let codex = Runnable {
            program: PathBuf::from("codex"),
            mcp_off: vec!["node_repl".to_owned()],
        };
        assert_eq!(
            command_line(&codex, &folders, &Launch::Codex),
            harness::codex_arguments(&["node_repl".to_owned()])
        );
    }

    #[test]
    fn only_plain_values_reach_a_command_line() {
        let with =
            |model: &str, effort: Option<&str>, session: &str, prompt: &str| Launch::Claude {
                model: model.to_owned(),
                effort: effort.map(str::to_owned),
                session: ClaudeSession::New(session.to_owned()),
                prompt: prompt.to_owned(),
            };
        assert_eq!(
            with("claude-opus-4-8[1m]", Some("xhigh"), UUID, "p").check(),
            Ok(())
        );
        for (launch, says) in [
            (with("opus --dangerously", None, UUID, "p"), "model"),
            (with("", None, UUID, "p"), "model"),
            (with("opus", Some("low; rm"), UUID, "p"), "effort"),
            (with("opus", None, "not-a-uuid", "p"), "uuid"),
            (with("opus", None, &UUID.replace('a', "g"), "p"), "uuid"),
            (
                with("opus", None, UUID, &"x".repeat(MAX_PROMPT_CHARS + 1)),
                "prompt",
            ),
            (with("opus", None, UUID, "a\0b"), "prompt"),
        ] {
            let err = launch.check().unwrap_err();
            assert!(err.contains(says), "{launch:?}: {err}");
        }
    }

    /// A script that stands in for a CLI: `windows` as a batch file there, `unix` as a shell
    /// script elsewhere.
    #[cfg(windows)]
    fn script(dir: &Path, name: &str, windows: &str, _unix: &str) -> PathBuf {
        let path = dir.join(format!("{name}.cmd"));
        std::fs::write(&path, windows).unwrap();
        path
    }

    #[cfg(unix)]
    fn script(dir: &Path, name: &str, _windows: &str, unix: &str) -> PathBuf {
        let path = dir.join(name);
        crate::harness::tests::write_script(&path, unix);
        path
    }

    /// A machine sharing one folder, `work`, under `limits`; and that folder.
    fn machine(limits: Limits) -> (tempfile::TempDir, Arc<Shared>, String) {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("work")).unwrap();
        std::fs::create_dir(root.path().join("data")).unwrap();
        let work = dunce::canonicalize(root.path().join("work")).unwrap();
        let data = dunce::canonicalize(root.path().join("data")).unwrap();
        let shared = Shared::with_limits(data, Roots::Under(vec![work.clone()]), limits);
        (root, Arc::new(shared), work.display().to_string())
    }

    /// Starts harness 7 in `folder` on its own task; what it writes comes over the receiver.
    fn start_run(
        shared: &Arc<Shared>,
        harnesses: &Arc<Harnesses>,
        folder: &str,
    ) -> (tokio::task::JoinHandle<()>, mpsc::Receiver<Sent>) {
        let (out, sent) = mpsc::channel(64);
        let (shared, harnesses) = (Arc::clone(shared), Arc::clone(harnesses));
        let folders = vec![folder.to_owned()];
        let task = tokio::spawn(async move {
            serve_run(&shared, &harnesses, 7, folders, Launch::Codex, &out).await;
        });
        (task, sent)
    }

    async fn next(sent: &mut mpsc::Receiver<Sent>) -> serde_json::Value {
        match tokio::time::timeout(LONG, sent.recv())
            .await
            .unwrap()
            .unwrap()
        {
            Sent::Message(message) => serde_json::to_value(message).unwrap(),
            Sent::Body { id, bytes } => {
                serde_json::json!({ "body": id, "line": String::from_utf8(bytes).unwrap() })
            }
        }
    }

    /// The run's first message, which must be `Started`: anything else, such as a refusal, is
    /// shown whole.
    async fn started(sent: &mut mpsc::Receiver<Sent>) {
        let first = next(sent).await;
        assert_eq!(first["type"], "started", "{first}");
    }

    #[tokio::test]
    async fn a_harness_passes_its_lines_both_ways_then_ends() {
        let (root, shared, work) = machine(Limits::default());
        let echo = script(
            root.path(),
            "echo",
            "@findstr \"^\"\r\n",
            "#!/bin/sh\nexec cat\n",
        );
        let harnesses = Harnesses::offering(HarnessKind::Codex, echo);
        let (task, mut sent) = start_run(&shared, &harnesses, &work);
        started(&mut sent).await;
        assert!(shared.harness_runs.write(7, Some(r#"{"id":1}"#.to_owned())));
        assert!(shared.harness_runs.write(7, Some("second".to_owned())));
        // A line break would split a line in two: refused, and so is a harness that isn't here.
        assert!(!shared.harness_runs.write(7, Some("a\nb".to_owned())));
        assert!(!shared.harness_runs.write(8, Some("x".to_owned())));
        assert!(shared.harness_runs.write(7, None));
        let mut lines = Vec::new();
        let end = loop {
            let message = next(&mut sent).await;
            match message.get("line") {
                Some(line) => lines.push(
                    line.as_str()
                        .unwrap()
                        .trim_end_matches(['\r', '\n'])
                        .to_owned(),
                ),
                None => break message,
            }
        };
        assert_eq!(lines, [r#"{"id":1}"#, "second"]);
        assert_eq!(
            end,
            serde_json::json!({"type": "end", "id": 7, "error": null})
        );
        task.await.unwrap();
        // Ended, it's forgotten.
        assert!(!shared.harness_runs.write(7, Some("late".to_owned())));
    }

    #[tokio::test]
    async fn a_harness_that_fails_says_how() {
        let (root, shared, work) = machine(Limits::default());
        let fails = script(
            root.path(),
            "fails",
            "@echo oops 1>&2\r\n@exit /b 3\r\n",
            "#!/bin/sh\necho oops >&2\nexit 3\n",
        );
        let harnesses = Harnesses::offering(HarnessKind::Codex, fails);
        let (_task, mut sent) = start_run(&shared, &harnesses, &work);
        started(&mut sent).await;
        let end = next(&mut sent).await;
        let error = end["error"].as_str().unwrap();
        assert!(error.contains('3') && error.ends_with("oops"), "{error}");
    }

    #[tokio::test]
    async fn a_harness_is_refused_when_it_may_not_run() {
        let (root, shared, work) = machine(Limits::default());
        let echo = script(
            root.path(),
            "echo",
            "@findstr \"^\"\r\n",
            "#!/bin/sh\nexec cat\n",
        );
        // A refusal's text, or what else it answered.
        let refused = |sent: serde_json::Value| match sent["answer"].as_str() {
            Some("refused") => sent["value"].as_str().unwrap().to_owned(),
            _ => sent["answer"].to_string(),
        };
        // Not offered here.
        let none = Harnesses::new();
        let (_task, mut sent) = start_run(&shared, &none, &work);
        let answer = refused(next(&mut sent).await);
        assert!(answer.contains("isn't offered"), "{answer}");
        // A folder it doesn't share.
        let harnesses = Harnesses::offering(HarnessKind::Codex, echo);
        let elsewhere = root.path().join("data").display().to_string();
        let (_task, mut sent) = start_run(&shared, &harnesses, &elsewhere);
        let answer = refused(next(&mut sent).await);
        assert!(answer.contains("isn't shared"), "{answer}");
        // The shell off.
        let (_root, off, work) = machine(Limits {
            shell: false,
            lock: None,
        });
        let (_task, mut sent) = start_run(&off, &harnesses, &work);
        assert_eq!(refused(next(&mut sent).await), SHELL_OFF);
        // Locked.
        let (lock, _soft, _passkey) = crate::protocol::tests::locked(12);
        let (_root, locked, work) = machine(Limits {
            shell: true,
            lock: Some(lock),
        });
        let (_task, mut sent) = start_run(&locked, &harnesses, &work);
        assert_eq!(refused(next(&mut sent).await), r#""needs_unlock""#);
    }

    #[tokio::test]
    async fn a_fifth_waits_for_none_and_a_dropped_one_leaves_nothing_running() {
        let (root, shared, work) = machine(Limits::default());
        // Starts a child that writes a marker after 3 s, unless the whole tree was killed.
        script(
            root.path(),
            "inner",
            "@ping -n 4 127.0.0.1 > nul\r\n@echo done > \"%~dp0marker\"\r\n",
            "#!/bin/sh\nsleep 3\necho done > \"$(dirname \"$0\")/marker\"\n",
        );
        let slow = script(
            root.path(),
            "slow",
            "@cmd /c \"%~dp0inner.cmd\"\r\n",
            "#!/bin/sh\n\"$(dirname \"$0\")/inner\"\n",
        );
        let harnesses = Harnesses::offering(HarnessKind::Codex, slow);
        let mut running = Vec::new();
        for _ in 0..MAX_RUNNING {
            let (out, mut sent) = mpsc::channel(64);
            let (shared, harnesses, work) =
                (Arc::clone(&shared), Arc::clone(&harnesses), work.clone());
            let id = running.len() as u64 + 1;
            running.push(tokio::spawn(async move {
                serve_run(&shared, &harnesses, id, vec![work], Launch::Codex, &out).await;
            }));
            started(&mut sent).await;
            std::mem::forget(sent);
        }
        let (_task, mut sent) = start_run(&shared, &harnesses, &work);
        let answer = next(&mut sent).await;
        assert!(
            answer["value"].as_str().unwrap().contains("must end first"),
            "{answer}"
        );
        // Dropped (an `Abort`, or its link's end), each is killed whole, and forgotten. A second
        // first, so each has started the child that writes the marker.
        tokio::time::sleep(Duration::from_secs(1)).await;
        for task in &running {
            task.abort();
        }
        for task in running {
            assert!(task.await.unwrap_err().is_cancelled());
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(
            !root.path().join("marker").exists(),
            "a dropped harness ran on"
        );
        assert!(shared.harness_runs.lock().is_empty());
    }

    #[tokio::test]
    async fn the_lock_stops_a_running_harness() {
        let (root, shared, work) = machine(Limits::default());
        let echo = script(
            root.path(),
            "echo",
            "@findstr \"^\"\r\n",
            "#!/bin/sh\nexec cat\n",
        );
        let harnesses = Harnesses::offering(HarnessKind::Codex, echo);
        let (task, mut sent) = start_run(&shared, &harnesses, &work);
        started(&mut sent).await;
        shared.harness_runs.cancel_all();
        let end = next(&mut sent).await;
        assert!(
            end["error"].as_str().unwrap().starts_with("stopped"),
            "{end}"
        );
        task.await.unwrap();
    }
}
