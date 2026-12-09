//! What a Director server asks of a machine (`Op`), what the machine answers (`Answer`), and
//! `serve`, which answers one on the disk of the machine it runs on. The server calls `serve` in
//! process for its own disk; the `director-machine` program calls it for a server elsewhere, over
//! the link it keeps open to that server (a WebSocket, `GET /api/machine/link`), where the two
//! exchange `ToMachine` and `FromMachine`, one JSON text message each. Each side parses what the
//! other sends: neither trusts the other's checks.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::context::{self, LoadedContext};
#[cfg(test)]
use crate::context::{LoadedFile, SkillRef};
use crate::file_tools::{self, FileTool};
use crate::folders::{self, FolderListing, Roots, SharedFolder};
use crate::harness::HarnessReport;
use crate::harness_runs::{Launch, Runs};
use crate::jobs::{Job, Jobs, StartCall};
use crate::kernels::{self, Kernels};
use crate::lock::{Challenge, Lock, LockState};
use crate::mcp_servers::Calls;
use crate::scratch::Scratch;
use crate::service_files;
use crate::shell::{self, ShellCall, Shells};
use crate::terminal::{self, Terminals};
use crate::transcripts::{self, TranscriptFile, TranscriptPart};
use crate::{Outcome, fs_scope};

/// `POST /api/machines/join`: a machine joins its owner's account with a code from the web app's
/// Machines page. The code works once, for 10 minutes.
#[derive(Serialize, Deserialize)]
pub struct Join {
    pub code: String,
    /// What the owner will see it as: 1 to 100 characters, trimmed.
    pub name: String,
    /// The machine's OS (`std::env::consts::OS`), at most 32 characters.
    pub os: String,
}

/// The answer to `Join`: the machine's id, and the token it opens its link with, which is never
/// shown again (the server keeps only its SHA-256).
#[derive(Serialize, Deserialize)]
pub struct Joined {
    pub machine_id: i64,
    pub token: String,
}

/// What a server writes to a machine's link.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToMachine {
    Request(Request),
    /// Drop model call `id` (`Op::Model`): closing its connection is the model server's cue to
    /// stop generating. Nothing answers it.
    Abort {
        id: u64,
    },
}

/// What a machine writes to its link as text. A model call's body goes in binary messages
/// instead (`body_frame`).
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromMachine {
    /// The first message on each link: what the machine shares and offers. `shares` is for
    /// display only, since the machine checks every path itself.
    Hello {
        models: Option<Offered>,
        #[serde(default)]
        shares: Vec<SharedFolder>,
        #[serde(default)]
        lock: LockState,
        /// The program's own build; `None` when it couldn't read its own file.
        #[serde(default)]
        build: Option<Build>,
        /// What the computer has, read once at startup; `None` from a program older than this.
        #[serde(default)]
        hardware: Option<Hardware>,
    },
    /// What the machine shares now, and how its lock stands, after its config changed under it
    /// (`share`, `unshare`, `shell`, `lock`, or an edit); no shares while the config doesn't
    /// parse.
    Changed {
        shares: Vec<SharedFolder>,
        lock: LockState,
    },
    /// The MCP servers this machine runs and the tools they offer (`mcp_servers`): sent after
    /// `Hello` once every server has started, and again whenever that changes.
    Mcp {
        servers: Vec<McpServer>,
    },
    /// The background commands this machine runs, and those that ended which the server hasn't
    /// forgotten (`Op::Forget`): sent after `Hello`, and again whenever a job starts, ends or is
    /// forgotten (`Jobs::snapshot`).
    Jobs {
        jobs: Vec<Job>,
    },
    /// The coding CLIs this machine offers (`harness`): sent after `Hello` once each has been
    /// asked what it offers, and again whenever that changes.
    Harnesses {
        harnesses: Vec<HarnessReport>,
    },
    /// Whether the machine is free to take queued work, by the rules set at it (`director-machine
    /// free`; none: always free), and why not ("on battery", "idle time unknown"): sent after
    /// `Hello` once first checked, and again whenever either changes.
    Free {
        free: bool,
        why: Option<String>,
    },
    Reply(Reply),
    /// Model call `id`'s response began: its HTTP status, whether it is an event stream, and its
    /// `Retry-After` in seconds.
    Head {
        id: u64,
        status: u16,
        event_stream: bool,
        retry_after_secs: Option<u64>,
    },
    /// Harness `id` (`Op::Harness`) started: its output follows in body frames, whole lines,
    /// then `End`.
    Started {
        id: u64,
    },
    /// Model call or harness `id` is over. `error`: it failed first, because the model server
    /// couldn't be reached (no `Head` came) or its reply broke off; or the harness exited with an
    /// error, broke a limit, or was stopped on the machine.
    End {
        id: u64,
        error: Option<String>,
    },
}

/// An MCP server a machine runs (`director-machine mcp add`), as its server is told.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct McpServer {
    /// 1 to 20 lowercase letters, digits and `-` (`mcp_servers::check_name`).
    pub name: String,
    pub tools: Vec<McpTool>,
    /// Why it offers nothing, or skipped some: it didn't start, a tool's schema is too large, ...
    pub problems: Vec<String>,
}

/// A tool an MCP server offers, under the name the model calls it by.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct McpTool {
    /// `mcp__<server>__<tool>`, the tool's own name with what models' APIs refuse made `_`.
    pub name: String,
    pub description: String,
    /// A JSON Schema of `"type": "object"`, at most 16 KB.
    pub input_schema: serde_json::Value,
}

/// The program a machine runs, read from its own file once at startup (`update::this_build`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Build {
    /// `std::env::consts::OS`-`ARCH`: "linux-x86_64", "windows-x86_64", "macos-aarch64", ...
    pub target: String,
    /// The SHA-256 of its file, 64 lowercase hex digits.
    pub sha256: String,
}

/// What a machine's computer has, read once at startup (`director-machine`'s `hardware`). What
/// it couldn't read is empty or 0.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hardware {
    /// `std::env::consts::OS`: "linux", "macos", "windows", ...
    pub os: String,
    /// The CPU's name, as the OS gives it: "AMD Ryzen 9 7950X 16-Core Processor", "Apple M4 Max".
    pub cpu: String,
    /// Logical processors: as many as a build may run at once.
    pub cores: u32,
    /// Total memory.
    pub memory_bytes: u64,
    /// Each GPU: NVIDIA's from `nvidia-smi`, and Apple silicon's chip with its unified memory.
    pub gpus: Vec<Gpu>,
}

/// A GPU in a machine's `Hardware`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gpu {
    pub name: String,
    /// Its own memory; on Apple silicon, the memory it shares with the CPU.
    pub memory_bytes: u64,
}

/// A model server a machine offers (`director-machine models`). Its address stays on the machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offered {
    /// Its context window in tokens, as `models --window` stated it; `None`: not stated.
    pub window: Option<u32>,
}

/// One of the two calls a server makes through a machine's model server (`models`).
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelCall {
    /// `GET {root}/models`.
    List,
    /// `POST {root}/chat/completions` with this JSON body, as the server built it. The machine
    /// checks that it is a JSON object and nothing more.
    Complete { body: String },
}

impl From<ModelCall> for Op {
    fn from(call: ModelCall) -> Self {
        Op::Model { call }
    }
}

/// What a machine sends over its link, before it becomes a message: a `FromMachine` as text, or
/// part of a model call's body as a binary message (`body_frame`).
#[derive(Debug)]
pub enum Sent {
    Message(FromMachine),
    Body { id: u64, bytes: Vec<u8> },
}

/// A binary message carrying part of model call `id`'s body: the id (8 bytes, big-endian), then
/// the bytes.
pub fn body_frame(id: u64, bytes: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(8 + bytes.len());
    frame.extend_from_slice(&id.to_be_bytes());
    frame.extend_from_slice(bytes);
    frame
}

/// The id and bytes in a `body_frame`; `None` for one shorter than its id.
pub fn read_body_frame(frame: &[u8]) -> Option<(u64, &[u8])> {
    let (id, bytes) = frame.split_first_chunk::<8>()?;
    Some((u64::from_be_bytes(*id), bytes))
}

/// An `Op` as a server sends it, with the id its `Reply` names.
#[derive(Debug, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    #[serde(flatten)]
    pub op: Op,
}

/// The answer to the `Request` with this `id`.
#[derive(Debug, Serialize, Deserialize)]
pub struct Reply {
    pub id: u64,
    #[serde(flatten)]
    pub answer: Answer,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    /// The folder menu: a folder's subfolders; without `path`, the home folder's. Here and in
    /// `CheckFolders`, a path may start with `~` for the home folder (`folders::resolve_folder`).
    ListFolder { path: Option<String> },
    /// Before a chat's folders are stored: each as the OS resolves it, or why they can't be.
    CheckFolders { folders: Vec<String> },
    /// A file tool, `shell` or `shell_start` call as the model wrote it, in the chat's `folders`
    /// (stored resolved). Unless `approved`, it answers `NeedsApproval` instead of running when
    /// its path (a shell's `cwd`) is protected (a name that usually holds secrets, or inside
    /// `.git`), else `PolicyAsks` when `ask` (the tool's policy on the server is ask): the server
    /// lets an agent's hirer decide a policy ask, and only the user a protected path
    /// (`plans/the-company.md`). The path is checked first, so a call that can't run is refused
    /// without asking anyone.
    /// `call_id` is the tool call's, which `Cancel` names; for `shell_start`, the server's job
    /// (`job-<id>`), which `Jobs` reports and `Forget` names, and starting it answers at once.
    Run {
        call_id: String,
        folders: Vec<String>,
        tool: String,
        arguments: String,
        ask: bool,
        approved: bool,
        /// The chat's scratch folder's name (`scratch`): its file tools reach that folder too,
        /// after `folders`, and its commands get it as their temp folder. `None` from a server
        /// that has none to give. (This and `Python`'s `code` and `scratch` are boxed, which keeps
        /// the op as small as it was.)
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scratch: Option<Box<str>>,
    },
    /// Stop: kills the shell or background command running for this tool call, with everything
    /// it started, tells the MCP server running it to cancel it, interrupts the Python cell, or
    /// ends the terminal send's wait. Its `Run`, `McpCall`, `Python` or `Terminal` then answers
    /// that it was stopped; a background command's end says so in `Jobs`. A call that hasn't
    /// started yet doesn't start when it comes (a `Cancel` can arrive first).
    Cancel { call_id: String },
    /// The server has taken how these background commands ended (`Jobs`): they aren't kept or
    /// reported any more. Answered `Forgot`.
    Forget { call_ids: Vec<String> },
    /// A call to a tool an MCP server on this machine offers (`FromMachine::Mcp`), by the name
    /// it is offered under, with the model's arguments. Answered `Ran`, `PolicyAsks` (when `ask`
    /// and not `approved`), `NeedsUnlock`, or `Refused` when the machine doesn't list that
    /// tool now or the arguments aren't a JSON object. Only the `director-machine` program runs
    /// MCP servers: `serve` refuses it.
    McpCall {
        call_id: String,
        tool: String,
        arguments: String,
        ask: bool,
        approved: bool,
    },
    /// A chat's project instructions and skills, for its system prompt: the `AGENTS.md` (else
    /// `CLAUDE.md`) in each of its `folders` (stored resolved) and their parents within what this
    /// machine shares, and the skills in the folders themselves (`context`); with `scratch`, as for
    /// `Run`, the path of the chat's scratch folder, made now.
    LoadContext {
        folders: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scratch: Option<String>,
    },
    /// A call to the model server the machine offers (`models`), answered with `Head`, body
    /// frames and `End`, or with `Refused` when it offers none (`serve`'s answer).
    Model { call: ModelCall },
    /// Starts a harness (`harness_runs`): its CLI runs in `folders` (the first is where), as
    /// `launch` says, answered with `Started`, body frames and `End`, or a refusal
    /// (`harness_runs::serve_run`). `ToMachine::Abort` kills it. Boxed: it's the largest op.
    Harness {
        folders: Vec<String>,
        launch: Box<Launch>,
    },
    /// Writes `line` to the input of harness `harness` (the id of the `Harness` request that
    /// started it); `None` closes its input, which tells a CLI it's done. Answered `Written`.
    HarnessWrite { harness: u64, line: Option<String> },
    /// The folder menu's New folder: makes the folder `name` (one plain part) in `parent`, which
    /// must be served and is resolved as `ListFolder`'s path is. One level only; an existing
    /// folder is refused (`folders::make_folder`). Answered `Made`.
    MakeFolder { parent: String, name: String },
    /// Begins unlocking a locked machine: answered `Challenge`, for the owner's passkey to sign.
    UnlockStart,
    /// Ends the unlock `challenge` began, with what the passkey signed: answered `Lock`, or
    /// `Refused` with why (an unknown, used or expired challenge, a key that isn't pinned, the
    /// wrong origin, no user verification, a bad signature).
    UnlockFinish {
        challenge: u64,
        credential: Box<webauthn_rs::prelude::PublicKeyCredential>,
    },
    /// Locks the machine now, stopping the shells it is running. Answered `Lock`.
    Lock,
    /// A text file in the chat's `folders` (stored resolved), whole: `llm_map`'s input. Answered
    /// `Ran` with its text, or `Refused`: outside the folders, a name that usually holds secrets,
    /// over `MAX_READ_TEXT_BYTES`, binary, or not UTF-8 (`read_text`).
    ReadText { folders: Vec<String>, path: String },
    /// A `python_run` cell: `code`, in chat `owner`'s kernel (`kernels`), which starts on first
    /// use in the first of `folders` (stored resolved), for at most `timeout_secs`. `ask` as for
    /// `Run`; no protected path is possible here (it runs at the chat's folder, never one), so
    /// `approved` only lets a policy ask through. Answered `Ran`, `PolicyAsks`, `NeedsUnlock`, or
    /// `Refused`: the shell is off, a folder isn't shared, or the code or timeout is out of bounds.
    /// `Cancel { call_id }` interrupts it.
    Python {
        call_id: String,
        owner: String,
        folders: Vec<String>,
        code: Box<str>,
        timeout_secs: u64,
        ask: bool,
        approved: bool,
        /// As for `Run`: the kernel, when it starts, gets it as its temp folder.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scratch: Option<Box<str>>,
    },
    /// Ends chat `owner`'s kernel and terminal, because the chat was archived or deleted.
    /// Answered `Forgot`. The op keeps its wire name, from when `kernels` was `sessions`.
    EndSessions { owner: String },
    /// A `terminal_send`: `keys` typed into chat `owner`'s terminal (`terminal`), which opens on
    /// first use in the first of `folders`, then its screen once it has settled or `wait_ms` is
    /// up. `ask` as for `Run`; no protected path is possible here (it runs at the chat's folder,
    /// never one), so `approved` only lets a policy ask through. Answered `Ran`, `PolicyAsks`,
    /// `NeedsUnlock`, or `Refused`: the shell is off, a folder isn't shared, the keys are out of
    /// bounds, or an Enter would submit a line typed in an earlier call (`terminal::typed`).
    /// `Cancel { call_id }` ends the wait; the terminal keeps running.
    Terminal {
        call_id: String,
        owner: String,
        folders: Vec<String>,
        keys: Vec<String>,
        wait_ms: u64,
        ask: bool,
        approved: bool,
    },
    /// Replace this program with the server's build for its target, whose SHA-256 is `sha256`,
    /// and restart (`update`). `force`: even if something is running. Answered `Updated`, `Busy`,
    /// `NeedsUnlock`, or `Refused` with why: the shell is off, the program's folder isn't
    /// writable, or the download or its check failed. Only the `director-machine` program
    /// updates itself: `serve` refuses it.
    Update { sha256: String, force: bool },
    /// Claude Code's and Codex's transcripts of sessions that ran in a shared folder, the most
    /// recently changed first (`transcripts::list`). Answered `Transcripts`.
    Transcripts,
    /// Transcript `path`, as `Transcripts` lists it, from its line `from`, cut down to what was
    /// said and at most `transcripts::MAX_PART_BYTES` (`transcripts::read`). Answered `Transcript`.
    ReadTranscript { path: String, from: u64 },
}

/// What an update would stop on a machine (`Answer::Busy`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Running {
    pub shells: u32,
    pub jobs: u32,
    pub harnesses: u32,
    pub kernels: u32,
    pub terminals: u32,
}

/// Most bytes `ReadText` reads.
pub const MAX_READ_TEXT_BYTES: u64 = 4 << 20;
/// Most bytes a `ReadText` answer's text may take once written as JSON, where escaping can grow
/// it: with the reply around it, it stays within the 8 MB the server takes in one message.
pub const MAX_READ_TEXT_ANSWER_BYTES: usize = 6 << 20;

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "answer", content = "value", rename_all = "snake_case")]
pub enum Answer {
    /// To `ListFolder`: the listing, or why not (a message for the client).
    Folders(Result<FolderListing, String>),
    /// To `CheckFolders`: the folders to store, or why not (a message for the client).
    Checked(Result<Vec<String>, String>),
    /// To `Run` and `McpCall`: what the tool produced.
    Ran(Outcome),
    /// To `Run`: nothing ran, because the path is protected; the user must allow the call first.
    NeedsApproval,
    /// To `Run`, `Python`, `Terminal` and `McpCall`: nothing ran, because the tool's policy asks;
    /// the path isn't protected, so whoever decides the agent's asks may allow it.
    PolicyAsks,
    /// To `Run` and `McpCall`: nothing ran, and why (a message for the model): the call isn't one
    /// this machine can parse, or its path isn't allowed.
    Refused(String),
    /// To `Cancel`: whether a shell, an MCP call, a cell or a terminal send was running for that
    /// call (it is stopping now).
    Cancelled(bool),
    /// To `LoadContext`: what was found, or why not (a message for the client: a folder that
    /// isn't shared here).
    Context(Result<LoadedContext, String>),
    /// To `MakeFolder`: the new folder as the OS resolves it, or why not (a message for the
    /// client).
    Made(Result<String, String>),
    /// To `Run`, `McpCall`, `LoadContext` and `MakeFolder`: nothing ran; the machine is locked.
    NeedsUnlock,
    /// To `UnlockStart`: what the passkey must sign, or why not (a message for the client: the
    /// machine has no lock, or too many unlocks wait).
    Challenge(Result<Challenge, String>),
    /// To `UnlockFinish` and `Lock`: how the machine's lock stands now.
    Lock(LockState),
    /// To `Forget`.
    Forgot,
    /// To `HarnessWrite`: whether the line was queued for the harness's input; false when it
    /// isn't running, has 64 lines queued, or the line holds a line break.
    Written(bool),
    /// To `Update`: the new program is in place; this one now stops as on Ctrl+C and starts it.
    Updated,
    /// To `Update` without `force`: nothing was replaced, because an update would stop this.
    Busy(Running),
    /// To `Transcripts`: the list, or why not.
    Transcripts(Result<Vec<TranscriptFile>, String>),
    /// To `ReadTranscript`: the part, or why not.
    Transcript(Result<TranscriptPart, String>),
}

/// What a machine's owner set on it, which no server can change.
#[derive(Clone, Debug)]
pub struct Limits {
    /// `director-machine shell off` makes this false: every shell call is refused.
    pub shell: bool,
    /// `director-machine lock on`: while it is locked, nothing runs (`needs_unlock`).
    pub lock: Option<Arc<Lock>>,
}

impl Default for Limits {
    /// The shell on and no lock: what a machine did before there were limits, and what the
    /// server's own disk always does.
    fn default() -> Self {
        Self {
            shell: true,
            lock: None,
        }
    }
}

impl Limits {
    /// How its lock stands at `now`; `Off` without one.
    pub fn lock_state(&self, now: Instant) -> LockState {
        self.lock
            .as_ref()
            .map_or(LockState::Off, |lock| lock.report(now))
    }
}

/// What a machine serves, and under what limits: one set, replaced whole.
#[derive(Debug)]
pub struct Serving {
    /// The folders chats may choose and work in.
    pub roots: Roots,
    pub limits: Limits,
}

/// What a machine serves from.
#[derive(Debug)]
pub struct Shared {
    /// The serving program's own directory (the server's data directory, or the machine's
    /// config directory), resolved: no chat folder holds it or is inside it, and no tool
    /// reaches it.
    pub data_dir: PathBuf,
    /// What it serves now, or why it serves nothing (`refuse_all`). Replaced whole (`reload`);
    /// each request takes it once, when it starts, and keeps that set.
    serving: RwLock<Result<Arc<Serving>, String>>,
    /// The shells running here, for `Cancel`.
    pub shells: Shells,
    /// The background commands here, for `Cancel`, `Forget` and the `Jobs` report.
    pub jobs: Arc<Jobs>,
    /// The MCP calls running here, for `Cancel`; only the `director-machine` program runs any.
    pub mcp_calls: Calls,
    /// The harnesses running here, for `HarnessWrite` and the lock; only the
    /// `director-machine` program runs any.
    pub harness_runs: Runs,
    /// The chats' Python kernels, which outlive a call.
    pub kernels: Kernels,
    /// The chats' terminals, which outlive a call too.
    pub terminals: Terminals,
    /// The chats' scratch folders.
    pub scratch: Scratch,
}

impl Shared {
    /// Serving `roots` with the shell on: the server's own disk, and tests.
    pub fn new(data_dir: PathBuf, roots: Roots) -> Self {
        Self::with_limits(data_dir, roots, Limits::default())
    }

    /// Serving `roots` under its owner's `limits`: the `director-machine` program.
    pub fn with_limits(data_dir: PathBuf, roots: Roots, limits: Limits) -> Self {
        Self {
            data_dir,
            serving: RwLock::new(Ok(Arc::new(Serving { roots, limits }))),
            shells: Shells::default(),
            jobs: Arc::default(),
            mcp_calls: Calls::default(),
            harness_runs: Runs::default(),
            kernels: Kernels::default(),
            terminals: Terminals::default(),
            scratch: Scratch::default(),
        }
    }

    /// With the chats' scratch folders in `root`, not the temp folder's: a test's.
    pub fn scratch_in(self, root: PathBuf) -> Self {
        Self {
            scratch: Scratch::in_root(root),
            ..self
        }
    }

    /// What is served now, or why nothing is.
    pub fn serving(&self) -> Result<Arc<Serving>, String> {
        self.serving
            .read()
            .expect("the serving lock is never poisoned")
            .clone()
    }

    /// Serves `roots` under `limits` from now on. Requests already running keep the set they
    /// started with, except shells, background commands and MCP calls under a new lock. A lock
    /// made from the same settings as the one in use is that one, unlock and all; a changed lock
    /// starts locked, and stops the shells, background commands and MCP calls that are running.
    /// The shell turned off stops the background commands too, which could run for hours.
    pub fn reload(&self, roots: Roots, mut limits: Limits) {
        let mut serving = self
            .serving
            .write()
            .expect("the serving lock is never poisoned");
        let mut kept = false;
        if let (Ok(current), Some(new)) = (&*serving, &limits.lock)
            && let Some(old) = &current.limits.lock
            && old.is_same(new)
        {
            limits.lock = Some(Arc::clone(old));
            kept = true;
        }
        if limits.lock.is_some() && !kept {
            self.stop_all();
            self.jobs.cancel_all();
        }
        if !limits.shell {
            self.jobs.cancel_all();
            self.harness_runs.cancel_all();
            self.kernels.end_all();
            self.terminals.end_all();
        }
        *serving = Ok(Arc::new(Serving { roots, limits }));
    }

    /// Stops what runs for the server's chats here, short of background commands (`Jobs`, which a
    /// stopping program waits for or lets go on its own terms): shells, MCP calls, harnesses,
    /// kernels and terminals. Harnesses, kernels and terminals are ended outright: an exit would
    /// end them anyway, but a restart (`exec`) keeps the process and its children, and the new
    /// program wouldn't know them.
    pub fn stop_all(&self) {
        self.shells.cancel_all();
        self.mcp_calls.cancel_all();
        self.harness_runs.cancel_all();
        self.kernels.end_all();
        self.terminals.end_all();
    }

    /// Refuses everything but stopping a shell, saying `why` (a config that doesn't parse),
    /// until the next `reload`.
    pub fn refuse_all(&self, why: String) {
        *self
            .serving
            .write()
            .expect("the serving lock is never poisoned") = Err(why);
    }
}

/// Why a shell call is refused on a machine whose owner turned the shell off: for the model.
pub const SHELL_OFF: &str = "the shell is off on this machine: its owner turned it off there, \
                             and can turn it on with `director-machine shell on`; the file tools \
                             still work";

/// A `Run`'s call, parsed.
enum Call {
    File(FileTool),
    Shell(ShellCall),
    Start(StartCall),
}

impl Call {
    /// Where a shell runs: what `shell` and `shell_start` both take.
    fn shell_cwd(&self) -> Option<&str> {
        match self {
            Call::File(_) => None,
            Call::Shell(shell) => Some(&shell.cwd),
            Call::Start(start) => Some(&start.cwd),
        }
    }
}

/// `tool` called with `arguments`, parsed by the same code the server parsed it with. The error
/// is a message for the model.
fn parse_call(tool: &str, arguments: &str) -> Result<Call, String> {
    if let Some(file) = FileTool::parse(tool, arguments)? {
        return Ok(Call::File(file));
    }
    if let Some(start) = StartCall::parse(tool, arguments)? {
        return Ok(Call::Start(start));
    }
    match ShellCall::parse(tool, arguments)? {
        Some(shell) => Ok(Call::Shell(shell)),
        None => Err("this machine doesn't have that tool; update director-machine".to_owned()),
    }
}

/// Answers `op` from `shared`. A `Run`'s folders, which the server sends with every call, must
/// still be shared: a server can't widen what this machine serves. Blocks: call it on a
/// blocking thread.
pub fn serve(op: Op, shared: &Shared) -> Answer {
    // Stopping a shell, a background command, an MCP call or a cell is always allowed, and so
    // are forgetting how a background command ended and ending a chat's kernel.
    match &op {
        Op::Cancel { call_id } => return Answer::Cancelled(cancel(shared, call_id)),
        Op::Forget { call_ids } => {
            shared.jobs.forget(call_ids);
            return Answer::Forgot;
        }
        Op::EndSessions { owner } => {
            shared.kernels.end(owner);
            shared.terminals.end(owner);
            return Answer::Forgot;
        }
        _ => {}
    }
    // One set for the whole request, whatever a reload does meanwhile.
    let serving = match shared.serving() {
        Ok(serving) => serving,
        Err(why) => return refusal(op, why),
    };
    let roots = &serving.roots;
    let data_dir = shared.data_dir.as_path();
    let now = Instant::now();
    // Any request is a moment to end the kernels and terminals unused for a day, and what
    // runs past the lock's window.
    shared.kernels.reap(now);
    shared.terminals.reap(now);
    shared.scratch.sweep_if_due(now);
    end_if_locked(shared, now);
    if needs_unlock(&op)
        && serving
            .limits
            .lock
            .as_ref()
            .is_some_and(|lock| !lock.is_open(now))
    {
        return Answer::NeedsUnlock;
    }
    match op {
        Op::ListFolder { path } => Answer::Folders(folders::list_folder(path.as_deref(), roots)),
        Op::CheckFolders { folders } => Answer::Checked(folders::check(&folders, data_dir, roots)),
        Op::Run {
            call_id,
            folders,
            tool,
            arguments,
            ask,
            approved,
            scratch,
        } => {
            // A scratch folder that can't be made is left out: the call runs without it.
            let scratch = scratch.and_then(|name| shared.scratch.folder(&name).ok());
            let scratch = scratch.as_deref();
            let call = match parse_call(&tool, &arguments) {
                Ok(call) => call,
                Err(why) => return Answer::Refused(why),
            };
            let cwd = call.shell_cwd();
            if cwd.is_some() && !serving.limits.shell {
                return Answer::Refused(SHELL_OFF.to_owned());
            }
            let place = match &call {
                Call::File(file) if file.writes() => Place::Write(file.path()),
                Call::File(file) => Place::Read(file.path()),
                Call::Shell(shell) => Place::Folder(&shell.cwd),
                Call::Start(start) => Place::Folder(&start.cwd),
            };
            let reach = (folders.as_slice(), scratch);
            let scoped = match gate(roots, data_dir, reach, place, (ask, approved)) {
                Ok(scoped) => scoped,
                Err(answer) => return *answer,
            };
            let at = shell::At {
                dir: scoped.path(),
                scratch,
            };
            Answer::Ran(match call {
                Call::File(file) => file.run(&scoped, data_dir),
                Call::Shell(shell) => shell::run(&shell, at, &shared.shells, &call_id),
                Call::Start(start) => shared.jobs.start(&start, at, &shared.shells, &call_id),
            })
        }
        // Answered above.
        Op::Cancel { call_id } => Answer::Cancelled(cancel(shared, &call_id)),
        Op::Forget { .. } => Answer::Forgot,
        // The director-machine program answers these before they get here.
        Op::McpCall { .. } => Answer::Refused(NO_MCP.to_owned()),
        Op::Harness { .. } => Answer::Refused(NO_HARNESS.to_owned()),
        Op::Update { .. } => Answer::Refused(NO_UPDATE.to_owned()),
        Op::HarnessWrite { harness, line } => {
            Answer::Written(shared.harness_runs.write(harness, line))
        }
        Op::LoadContext { folders, scratch } => {
            let mut loaded = context::load(&folders, data_dir, roots);
            if let (Ok(loaded), Some(name)) = (&mut loaded, scratch) {
                match shared.scratch.folder(&name) {
                    Ok(dir) => loaded.scratch = Some(dir.to_string_lossy().into_owned()),
                    Err(why) => loaded.skipped.push(why),
                }
            }
            Answer::Context(loaded)
        }
        Op::Python {
            call_id,
            owner,
            folders,
            code,
            timeout_secs,
            ask,
            approved,
            scratch,
        } => {
            if !serving.limits.shell {
                return Answer::Refused(SHELL_OFF.to_owned());
            }
            if code.trim().is_empty() || code.chars().count() > kernels::MAX_CODE_CHARS {
                return Answer::Refused(format!(
                    "code must be 1 to {} characters",
                    kernels::MAX_CODE_CHARS
                ));
            }
            if !(1..=kernels::MAX_TIMEOUT_SECS).contains(&timeout_secs) {
                return Answer::Refused(format!(
                    "timeout_seconds must be 1 to {}",
                    kernels::MAX_TIMEOUT_SECS
                ));
            }
            let scratch = scratch.and_then(|name| shared.scratch.folder(&name).ok());
            let reach = (folders.as_slice(), scratch.as_deref());
            let dir = match gate(roots, data_dir, reach, Place::Folder("."), (ask, approved)) {
                Ok(dir) => dir,
                Err(answer) => return *answer,
            };
            let timeout = Duration::from_secs(timeout_secs);
            let at = shell::At {
                dir: dir.path(),
                scratch: reach.1,
            };
            Answer::Ran(
                shared
                    .kernels
                    .python((&owner, &call_id), at, &code, timeout, now),
            )
        }
        Op::Terminal {
            call_id,
            owner,
            folders,
            keys,
            wait_ms,
            ask,
            approved,
        } => {
            if !serving.limits.shell {
                return Answer::Refused(SHELL_OFF.to_owned());
            }
            if let Err(why) = terminal::check_keys(&keys) {
                return Answer::Refused(why);
            }
            if wait_ms > terminal::MAX_WAIT_MS {
                return Answer::Refused(format!(
                    "wait_seconds must be 0 to {}",
                    terminal::MAX_WAIT_MS / 1_000
                ));
            }
            let dir = match gate(
                roots,
                data_dir,
                (&folders, None),
                Place::Folder("."),
                (ask, approved),
            ) {
                Ok(dir) => dir,
                Err(answer) => return *answer,
            };
            let wait = Duration::from_millis(wait_ms);
            match shared
                .terminals
                .send((&owner, &call_id), dir.path(), &keys, wait, now)
            {
                Ok(outcome) => Answer::Ran(outcome),
                Err(why) => Answer::Refused(why),
            }
        }
        // Answered above.
        Op::EndSessions { .. } => Answer::Forgot,
        Op::Transcripts => {
            Answer::Transcripts(service_files::home().map(|home| transcripts::list(&home, roots)))
        }
        Op::ReadTranscript { path, from } => Answer::Transcript(
            service_files::home().and_then(|home| transcripts::read(&home, roots, &path, from)),
        ),
        Op::ReadText { folders, path } => {
            if let Some(folder) = folders
                .iter()
                .find(|folder| !roots.allows(Path::new(folder)))
            {
                return Answer::Refused(folders::not_shared(folder));
            }
            match read_text(&folders, data_dir, &path) {
                Ok(text) => Answer::Ran(Outcome::ok(text)),
                Err(why) => Answer::Refused(why),
            }
        }
        // A machine that offers a model server answers these before they get here.
        Op::Model { .. } => Answer::Refused(
            "this machine offers no models; run `director-machine models <url>` there".to_owned(),
        ),
        Op::MakeFolder { parent, name } => {
            Answer::Made(folders::make_folder(&parent, &name, data_dir, roots))
        }
        Op::UnlockStart => Answer::Challenge(match &serving.limits.lock {
            Some(lock) => lock.challenge(now),
            None => Err(NO_LOCK.to_owned()),
        }),
        Op::UnlockFinish {
            challenge,
            credential,
        } => match &serving.limits.lock {
            Some(lock) => match lock.unlock(challenge, &credential, now) {
                Ok(state) => Answer::Lock(state),
                Err(why) => Answer::Refused(why),
            },
            None => Answer::Refused(NO_LOCK.to_owned()),
        },
        Op::Lock => {
            if let Some(lock) = &serving.limits.lock {
                lock.close();
                // Locked, nothing runs: shells, background commands and MCP calls started while
                // it was open stop too.
                shared.stop_all();
                shared.jobs.cancel_all();
            }
            Answer::Lock(serving.limits.lock_state(now))
        }
    }
}

/// Where an op that runs something works, as it names it.
#[derive(Clone, Copy)]
enum Place<'a> {
    /// A file that exists.
    Read(&'a str),
    /// A file a tool may create or replace.
    Write(&'a str),
    /// A folder a command runs in; `.` is the chat's first folder.
    Folder(&'a str),
}

/// The checks every op that runs something passes before it does, in this order: every one of the
/// chat's `folders` is still shared here (a server can't widen what this machine serves), `place`
/// resolves inside them or the chat's scratch folder (`scratch`, made here, never the first, and
/// only beside folders of its own) and, for a folder, is one, then the asks. Unless `approved`, a protected
/// path (a name that usually holds secrets, or inside `.git`) answers `NeedsApproval`, which only
/// the user may allow, and else a tool whose policy asks (`ask`) answers `PolicyAsks`, which
/// whoever decides the agent's asks may allow. So a call that can't run is refused without asking
/// anyone. (The answer is boxed: it is the largest thing a Result here would carry.)
fn gate(
    roots: &Roots,
    data_dir: &Path,
    (folders, scratch): (&[String], Option<&Path>),
    place: Place<'_>,
    (ask, approved): (bool, bool),
) -> Result<fs_scope::ScopedPath, Box<Answer>> {
    if let Some(folder) = folders
        .iter()
        .find(|folder| !roots.allows(Path::new(folder)))
    {
        return Err(Box::new(Answer::Refused(folders::not_shared(folder))));
    }
    let mut reach = folders.to_vec();
    if !folders.is_empty()
        && let Some(scratch) = scratch.and_then(Path::to_str)
    {
        reach.push(scratch.to_owned());
    }
    let scoped = match place {
        Place::Write(path) => fs_scope::resolve_for_writing(&reach, data_dir, path),
        Place::Read(path) | Place::Folder(path) => fs_scope::resolve(&reach, data_dir, path),
    }
    .map_err(|why| Box::new(Answer::Refused(why)))?;
    if matches!(place, Place::Folder(_)) && !scoped.path().is_dir() {
        return Err(Box::new(Answer::Refused(format!(
            "{} is not a folder",
            scoped.path().display()
        ))));
    }
    if scoped.is_protected() && !approved {
        return Err(Box::new(Answer::NeedsApproval));
    }
    if ask && !approved {
        return Err(Box::new(Answer::PolicyAsks));
    }
    Ok(scoped)
}

/// The text of the file at `path` in `folders`, for `ReadText`; otherwise why not, for the model.
/// A protected name is refused outright: no one is asked, since it would be read in full.
fn read_text(folders: &[String], data_dir: &Path, path: &str) -> Result<String, String> {
    let scoped = fs_scope::resolve(folders, data_dir, path)?;
    let shown = scoped.path().display().to_string();
    if scoped.is_protected() {
        return Err(format!(
            "{shown} has a name that usually holds secrets; it isn't read as input"
        ));
    }
    let io = |err: std::io::Error| format!("{shown}: {err}");
    let mut file = file_tools::open_regular(scoped.path(), "an input is a file").map_err(io)??;
    let size = file.metadata().map_err(io)?.len();
    if size > MAX_READ_TEXT_BYTES {
        return Err(format!(
            "{shown} is {size} bytes, over the {} MB an input may be",
            MAX_READ_TEXT_BYTES >> 20
        ));
    }
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut file, &mut bytes).map_err(io)?;
    if bytes.contains(&0) {
        return Err(format!("{shown} looks binary (it has NUL bytes)"));
    }
    let text = String::from_utf8(bytes).map_err(|_| format!("{shown} isn't UTF-8 text"))?;
    let encoded = serde_json::to_string(&text).map_or(usize::MAX, |json| json.len());
    if encoded > MAX_READ_TEXT_ANSWER_BYTES {
        return Err(format!(
            "{shown} holds too many characters that need escaping to send whole"
        ));
    }
    Ok(text)
}

/// Stops the background command, shell or MCP call running for tool call `call_id`; whether one
/// was. A background command running for it is all there is; otherwise the shells and MCP calls
/// are both told, so whichever starts later doesn't (`Shells::cancel`), a background command
/// among them (`Jobs::start`).
fn cancel(shared: &Shared, call_id: &str) -> bool {
    if shared.jobs.cancel(call_id) {
        return true;
    }
    let shell = shared.shells.cancel(call_id);
    let mcp = shared.mcp_calls.cancel(call_id);
    let cell = shared.kernels.cancel(call_id);
    let wait = shared.terminals.cancel(call_id);
    shell || mcp || cell || wait
}

/// Why a machine without a lock refuses to unlock: for the client.
const NO_LOCK: &str = "this machine has no lock; turn it on there with `director-machine lock on`";

/// Why the server's own disk refuses an MCP call: for the model.
const NO_MCP: &str = "MCP servers run only on their owner's machines, through director-machine";
const NO_HARNESS: &str = "harnesses run only on their owner's machines, through director-machine";
/// Why the server's own disk refuses `Update`: only a `director-machine` replaces itself.
const NO_UPDATE: &str = "only the director-machine program updates itself";

/// Stops what runs here once the lock's window has ended by `now`, as Lock now does: shells,
/// MCP calls, harnesses, kernels, terminals and background commands, once per window. Checked
/// at every request, every message from the server (pings included, every 30 s) and every look
/// at the config, so nothing a server started goes on long on a locked machine.
pub fn end_if_locked(shared: &Shared, now: Instant) {
    let Ok(serving) = shared.serving() else {
        return;
    };
    if serving
        .limits
        .lock
        .as_ref()
        .is_some_and(|lock| lock.window_ended(now))
    {
        shared.stop_all();
        shared.jobs.cancel_all();
    }
}

/// Whether `op` waits while the machine is locked: everything that reads files, runs a tool or
/// changes the disk. Listing and checking folders, stopping a shell, forgetting a background
/// command's end, model calls and the lock's own ops don't.
fn needs_unlock(op: &Op) -> bool {
    match op {
        Op::Run { .. }
        | Op::McpCall { .. }
        | Op::LoadContext { .. }
        | Op::MakeFolder { .. }
        | Op::ReadText { .. }
        | Op::Python { .. }
        | Op::Terminal { .. }
        | Op::Transcripts
        | Op::ReadTranscript { .. }
        | Op::Harness { .. } => true,
        // The lock stops a running harness, at Lock now or its window's end; one that got past
        // that still can't be steered.
        Op::HarnessWrite { .. } => true,
        Op::ListFolder { .. }
        | Op::CheckFolders { .. }
        | Op::Cancel { .. }
        | Op::Forget { .. }
        | Op::EndSessions { .. }
        | Op::Model { .. }
        | Op::UnlockStart
        | Op::UnlockFinish { .. }
        | Op::Lock => false,
        // The program answers it before it gets here, with its own check of the lock.
        Op::Update { .. } => false,
    }
}

/// The answer to `op` from a machine that serves nothing now (`Shared::refuse_all`), or won't
/// take it now (too many at once), saying `why`.
pub fn refusal(op: Op, why: String) -> Answer {
    match op {
        Op::ListFolder { .. } => Answer::Folders(Err(why)),
        Op::CheckFolders { .. } => Answer::Checked(Err(why)),
        Op::LoadContext { .. } => Answer::Context(Err(why)),
        Op::MakeFolder { .. } => Answer::Made(Err(why)),
        Op::UnlockStart => Answer::Challenge(Err(why)),
        Op::Transcripts => Answer::Transcripts(Err(why)),
        Op::ReadTranscript { .. } => Answer::Transcript(Err(why)),
        // A refused write leaves the harness as it was: it isn't served.
        Op::HarnessWrite { .. } => Answer::Written(false),
        // Answered before serving is looked at.
        Op::EndSessions { .. } => Answer::Forgot,
        Op::Run { .. }
        | Op::Cancel { .. }
        | Op::Forget { .. }
        | Op::McpCall { .. }
        | Op::Model { .. }
        | Op::Harness { .. }
        | Op::UnlockFinish { .. }
        | Op::ReadText { .. }
        | Op::Python { .. }
        | Op::Terminal { .. }
        | Op::Update { .. }
        | Op::Lock => Answer::Refused(why),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;

    use super::*;

    /// A chat folder `ws`, resolved, and what serves it: any folder, keeping the serving
    /// program's `data` directory beside it out of reach.
    fn tree() -> (tempfile::TempDir, PathBuf, Shared) {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("ws")).unwrap();
        fs::create_dir_all(root.path().join("data")).unwrap();
        let ws = dunce::canonicalize(root.path().join("ws")).unwrap();
        let data = Shared::new(
            dunce::canonicalize(root.path().join("data")).unwrap(),
            Roots::All,
        );
        (root, ws, data)
    }

    /// Only the director-machine program replaces itself: the server's own disk refuses an
    /// update, whatever `force` says.
    #[test]
    fn serve_refuses_an_update() {
        let (_root, _ws, shared) = tree();
        let update = Op::Update {
            sha256: "ab".repeat(32),
            force: true,
        };
        assert!(matches!(serve(update, &shared), Answer::Refused(why) if why == NO_UPDATE));
        // Its answers, as a machine writes them.
        let busy = Answer::Busy(Running {
            jobs: 1,
            terminals: 2,
            ..Running::default()
        });
        assert_eq!(
            serde_json::to_value(&busy).unwrap(),
            serde_json::json!({ "answer": "busy", "value": { "shells": 0, "jobs": 1,
                "harnesses": 0, "kernels": 0, "terminals": 2 } })
        );
        assert_eq!(
            serde_json::to_value(Answer::Updated).unwrap(),
            serde_json::json!({ "answer": "updated" })
        );
    }

    /// A `python_run` cell in chat 1's kernel, its policy asking or not, in folder `ws`.
    fn python(ws: &Path, code: &str, ask: bool) -> Op {
        Op::Python {
            call_id: "py".to_owned(),
            owner: "chat-1".to_owned(),
            folders: vec![ws.to_str().unwrap().to_owned()],
            code: code.into(),
            timeout_secs: 30,
            ask,
            approved: false,
            scratch: None,
        }
    }

    /// A `terminal_send` to chat 1's terminal, its policy asking or not, in folder `ws`.
    fn terminal(ws: &Path, keys: &[&str], ask: bool) -> Op {
        Op::Terminal {
            call_id: "term".to_owned(),
            owner: "chat-1".to_owned(),
            folders: vec![ws.to_str().unwrap().to_owned()],
            keys: keys.iter().map(|key| (*key).to_owned()).collect(),
            wait_ms: 15_000,
            ask,
            approved: false,
        }
    }

    /// A machine serves one poll's requests at once, so a Stop's `Cancel` can come before the
    /// cell or send it stops: that one doesn't start, and nothing is opened for it.
    #[test]
    fn a_cancel_before_its_cell_or_terminal_send_starts_stops_it() {
        let (_root, ws, data) = tree();
        for (call_id, op) in [
            ("py", python(&ws, "1", false)),
            ("term", terminal(&ws, &["echo hi", "Enter"], false)),
        ] {
            let cancel = Op::Cancel {
                call_id: call_id.to_owned(),
            };
            assert!(matches!(serve(cancel, &data), Answer::Cancelled(false)));
            match serve(op, &data) {
                Answer::Ran(outcome) => assert!(
                    outcome.is_error && outcome.output.contains("stopped by the user"),
                    "{call_id}: {outcome:?}"
                ),
                Answer::Refused(why) => assert!(why.contains("stopped by the user"), "{why}"),
                other => panic!("{call_id}: {other:?}"),
            }
        }
        assert!(data.kernels.owners().is_empty() && data.terminals.owners().is_empty());
    }

    /// Keys go to the chat's terminal in its first folder; it asks as a `Run` asks, refuses an
    /// Enter for a line typed earlier, and ends with its chat and when the shell is turned off.
    #[test]
    fn a_terminal_send_types_into_the_chats_terminal_and_ends_with_its_chat() {
        let (_root, ws, data) = tree();
        let ran = |op| match serve(op, &data) {
            Answer::Ran(outcome) => outcome.output,
            other => panic!("{other:?}"),
        };
        let shown = ran(terminal(&ws, &["echo in-the-terminal", "Enter"], false));
        assert!(
            shown.lines().any(|line| line == "in-the-terminal"),
            "{shown}"
        );
        assert!(matches!(
            serve(terminal(&ws, &["ls"], true), &data),
            Answer::PolicyAsks
        ));
        ran(terminal(&ws, &["typed later"], false));
        match serve(terminal(&ws, &["Enter"], false), &data) {
            Answer::Refused(why) => assert!(why.starts_with("refused: text typed"), "{why}"),
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            serve(
                Op::EndSessions {
                    owner: "chat-1".to_owned()
                },
                &data
            ),
            Answer::Forgot
        ));
        assert!(data.terminals.owners().is_empty());

        ran(terminal(&ws, &["echo again", "Enter"], false));
        let off = Limits {
            shell: false,
            lock: None,
        };
        data.reload(Roots::All, off);
        assert!(
            data.terminals.owners().is_empty(),
            "the shell turned off ends it"
        );
        match serve(terminal(&ws, &["ls", "Enter"], false), &data) {
            Answer::Refused(why) => assert!(why.contains("director-machine shell on"), "{why}"),
            other => panic!("{other:?}"),
        }
    }

    /// A cell runs in its chat's kernel in its first folder, asks as a `Run` asks, is refused
    /// with the shell off, and its kernel ends with its chat, with a lock, and with the shell.
    #[test]
    fn python_runs_in_the_chats_kernel_asks_as_run_does_and_ends_with_its_chat() {
        let (_root, ws, data) = tree();
        fs::write(ws.join("data.txt"), "from the folder").unwrap();
        let ran = |op| match serve(op, &data) {
            Answer::Ran(outcome) => outcome,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            ran(python(&ws, "x = open('data.txt').read()\nx", false)),
            Outcome::ok("'from the folder'".into())
        );
        assert_eq!(
            ran(python(&ws, "x[:4]", false)),
            Outcome::ok("'from'".into())
        );
        assert!(matches!(
            serve(python(&ws, "x", true), &data),
            Answer::PolicyAsks
        ));
        let mut too_long = python(&ws, "1", false);
        if let Op::Python { timeout_secs, .. } = &mut too_long {
            *timeout_secs = 601;
        }
        assert!(matches!(serve(too_long, &data), Answer::Refused(_)));

        assert!(matches!(
            serve(
                Op::EndSessions {
                    owner: "chat-1".to_owned()
                },
                &data
            ),
            Answer::Forgot
        ));
        assert!(data.kernels.owners().is_empty());
        ran(python(&ws, "y = 1", false));
        let (lock, _, _) = locked(12);
        let locking = Limits {
            shell: true,
            lock: Some(lock),
        };
        data.reload(Roots::All, locking);
        assert!(
            data.kernels.owners().is_empty(),
            "a new lock, locked, ends it"
        );

        data.reload(Roots::All, Limits::default());
        ran(python(&ws, "y = 1", false));
        let off = Limits {
            shell: false,
            lock: None,
        };
        data.reload(Roots::All, off);
        assert!(
            data.kernels.owners().is_empty(),
            "the shell turned off ends it"
        );
        match serve(python(&ws, "1", false), &data) {
            Answer::Refused(why) => assert!(why.contains("director-machine shell on"), "{why}"),
            other => panic!("{other:?}"),
        }
    }

    /// Runs `tool` with `arguments` in chat folder `ws`, with scratch folder `scratch`.
    fn in_scratch(ws: &Path, scratch: &str, tool: &str, arguments: serde_json::Value) -> Op {
        Op::Run {
            call_id: "c1".to_owned(),
            folders: vec![ws.to_str().unwrap().to_owned()],
            tool: tool.to_owned(),
            arguments: arguments.to_string(),
            ask: false,
            approved: false,
            scratch: Some(scratch.into()),
        }
    }

    /// The chat's scratch folder is one more of its folders, never the first, and its commands'
    /// temp folder; another chat's isn't reachable, and the context answer names it.
    #[test]
    fn a_chats_scratch_folder_is_its_own_after_its_folders_and_its_commands_temp_folder() {
        let (root, ws, mut data) = tree();
        data.scratch = Scratch::in_root(root.path().join(crate::scratch::ROOT));
        let mine = data.scratch.folder("s-1").unwrap();
        let theirs = data.scratch.folder("s-2").unwrap();
        let ran = |op| match serve(op, &data) {
            Answer::Ran(outcome) => outcome,
            other => panic!("{other:?}"),
        };
        let note = mine.join("note.txt");
        let written = ran(in_scratch(
            &ws,
            "s-1",
            "write_file",
            serde_json::json!({ "path": note.to_str().unwrap(), "content": "x" }),
        ));
        assert!(!written.is_error && note.is_file(), "{written:?}");
        // A relative path is still the first folder's.
        let relative = ran(in_scratch(
            &ws,
            "s-1",
            "write_file",
            serde_json::json!({ "path": "rel.txt", "content": "x" }),
        ));
        assert!(!relative.is_error && ws.join("rel.txt").is_file());
        let other = theirs.join("note.txt");
        let refused = serve(
            in_scratch(
                &ws,
                "s-1",
                "write_file",
                serde_json::json!({ "path": other.to_str().unwrap(), "content": "x" }),
            ),
            &data,
        );
        assert!(matches!(refused, Answer::Refused(_)), "{refused:?}");
        assert!(!other.exists());
        #[cfg(unix)]
        {
            let echoed = ran(in_scratch(
                &ws,
                "s-1",
                "shell",
                serde_json::json!({ "command": "pwd; echo \"$TMPDIR\"" }),
            ));
            let lines: Vec<&str> = echoed.output.lines().collect();
            assert!(lines.contains(&ws.to_str().unwrap()), "{lines:?}");
            assert!(lines.contains(&mine.to_str().unwrap()), "{lines:?}");
        }
        let load = |scratch: &str| match serve(
            Op::LoadContext {
                folders: vec![ws.to_str().unwrap().to_owned()],
                scratch: Some(scratch.to_owned()),
            },
            &data,
        ) {
            Answer::Context(Ok(loaded)) => loaded,
            other => panic!("{other:?}"),
        };
        assert_eq!(load("s-1").scratch.as_deref(), mine.to_str());
        let bad = load("../s-2");
        assert_eq!(bad.scratch, None);
        assert!(
            bad.skipped.iter().any(|why| why.contains("scratch")),
            "{:?}",
            bad.skipped
        );
    }

    fn write(ws: &Path, path: &str, ask: bool, approved: bool) -> Op {
        Op::Run {
            call_id: "c1".to_owned(),
            folders: vec![ws.to_str().unwrap().to_owned()],
            tool: "write_file".to_owned(),
            arguments: serde_json::json!({ "path": path, "content": "x" }).to_string(),
            ask,
            approved,
            scratch: None,
        }
    }

    /// `ReadText` reads a text file in the folders whole, and refuses what it mustn't read: a
    /// protected name (asking no one), a binary file, one past 4 MB, or one outside the folders.
    #[test]
    fn read_text_reads_a_text_file_whole_and_refuses_secrets_binaries_and_big_files() {
        let (root, ws, data) = tree();
        let read = |path: &str| {
            serve(
                Op::ReadText {
                    folders: vec![ws.to_str().unwrap().to_owned()],
                    path: path.to_owned(),
                },
                &data,
            )
        };
        fs::write(ws.join("items.jsonl"), "\"a\"\n\"b\"\n").unwrap();
        assert!(
            matches!(read("items.jsonl"), Answer::Ran(Outcome { output, is_error: false }) if output == "\"a\"\n\"b\"\n")
        );
        fs::write(ws.join(".env"), "KEY=1").unwrap();
        fs::write(ws.join("b.bin"), b"PNG\x00").unwrap();
        let big = fs::File::create(ws.join("big.txt")).unwrap();
        big.set_len(MAX_READ_TEXT_BYTES + 1).unwrap();
        fs::write(root.path().join("outside.txt"), "x").unwrap();
        // Under 4 MB, but past 6 MB written as JSON: each control character takes six bytes.
        fs::write(ws.join("escaped.txt"), "\u{1}".repeat(2 << 20)).unwrap();
        for (path, said) in [
            (".env", "usually holds secrets"),
            ("b.bin", "looks binary"),
            ("big.txt", "over the 4 MB"),
            ("escaped.txt", "need escaping"),
            ("../outside.txt", "outside"),
        ] {
            match read(path) {
                Answer::Refused(why) => assert!(why.contains(said), "{path}: {why}"),
                other => panic!("{path}: {other:?}"),
            }
        }
    }

    /// A machine answers `PolicyAsks` when only the policy stops a call and `NeedsApproval` for a
    /// protected path, asked or not. A server from before that, which asked for the difference
    /// with `policy_asks_apart`, still reads: a rollback keeps working.
    #[test]
    fn a_policy_ask_is_told_apart_from_a_protected_path() {
        let (_root, ws, data) = tree();
        let asked = serve(write(&ws, "a.txt", true, false), &data);
        assert!(matches!(asked, Answer::PolicyAsks), "{asked:?}");
        for (path, ask) in [(".env", true), (".env", false), (".git/config", true)] {
            let answer = serve(write(&ws, path, ask, false), &data);
            assert!(
                matches!(answer, Answer::NeedsApproval),
                "{path}: {answer:?}"
            );
        }
        assert!(!ws.join("a.txt").exists() && !ws.join(".env").exists());

        let older: Op = serde_json::from_value(serde_json::json!({
            "op": "run", "call_id": "c1", "folders": [], "tool": "write_file",
            "arguments": "{}", "ask": true, "approved": false, "policy_asks_apart": true,
        }))
        .unwrap();
        assert!(matches!(older, Op::Run { ask: true, .. }));
    }

    #[test]
    fn a_call_runs_only_once_its_path_is_allowed_and_any_asking_is_done() {
        let (_root, ws, data) = tree();
        let refused = |answer| match answer {
            Answer::Refused(why) => why,
            other => panic!("{other:?}"),
        };

        // A path outside the folders is refused before anyone is asked.
        let why = refused(serve(write(&ws, "../out.txt", true, false), &data));
        assert!(why.contains("outside the chat's folders"), "{why}");

        // Asking, by the server's policy or for a protected name, runs nothing.
        for (path, ask, protected) in [
            ("a.txt", true, false),
            (".env", false, true),
            (".git/config", false, true),
        ] {
            let answer = serve(write(&ws, path, ask, false), &data);
            assert!(
                match protected {
                    true => matches!(answer, Answer::NeedsApproval),
                    false => matches!(answer, Answer::PolicyAsks),
                },
                "{path}: {answer:?}"
            );
            assert!(!ws.join(path).exists(), "{path}");
        }

        // Approved, or allowed and not protected, it runs.
        for (path, ask, approved) in [("a.txt", true, true), (".env", false, true)] {
            let answer = serve(write(&ws, path, ask, approved), &data);
            assert!(
                matches!(
                    answer,
                    Answer::Ran(Outcome {
                        is_error: false,
                        ..
                    })
                ),
                "{path}"
            );
            assert_eq!(fs::read_to_string(ws.join(path)).unwrap(), "x");
        }
        let answer = serve(write(&ws, "b.txt", false, false), &data);
        assert!(matches!(
            answer,
            Answer::Ran(Outcome {
                is_error: false,
                ..
            })
        ));

        // A call this machine can't parse is refused, whoever approved it.
        let mut bad = write(&ws, "a.txt", false, true);
        if let Op::Run { arguments, .. } = &mut bad {
            *arguments = "{}".to_owned();
        }
        assert!(refused(serve(bad, &data)).contains("missing field"));
        let mut unknown = write(&ws, "a.txt", false, true);
        if let Op::Run { tool, .. } = &mut unknown {
            *tool = "format_disk".to_owned();
        }
        assert!(refused(serve(unknown, &data)).contains("update director-machine"));

        // A folder the machine doesn't share is refused, whatever the server sends with the call.
        data.reload(
            Roots::Under(vec![data.data_dir.parent().unwrap().join("other")]),
            Limits::default(),
        );
        let why = refused(serve(write(&ws, "c.txt", false, true), &data));
        assert!(why.contains("isn't shared on this machine"), "{why}");
        assert!(!ws.join("c.txt").exists());
    }

    #[test]
    fn requests_and_replies_cross_as_json_and_an_unknown_op_is_refused_when_read() {
        let request = Request {
            id: 7,
            op: Op::Run {
                call_id: "c1".to_owned(),
                folders: vec!["/w".to_owned()],
                tool: "read_file".to_owned(),
                arguments: r#"{"path":"a"}"#.to_owned(),
                ask: false,
                approved: true,
                scratch: None,
            },
        };
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            serde_json::json!({ "id": 7, "op": "run", "call_id": "c1", "folders": ["/w"],
                                "tool": "read_file", "arguments": "{\"path\":\"a\"}",
                                "ask": false, "approved": true })
        );
        for op in [
            Op::ListFolder { path: None },
            Op::CheckFolders {
                folders: vec!["/w".to_owned()],
            },
            Op::Cancel {
                call_id: "c1".to_owned(),
            },
            Op::Forget {
                call_ids: vec!["job-1".to_owned()],
            },
            Op::McpCall {
                call_id: "c2".to_owned(),
                tool: "mcp__github__search".to_owned(),
                arguments: r#"{"q":"x"}"#.to_owned(),
                ask: true,
                approved: false,
            },
            Op::LoadContext {
                folders: vec!["/w".to_owned()],
                scratch: None,
            },
            Op::MakeFolder {
                parent: "/w".to_owned(),
                name: "repo".to_owned(),
            },
            Op::ReadText {
                folders: vec!["/w".to_owned()],
                path: "items.jsonl".to_owned(),
            },
            Op::Python {
                call_id: "c3".to_owned(),
                owner: "chat-1".to_owned(),
                folders: vec!["/w".to_owned()],
                code: "1 + 1".into(),
                timeout_secs: 120,
                ask: false,
                approved: false,
                scratch: None,
            },
            Op::EndSessions {
                owner: "chat-1".to_owned(),
            },
            Op::Terminal {
                call_id: "c4".to_owned(),
                owner: "chat-1".to_owned(),
                folders: vec!["/w".to_owned()],
                keys: vec!["ls".to_owned(), "Enter".to_owned()],
                wait_ms: 2_000,
                ask: false,
                approved: false,
            },
            Op::UnlockStart,
            Op::Lock,
            Op::Update {
                sha256: "ab".repeat(32),
                force: false,
            },
            request.op,
        ] {
            let json = serde_json::to_string(&Request { id: 1, op }).unwrap();
            let back: Request = serde_json::from_str(&json).unwrap();
            assert_eq!(serde_json::to_string(&back).unwrap(), json);
        }
        let unknown = serde_json::json!({ "id": 2, "op": "format_disk" });
        assert!(serde_json::from_value::<Request>(unknown).is_err());
        // On the link, each is one message, tagged with its type.
        let written = ToMachine::Request(Request {
            id: 3,
            op: Op::ListFolder { path: None },
        });
        let json = serde_json::to_value(&written).unwrap();
        assert_eq!(
            json,
            serde_json::json!({ "type": "request", "id": 3, "op": "list_folder", "path": null })
        );
        let Ok(ToMachine::Request(back)) = serde_json::from_value(json) else {
            panic!("a request");
        };
        assert!(back.id == 3 && matches!(back.op, Op::ListFolder { path: None }));
        let unknown = serde_json::json!({ "type": "format", "id": 2 });
        assert!(serde_json::from_value::<ToMachine>(unknown).is_err());
        let complete = ToMachine::Request(Request {
            id: 4,
            op: Op::Model {
                call: ModelCall::Complete {
                    body: r#"{"model":"m"}"#.to_owned(),
                },
            },
        });
        for written in [
            complete,
            ToMachine::Request(Request {
                id: 5,
                op: Op::Model {
                    call: ModelCall::List,
                },
            }),
            ToMachine::Abort { id: 4 },
        ] {
            let json = serde_json::to_string(&written).unwrap();
            let back: ToMachine = serde_json::from_str(&json).unwrap();
            assert_eq!(serde_json::to_string(&back).unwrap(), json);
        }
        let shares = vec![
            SharedFolder {
                path: "/home/ann".to_owned(),
                whole_drive: false,
            },
            SharedFolder {
                path: "/".to_owned(),
                whole_drive: true,
            },
        ];
        for sent in [
            FromMachine::Hello {
                models: Some(Offered {
                    window: Some(32_768),
                }),
                shares: shares.clone(),
                lock: LockState::Unlocked { for_secs: 60 },
                build: Some(Build {
                    target: "linux-x86_64".to_owned(),
                    sha256: "ab".repeat(32),
                }),
                hardware: Some(Hardware {
                    os: "windows".to_owned(),
                    cpu: "AMD Ryzen 9 7950X 16-Core Processor".to_owned(),
                    cores: 32,
                    memory_bytes: 64 << 30,
                    gpus: vec![Gpu {
                        name: "NVIDIA GeForce RTX 4090".to_owned(),
                        memory_bytes: 24_564 << 20,
                    }],
                }),
            },
            FromMachine::Hello {
                models: None,
                shares: vec![],
                lock: LockState::Off,
                build: None,
                hardware: None,
            },
            FromMachine::Changed {
                shares,
                lock: LockState::Locked,
            },
            FromMachine::Changed {
                shares: vec![],
                lock: LockState::Off,
            },
            FromMachine::Mcp {
                servers: vec![McpServer {
                    name: "github".to_owned(),
                    tools: vec![McpTool {
                        name: "mcp__github__search".to_owned(),
                        description: "Searches.".to_owned(),
                        input_schema: serde_json::json!({ "type": "object" }),
                    }],
                    problems: vec!["x: skipped".to_owned()],
                }],
            },
            FromMachine::Free {
                free: false,
                why: Some("on battery".to_owned()),
            },
            FromMachine::Free {
                free: true,
                why: None,
            },
            FromMachine::Head {
                id: 4,
                status: 429,
                event_stream: false,
                retry_after_secs: Some(7),
            },
            FromMachine::End {
                id: 4,
                error: Some("reset".to_owned()),
            },
        ] {
            let json = serde_json::to_string(&sent).unwrap();
            let back: FromMachine = serde_json::from_str(&json).unwrap();
            assert_eq!(serde_json::to_string(&back).unwrap(), json);
        }
        // A hello without shares, lock, build or hardware reads with their defaults.
        let old = serde_json::json!({ "type": "hello", "models": null });
        assert!(matches!(
            serde_json::from_value(old).unwrap(),
            FromMachine::Hello {
                models: None,
                shares,
                lock: LockState::Off,
                build: None,
                hardware: None,
            }
                if shares.is_empty()
        ));
        // A model call's body: its id, then its bytes; too short to hold an id, it is refused.
        let frame = body_frame(0x0102_0304_0506_0708, b"data: {}\n\n");
        assert_eq!(&frame[..8], &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(
            read_body_frame(&frame),
            Some((0x0102_0304_0506_0708, &b"data: {}\n\n"[..]))
        );
        assert_eq!(read_body_frame(&body_frame(9, b"")), Some((9, &b""[..])));
        assert_eq!(read_body_frame(&[0; 7]), None);

        let reply = Reply {
            id: 7,
            answer: Answer::Ran(Outcome::ok("hi".to_owned())),
        };
        assert_eq!(
            serde_json::to_value(&reply).unwrap(),
            serde_json::json!({ "id": 7, "answer": "ran",
                                "value": { "output": "hi", "is_error": false } })
        );
        let json = serde_json::to_string(&FromMachine::Reply(reply)).unwrap();
        let Ok(FromMachine::Reply(reply)) = serde_json::from_str(&json) else {
            panic!("a reply");
        };
        assert_eq!(reply.id, 7);
        assert!(matches!(&reply.answer, Answer::Ran(outcome) if outcome.output == "hi"));
        let listing = FolderListing {
            path: "/w".to_owned(),
            folders: vec!["src".to_owned()],
            truncated: false,
        };
        for answer in [
            Answer::Folders(Ok(listing)),
            Answer::Folders(Err("no".to_owned())),
            Answer::Checked(Ok(vec!["/w".to_owned()])),
            Answer::Checked(Err("no".to_owned())),
            reply.answer,
            Answer::NeedsApproval,
            Answer::Refused("no".to_owned()),
            Answer::Cancelled(true),
            Answer::Context(Ok(LoadedContext {
                instructions: vec![LoadedFile {
                    path: "/w/AGENTS.md".to_owned(),
                    text: "hi".to_owned(),
                    cut: false,
                }],
                skills: vec![SkillRef {
                    name: "n".to_owned(),
                    description: "d".to_owned(),
                    path: "/w/.agents/skills/n/SKILL.md".to_owned(),
                }],
                agent_types: vec![LoadedFile {
                    path: "/w/.claude/agents/t.md".to_owned(),
                    text: "---\nname: t\n---\nDo.".to_owned(),
                    cut: false,
                }],
                skipped: vec!["/w/x: no".to_owned()],
                scratch: Some("/tmp/director-scratch/s-1".to_owned()),
            })),
            Answer::Context(Err("no".to_owned())),
            Answer::Made(Ok("/w/repo".to_owned())),
            Answer::Made(Err("no".to_owned())),
            Answer::NeedsUnlock,
            Answer::Challenge(Err("no".to_owned())),
            Answer::Lock(LockState::Locked),
        ] {
            let json = serde_json::to_string(&Reply { id: 1, answer }).unwrap();
            let back: Reply = serde_json::from_str(&json).unwrap();
            assert_eq!(serde_json::to_string(&back).unwrap(), json);
        }
    }

    #[test]
    fn with_the_shell_off_a_shell_call_is_refused_and_the_file_tools_still_run() {
        let (_root, ws, data) = tree();
        fs::write(ws.join("a.txt"), "hi").unwrap();
        let run = |tool: &str, arguments: serde_json::Value| Op::Run {
            call_id: "c1".to_owned(),
            folders: vec![ws.to_str().unwrap().to_owned()],
            tool: tool.to_owned(),
            arguments: arguments.to_string(),
            ask: false,
            approved: true,
            scratch: None,
        };
        let shell = || run("shell", serde_json::json!({ "command": "echo ran" }));
        let read = || run("read_file", serde_json::json!({ "path": "a.txt" }));
        assert!(matches!(
            serve(shell(), &data),
            Answer::Ran(Outcome {
                is_error: false,
                ..
            })
        ));
        // Off, even approved: refused, saying how to turn it back on; nothing runs.
        data.reload(
            Roots::All,
            Limits {
                shell: false,
                lock: None,
            },
        );
        match serve(shell(), &data) {
            Answer::Refused(why) => assert!(why.contains("director-machine shell on"), "{why}"),
            other => panic!("{other:?}"),
        }
        match serve(read(), &data) {
            Answer::Ran(outcome) => assert!(outcome.output.contains("hi"), "{outcome:?}"),
            other => panic!("{other:?}"),
        }
        // On again, with no restart.
        data.reload(Roots::All, Limits::default());
        assert!(matches!(serve(shell(), &data), Answer::Ran(_)));
    }

    /// A lock for `http://localhost:7787` opened by one passkey, with the soft authenticator
    /// that holds it and the passkey as the account keeps it.
    pub(crate) fn locked(
        hours: u32,
    ) -> (
        Arc<Lock>,
        crate::lock::soft::SoftPasskey,
        webauthn_rs::prelude::Passkey,
    ) {
        let server = "http://localhost:7787";
        let (soft, passkey) = crate::lock::soft::SoftPasskey::enroll(server);
        let lock = Lock::new(server, vec![passkey.clone()], hours, 0).unwrap();
        (Arc::new(lock), soft, passkey)
    }

    /// Unlocks `data`'s lock with `soft`, through the ops a server sends.
    /// Each request and answer crosses as JSON, as on a link.
    pub(crate) fn unlock(data: &Shared, soft: &mut crate::lock::soft::SoftPasskey) -> Answer {
        let across = |answer: Answer| -> Answer {
            serde_json::from_str(&serde_json::to_string(&answer).unwrap()).unwrap()
        };
        let Answer::Challenge(Ok(challenge)) = across(serve(Op::UnlockStart, data)) else {
            panic!("a challenge");
        };
        let options = serde_json::to_value(&challenge.options).unwrap();
        let finish = serde_json::json!({
            "op": "unlock_finish",
            "challenge": challenge.id,
            "credential": soft.sign(&options),
        });
        across(serve(serde_json::from_value(finish).unwrap(), data))
    }

    #[test]
    fn a_locked_machine_runs_nothing_until_its_owners_passkey_unlocks_it() {
        let (_root, ws, data) = tree();
        fs::write(ws.join("AGENTS.md"), "hi").unwrap();
        let (lock, mut soft, _) = locked(12);
        let limits = Limits {
            shell: true,
            lock: Some(lock),
        };
        data.reload(Roots::All, limits);
        let ws_str = ws.to_str().unwrap().to_owned();
        let gated = || {
            vec![
                write(&ws, "a.txt", false, true),
                Op::Run {
                    call_id: "c2".to_owned(),
                    folders: vec![ws_str.clone()],
                    tool: "shell".to_owned(),
                    arguments: r#"{"command":"echo ran"}"#.to_owned(),
                    ask: false,
                    approved: true,
                    scratch: None,
                },
                Op::McpCall {
                    call_id: "c3".to_owned(),
                    tool: "mcp__fake__echo".to_owned(),
                    arguments: "{}".to_owned(),
                    ask: false,
                    approved: true,
                },
                Op::LoadContext {
                    folders: vec![ws_str.clone()],
                    scratch: None,
                },
                Op::MakeFolder {
                    parent: ws_str.clone(),
                    name: "repo".to_owned(),
                },
                Op::ReadText {
                    folders: vec![ws_str.clone()],
                    path: "a.txt".to_owned(),
                },
                python(&ws, "1", false),
                terminal(&ws, &["echo hi", "Enter"], false),
            ]
        };
        // Locked: approved or not, nothing runs, loads or is made.
        for op in gated() {
            assert!(matches!(serve(op, &data), Answer::NeedsUnlock));
        }
        assert!(!ws.join("a.txt").exists() && !ws.join("repo").exists());
        // Listing, checking folders and stopping a shell still answer.
        assert!(matches!(
            serve(
                Op::ListFolder {
                    path: Some(ws_str.clone())
                },
                &data
            ),
            Answer::Folders(Ok(_))
        ));
        assert!(matches!(
            serve(
                Op::CheckFolders {
                    folders: vec![ws_str.clone()]
                },
                &data
            ),
            Answer::Checked(Ok(_))
        ));
        let cancel = Op::Cancel {
            call_id: "c1".to_owned(),
        };
        assert!(matches!(serve(cancel, &data), Answer::Cancelled(false)));

        // Unlocked by the pinned passkey: everything runs.
        let answer = unlock(&data, &mut soft);
        assert!(
            matches!(answer, Answer::Lock(LockState::Unlocked { for_secs }) if for_secs == 12 * 3600),
            "{answer:?}"
        );
        for op in gated() {
            let answer = serve(op, &data);
            assert!(!matches!(answer, Answer::NeedsUnlock), "{answer:?}");
        }
        assert!(ws.join("a.txt").exists() && ws.join("repo").is_dir());

        // A share change keeps the unlock; another lock starts locked.
        let current = data.serving().unwrap().limits.clone();
        data.reload(Roots::Under(vec![ws.clone()]), current.clone());
        assert!(!matches!(
            serve(write(&ws, "b.txt", false, true), &data),
            Answer::NeedsUnlock
        ));
        let (other, _, _) = locked(12);
        data.reload(
            Roots::All,
            Limits {
                shell: true,
                lock: Some(other),
            },
        );
        assert!(matches!(
            serve(write(&ws, "c.txt", false, true), &data),
            Answer::NeedsUnlock
        ));

        // Lock now: locked again.
        data.reload(Roots::All, current);
        assert!(!matches!(
            serve(write(&ws, "d.txt", false, true), &data),
            Answer::NeedsUnlock
        ));
        assert!(matches!(
            serve(Op::Lock, &data),
            Answer::Lock(LockState::Locked)
        ));
        assert!(matches!(
            serve(write(&ws, "e.txt", false, true), &data),
            Answer::NeedsUnlock
        ));
    }

    /// Lock now, and a lock pinned again, stop the shells running: locked, nothing runs.
    #[test]
    fn locking_stops_the_shells_running() {
        let (_root, ws, data) = tree();
        let (lock, mut soft, passkey) = locked(12);
        data.reload(
            Roots::All,
            Limits {
                shell: true,
                lock: Some(lock),
            },
        );
        let command = if cfg!(windows) {
            "Set-Content started.txt x; Start-Sleep 60"
        } else {
            "touch started.txt; sleep 60"
        };
        let shell = || Op::Run {
            call_id: "c1".to_owned(),
            folders: vec![ws.to_str().unwrap().to_owned()],
            tool: "shell".to_owned(),
            arguments: serde_json::json!({ "command": command }).to_string(),
            ask: false,
            approved: true,
            scratch: None,
        };
        for lock_now in [true, false] {
            let _ = fs::remove_file(ws.join("started.txt"));
            assert!(matches!(
                unlock(&data, &mut soft),
                Answer::Lock(LockState::Unlocked { .. })
            ));
            let started = Instant::now();
            std::thread::scope(|scope| {
                let running = scope.spawn(|| serve(shell(), &data));
                let deadline = Instant::now() + std::time::Duration::from_secs(20);
                while !ws.join("started.txt").exists() {
                    assert!(Instant::now() < deadline, "the shell didn't start in 20 s");
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                if lock_now {
                    assert!(matches!(
                        serve(Op::Lock, &data),
                        Answer::Lock(LockState::Locked)
                    ));
                } else {
                    let repinned =
                        Lock::new("http://localhost:7787", vec![passkey.clone()], 12, 1).unwrap();
                    data.reload(
                        Roots::All,
                        Limits {
                            shell: true,
                            lock: Some(Arc::new(repinned)),
                        },
                    );
                }
                match running.join().unwrap() {
                    Answer::Ran(outcome) => {
                        assert!(outcome.output.starts_with("stopped"), "{outcome:?}");
                    }
                    other => panic!("{other:?}"),
                }
            });
            assert!(
                started.elapsed() < std::time::Duration::from_secs(40),
                "lock now: {lock_now}"
            );
        }
    }

    /// A `shell_start` call in folder `ws` as job `call_id`, its command sleeping a minute.
    fn start_job(ws: &Path, call_id: &str, ask: bool, approved: bool) -> Op {
        let sleep = if cfg!(windows) {
            "Start-Sleep 60"
        } else {
            "sleep 60"
        };
        Op::Run {
            call_id: call_id.to_owned(),
            folders: vec![ws.to_str().unwrap().to_owned()],
            tool: "shell_start".to_owned(),
            arguments: serde_json::json!({ "command": sleep }).to_string(),
            ask,
            approved,
            scratch: None,
        }
    }

    /// `shell_start` asks first as a shell call does, then answers at once with its job running;
    /// Cancel stops it, and Forget drops its end. The report crosses as JSON.
    #[test]
    fn a_background_command_starts_at_once_and_cancel_and_forget_reach_it() {
        use crate::jobs::JobExit;
        use crate::jobs::tests::ended;

        let (_root, ws, data) = tree();
        assert!(matches!(
            serve(start_job(&ws, "job-1", true, false), &data),
            Answer::PolicyAsks
        ));
        let started = Instant::now();
        assert!(matches!(
            serve(start_job(&ws, "job-1", true, true), &data),
            Answer::Ran(Outcome {
                is_error: false,
                ..
            })
        ));
        assert!(started.elapsed() < std::time::Duration::from_secs(20));
        let cancel = Op::Cancel {
            call_id: "job-1".to_owned(),
        };
        assert!(matches!(serve(cancel, &data), Answer::Cancelled(true)));
        assert_eq!(ended(&data.jobs, "job-1").how, JobExit::Stopped);

        let report = FromMachine::Jobs {
            jobs: data.jobs.snapshot(),
        };
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(
            (&json["type"], &json["jobs"][0]["call_id"]),
            (&serde_json::json!("jobs"), &serde_json::json!("job-1"))
        );
        assert_eq!(
            json["jobs"][0]["ended"]["how"],
            serde_json::json!({ "exit": "stopped" })
        );
        let FromMachine::Jobs { jobs } = serde_json::from_value(json).unwrap() else {
            panic!("a jobs report");
        };
        assert_eq!(jobs, data.jobs.snapshot());

        let forget = Op::Forget {
            call_ids: vec!["job-1".to_owned()],
        };
        assert!(matches!(serve(forget, &data), Answer::Forgot));
        assert!(data.jobs.snapshot().is_empty());
    }

    /// Locking the machine, or turning its shell off, stops its background commands; with the
    /// shell off, none starts.
    #[test]
    fn locking_or_turning_the_shell_off_stops_the_background_commands() {
        use crate::jobs::JobExit;
        use crate::jobs::tests::ended;

        let (_root, ws, data) = tree();
        let (lock, mut soft, _) = locked(12);
        data.reload(
            Roots::All,
            Limits {
                shell: true,
                lock: Some(lock),
            },
        );
        assert!(matches!(
            unlock(&data, &mut soft),
            Answer::Lock(LockState::Unlocked { .. })
        ));
        let ran = |answer| {
            matches!(
                answer,
                Answer::Ran(Outcome {
                    is_error: false,
                    ..
                })
            )
        };
        assert!(ran(serve(start_job(&ws, "job-1", false, true), &data)));
        assert!(matches!(
            serve(Op::Lock, &data),
            Answer::Lock(LockState::Locked)
        ));
        assert_eq!(ended(&data.jobs, "job-1").how, JobExit::Stopped);

        data.reload(Roots::All, Limits::default());
        assert!(ran(serve(start_job(&ws, "job-2", false, true), &data)));
        let off = Limits {
            shell: false,
            lock: None,
        };
        data.reload(Roots::All, off);
        assert_eq!(ended(&data.jobs, "job-2").how, JobExit::Stopped);
        match serve(start_job(&ws, "job-3", false, true), &data) {
            Answer::Refused(why) => assert!(why.contains("director-machine shell on"), "{why}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_reload_with_an_equal_lock_keeps_its_unlock() {
        let (_root, ws, data) = tree();
        let (lock, mut soft, passkey) = locked(12);
        data.reload(
            Roots::All,
            Limits {
                shell: true,
                lock: Some(lock),
            },
        );
        assert!(matches!(
            unlock(&data, &mut soft),
            Answer::Lock(LockState::Unlocked { .. })
        ));
        // The config read again makes a new lock from the same settings: it is the same one.
        let again = Lock::new("http://localhost:7787", vec![passkey.clone()], 12, 0).unwrap();
        data.reload(
            Roots::Under(vec![ws.clone()]),
            Limits {
                shell: false,
                lock: Some(Arc::new(again)),
            },
        );
        assert!(!matches!(
            serve(write(&ws, "a.txt", false, true), &data),
            Answer::NeedsUnlock
        ));
        // Other hours: a changed lock, locked.
        let longer = Lock::new("http://localhost:7787", vec![passkey.clone()], 13, 0).unwrap();
        data.reload(
            Roots::All,
            Limits {
                shell: true,
                lock: Some(Arc::new(longer)),
            },
        );
        assert!(matches!(
            serve(write(&ws, "b.txt", false, true), &data),
            Answer::NeedsUnlock
        ));
        // Pinned again (`lock on`), with the same keys and hours: locked too.
        assert!(matches!(
            unlock(&data, &mut soft),
            Answer::Lock(LockState::Unlocked { .. })
        ));
        let repinned = Lock::new("http://localhost:7787", vec![passkey], 13, 1).unwrap();
        data.reload(
            Roots::All,
            Limits {
                shell: true,
                lock: Some(Arc::new(repinned)),
            },
        );
        assert!(matches!(
            serve(write(&ws, "c.txt", false, true), &data),
            Answer::NeedsUnlock
        ));
    }

    #[test]
    fn without_a_lock_unlocking_is_refused_and_locking_says_off() {
        let (_root, _ws, data) = tree();
        let Answer::Challenge(Err(why)) = serve(Op::UnlockStart, &data) else {
            panic!("refused");
        };
        assert!(why.contains("lock on"), "{why}");
        assert!(matches!(
            serve(Op::Lock, &data),
            Answer::Lock(LockState::Off)
        ));
    }

    #[test]
    fn a_reload_applies_to_the_next_request_and_a_refusal_to_all_but_stopping() {
        let (_root, ws, data) = tree();
        let ws_str = ws.to_str().unwrap().to_owned();
        let list = |data: &Shared| {
            let op = Op::ListFolder {
                path: Some(ws_str.clone()),
            };
            match serve(op, data) {
                Answer::Folders(listed) => listed.map(|listing| listing.path),
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(list(&data), Ok(ws_str.clone()));
        // A request takes the set it starts with: one taken before the reload keeps serving ws.
        let before = data.serving().unwrap();
        data.reload(Roots::Under(vec![]), Limits::default());
        assert!(before.roots.allows(&ws));
        assert!(list(&data).unwrap_err().contains("isn't shared"));
        data.reload(Roots::Under(vec![ws.clone()]), Limits::default());
        assert_eq!(list(&data), Ok(ws_str.clone()));

        // A config that doesn't parse: everything that touches the disk says why, until a reload.
        let why = "machine.json is malformed".to_owned();
        data.refuse_all(why.clone());
        let ops = || {
            vec![
                Op::ListFolder { path: None },
                Op::CheckFolders {
                    folders: vec![ws_str.clone()],
                },
                write(&ws, "a.txt", false, true),
                Op::LoadContext {
                    folders: vec![ws_str.clone()],
                    scratch: None,
                },
                Op::MakeFolder {
                    parent: ws_str.clone(),
                    name: "repo".to_owned(),
                },
                Op::ReadText {
                    folders: vec![ws_str.clone()],
                    path: "a.txt".to_owned(),
                },
                python(&ws, "1", false),
                terminal(&ws, &["echo hi", "Enter"], false),
            ]
        };
        for op in ops() {
            let answer = serve(op, &data);
            let said = match &answer {
                Answer::Folders(Err(said))
                | Answer::Checked(Err(said))
                | Answer::Refused(said)
                | Answer::Context(Err(said))
                | Answer::Made(Err(said)) => said,
                other => panic!("{other:?}"),
            };
            assert_eq!(said, &why);
        }
        assert!(!ws.join("a.txt").exists() && !ws.join("repo").exists());
        // Stopping a shell still answers.
        let cancel = Op::Cancel {
            call_id: "c1".to_owned(),
        };
        assert!(matches!(serve(cancel, &data), Answer::Cancelled(false)));
        data.reload(Roots::Under(vec![ws.clone()]), Limits::default());
        assert_eq!(list(&data), Ok(ws_str));
    }

    #[test]
    fn folder_ops_list_and_check_on_this_disk() {
        let (_root, ws, data) = tree();
        fs::create_dir(ws.join("src")).unwrap();
        let ws_str = ws.to_str().unwrap().to_owned();
        let Answer::Folders(Ok(listing)) = serve(
            Op::ListFolder {
                path: Some(ws_str.clone()),
            },
            &data,
        ) else {
            panic!("ws lists");
        };
        assert_eq!(listing.folders, ["src"]);
        let Answer::Checked(checked) = serve(
            Op::CheckFolders {
                folders: vec![ws_str, data.data_dir.to_str().unwrap().to_owned()],
            },
            &data,
        ) else {
            panic!("a check answers Checked");
        };
        assert!(checked.unwrap_err().contains("data directory"));
        // New folder: made in a served folder, refused in the data directory.
        let made = |parent: &Path| {
            let op = Op::MakeFolder {
                parent: parent.to_str().unwrap().to_owned(),
                name: "repo".to_owned(),
            };
            match serve(op, &data) {
                Answer::Made(made) => made,
                other => panic!("{other:?}"),
            }
        };
        let repo = ws.join("repo");
        assert_eq!(made(&ws), Ok(repo.to_str().unwrap().to_owned()));
        assert!(repo.is_dir());
        assert!(made(&data.data_dir).unwrap_err().contains("data directory"));
        assert!(!data.data_dir.join("repo").exists());
    }
}
