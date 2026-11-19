//! Machines: the computers running `director-machine` whose folders an account's chats work in.
//! A machine joins with a single-use code from its owner's Machines page, gets a token, and keeps
//! a link open to this daemon that requests go out on and answers come back on (`relay`); only its
//! owner's chats use it. A chat on the daemon's own disk names no machine: that is "This
//! computer", served in process, and only on a server without a public URL.
//!
//! The routes a machine calls (`/api/machine/...`: its link, its owner's passkeys, its update's
//! download) take only its token, never a login; every other route here takes only a login.
//! `/api/machines/join` takes the join code, and `/api/machines/download/{target}` a login or the
//! join code.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::rejection::PathRejection;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as UrlPath, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use axum::routing::{get, patch, post, put};
use axum::{Extension, Json, Router};
use director_machine::folders::{FolderListing, Roots, SharedFolder};
use director_machine::harness::{self, HarnessKind, HarnessReport};
use director_machine::jobs::Job;
use director_machine::lock::{AccountPasskey, LockState};
use director_machine::mcp_servers;
use director_machine::protocol::{
    self, Answer, Build, FromMachine, Join, Joined, McpServer, Offered, Op, Running, Sent, Shared,
};
use director_machine::update;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tower_http::services::ServeFile;
use ts_rs::TS;
use webauthn_rs::prelude::{PublicKeyCredential, RequestChallengeResponse};

use crate::auth::{self, Caller, UserId};
use crate::db::Db;
use crate::http::ApiError;
use crate::jobs;
use crate::passkeys;
use crate::providers::NotReady;
use crate::relay::{Link, Relay, RelayError, StreamError, Streamed};
use crate::teams;

/// How often the daemon pings a machine's link: the traffic keeps it open through NATs and
/// proxies, and the answers show the machine is still there.
const PING_EVERY: Duration = Duration::from_secs(30);
/// A link nothing has come over for this long (two pings unanswered) is closed, and its machine
/// is offline.
const SILENT_FOR: Duration = Duration::from_secs(75);
/// Most bytes in one message from a machine. An answer is a tool's output (cut to 20,000
/// characters), a folder listing, a chat's instruction files, or a file read whole as input,
/// which the machine keeps within `protocol::MAX_READ_TEXT_ANSWER_BYTES`.
const MAX_FROM_MACHINE: usize = 8 << 20;
/// How long a link that is ending waits for the machine to take its close.
const CLOSE_WAIT: Duration = Duration::from_secs(5);
/// How long the folder menu and a folder change wait for a machine to list or check folders.
pub const FOLDER_TIMEOUT: Duration = Duration::from_secs(10);
/// How long an update waits for its machine: the download (4 minutes at most), the new program's
/// check (10 s), and putting it in place.
const UPDATE_TIMEOUT: Duration = Duration::from_secs(300);
/// How long a chat waits for a machine to run a file tool.
pub const TOOL_TIMEOUT: Duration = Duration::from_secs(60);
/// What a `terminal_send` may take beyond its wait: opening the terminal and its shell's first
/// prompt, and the trip there and back.
pub const TERMINAL_MARGIN: Duration = Duration::from_secs(30);
/// A shell's machine has the command's own timeout plus this to answer.
pub const SHELL_MARGIN: Duration = Duration::from_secs(10);
/// How long a chat waits for a machine to run an MCP tool: the call's own limit
/// (`director_machine::mcp::CALL_WAIT`), and 90 s more to start its server again first (the
/// probe, `initialize` and listing its tools take at most 65 s).
pub const MCP_TIMEOUT: Duration =
    Duration::from_secs(director_machine::mcp::CALL_WAIT.as_secs() + 90);
/// Longest machine name, in characters.
const MAX_NAME_CHARS: usize = 100;
/// Longest OS name a machine reports, in characters.
const MAX_OS_CHARS: usize = 32;
const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%fZ', 'now')";
/// What this computer answers on a server with a public URL.
pub const NO_THIS_COMPUTER: &str =
    "this server offers no folders of its own; pick one of your machines";
/// A tool call's result when its machine answered that it is locked (`Answer::NeedsUnlock`).
pub const NOT_RUN_LOCKED: &str = "not run: the machine is locked; its owner unlocks it with \
                                  their passkey, in Settings → Machines";

/// Where requests for folders and file tools go: this computer, in process, or a machine
/// elsewhere through the relay.
#[cfg(test)]
impl Machines {
    /// What this computer serves, for a test to look at its kernels.
    pub fn this_computer(&self) -> Option<&Shared> {
        self.this_computer.as_deref()
    }
}

pub struct Machines {
    db: Db,
    relay: Relay,
    /// What "This computer" serves: any local folder, but never the daemon's data directory.
    /// `None` on a server with a public URL, which never offers its own disk.
    this_computer: Option<Arc<Shared>>,
    /// `PING_EVERY` and `SILENT_FOR`, which tests shorten.
    ping_every: Duration,
    silent_for: Duration,
    /// The `director-machine` builds this server offers, in `DownloadTarget::ALL`'s order
    /// (`with_downloads`).
    downloads: Vec<Download>,
    /// The chats a machine's report of its background commands queued a message for
    /// (`take_jobs`), to wake: the chat takes them (`take_woken`), as `Machines` can't reach it.
    woken: mpsc::UnboundedSender<i64>,
    woken_rx: Mutex<Option<mpsc::UnboundedReceiver<i64>>>,
}

/// A test's CLI behind `Op::Harness` (`Machines::serve_fake_harness`): from its launch, the lines
/// written to its input (`None`: closed), and where its own lines go, the run, which ends when it
/// does, with how it exited: `End`'s error, `None` for exit 0.
#[cfg(test)]
pub type FakeCli = Arc<
    dyn Fn(
            director_machine::harness_runs::Launch,
            tokio::sync::mpsc::UnboundedReceiver<Option<String>>,
            tokio::sync::mpsc::UnboundedSender<String>,
        ) -> std::pin::Pin<Box<dyn Future<Output = Option<String>> + Send>>
        + Send
        + Sync,
>;

/// A test's answers for `Machines::serve_in_process`: an op's answer, or the op back for `serve`.
#[cfg(test)]
pub type StandIn = Arc<
    dyn Fn(Op) -> Result<std::pin::Pin<Box<dyn Future<Output = Answer> + Send>>, Op> + Send + Sync,
>;

/// A machine a session's folders are on.
#[derive(Debug, Clone, PartialEq)]
pub struct OnMachine {
    pub id: i64,
    pub name: String,
    /// As the machine reported it when it joined (`std::env::consts::OS`).
    pub os: String,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Machine {
    pub id: i64,
    pub name: String,
    /// As the machine reported it when it joined: `windows`, `macos`, `linux`, ...
    pub os: String,
    /// Whether its link is open now, so requests reach it.
    pub online: bool,
    /// Whether it is online and offers a model server (`director-machine models`), whose models
    /// `GET /api/machines/:id/models` lists.
    pub offers_models: bool,
    /// What it shares, as it last said while online (at most 100); none while it's offline, or
    /// from a program too old to say. For display: the machine checks every path itself.
    pub shares: Vec<SharedFolder>,
    /// Its lock, by its last report while online (an unlock's seconds counted down since);
    /// `Off` while it's offline, or for a program too old to have one. For display: the machine
    /// enforces it.
    pub lock: LockState,
    /// The teams (`GET /api/orgs`) its models are shared with, by id, ascending
    /// (`PUT /api/machines/:id/model-teams/:team`): their members' chats in that team may run
    /// their models on it, while its owner may still use the team. Only its owner gets `Machine`.
    pub model_teams: Vec<i64>,
    /// The MCP servers it runs (`director-machine mcp add`), by name, as it last reported them,
    /// online or not; none from a program too old to report them.
    pub mcp: Vec<McpServerInfo>,
    /// The coding CLIs it offers (`director-machine harness add`), as it last reported them,
    /// online or not: each one's version, models, problems and warnings. None from a program too
    /// old to report them.
    pub harnesses: Vec<HarnessReport>,
    /// How its program compares with the build this server offers for it; `None` while it's
    /// offline.
    pub program: Option<Program>,
    /// When its link last opened or closed. UTC, RFC 3339 with milliseconds.
    pub last_seen_at: String,
    pub created_at: String,
}

/// How a machine's program compares with the `director-machine` build this server offers for its
/// target (`plans/machine-self-update.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum Program {
    /// It runs that build.
    Same,
    /// It runs another, older or newer: the server's is the one to run.
    Differs,
    /// Its program doesn't say which build it is, so this server can't update it. Either it
    /// predates self-update, or it couldn't read its own file (it logs why).
    Unknown,
    /// This server offers no build for it: macOS, Linux on ARM, or a server without downloads.
    NoBuild,
}

/// A `director-machine` build this server offers: a file in a release's `downloads/` folder,
/// hashed once at startup, since a release's files don't change while it runs.
struct Download {
    target: DownloadTarget,
    file: PathBuf,
    /// The file's SHA-256, as a machine's `Build` says its own.
    sha256: String,
}

/// How a machine's program compares with the builds `offered`: `build` is what its hello said,
/// `os` what it reported when it joined.
fn program_of(os: &str, build: Option<&Build>, offered: &[Download]) -> Program {
    let Some(build) = build else {
        // Its architecture is unknown: whether updating it by hand would help goes by its OS.
        return if offered.iter().any(|download| download.target.os() == os) {
            Program::Unknown
        } else {
            Program::NoBuild
        };
    };
    match offered
        .iter()
        .find(|download| download.target.name() == build.target)
    {
        None => Program::NoBuild,
        Some(download) if download.sha256 == build.sha256 => Program::Same,
        Some(_) => Program::Differs,
    }
}

/// An MCP server a machine runs, for its owner to see.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct McpServerInfo {
    /// 1 to 20 lowercase letters, digits and `-`.
    pub name: String,
    /// Its tools as chats are offered them (`mcp__<server>__<tool>`), in its order.
    pub tools: Vec<String>,
    /// Why it offers nothing, or skipped some of its tools.
    pub problems: Vec<String>,
}

impl From<McpServer> for McpServerInfo {
    fn from(server: McpServer) -> Self {
        Self {
            name: server.name,
            tools: server.tools.into_iter().map(|tool| tool.name).collect(),
            problems: server.problems,
        }
    }
}

/// `GET /api/machines`: where the caller's chats can have folders.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct MachineList {
    /// Whether "This computer", the daemon's own disk, is one of the places
    /// (`Machines::this_computer_refusal`).
    pub this_computer: bool,
    /// The caller's machines, by name.
    pub machines: Vec<Machine>,
    /// The `director-machine` builds this server offers for download, in `DownloadTarget::ALL`'s
    /// order; none on a server without them (a dev build, or a release made before them).
    pub downloads: Vec<DownloadTarget>,
}

/// `GET /api/teams/:id/machines`: a machine whose models the team's chats may run on because its
/// owner shares them with the team. Never its folders, lock, OS or model server.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct TeamMachine {
    pub id: i64,
    pub name: String,
    /// Its owner's account name.
    pub owner: String,
    /// Whether it is the caller's.
    pub mine: bool,
    /// Whether its link is open now.
    pub online: bool,
    /// Whether it is online and offers a model server, whose models
    /// `GET /api/machines/:id/models?team=` lists.
    pub offers_models: bool,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct JoinCode {
    /// For `director-machine join <server> <code>`: works once, until `expires_at`.
    pub code: String,
    pub expires_at: String,
}

/// A `director-machine` build this server offers (`GET /api/machines/download/{target}`): a file
/// in a release's `downloads/` folder, beside the running `directord`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub enum DownloadTarget {
    /// For x86_64 Linux.
    #[serde(rename = "linux-x86_64")]
    LinuxX86_64,
    /// For x86_64 Windows.
    #[serde(rename = "windows-x86_64")]
    WindowsX86_64,
}

impl DownloadTarget {
    /// In the order `MachineList::downloads` lists them.
    pub const ALL: [Self; 2] = [Self::LinuxX86_64, Self::WindowsX86_64];

    /// Its name, as in its URL and in a machine's `Build::target`.
    fn name(self) -> &'static str {
        match self {
            Self::LinuxX86_64 => "linux-x86_64",
            Self::WindowsX86_64 => "windows-x86_64",
        }
    }

    /// The OS it runs on, as a machine reports it when it joins (`std::env::consts::OS`).
    fn os(self) -> &'static str {
        match self {
            Self::LinuxX86_64 => "linux",
            Self::WindowsX86_64 => "windows",
        }
    }

    /// Its file in a release's `downloads/` folder, as `scripts/release-linux.sh` names it.
    pub fn file(self) -> &'static str {
        match self {
            Self::LinuxX86_64 => "director-machine-linux-x86_64",
            Self::WindowsX86_64 => "director-machine-windows-x86_64.exe",
        }
    }

    /// The name it downloads as: the program the join command runs.
    fn saved_as(self) -> &'static str {
        match self {
            Self::LinuxX86_64 => "director-machine",
            Self::WindowsX86_64 => "director-machine.exe",
        }
    }
}

#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct MachineUpdate {
    /// 1 to 100 characters, trimmed.
    pub name: String,
}

/// `POST /api/machines/:id/update`.
#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct UpdateProgram {
    /// Even if something is running there, which the update stops.
    pub force: bool,
}

#[derive(Deserialize)]
struct ListQuery {
    path: Option<String>,
}

/// `POST /api/folders` and `/api/machines/:id/folders`: the folder menu's New folder. Also
/// `agents_delegate`'s `new_folder`.
#[derive(Debug, PartialEq, Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct NewFolder {
    /// The folder to make it in, as a listing names it (`FolderListing::path`); it must be
    /// shared there.
    pub parent: String,
    /// One plain part: no separator, at most 255 bytes, a name the OS creates as given.
    pub name: String,
}

/// `POST /api/machines/:id/unlock`'s answer: what the owner's passkey signs.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Unlocking {
    /// For `POST /api/machines/:id/unlock/finish`, within 2 minutes.
    pub challenge: u64,
    /// For `navigator.credentials.get`, as JSON.
    #[ts(type = "{ publicKey: PublicKeyCredentialRequestOptionsJSON }")]
    pub options: RequestChallengeResponse,
}

/// `POST /api/machines/:id/unlock/finish`.
#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct UnlockMachine {
    /// `Unlocking::challenge`.
    pub challenge: u64,
    /// What `navigator.credentials.get` signed, as JSON.
    #[ts(type = "AuthenticationResponseJSON")]
    pub credential: PublicKeyCredential,
}

/// The answer to `NewFolder`.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct MadeFolder {
    /// The new folder as the OS resolves it, ready to add to a chat's folders.
    pub path: String,
}

impl Machines {
    /// With `this_computer`, the daemon's data directory, resolved (`dunce::canonicalize`), this
    /// computer serves any other folder; without, it serves nothing.
    pub fn new(db: Db, this_computer: Option<Arc<Path>>) -> Self {
        let (woken, woken_rx) = mpsc::unbounded_channel();
        Self {
            db,
            relay: Relay::default(),
            this_computer: this_computer
                .map(|data_dir| Arc::new(Shared::new(data_dir.to_path_buf(), Roots::All))),
            ping_every: PING_EVERY,
            silent_for: SILENT_FOR,
            downloads: Vec::new(),
            woken,
            woken_rx: Mutex::new(Some(woken_rx)),
        }
    }

    /// The chats to wake, each after a message its background command's end queued: `None` once
    /// taken, by the one chat that wakes them.
    pub fn take_woken(&self) -> Option<mpsc::UnboundedReceiver<i64>> {
        self.woken_rx
            .lock()
            .expect("the woken receiver's lock is never poisoned")
            .take()
    }

    /// Takes machine `machine`'s (`None`: this computer's) report of its background commands,
    /// `reported` (`jobs::reconcile`; `first`: the first on its link): wakes the chats whose
    /// messages it queued, and tells the machine which ends it may forget and which jobs nobody
    /// owns to stop, without waiting for its answers, which its next report shows.
    async fn take_jobs(self: &Arc<Self>, machine: Option<i64>, reported: Vec<Job>, first: bool) {
        let reconciled = self
            .db
            .call(move |conn| {
                let tx = conn.transaction()?;
                let done = jobs::reconcile(&tx, machine, &reported, first)?;
                tx.commit()?;
                Ok(done)
            })
            .await;
        let done = match reconciled {
            Ok(done) => done,
            Err(err) => {
                tracing::error!(machine_id = machine, error = %err, "taking a machine's jobs failed");
                return;
            }
        };
        for session in done.wake {
            // The chat holds the receiver for as long as the server runs.
            let _ = self.woken.send(session);
        }
        if done.forget.is_empty() && done.cancel.is_empty() {
            return;
        }
        let machines = Arc::clone(self);
        tokio::spawn(async move {
            if !done.forget.is_empty() {
                let forget = Op::Forget {
                    call_ids: done.forget,
                };
                // Unanswered, it is asked again after the next report.
                let _ = machines.ask(machine, forget, FOLDER_TIMEOUT).await;
            }
            for call_id in done.cancel {
                tracing::warn!(
                    machine_id = machine,
                    job = call_id,
                    "stopping a background command no chat waits for"
                );
                let cancel = Op::Cancel { call_id };
                let _ = machines.ask(machine, cancel, FOLDER_TIMEOUT).await;
            }
        });
    }

    /// This computer's background commands, from startup until the server ends: each change to
    /// them is taken as a machine's report is (`take_jobs`). Nothing without this computer.
    pub async fn follow_jobs_here(self: Arc<Self>) {
        let Some(shared) = self.this_computer.clone() else {
            return;
        };
        let mut changed = shared.jobs.watch();
        loop {
            // Marked seen before the report is read, so a change meanwhile brings another.
            changed.borrow_and_update();
            self.take_jobs(None, shared.jobs.snapshot(), false).await;
            if changed.changed().await.is_err() {
                return;
            }
        }
    }

    /// This computer's background commands, for a test to watch.
    #[cfg(test)]
    pub fn jobs_here(&self) -> Arc<director_machine::jobs::Jobs> {
        let shared = self.this_computer.as_ref().expect("this computer serves");
        Arc::clone(&shared.jobs)
    }

    /// Stops this computer's background commands and waits for them, a few seconds at most: the
    /// server is stopping, and on Unix nothing else would kill what they started.
    pub async fn stop_jobs_here(&self) {
        if let Some(shared) = self.this_computer.clone() {
            let _ = tokio::task::spawn_blocking(move || shared.jobs.stop_all()).await;
        }
    }

    /// The same, offering the `director-machine` builds in `dir`, a release's `downloads/`
    /// folder: each `DownloadTarget` whose file is there, hashed here (about 20 ms per build). A
    /// missing folder offers none; a file that can't be read is logged and not offered.
    pub fn with_downloads(self, dir: &Path) -> Self {
        let downloads = DownloadTarget::ALL
            .into_iter()
            .map(|target| (target, dir.join(target.file())))
            .filter(|(_, file)| file.is_file())
            .filter_map(|(target, file)| match update::sha256_of_file(&file) {
                Ok(sha256) => Some(Download {
                    target,
                    file,
                    sha256,
                }),
                Err(err) => {
                    tracing::error!(
                        error = %err,
                        file = %file.display(),
                        "reading a download failed; not offering it"
                    );
                    None
                }
            })
            .collect();
        Self { downloads, ..self }
    }

    /// The builds `with_downloads` found, in `DownloadTarget::ALL`'s order.
    pub fn downloads(&self) -> Vec<DownloadTarget> {
        self.downloads
            .iter()
            .map(|download| download.target)
            .collect()
    }

    /// The same, with a link pinged every `ping_every` and closed once silent for `silent_for`,
    /// so a test sees a silent link closed quickly.
    #[cfg(test)]
    fn with_link_times(self, ping_every: Duration, silent_for: Duration) -> Self {
        Self {
            ping_every,
            silent_for,
            ..self
        }
    }

    /// Asks `machine` (`None`: this computer) `op`. A machine elsewhere has `timeout` to answer;
    /// this computer answers in process, on a blocking thread, and never fails. Where it serves
    /// nothing, it refuses everything.
    pub async fn ask(
        &self,
        machine: Option<i64>,
        op: Op,
        timeout: Duration,
    ) -> Result<Answer, RelayError> {
        match machine {
            None => {
                let Some(shared) = self.this_computer.clone() else {
                    return Ok(Answer::Refused(NO_THIS_COMPUTER.to_owned()));
                };
                Ok(
                    tokio::task::spawn_blocking(move || protocol::serve(op, &shared))
                        .await
                        .expect("serving a request panicked"),
                )
            }
            Some(id) => self.relay.call(id, op, timeout).await,
        }
    }

    /// Why `user` may not use this computer, if they may not: it serves nothing on a server with
    /// a public URL, and otherwise only the operator (`teams::is_operator`).
    pub async fn this_computer_refusal(
        &self,
        user: UserId,
    ) -> rusqlite::Result<Option<&'static str>> {
        if self.this_computer.is_none() {
            return Ok(Some(NO_THIS_COMPUTER));
        }
        let operator = self
            .db
            .call(move |conn| teams::is_operator(conn, user))
            .await?;
        Ok((!operator).then_some(teams::NOT_THE_OPERATOR))
    }

    /// `user`'s machine `id`, or `None` if there is none or it is someone else's.
    pub async fn find(&self, user: UserId, id: i64) -> rusqlite::Result<Option<OnMachine>> {
        self.db.call(move |conn| find(conn, user, id)).await
    }

    /// Whether a chat of `user`'s in team `team` may run its model on machine `id`
    /// (`model_access`).
    pub async fn model_access(
        &self,
        user: UserId,
        team: i64,
        id: i64,
    ) -> rusqlite::Result<ModelAccess> {
        self.db
            .call(move |conn| model_access(conn, user, team, id))
            .await
    }

    /// Whether machine `id` has its link open, so requests reach it.
    pub fn is_online(&self, id: i64) -> bool {
        self.relay.is_online(id)
    }

    /// Ends every machine's link and fails every waiting call: the daemon is shutting down.
    pub fn close(&self) {
        self.relay.close();
    }

    /// Machines with a link open now.
    pub fn linked(&self) -> usize {
        self.relay.linked()
    }

    /// `machine` as its link has it now: online or not, and offering models or not.
    fn as_linked(&self, machine: Machine) -> Machine {
        let online = self.is_online(machine.id);
        Machine {
            online,
            offers_models: self.offered(machine.id).is_some(),
            shares: self.relay.shares(machine.id),
            lock: self.relay.lock_state(machine.id),
            program: online.then(|| self.program(machine.id, &machine.os)),
            ..machine
        }
    }

    /// How the program machine `id` runs, whose OS is `os`, compares with the build this server
    /// offers for it (`program_of`), by its link's hello.
    fn program(&self, id: i64, os: &str) -> Program {
        program_of(os, self.relay.build(id).as_ref(), &self.downloads)
    }

    /// How machine `id`'s lock stands, by its last report (`Relay::lock_state`).
    pub fn lock_state(&self, id: i64) -> LockState {
        self.relay.lock_state(id)
    }

    /// What machine `id` offers, while its link is open.
    pub fn offered(&self, id: i64) -> Option<Offered> {
        self.relay.offered(id)
    }

    /// The folders machine `id` shares, as it last said while online (`Relay::shares`).
    pub fn shares(&self, id: i64) -> Vec<SharedFolder> {
        self.relay.shares(id)
    }

    /// `op` on machine `id`, whose answer streams (a model call through its model server, or a
    /// harness), within `timeout`: its response once it begins (`Relay::stream`).
    pub async fn stream(
        &self,
        id: i64,
        op: impl Into<Op>,
        timeout: Duration,
    ) -> Result<Streamed<'_>, StreamError> {
        self.relay.stream(id, op, timeout).await
    }

    /// Stands in for `director-machine` on machine `id` for a harness: each `Op::Harness` runs
    /// `cli` in process, as `harness_runs::serve_run` runs a CLI (`Started`, its lines, `End`),
    /// `HarnessWrite` reaches its input, and `Abort` drops it. Anything else is refused. Until
    /// the task is dropped.
    #[cfg(test)]
    pub async fn serve_fake_harness(&self, id: i64, cli: FakeCli) {
        use protocol::{Reply, Request, ToMachine};
        use tokio::sync::mpsc;

        let link = self.relay.open(id, None);
        // Large enough that answering a request never waits on the loop that drains it.
        let (out, mut sent) = mpsc::channel(1024);
        let mut inputs = std::collections::HashMap::new();
        let mut runs = std::collections::HashMap::new();
        let mut tasks = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                taken = link.next() => {
                    let Some(taken) = taken else { break };
                    for written in taken {
                        let reply = |call: u64, answer: Answer| {
                            Sent::Message(FromMachine::Reply(Reply { id: call, answer }))
                        };
                        match written {
                            ToMachine::Abort { id: call } => {
                                if let Some(run) = runs.remove(&call) {
                                    tokio::task::AbortHandle::abort(&run);
                                }
                            }
                            ToMachine::Request(Request {
                                id: call,
                                op: Op::Harness { launch, .. },
                            }) => {
                                let (input, lines_in) = mpsc::unbounded_channel();
                                inputs.insert(call, input);
                                let (lines, mut lines_out) = mpsc::unbounded_channel::<String>();
                                let run = cli(*launch, lines_in, lines);
                                let out = out.clone();
                                let task = tasks.spawn(async move {
                                    let started = FromMachine::Started { id: call };
                                    let _ = out.send(Sent::Message(started)).await;
                                    // Its lines end when it does, dropping their sender.
                                    let forward = async {
                                        while let Some(line) = lines_out.recv().await {
                                            let bytes = format!("{line}\n").into_bytes();
                                            let _ = out.send(Sent::Body { id: call, bytes }).await;
                                        }
                                    };
                                    let (error, ()) = tokio::join!(run, forward);
                                    let end = FromMachine::End { id: call, error };
                                    let _ = out.send(Sent::Message(end)).await;
                                });
                                runs.insert(call, task);
                            }
                            ToMachine::Request(Request {
                                id: call,
                                op: Op::HarnessWrite { harness, line },
                            }) => {
                                let written = inputs
                                    .get(&harness)
                                    .is_some_and(|input: &mpsc::UnboundedSender<_>| {
                                        input.send(line).is_ok()
                                    });
                                let _ = out.send(reply(call, Answer::Written(written))).await;
                            }
                            ToMachine::Request(Request { id: call, .. }) => {
                                let refused = Answer::Refused("a harness stand-in".to_owned());
                                let _ = out.send(reply(call, refused)).await;
                            }
                        }
                    }
                }
                Some(sent) = sent.recv() => {
                    self.relay.receive(id, sent).await;
                }
            }
        }
    }

    /// Stands in for `director-machine` on machine `id`: holds its link open, says what it shares
    /// as the program's hello does, answers its requests in process with `serve`, on this disk,
    /// from `shared`, and makes its model calls through `models` when it offers one, until the
    /// task is dropped. `answers` answers the ops it takes first, `serve` the ones it hands back:
    /// a test's MCP servers, which `serve` has none of. Each request is answered on a task of its
    /// own, as the program does.
    #[cfg(test)]
    pub async fn serve_in_process(
        &self,
        id: i64,
        shared: Shared,
        models: Option<(Arc<director_machine::models::ModelServer>, Offered)>,
        answers: Option<StandIn>,
    ) {
        use protocol::{Request, ToMachine};

        let shared = Arc::new(shared);
        let link = self
            .relay
            .open(id, models.as_ref().map(|(_, offered)| *offered));
        if let Ok(serving) = shared.serving()
            && let Roots::Under(roots) = &serving.roots
        {
            let shares = roots.iter().map(|root| SharedFolder::of(root)).collect();
            self.relay.set_shares(id, shares);
        }
        let (out, mut sent) = tokio::sync::mpsc::channel(16);
        let mut calls = std::collections::HashMap::new();
        let mut tasks = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                taken = link.next() => {
                    let Some(taken) = taken else { break };
                    for written in taken {
                        let out = out.clone();
                        match written {
                            ToMachine::Abort { id: call_id } => {
                                if let Some(call) = calls.remove(&call_id) {
                                    tokio::task::AbortHandle::abort(&call);
                                }
                            }
                            ToMachine::Request(Request {
                                id: call_id,
                                op: Op::Model { call },
                            }) if models.is_some() => {
                                let server = Arc::clone(&models.as_ref().expect("checked").0);
                                let task = tasks.spawn(async move {
                                    server.forward(call_id, call, &out).await;
                                });
                                calls.insert(call_id, task);
                            }
                            ToMachine::Request(request) => {
                                let shared = Arc::clone(&shared);
                                let answers = answers.clone();
                                tasks.spawn(async move {
                                    let op = match answers {
                                        Some(answers) => match answers(request.op) {
                                            Ok(answering) => {
                                                let reply = protocol::Reply {
                                                    id: request.id,
                                                    answer: answering.await,
                                                };
                                                let sent =
                                                    Sent::Message(FromMachine::Reply(reply));
                                                let _ = out.send(sent).await;
                                                return;
                                            }
                                            Err(op) => op,
                                        },
                                        None => request.op,
                                    };
                                    let answer = tokio::task::spawn_blocking(move || {
                                        protocol::serve(op, &shared)
                                    })
                                    .await
                                    .unwrap();
                                    let reply = protocol::Reply {
                                        id: request.id,
                                        answer,
                                    };
                                    let _ = out.send(Sent::Message(FromMachine::Reply(reply))).await;
                                });
                            }
                        }
                    }
                }
                Some(sent) = sent.recv() => {
                    self.relay.receive(id, sent).await;
                }
            }
        }
    }

    /// Serves machine `machine`'s link until it closes, goes silent for `SILENT_FOR`, or the link
    /// ends here (the machine was removed, or the daemon is stopping). Its first message says
    /// what it offers (`Hello`); only then is it online. Requests go out as the relay hands them
    /// over, with a ping every `PING_EVERY`, and what the machine sends is read on its own task,
    /// so neither direction waits on the other. The machine is marked seen when its link closes.
    async fn serve_link(self: &Arc<Self>, machine: i64, socket: WebSocket) {
        let (sink, mut stream) = socket.split();
        let Some(hello) = read_hello(&mut stream, machine, self.silent_for).await else {
            return;
        };
        let link = self.relay.open(machine, hello.offered);
        tracing::info!(
            machine_id = machine,
            offers_models = hello.offered.is_some(),
            shares = hello.shares.len(),
            build = hello.build.as_ref().map(|build| &build.sha256[..]),
            "machine linked"
        );
        self.relay.set_shares(machine, hello.shares);
        self.relay.set_lock(machine, hello.lock);
        self.relay.set_build(machine, hello.build);
        tokio::select! {
            () = write_link(&link, sink, self.ping_every) => {}
            () = read_link(self, machine, stream) => {}
        }
        drop(link);
        let seen = self
            .db
            .call(move |conn| {
                conn.execute(
                    &format!("UPDATE machines SET last_seen_at = {NOW} WHERE id = ?1"),
                    [machine],
                )
            })
            .await;
        if let Err(err) = seen {
            tracing::error!(machine_id = machine, error = %err, "marking a machine seen failed");
        }
        tracing::info!(machine_id = machine, "machine's link closed");
    }

    /// The machine whose token the request carries (`Authorization: Bearer <token>`). Marks it
    /// seen: its link is opening.
    async fn authenticate(&self, headers: &HeaderMap) -> Result<i64, ApiError> {
        let token = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .filter(|token| auth::is_token_shaped(token));
        let Some(token) = token else {
            return Err(unauthorized());
        };
        let token_hash = auth::hash_token(token);
        let machine = self
            .db
            .call(move |conn| {
                let id: Option<i64> = conn
                    .query_row(
                        "SELECT id FROM machines WHERE token_hash = ?1",
                        [&token_hash],
                        |row| row.get(0),
                    )
                    .optional()?;
                if let Some(id) = id {
                    conn.execute(
                        &format!("UPDATE machines SET last_seen_at = {NOW} WHERE id = ?1"),
                        [id],
                    )?;
                }
                Ok(id)
            })
            .await?;
        machine.ok_or_else(unauthorized)
    }

    /// Whether the request carries a join code (`Authorization: Bearer <code>`) that's neither
    /// used nor expired. The code stays usable.
    async fn join_code_is_live(&self, headers: &HeaderMap) -> Result<bool, ApiError> {
        let code = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .filter(|code| auth::is_token_shaped(code));
        let Some(code) = code else {
            return Ok(false);
        };
        let code_hash = auth::hash_token(code);
        let live = self
            .db
            .call(move |conn| {
                conn.query_row(
                    &format!(
                        "SELECT EXISTS (SELECT 1 FROM machine_join_codes
                                        WHERE code_hash = ?1 AND expires_at > {NOW})"
                    ),
                    [&code_hash],
                    |row| row.get(0),
                )
            })
            .await?;
        Ok(live)
    }
}

/// Writes what `link` takes to the machine, and a ping every `ping_every`, until the link ends
/// here or a write fails. A link that ends here (the machine was removed, or the daemon is
/// stopping) is closed with a close message.
async fn write_link(
    link: &Link<'_>,
    mut sink: SplitSink<WebSocket, Message>,
    ping_every: Duration,
) {
    let start = tokio::time::Instant::now() + ping_every;
    let mut ping = tokio::time::interval_at(start, ping_every);
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let messages = tokio::select! {
            taken = link.next() => match taken {
                Some(taken) => taken
                    .iter()
                    .map(|written| {
                        let json = serde_json::to_string(written)
                            .expect("a message to a machine always serializes");
                        Message::text(json)
                    })
                    .collect(),
                None => break,
            },
            _ = ping.tick() => vec![Message::Ping(Default::default())],
        };
        for message in messages {
            if let Err(err) = sink.send(message).await {
                tracing::info!(error = %err, "writing to a machine's link failed");
                return;
            }
        }
    }
    // Waiting on a machine that doesn't read would hold up removing it.
    let _ = tokio::time::timeout(CLOSE_WAIT, sink.close()).await;
}

/// The next message from a machine's link: `None` when it closed, failed (a message over
/// `MAX_FROM_MACHINE` among the reasons), or nothing came for `silent_for`.
async fn next_message(
    stream: &mut SplitStream<WebSocket>,
    machine: i64,
    silent_for: Duration,
) -> Option<Message> {
    match tokio::time::timeout(silent_for, stream.next()).await {
        Ok(Some(Ok(Message::Close(_)))) | Ok(None) => None,
        Ok(Some(Ok(message))) => Some(message),
        Ok(Some(Err(err))) => {
            tracing::info!(machine_id = machine, error = %err, "a machine's link failed");
            None
        }
        Err(_) => {
            tracing::warn!(
                machine_id = machine,
                "nothing came over a machine's link for {} s; closing it",
                silent_for.as_secs()
            );
            None
        }
    }
}

/// What a machine's hello says (`FromMachine::Hello`).
struct Hello {
    offered: Option<Offered>,
    shares: Vec<SharedFolder>,
    lock: LockState,
    build: Option<Build>,
}

/// What machine `machine` offers and shares, how its lock stands and which program it runs, from
/// the `Hello` its link must begin with; `None` when it begins with anything else, or closes
/// first.
async fn read_hello(
    stream: &mut SplitStream<WebSocket>,
    machine: i64,
    silent_for: Duration,
) -> Option<Hello> {
    let Message::Text(text) = next_message(stream, machine, silent_for).await? else {
        tracing::warn!(
            machine_id = machine,
            "a machine's link didn't begin with its hello"
        );
        return None;
    };
    match serde_json::from_str(text.as_str()) {
        Ok(FromMachine::Hello {
            models,
            shares,
            lock,
            build,
        }) => Some(Hello {
            offered: models,
            shares,
            lock,
            build,
        }),
        _ => {
            tracing::warn!(
                machine_id = machine,
                "a machine's link didn't begin with its hello"
            );
            None
        }
    }
}

/// Reads what machine `machine` writes to its link until it closes, fails, or goes silent
/// (`next_message`): what its MCP servers and harnesses offer is stored (`store_mcp`,
/// `store_harnesses`), its background commands
/// are taken (`Machines::take_jobs`), each report before the next message is read, and the rest
/// goes to the relay: answers, and model calls' responses. A message this build can't read is
/// logged and skipped, so a newer machine keeps its link.
async fn read_link(machines: &Arc<Machines>, machine: i64, mut stream: SplitStream<WebSocket>) {
    let (relay, db) = (&machines.relay, &machines.db);
    // The machine sends its first report of its jobs before it reads any request.
    let mut first_jobs = true;
    while let Some(message) = next_message(&mut stream, machine, machines.silent_for).await {
        let sent = match message {
            Message::Text(text) => match serde_json::from_str::<FromMachine>(text.as_str()) {
                Ok(FromMachine::Mcp { servers }) => {
                    store_mcp(db, machine, servers).await;
                    continue;
                }
                Ok(FromMachine::Harnesses { harnesses }) => {
                    store_harnesses(db, machine, harnesses).await;
                    continue;
                }
                Ok(FromMachine::Jobs { jobs }) => {
                    let first = std::mem::replace(&mut first_jobs, false);
                    machines.take_jobs(Some(machine), jobs, first).await;
                    continue;
                }
                Ok(message) => Sent::Message(message),
                Err(err) => {
                    tracing::warn!(
                        machine_id = machine,
                        error = %err,
                        "skipped a message from a machine that this build can't read"
                    );
                    continue;
                }
            },
            Message::Binary(frame) => match protocol::read_body_frame(&frame) {
                Some((id, bytes)) => Sent::Body {
                    id,
                    bytes: bytes.to_vec(),
                },
                None => {
                    tracing::warn!(
                        machine_id = machine,
                        "skipped a binary message from a machine too short to name its call"
                    );
                    continue;
                }
            },
            // Pings are answered by the WebSocket library; either kind shows the link is alive.
            Message::Ping(_) | Message::Pong(_) | Message::Close(_) => continue,
        };
        if !relay.receive(machine, sent).await {
            tracing::info!(
                machine_id = machine,
                "a message from a machine no call waits for: answered already, or given up on"
            );
        }
    }
}

/// Keeps `servers` as what machine `machine`'s MCP servers offer, held to the limits the machine
/// applies (`mcp_servers::checked`): a machine's checks aren't trusted.
async fn store_mcp(db: &Db, machine: i64, servers: Vec<McpServer>) {
    let servers = mcp_servers::checked(servers);
    let tools: usize = servers.iter().map(|server| server.tools.len()).sum();
    let json = serde_json::to_string(&servers).expect("MCP servers always serialize");
    let stored = db
        .call(move |conn| {
            conn.execute(
                "UPDATE machines SET mcp_json = ?1 WHERE id = ?2",
                params![json, machine],
            )
        })
        .await;
    match stored {
        Ok(_) => tracing::info!(
            machine_id = machine,
            servers = servers.len(),
            tools,
            "a machine's MCP servers reported"
        ),
        Err(err) => tracing::error!(
            machine_id = machine,
            error = %err,
            "storing what a machine's MCP servers offer failed"
        ),
    }
}

/// The MCP servers machine `id` last reported, with their tools (`read_mcp`); none for a machine
/// that is gone.
pub fn mcp_servers(conn: &Connection, id: i64) -> rusqlite::Result<Vec<McpServer>> {
    let json = conn
        .prepare_cached("SELECT mcp_json FROM machines WHERE id = ?1")?
        .query_row([id], |row| row.get(0))
        .optional()?
        .flatten();
    Ok(read_mcp(id, json))
}

/// The MCP servers machine `machine` last reported, from its `mcp_json`: none before its first
/// report. What doesn't read (which only a bug here could write) is logged and taken as none.
fn read_mcp(machine: i64, json: Option<String>) -> Vec<McpServer> {
    let Some(json) = json else {
        return Vec::new();
    };
    serde_json::from_str(&json).unwrap_or_else(|err| {
        tracing::error!(
            machine_id = machine,
            error = %err,
            "a machine's stored MCP servers can't be read"
        );
        Vec::new()
    })
}

/// Whether a chat on machine `id` may run its turns in `kind` there: its last report offers it,
/// with no problems. Whether it's online is the turn's to find out.
pub fn harness_ready(
    conn: &Connection,
    id: i64,
    kind: HarnessKind,
) -> rusqlite::Result<Result<(), NotReady>> {
    let (label, name) = (kind.label(), kind.name());
    Ok(
        match harnesses(conn, id)?
            .iter()
            .find(|report| report.kind == kind)
        {
            None => Err(NotReady::NoHarness { label, name }),
            Some(report) if !report.problems.is_empty() => Err(NotReady::HarnessProblem { label }),
            Some(_) => Ok(()),
        },
    )
}

/// The coding CLIs machine `id` last reported (`read_harnesses`); none for a machine that is
/// gone.
pub fn harnesses(conn: &Connection, id: i64) -> rusqlite::Result<Vec<HarnessReport>> {
    let json = conn
        .prepare_cached("SELECT harnesses_json FROM machines WHERE id = ?1")?
        .query_row([id], |row| row.get(0))
        .optional()?
        .flatten();
    Ok(read_harnesses(id, json))
}

/// Keeps `reports` as the coding CLIs machine `machine` offers, held to the limits the machine
/// applies (`harness::checked`): a machine's checks aren't trusted.
async fn store_harnesses(db: &Db, machine: i64, reports: Vec<HarnessReport>) {
    let reports = harness::checked(reports);
    let offered = reports.len();
    let json = serde_json::to_string(&reports).expect("harness reports always serialize");
    let stored = db
        .call(move |conn| {
            conn.execute(
                "UPDATE machines SET harnesses_json = ?1 WHERE id = ?2",
                params![json, machine],
            )
        })
        .await;
    match stored {
        Ok(_) => tracing::info!(
            machine_id = machine,
            harnesses = offered,
            "a machine's harnesses reported"
        ),
        Err(err) => tracing::error!(
            machine_id = machine,
            error = %err,
            "storing what a machine's harnesses offer failed"
        ),
    }
}

/// The coding CLIs machine `machine` last reported, from its `harnesses_json`: none before its
/// first report. What doesn't read (which only a bug here could write) is logged and taken as
/// none.
fn read_harnesses(machine: i64, json: Option<String>) -> Vec<HarnessReport> {
    let Some(json) = json else {
        return Vec::new();
    };
    serde_json::from_str(&json).unwrap_or_else(|err| {
        tracing::error!(
            machine_id = machine,
            error = %err,
            "a machine's stored harnesses can't be read"
        );
        Vec::new()
    })
}

fn unauthorized() -> ApiError {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        "this machine's token isn't valid: it was removed, or never joined; join it again",
    )
}

/// `user`'s machine `id`, or `None` if there is none or it is someone else's.
pub fn find(conn: &Connection, user: UserId, id: i64) -> rusqlite::Result<Option<OnMachine>> {
    conn.query_row(
        "SELECT name, os FROM machines WHERE id = ?1 AND user_id = ?2",
        params![id, user.0],
        |row| {
            Ok(OnMachine {
                id,
                name: row.get(0)?,
                os: row.get(1)?,
            })
        },
    )
    .optional()
}

/// Whether a chat may run its model on a machine now (`model_access`).
#[derive(Debug, PartialEq)]
pub enum ModelAccess {
    Usable(OnMachine),
    /// The machine exists, but it isn't the chat's account's, and isn't shared with the chat's
    /// team now.
    NotShared,
    /// No such machine.
    Gone,
}

/// Whether a chat of `user`'s in team `team` may run its model on machine `id`. Yes when the
/// machine is `user`'s own, in any team; or when its owner shares its models with `team`
/// (`machine_model_teams`) and both its owner and `user` may use `team` now (`teams::usable`), so
/// a share stops counting while its owner is out of the team, and counts again once they are
/// back. This is the only place that decides: every path that names a model machine calls it,
/// and so does each model call, through `sessions::settings`. Folders and the shell keep `find`,
/// owner only.
pub fn model_access(
    conn: &Connection,
    user: UserId,
    team: i64,
    id: i64,
) -> rusqlite::Result<ModelAccess> {
    let found = conn
        .query_row(
            "SELECT m.user_id, m.name, m.os,
                    EXISTS (SELECT 1 FROM machine_model_teams s
                            WHERE s.machine_id = m.id AND s.team_id = ?2)
             FROM machines m WHERE m.id = ?1",
            params![id, team],
            |row| {
                let owner: i64 = row.get(0)?;
                let machine = OnMachine {
                    id,
                    name: row.get(1)?,
                    os: row.get(2)?,
                };
                Ok((UserId(owner), machine, row.get::<_, bool>(3)?))
            },
        )
        .optional()?;
    Ok(match found {
        None => ModelAccess::Gone,
        Some((owner, machine, _)) if owner == user => ModelAccess::Usable(machine),
        Some((owner, machine, true))
            if teams::usable(conn, owner, team)?.is_some()
                && teams::usable(conn, user, team)?.is_some() =>
        {
            ModelAccess::Usable(machine)
        }
        Some(_) => ModelAccess::NotShared,
    })
}

/// A machine shared with a team, as `shared_with` finds it.
pub struct SharedMachine {
    pub machine: OnMachine,
    pub owner: UserId,
    /// The owner's account name.
    pub owner_name: String,
}

/// The machines shared with team `team` whose models `user`'s chats there may use now
/// (`model_access`), `user`'s own included: by name, then owner.
pub fn shared_with(
    conn: &Connection,
    user: UserId,
    team: i64,
) -> rusqlite::Result<Vec<SharedMachine>> {
    let rows = conn
        .prepare_cached(
            "SELECT m.id, m.user_id, u.name FROM machine_model_teams s
             JOIN machines m ON m.id = s.machine_id
             JOIN users u ON u.id = m.user_id
             WHERE s.team_id = ?1
             ORDER BY m.name COLLATE NOCASE, u.name COLLATE NOCASE, m.id",
        )?
        .query_map([team], |row| {
            Ok((row.get::<_, i64>(0)?, UserId(row.get(1)?), row.get(2)?))
        })?
        .collect::<rusqlite::Result<Vec<(i64, UserId, String)>>>()?;
    let mut shared = Vec::new();
    for (id, owner, owner_name) in rows {
        if let ModelAccess::Usable(machine) = model_access(conn, user, team, id)? {
            shared.push(SharedMachine {
                machine,
                owner,
                owner_name,
            });
        }
    }
    Ok(shared)
}

/// The teams machine `id`'s models are shared with, by id, ascending: every share its owner
/// made, those that don't count while they are out of the team included (`model_access`).
fn model_teams(conn: &Connection, id: i64) -> rusqlite::Result<Vec<i64>> {
    conn.prepare_cached(
        "SELECT team_id FROM machine_model_teams WHERE machine_id = ?1 ORDER BY team_id",
    )?
    .query_map([id], |row| row.get(0))?
    .collect()
}

/// Clears the model machine of every chat whose model runs on machine `id`, whoever's chat it
/// is, so the machine can be deleted (`chat_sessions.model_machine_id` holds it). Those chats keep
/// provider `machine`, so they make no call until another model is picked.
pub fn clear_model_machine(conn: &Connection, id: i64) -> rusqlite::Result<usize> {
    conn.execute(
        "UPDATE chat_sessions SET model_machine_id = NULL WHERE model_machine_id = ?1",
        [id],
    )
}

/// What a folder change or the folder menu says when `machine` gave no answer.
pub fn unavailable(machine: &str, err: &RelayError) -> String {
    match err {
        RelayError::Offline => {
            format!("{machine} is offline; start director-machine there, or pick another machine")
        }
        RelayError::Busy => format!("{machine} has too many requests waiting; try again shortly"),
        RelayError::NoAnswer => format!("{machine} didn't answer in time"),
    }
}

/// Why a harness didn't start on `machine`: it's offline or busy, or the machine refused it (the
/// harness isn't offered there, the shell is off, it's locked, 4 run already).
pub fn unavailable_harness(machine: &str, err: &StreamError) -> String {
    match err {
        StreamError::Relay(err) => unavailable(machine, err),
        StreamError::Refused(why) | StreamError::Failed(why) => format!("{machine} said: {why}"),
        StreamError::Timeout => format!("{machine} didn't start it in time"),
    }
}

/// Why a harness that started ended before its CLI exited.
pub fn harness_failed(err: &StreamError) -> String {
    match err {
        StreamError::Relay(_) => {
            "its machine's link closed, so its running call's outcome is unknown".to_owned()
        }
        StreamError::Refused(why) | StreamError::Failed(why) => why.clone(),
        StreamError::Timeout => "the turn's time ran out".to_owned(),
    }
}

/// The result of a tool call `machine` gave no answer to. A call that `writes` and was handed
/// over may have run: its outcome is unknown, and the model must check before trying again.
pub fn unanswered_tool(machine: &str, err: &RelayError, writes: bool) -> String {
    match err {
        RelayError::NoAnswer if writes => format!(
            "outcome unknown: {machine} didn't answer in time, so this may have run in part or in \
             full; check before trying again"
        ),
        RelayError::NoAnswer => unavailable(machine, err),
        RelayError::Offline | RelayError::Busy => format!("not run: {}", unavailable(machine, err)),
    }
}

pub fn routes() -> Router<Arc<Machines>> {
    Router::new()
        .route("/folders", get(list_local_folder).post(make_local_folder))
        .route("/machines", get(list))
        .route("/machines/join-codes", post(new_join_code))
        .route("/machines/join", post(join))
        .route("/machines/download/{target}", get(download))
        .route("/machines/{id}", patch(rename).delete(remove))
        .route(
            "/machines/{id}/model-teams/{team}",
            put(share_models).delete(unshare_models),
        )
        .route("/teams/{id}/machines", get(team_machines))
        .route(
            "/machines/{id}/folders",
            get(list_machine_folder).post(make_machine_folder),
        )
        .route("/machines/{id}/unlock", post(start_unlock))
        .route("/machines/{id}/unlock/finish", post(finish_unlock))
        .route("/machines/{id}/lock", post(lock_machine))
        .route("/machines/{id}/update", post(update_program))
        .route("/machine/link", get(link))
        .route("/machine/passkeys", get(account_passkeys))
        .route("/machine/download/{target}", get(machine_download))
}

/// `GET /api/folders?path=`: a folder's subfolders on this computer, to pick a chat's folders
/// from; without `path`, the home folder's, which a `path` may also start with as `~`. 403 on a
/// server with a public URL and for anyone but the operator (`Machines::this_computer_refusal`);
/// 400 when the path is relative, a network share or device path, missing or not a folder, or
/// when the folder can't be read.
async fn list_local_folder(
    State(machines): State<Arc<Machines>>,
    Extension(user): Extension<UserId>,
    Query(query): Query<ListQuery>,
) -> Result<Json<FolderListing>, ApiError> {
    if let Some(why) = machines.this_computer_refusal(user).await? {
        return Err(ApiError::new(StatusCode::FORBIDDEN, why));
    }
    list_folder(&machines, None, query.path).await
}

/// `GET /api/machines/:id/folders?path=`: the same, on one of the caller's machines. 404 when it
/// isn't theirs; 503 while it is offline or busy, 504 when it doesn't answer in 10 s.
async fn list_machine_folder(
    State(machines): State<Arc<Machines>>,
    Extension(user): Extension<UserId>,
    UrlPath(id): UrlPath<i64>,
    Query(query): Query<ListQuery>,
) -> Result<Json<FolderListing>, ApiError> {
    let machine = machines.find(user, id).await?.ok_or_else(no_such_machine)?;
    list_folder(&machines, Some(&machine), query.path).await
}

async fn list_folder(
    machines: &Machines,
    machine: Option<&OnMachine>,
    path: Option<String>,
) -> Result<Json<FolderListing>, ApiError> {
    let answer = machines
        .ask(
            machine.map(|machine| machine.id),
            Op::ListFolder { path },
            FOLDER_TIMEOUT,
        )
        .await;
    match answer {
        Ok(Answer::Folders(listing)) => listing.map(Json).map_err(ApiError::bad_request),
        Ok(_) => Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "the machine's answer isn't a listing",
        )),
        Err(err) => {
            let status = match err {
                RelayError::Offline | RelayError::Busy => StatusCode::SERVICE_UNAVAILABLE,
                RelayError::NoAnswer => StatusCode::GATEWAY_TIMEOUT,
            };
            let name = machine.map_or("this computer", |machine| &machine.name);
            Err(ApiError::new(status, unavailable(name, &err)))
        }
    }
}

/// `POST /api/folders`: New folder on this computer (`Op::MakeFolder`): 201 with the folder.
/// 403 as for `GET /api/folders`; 400 with the reason when the folder can't be made
/// (`folders::make_folder`).
async fn make_local_folder(
    State(machines): State<Arc<Machines>>,
    Extension(user): Extension<UserId>,
    Json(input): Json<NewFolder>,
) -> Result<(StatusCode, Json<MadeFolder>), ApiError> {
    if let Some(why) = machines.this_computer_refusal(user).await? {
        return Err(ApiError::new(StatusCode::FORBIDDEN, why));
    }
    make_folder(&machines, None, input).await
}

/// `POST /api/machines/:id/folders`: the same on one of the caller's machines. 404 when it isn't
/// theirs; 423 while it is locked; 503 while it is offline or busy; 504 when it doesn't answer in
/// 10 s, when the folder may or may not have been made.
async fn make_machine_folder(
    State(machines): State<Arc<Machines>>,
    Extension(user): Extension<UserId>,
    UrlPath(id): UrlPath<i64>,
    Json(input): Json<NewFolder>,
) -> Result<(StatusCode, Json<MadeFolder>), ApiError> {
    let machine = machines.find(user, id).await?.ok_or_else(no_such_machine)?;
    make_folder(&machines, Some(&machine), input).await
}

async fn make_folder(
    machines: &Machines,
    machine: Option<&OnMachine>,
    input: NewFolder,
) -> Result<(StatusCode, Json<MadeFolder>), ApiError> {
    let op = Op::MakeFolder {
        parent: input.parent,
        name: input.name,
    };
    let answer = machines
        .ask(machine.map(|machine| machine.id), op, FOLDER_TIMEOUT)
        .await;
    match answer {
        Ok(Answer::Made(made)) => made
            .map(|path| (StatusCode::CREATED, Json(MadeFolder { path })))
            .map_err(ApiError::bad_request),
        // An older director-machine can't read the op, and says to update it.
        Ok(Answer::Refused(why)) => Err(ApiError::bad_request(why)),
        Ok(Answer::NeedsUnlock) => Err(locked(machine)),
        Ok(_) => Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "the machine's answer isn't a new folder",
        )),
        Err(err) => {
            let status = match err {
                RelayError::Offline | RelayError::Busy => StatusCode::SERVICE_UNAVAILABLE,
                RelayError::NoAnswer => StatusCode::GATEWAY_TIMEOUT,
            };
            let name = machine.map_or("this computer", |machine| &machine.name);
            Err(ApiError::new(status, unanswered_tool(name, &err, true)))
        }
    }
}

/// `POST /api/machines/:id/unlock`: begins unlocking one of the caller's machines
/// (`Op::UnlockStart`): what one of their passkeys pinned there must sign. 404 when it isn't
/// theirs; 400 when it has no lock, or too many unlocks wait; 503 while it's offline or busy;
/// 504 when it doesn't answer in 10 s.
async fn start_unlock(
    State(machines): State<Arc<Machines>>,
    Extension(user): Extension<UserId>,
    UrlPath(id): UrlPath<i64>,
) -> Result<Json<Unlocking>, ApiError> {
    let machine = machines.find(user, id).await?.ok_or_else(no_such_machine)?;
    match ask_lock(&machines, &machine, Op::UnlockStart).await? {
        Answer::Challenge(Ok(challenge)) => Ok(Json(Unlocking {
            challenge: challenge.id,
            options: challenge.options,
        })),
        Answer::Challenge(Err(why)) | Answer::Refused(why) => Err(ApiError::bad_request(why)),
        _ => Err(not_a_lock_answer()),
    }
}

/// `POST /api/machines/:id/unlock/finish`: the passkey's answer to the machine's challenge,
/// which the machine checks itself. 200 with its lock now; 400 with why when it refused; the
/// rest as for `start_unlock`.
async fn finish_unlock(
    State(machines): State<Arc<Machines>>,
    Extension(user): Extension<UserId>,
    UrlPath(id): UrlPath<i64>,
    Json(input): Json<UnlockMachine>,
) -> Result<Json<LockState>, ApiError> {
    let machine = machines.find(user, id).await?.ok_or_else(no_such_machine)?;
    let op = Op::UnlockFinish {
        challenge: input.challenge,
        credential: Box::new(input.credential),
    };
    match ask_lock(&machines, &machine, op).await? {
        Answer::Lock(lock) => {
            tracing::info!(machine_id = machine.id, ?lock, "machine unlocked");
            Ok(Json(lock))
        }
        Answer::Refused(why) => Err(ApiError::bad_request(why)),
        _ => Err(not_a_lock_answer()),
    }
}

/// `POST /api/machines/:id/lock`: Lock now, on one of the caller's machines. 200 with its lock
/// now (`off` when it has none); the rest as for `start_unlock`.
async fn lock_machine(
    State(machines): State<Arc<Machines>>,
    Extension(user): Extension<UserId>,
    UrlPath(id): UrlPath<i64>,
) -> Result<Json<LockState>, ApiError> {
    let machine = machines.find(user, id).await?.ok_or_else(no_such_machine)?;
    match ask_lock(&machines, &machine, Op::Lock).await? {
        Answer::Lock(lock) => Ok(Json(lock)),
        Answer::Refused(why) => Err(ApiError::bad_request(why)),
        _ => Err(not_a_lock_answer()),
    }
}

/// `op`'s answer from `machine`; an unreachable machine as for the folder menu.
async fn ask_lock(machines: &Machines, machine: &OnMachine, op: Op) -> Result<Answer, ApiError> {
    machines
        .ask(Some(machine.id), op, FOLDER_TIMEOUT)
        .await
        .map_err(|err| {
            let status = match err {
                RelayError::Offline | RelayError::Busy => StatusCode::SERVICE_UNAVAILABLE,
                RelayError::NoAnswer => StatusCode::GATEWAY_TIMEOUT,
            };
            ApiError::new(status, unavailable(&machine.name, &err))
        })
}

/// `POST /api/machines/:id/update`: replaces the program on one of the caller's machines with
/// this server's build for it, which the machine fetches, checks and restarts on (`Op::Update`).
/// 202 once the new program is in place, the machine then restarting; 409 saying what it would
/// stop, while that runs and `force` isn't given; 400 with why when it runs this build already,
/// doesn't say its build (so can't be updated from here), this server offers no build for it, or it
/// refused (the shell off, a folder only an administrator may write to, a failed download or
/// check); 423 while it's locked; 404 when it isn't theirs; 503 while it's offline or busy; 504
/// when it doesn't answer within 5 minutes, when it may or may not have updated.
async fn update_program(
    State(machines): State<Arc<Machines>>,
    Extension(user): Extension<UserId>,
    UrlPath(id): UrlPath<i64>,
    Json(input): Json<UpdateProgram>,
) -> Result<StatusCode, ApiError> {
    let machine = machines.find(user, id).await?.ok_or_else(no_such_machine)?;
    let name = &machine.name;
    if !machines.is_online(id) {
        let offline = unavailable(name, &RelayError::Offline);
        return Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, offline));
    }
    let build = machines.relay.build(id);
    let offered = build.as_ref().and_then(|build| {
        machines
            .downloads
            .iter()
            .find(|download| download.target.name() == build.target)
    });
    let program = program_of(&machine.os, build.as_ref(), &machines.downloads);
    let (build, offered) = match (program, &build, offered) {
        (Program::Differs, Some(build), Some(offered)) => (build, offered),
        (Program::Same, ..) => {
            let why = format!("{name} runs this server's build already");
            return Err(ApiError::bad_request(why));
        }
        (Program::Unknown, ..) => {
            let why = format!(
                "{name} didn't say which build it runs, so it can't be updated from here: if \
                 it's an old director-machine, update it by hand once (Add a machine has the \
                 command); otherwise see why its log says it can't read its own file"
            );
            return Err(ApiError::bad_request(why));
        }
        _ => {
            let why = format!("this server offers no build for {name}");
            return Err(ApiError::bad_request(why));
        }
    };
    tracing::info!(
        machine_id = id,
        from = %build.sha256,
        to = %offered.sha256,
        force = input.force,
        "machine updating"
    );
    let op = Op::Update {
        sha256: offered.sha256.clone(),
        force: input.force,
    };
    let answer = machines
        .ask(Some(id), op, UPDATE_TIMEOUT)
        .await
        .map_err(|err| {
            let status = match err {
                RelayError::Offline | RelayError::Busy => StatusCode::SERVICE_UNAVAILABLE,
                RelayError::NoAnswer => StatusCode::GATEWAY_TIMEOUT,
            };
            ApiError::new(status, unavailable(name, &err))
        })?;
    match answer {
        Answer::Updated => {
            tracing::info!(machine_id = id, "machine updated; restarting");
            Ok(StatusCode::ACCEPTED)
        }
        Answer::Busy(running) => Err(ApiError::new(
            StatusCode::CONFLICT,
            format!("{name} would stop {}", would_stop(&running)),
        )),
        Answer::NeedsUnlock => Err(locked(Some(&machine))),
        Answer::Refused(why) => Err(ApiError::bad_request(format!("{name} said: {why}"))),
        _ => Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "the machine's answer isn't an update's; update director-machine there",
        )),
    }
}

/// What a busy machine's update would stop, for its owner: "1 background job, 2 terminals".
fn would_stop(running: &Running) -> String {
    [
        (running.shells, "shell command"),
        (running.jobs, "background job"),
        (running.harnesses, "harness run"),
        (running.kernels, "Python kernel"),
        (running.terminals, "terminal"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, what)| match count {
        1 => format!("1 {what}"),
        _ => format!("{count} {what}s"),
    })
    .collect::<Vec<_>>()
    .join(", ")
}

fn not_a_lock_answer() -> ApiError {
    ApiError::new(
        StatusCode::BAD_GATEWAY,
        "the machine's answer isn't its lock's; update director-machine there",
    )
}

/// 423: `machine` is locked.
fn locked(machine: Option<&OnMachine>) -> ApiError {
    let name = machine.map_or("this computer", |machine| &machine.name);
    ApiError::new(
        StatusCode::LOCKED,
        format!("{name} is locked; unlock it with your passkey first"),
    )
}

/// `GET /api/machines`: whether the caller may use this computer, and their machines.
async fn list(
    State(machines): State<Arc<Machines>>,
    Extension(user): Extension<UserId>,
) -> Result<Json<MachineList>, ApiError> {
    let this_computer = machines.this_computer_refusal(user).await?.is_none();
    let rows = machines
        .db
        .call(move |conn| {
            let mut rows = conn
                .prepare_cached(
                    "SELECT id, name, os, last_seen_at, created_at, mcp_json, harnesses_json
                     FROM machines
                     WHERE user_id = ?1 ORDER BY name COLLATE NOCASE, id",
                )?
                .query_map([user.0], |row| {
                    let id = row.get(0)?;
                    Ok(Machine {
                        id,
                        name: row.get(1)?,
                        os: row.get(2)?,
                        online: false,
                        offers_models: false,
                        shares: Vec::new(),
                        lock: LockState::Off,
                        model_teams: Vec::new(),
                        mcp: read_mcp(id, row.get(5)?)
                            .into_iter()
                            .map(McpServerInfo::from)
                            .collect(),
                        harnesses: read_harnesses(id, row.get(6)?),
                        program: None,
                        last_seen_at: row.get(3)?,
                        created_at: row.get(4)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<Machine>>>()?;
            for machine in &mut rows {
                machine.model_teams = model_teams(conn, machine.id)?;
            }
            Ok(rows)
        })
        .await?;
    let listed = rows
        .into_iter()
        .map(|machine| machines.as_linked(machine))
        .collect();
    Ok(Json(MachineList {
        this_computer,
        machines: listed,
        downloads: machines.downloads(),
    }))
}

/// `POST /api/machines/join-codes`: a code that joins one machine to the caller's account, for
/// 10 minutes. Expired codes are dropped. On a server with a public URL, 403 until the account
/// has a passkey.
async fn new_join_code(
    State(machines): State<Arc<Machines>>,
    Extension(user): Extension<UserId>,
) -> Result<(StatusCode, Json<JoinCode>), ApiError> {
    // On a server with a public URL, a password alone mustn't add a machine, and the machine's
    // lock pins the account's passkeys when it joins.
    if machines.this_computer.is_none() {
        let passkeys = machines
            .db
            .call(move |conn| passkeys::count(conn, user))
            .await?;
        if passkeys == 0 {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "add a passkey first (Settings → Account): on this server, adding a machine takes one",
            ));
        }
    }
    let (code, code_hash) = auth::new_token()?;
    let expires_at = machines
        .db
        .call(move |conn| {
            conn.execute(
                &format!("DELETE FROM machine_join_codes WHERE expires_at <= {NOW}"),
                [],
            )?;
            conn.query_row(
                "INSERT INTO machine_join_codes (code_hash, user_id, expires_at)
                 VALUES (?1, ?2, strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '+10 minutes'))
                 RETURNING expires_at",
                params![code_hash, user.0],
                |row| row.get(0),
            )
        })
        .await?;
    Ok((StatusCode::CREATED, Json(JoinCode { code, expires_at })))
}

/// `POST /api/machines/join`, with no login: a machine joins the account whose code it has. The
/// code is used up; the token in the answer is the machine's from then on. 401 for a code that
/// is wrong, used or expired, 400 for a bad name or OS.
async fn join(
    State(machines): State<Arc<Machines>>,
    Json(input): Json<Join>,
) -> Result<(StatusCode, Json<Joined>), ApiError> {
    let name = check_name(&input.name)?;
    let os = input.os.trim().to_owned();
    if os.is_empty() || os.chars().count() > MAX_OS_CHARS {
        return Err(ApiError::bad_request(format!(
            "os must be 1 to {MAX_OS_CHARS} characters"
        )));
    }
    let bad_code = || {
        ApiError::new(
            StatusCode::UNAUTHORIZED,
            "that join code is wrong, used or expired; make a new one on the Machines page",
        )
    };
    if !auth::is_token_shaped(&input.code) {
        return Err(bad_code());
    }
    let code_hash = auth::hash_token(&input.code);
    let (token, token_hash) = auth::new_token()?;
    let joined = machines
        .db
        .call(move |conn| {
            let tx = conn.transaction()?;
            let user: Option<i64> = tx
                .query_row(
                    &format!(
                        "DELETE FROM machine_join_codes WHERE code_hash = ?1 AND expires_at > {NOW}
                         RETURNING user_id"
                    ),
                    [&code_hash],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(user) = user else {
                return Ok(None);
            };
            let id: i64 = tx.query_row(
                "INSERT INTO machines (user_id, name, os, token_hash) VALUES (?1, ?2, ?3, ?4)
                 RETURNING id",
                params![user, name, os, token_hash],
                |row| row.get(0),
            )?;
            tx.commit()?;
            Ok(Some(id))
        })
        .await?;
    let machine_id = joined.ok_or_else(bad_code)?;
    tracing::info!(machine_id, "machine joined");
    Ok((StatusCode::CREATED, Json(Joined { machine_id, token })))
}

/// `GET /api/machines/download/{target}`: a `director-machine` build this server offers, as a
/// file to save. For a login or, with none, a join code that's neither used nor expired
/// (`Authorization: Bearer <code>`), which this doesn't use up: a computer with no browser fetches
/// the program with the code it then joins with. 401 with neither, 404 for a build this server
/// doesn't offer.
async fn download(
    State(machines): State<Arc<Machines>>,
    Extension(Caller(caller)): Extension<Caller>,
    target: Result<UrlPath<DownloadTarget>, PathRejection>,
    req: Request,
) -> Result<Response, ApiError> {
    if caller.is_none() && !machines.join_code_is_live(req.headers()).await? {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "sign in first, or send a live join code",
        ));
    }
    serve_download(&machines, target, req).await
}

/// `GET /api/machine/download/{target}`: a `director-machine` build this server offers, for a
/// machine fetching its own update (`Op::Update`) with its token (`Authorization: Bearer
/// <token>`), as its link takes; a login or join code doesn't open it. 401 without the token, 404
/// for a build this server doesn't offer. The public limit doesn't count it: machines behind one
/// router shouldn't share sign-ins' limit, and the token is checked by a SHA-256 alone.
async fn machine_download(
    State(machines): State<Arc<Machines>>,
    target: Result<UrlPath<DownloadTarget>, PathRejection>,
    req: Request,
) -> Result<Response, ApiError> {
    let machine = machines.authenticate(req.headers()).await?;
    tracing::info!(machine_id = machine, "machine downloading its update");
    serve_download(&machines, target, req).await
}

/// The build `target` names, as a file to save; 404 for a build this server doesn't offer.
async fn serve_download(
    machines: &Machines,
    target: Result<UrlPath<DownloadTarget>, PathRejection>,
    req: Request,
) -> Result<Response, ApiError> {
    let no_such_download = || ApiError::new(StatusCode::NOT_FOUND, "no such download");
    // A name that isn't a `DownloadTarget` is one more build this server doesn't offer; the
    // target only ever picks a file from `downloads`, so nothing in it reaches a path.
    let UrlPath(target) = target.map_err(|_| no_such_download())?;
    let file = &machines
        .downloads
        .iter()
        .find(|download| download.target == target)
        .ok_or_else(no_such_download)?
        .file;
    let res = ServeFile::new(file).try_call(req).await.map_err(|err| {
        tracing::error!(error = %err, file = %file.display(), "reading a download failed");
        ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
    })?;
    // Its file was there at startup; a release's files don't go while it runs.
    if res.status() == StatusCode::NOT_FOUND {
        return Err(no_such_download());
    }
    let mut res = res.map(Body::new);
    let headers = res.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    let disposition = format!("attachment; filename=\"{}\"", target.saved_as());
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&disposition).expect("a file name in plain ASCII"),
    );
    Ok(res)
}

/// `PATCH /api/machines/:id`: renames one of the caller's machines.
async fn rename(
    State(machines): State<Arc<Machines>>,
    Extension(user): Extension<UserId>,
    UrlPath(id): UrlPath<i64>,
    Json(update): Json<MachineUpdate>,
) -> Result<Json<Machine>, ApiError> {
    let name = check_name(&update.name)?;
    let renamed = machines
        .db
        .call(move |conn| {
            let renamed = conn
                .query_row(
                    "UPDATE machines SET name = ?3 WHERE id = ?1 AND user_id = ?2
                     RETURNING id, name, os, last_seen_at, created_at, mcp_json, harnesses_json",
                    params![id, user.0, name],
                    |row| {
                        let id = row.get(0)?;
                        Ok(Machine {
                            id,
                            name: row.get(1)?,
                            os: row.get(2)?,
                            online: false,
                            offers_models: false,
                            shares: Vec::new(),
                            lock: LockState::Off,
                            model_teams: Vec::new(),
                            mcp: read_mcp(id, row.get(5)?)
                                .into_iter()
                                .map(McpServerInfo::from)
                                .collect(),
                            harnesses: read_harnesses(id, row.get(6)?),
                            program: None,
                            last_seen_at: row.get(3)?,
                            created_at: row.get(4)?,
                        })
                    },
                )
                .optional()?;
            renamed
                .map(|machine| {
                    Ok(Machine {
                        model_teams: model_teams(conn, machine.id)?,
                        ..machine
                    })
                })
                .transpose()
        })
        .await?
        .ok_or_else(no_such_machine)?;
    Ok(Json(machines.as_linked(renamed)))
}

/// `PUT /api/machines/:id/model-teams/:team`: shares the models of one of the caller's machines
/// with a team they may use (`teams::usable`), so its members' chats in that team may run their
/// models on it (`model_access`); its folders, shell and lock stay the caller's. 404 when the
/// machine isn't theirs or they may not use the team; 400 for a personal team. Sharing again
/// changes nothing.
async fn share_models(
    State(machines): State<Arc<Machines>>,
    Extension(user): Extension<UserId>,
    UrlPath((id, team)): UrlPath<(i64, i64)>,
) -> Result<StatusCode, ApiError> {
    let added = machines
        .db
        .call(move |conn| {
            if find(conn, user, id)?.is_none() {
                return Ok(Err(no_such_machine()));
            }
            if teams::usable(conn, user, team)?.is_none() {
                return Ok(Err(ApiError::new(StatusCode::NOT_FOUND, "no such team")));
            }
            if teams::is_personal(conn, team)? {
                return Ok(Err(ApiError::bad_request(
                    "a personal team is yours alone; share with a team of an organization",
                )));
            }
            let added = conn.execute(
                "INSERT INTO machine_model_teams (machine_id, team_id) VALUES (?1, ?2)
                 ON CONFLICT DO NOTHING",
                params![id, team],
            )?;
            Ok(Ok(added > 0))
        })
        .await??;
    if added {
        tracing::info!(machine_id = id, team_id = team, "machine's models shared");
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/teams/:id/machines`: the machines whose models the caller's chats in team `id` may
/// run on because their owners share them with it, the caller's own included (`shared_with`).
/// 404 for a team the caller may not use.
async fn team_machines(
    State(machines): State<Arc<Machines>>,
    Extension(user): Extension<UserId>,
    UrlPath(team): UrlPath<i64>,
) -> Result<Json<Vec<TeamMachine>>, ApiError> {
    let shared = machines
        .db
        .call(move |conn| {
            if teams::usable(conn, user, team)?.is_none() {
                return Ok(None);
            }
            shared_with(conn, user, team).map(Some)
        })
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such team"))?;
    let listed = shared
        .into_iter()
        .map(|shared| {
            let id = shared.machine.id;
            TeamMachine {
                id,
                name: shared.machine.name,
                owner: shared.owner_name,
                mine: shared.owner == user,
                online: machines.is_online(id),
                offers_models: machines.offered(id).is_some(),
            }
        })
        .collect();
    Ok(Json(listed))
}

/// `DELETE /api/machines/:id/model-teams/:team`: stops sharing a machine's models with a team.
/// Its owner may, and so may the team's managers (`Team::manages`), who can already change its
/// keys. The team's chats on it make no call from their next one (`model_access`), and go on if
/// it is shared again. 403 for a member of the team who doesn't manage it; 404 when the caller
/// may use neither the machine nor the team. Not shared already: 204.
async fn unshare_models(
    State(machines): State<Arc<Machines>>,
    Extension(user): Extension<UserId>,
    UrlPath((id, team)): UrlPath<(i64, i64)>,
) -> Result<StatusCode, ApiError> {
    let removed = machines
        .db
        .call(move |conn| {
            if find(conn, user, id)?.is_none() {
                match teams::usable(conn, user, team)? {
                    None => return Ok(Err(no_such_machine())),
                    Some(found) => {
                        if let Err(refused) = found.managed() {
                            return Ok(Err(refused));
                        }
                    }
                }
            }
            let removed = conn.execute(
                "DELETE FROM machine_model_teams WHERE machine_id = ?1 AND team_id = ?2",
                params![id, team],
            )?;
            Ok(Ok(removed > 0))
        })
        .await??;
    if removed {
        tracing::info!(
            machine_id = id,
            team_id = team,
            "machine's models no longer shared"
        );
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /api/machines/:id`: removes one of the caller's machines. Its token stops working at
/// once, its link closes, calls waiting on it fail, the caller's chats on it lose their folders,
/// every chat whose model ran on it, whoever's, loses its model machine, and each background
/// command running on it is lost, its chat told so and woken.
async fn remove(
    State(machines): State<Arc<Machines>>,
    Extension(user): Extension<UserId>,
    UrlPath(id): UrlPath<i64>,
) -> Result<StatusCode, ApiError> {
    let removed = machines
        .db
        .call(move |conn| {
            let tx = conn.transaction()?;
            // Before any chat is changed: someone else's machine is left as it is.
            if find(&tx, user, id)?.is_none() {
                return Ok(None);
            }
            // Only its owner's chats can have folders on it (`find`).
            tx.execute(
                "UPDATE chat_sessions SET machine_id = NULL, folders = '[]'
                 WHERE machine_id = ?1 AND user_id = ?2",
                params![id, user.0],
            )?;
            // They keep provider `machine`, so they make no call until another model is picked.
            clear_model_machine(&tx, id)?;
            // Its jobs' rows go with it, after their ends are told.
            let woken = jobs::lose_all(&tx, Some(id), jobs::MACHINE_REMOVED)?;
            tx.execute("DELETE FROM machines WHERE id = ?1", [id])?;
            tx.commit()?;
            Ok(Some(woken))
        })
        .await?;
    let Some(woken) = removed else {
        return Err(no_such_machine());
    };
    for session in woken {
        // The chat holds the receiver for as long as the server runs.
        let _ = machines.woken.send(session);
    }
    machines.relay.remove(id);
    tracing::info!(machine_id = id, "machine removed");
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/machine/passkeys`, with a machine's token (`Authorization: Bearer`), never a login:
/// its owner's passkeys, oldest first, for `director-machine lock on` to pin. Public keys only.
/// 401 for a token that isn't a machine's.
async fn account_passkeys(
    State(machines): State<Arc<Machines>>,
    headers: HeaderMap,
) -> Result<Json<Vec<AccountPasskey>>, ApiError> {
    let machine = machines.authenticate(&headers).await?;
    let rows = machines
        .db
        .call(move |conn| {
            conn.prepare_cached(
                "SELECT p.name, p.created_at, p.passkey
                 FROM passkeys p JOIN machines m ON m.user_id = p.user_id
                 WHERE m.id = ?1 ORDER BY p.id",
            )?
            .query_map([machine], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()
        })
        .await?;
    let passkeys = rows
        .into_iter()
        .map(|(name, created_at, json)| {
            let passkey = serde_json::from_str(&json).map_err(|err| {
                tracing::error!(error = %err, "a stored passkey can't be read");
                ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
            })?;
            Ok(AccountPasskey {
                name,
                created_at,
                passkey,
            })
        })
        .collect::<Result<Vec<_>, ApiError>>()?;
    Ok(Json(passkeys))
}

/// `GET /api/machine/link`, with the machine's token (`Authorization: Bearer`), checked before the
/// upgrade: then a WebSocket the machine keeps open while it runs (`Machines::serve_link`). The
/// daemon writes requests to it and the machine writes their answers (`protocol::ToMachine`,
/// `FromMachine`). It takes no login cookie, so a web page can't open it for a signed-in user (a
/// browser can't set this header on a WebSocket). A newer link replaces the machine's older one.
/// 401 for a token that is wrong or whose machine was removed.
async fn link(
    State(machines): State<Arc<Machines>>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let machine = machines.authenticate(&headers).await?;
    Ok(upgrade
        .max_message_size(MAX_FROM_MACHINE)
        .max_frame_size(MAX_FROM_MACHINE)
        .on_upgrade(move |socket| async move { machines.serve_link(machine, socket).await }))
}

fn check_name(name: &str) -> Result<String, ApiError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
        return Err(ApiError::bad_request(format!(
            "name must be 1 to {MAX_NAME_CHARS} characters"
        )));
    }
    Ok(name.to_owned())
}

fn no_such_machine() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "no such machine")
}

#[cfg(test)]
mod tests {
    use std::fs;

    use axum::body::Body;
    use axum::http::Request;
    use director_machine::protocol::ModelCall;
    use http_body_util::BodyExt;
    use reqwest::Url;
    use serde_json::Value;
    use tower::ServiceExt;

    use super::*;
    use crate::sessions::tests::insert_user;

    /// Who may run a model on a machine: its owner in any team, and others only in a team its
    /// owner shares it with, while the owner may still use that team.
    #[test]
    fn a_machines_models_are_its_owners_anywhere_and_a_teams_while_shared_with_it() {
        let db = Db::open_in_memory().unwrap();
        db.call_now(|conn| {
            let ana = insert_user(conn, "ana@example.com");
            let bob = insert_user(conn, "bob@example.com");
            let cy = insert_user(conn, "cy@example.com");
            let home = |user| teams::personal(conn, user).map(|team| team.unwrap().id);
            let (ana_home, bob_home) = (home(ana)?, home(bob)?);
            // Acme: Ana a member of Engineering, Bob a member of Engineering and Sales, Cy an
            // admin in neither.
            let acme: i64 = conn.query_row(
                "INSERT INTO orgs (name) VALUES ('Acme') RETURNING id",
                [],
                |r| r.get(0),
            )?;
            let team = |name: &str| {
                conn.query_row(
                    "INSERT INTO teams (org_id, name) VALUES (?1, ?2) RETURNING id",
                    params![acme, name],
                    |r| r.get::<_, i64>(0),
                )
            };
            let (engineering, sales) = (team("Engineering")?, team("Sales")?);
            conn.execute(
                "INSERT INTO org_members (org_id, user_id, role)
                 VALUES (?1, ?2, 'member'), (?1, ?3, 'member'), (?1, ?4, 'admin')",
                params![acme, ana.0, bob.0, cy.0],
            )?;
            conn.execute(
                "INSERT INTO team_members (team_id, user_id) VALUES (?1, ?3), (?1, ?4), (?2, ?4)",
                params![engineering, sales, ana.0, bob.0],
            )?;
            let gufo: i64 = conn.query_row(
                "INSERT INTO machines (user_id, name, os, token_hash)
                 VALUES (?1, 'gufo', 'linux', 'h') RETURNING id",
                [ana.0],
                |r| r.get(0),
            )?;
            let on_gufo = ModelAccess::Usable(OnMachine {
                id: gufo,
                name: "gufo".to_owned(),
                os: "linux".to_owned(),
            });
            let access = |user, team| model_access(conn, user, team, gufo);

            // Its owner's in any team, shared or not; nobody else's yet.
            assert_eq!(access(ana, ana_home)?, on_gufo);
            assert_eq!(access(ana, engineering)?, on_gufo);
            assert_eq!(access(bob, engineering)?, ModelAccess::NotShared);
            conn.execute(
                "INSERT INTO machine_model_teams (machine_id, team_id) VALUES (?1, ?2)",
                [gufo, engineering],
            )?;
            // Shared with Engineering: its members' and managers' there, and nowhere else.
            assert_eq!(access(bob, engineering)?, on_gufo);
            assert_eq!(access(cy, engineering)?, on_gufo);
            assert_eq!(access(bob, sales)?, ModelAccess::NotShared);
            assert_eq!(access(bob, bob_home)?, ModelAccess::NotShared);
            // While Ana is out of Engineering, the share doesn't count; back, it does.
            conn.execute(
                "DELETE FROM team_members WHERE team_id = ?1 AND user_id = ?2",
                [engineering, ana.0],
            )?;
            let listed = |user| {
                shared_with(conn, user, engineering).map(|shared| {
                    shared
                        .iter()
                        .map(|s| (s.machine.id, s.owner))
                        .collect::<Vec<_>>()
                })
            };
            assert_eq!(access(bob, engineering)?, ModelAccess::NotShared);
            assert_eq!(listed(bob)?, []);
            assert_eq!(access(ana, ana_home)?, on_gufo);
            conn.execute(
                "INSERT INTO team_members (team_id, user_id) VALUES (?1, ?2)",
                [engineering, ana.0],
            )?;
            assert_eq!(access(bob, engineering)?, on_gufo);
            assert_eq!(listed(bob)?, [(gufo, ana)]);
            // Nor for someone who may no longer use the team.
            conn.execute(
                "DELETE FROM team_members WHERE team_id = ?1 AND user_id = ?2",
                [engineering, bob.0],
            )?;
            assert_eq!(access(bob, engineering)?, ModelAccess::NotShared);
            assert_eq!(
                model_access(conn, ana, ana_home, gufo + 1)?,
                ModelAccess::Gone
            );
            Ok(())
        })
        .unwrap();
    }

    #[tokio::test]
    async fn the_route_takes_the_path_from_the_query_for_the_operator_alone() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("b/with space & more")).unwrap();
        fs::create_dir_all(root.path().join("data")).unwrap();
        let data_dir: Arc<Path> = dunce::canonicalize(root.path().join("data"))
            .unwrap()
            .into();
        let db = Db::open_in_memory().unwrap();
        let (operator, other) = db
            .call(|conn| {
                Ok((
                    insert_user(conn, "ann@example.com"),
                    insert_user(conn, "bob@example.com"),
                ))
            })
            .await
            .unwrap();
        let machines = Arc::new(Machines::new(db, Some(data_dir)));
        let given = |rel: &str| root.path().join(rel).to_str().unwrap().to_owned();
        let get_as = |user: UserId, path: String| {
            let machines = Arc::clone(&machines);
            async move {
                let url =
                    Url::parse_with_params("http://127.0.0.1/folders", [("path", path)]).unwrap();
                let uri = format!("{}?{}", url.path(), url.query().unwrap());
                let req = Request::get(uri)
                    .header(header::HOST, "127.0.0.1:7777")
                    .body(Body::empty())
                    .unwrap();
                let app = routes().layer(Extension(user)).with_state(machines);
                let res = app.oneshot(req).await.unwrap();
                let status = res.status();
                let bytes = res.into_body().collect().await.unwrap().to_bytes();
                (status, serde_json::from_slice::<Value>(&bytes).unwrap())
            }
        };
        let get = |path: String| get_as(operator, path);
        // This computer is the operator's alone.
        let (status, body) = get_as(other, given("b")).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        let (status, body) = get(given("b")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let resolved = dunce::canonicalize(root.path().join("b")).unwrap();
        assert_eq!(body["path"], resolved.to_str().unwrap());
        assert_eq!(body["folders"], serde_json::json!(["with space & more"]));
        assert_eq!(body["truncated"], false);
        let (status, body) = get(given("nope")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().contains("does not exist"));
    }

    /// New folder: on this computer for the operator alone, on a machine for its owner alone,
    /// and only where that machine shares; what it refuses is a 400 with its reason.
    #[tokio::test]
    async fn new_folder_is_made_on_this_computer_or_the_callers_machine() {
        let root = tempfile::tempdir().unwrap();
        for dir in ["dev", "data", "laptop-data"] {
            fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        let resolved = |rel: &str| dunce::canonicalize(root.path().join(rel)).unwrap();
        let given = |rel: &str| root.path().join(rel).to_str().unwrap().to_owned();
        let db = Db::open_in_memory().unwrap();
        let (operator, other, laptop, offline) = db
            .call(|conn| {
                let ann = insert_user(conn, "ann@example.com");
                let bob = insert_user(conn, "bob@example.com");
                let add = |name: &str| {
                    conn.query_row(
                        "INSERT INTO machines (user_id, name, os, token_hash)
                         VALUES (?1, ?2, 'linux', ?2) RETURNING id",
                        params![ann.0, name],
                        |row| row.get::<_, i64>(0),
                    )
                };
                let (laptop, offline) = (add("Laptop")?, add("Desk")?);
                Ok((ann, bob, laptop, offline))
            })
            .await
            .unwrap();
        let machines = Arc::new(Machines::new(db, Some(resolved("data").into())));
        // The laptop shares `dev` alone.
        let shared = Shared::new(resolved("laptop-data"), Roots::Under(vec![resolved("dev")]));
        let serving = tokio::spawn({
            let machines = Arc::clone(&machines);
            async move { machines.serve_in_process(laptop, shared, None, None).await }
        });
        tokio::time::timeout(Duration::from_secs(10), async {
            while !machines.is_online(laptop) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the laptop links");
        let post_as = |user: UserId, uri: String, parent: String, name: &str| {
            let machines = Arc::clone(&machines);
            let body = serde_json::json!({ "parent": parent, "name": name }).to_string();
            async move {
                let req = Request::post(uri)
                    .header(header::HOST, "127.0.0.1:7777")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body))
                    .unwrap();
                let app = routes().layer(Extension(user)).with_state(machines);
                let res = app.oneshot(req).await.unwrap();
                let status = res.status();
                let bytes = res.into_body().collect().await.unwrap().to_bytes();
                (status, serde_json::from_slice::<Value>(&bytes).unwrap())
            }
        };
        let on_laptop = format!("/machines/{laptop}/folders");

        // This computer is the operator's alone.
        let (status, body) = post_as(other, "/folders".into(), given("dev"), "a").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert!(!root.path().join("dev/a").exists());
        let (status, body) = post_as(operator, "/folders".into(), given("dev"), "a").await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(body["path"], resolved("dev/a").to_str().unwrap());
        let (status, body) = post_as(operator, "/folders".into(), given("dev"), "a").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body["error"].as_str().unwrap().contains("already exists"));

        // On the laptop, for its owner, inside what it shares; elsewhere, refused with why.
        let (status, body) = post_as(operator, on_laptop.clone(), given("dev"), "b").await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(body["path"], resolved("dev/b").to_str().unwrap());
        let (status, body) = post_as(operator, on_laptop.clone(), given(""), "c").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body["error"].as_str().unwrap().contains("isn't shared"));
        assert!(!root.path().join("c").exists());

        // Someone else's machine is a 404, and an offline one a 503; neither makes anything.
        let (status, _) = post_as(other, on_laptop, given("dev"), "d").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let uri = format!("/machines/{offline}/folders");
        let (status, body) = post_as(operator, uri, given("dev"), "d").await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert!(body["error"].as_str().unwrap().contains("Desk is offline"));
        assert!(!root.path().join("dev/d").exists());
        serving.abort();
    }

    /// Unlock, its finish and Lock now go to the owner's machine, which checks the passkey
    /// itself; the list shows its lock; New folder on it while locked is a 423.
    #[tokio::test]
    async fn a_machine_is_unlocked_and_locked_through_its_owner_alone() {
        use director_machine::lock::Lock;
        use director_machine::lock::soft::SoftPasskey;
        use director_machine::protocol::Limits;
        use webauthn_rs::prelude::{Url, Uuid, WebauthnBuilder};

        let root = tempfile::tempdir().unwrap();
        for dir in ["dev", "laptop-data"] {
            fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        let resolved = |rel: &str| dunce::canonicalize(root.path().join(rel)).unwrap();
        let db = Db::open_in_memory().unwrap();
        let (owner, other, laptop) = db
            .call(|conn| {
                let ann = insert_user(conn, "ann@example.com");
                let bob = insert_user(conn, "bob@example.com");
                let laptop = conn.query_row(
                    "INSERT INTO machines (user_id, name, os, token_hash)
                     VALUES (?1, 'Laptop', 'linux', 'h') RETURNING id",
                    [ann.0],
                    |row| row.get::<_, i64>(0),
                )?;
                Ok((ann, bob, laptop))
            })
            .await
            .unwrap();
        let server = "http://localhost:7777";
        let url = Url::parse(server).unwrap();
        let webauthn = WebauthnBuilder::new("localhost", &url)
            .unwrap()
            .build()
            .unwrap();
        let (options, state) = webauthn
            .start_passkey_registration(Uuid::new_v4(), "ann@example.com", "Ann", None)
            .unwrap();
        let mut soft = SoftPasskey::new(server);
        let answer = soft.register(&serde_json::to_value(&options).unwrap());
        let passkey = webauthn
            .finish_passkey_registration(&serde_json::from_value(answer).unwrap(), &state)
            .unwrap();
        let shared = Shared::with_limits(
            resolved("laptop-data"),
            Roots::Under(vec![resolved("dev")]),
            Limits {
                shell: true,
                lock: Some(Arc::new(Lock::new(server, vec![passkey], 12, 0).unwrap())),
            },
        );
        let machines = Arc::new(Machines::new(db, None));
        let serving = tokio::spawn({
            let machines = Arc::clone(&machines);
            async move { machines.serve_in_process(laptop, shared, None, None).await }
        });
        tokio::time::timeout(Duration::from_secs(10), async {
            while !machines.is_online(laptop) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the laptop links");
        let post_as = |user: UserId, uri: String, body: Option<Value>| {
            let machines = Arc::clone(&machines);
            async move {
                let mut req = Request::post(uri).header(header::HOST, "127.0.0.1:7777");
                let body = match body {
                    Some(body) => {
                        req = req.header(header::CONTENT_TYPE, "application/json");
                        Body::from(body.to_string())
                    }
                    None => Body::empty(),
                };
                let app = routes().layer(Extension(user)).with_state(machines);
                let res = app.oneshot(req.body(body).unwrap()).await.unwrap();
                let status = res.status();
                let bytes = res.into_body().collect().await.unwrap().to_bytes();
                (status, serde_json::from_slice::<Value>(&bytes).unwrap())
            }
        };
        let uri = |path: &str| format!("/machines/{laptop}{path}");
        let new_folder = || {
            let dev = root.path().join("dev").to_str().unwrap().to_owned();
            post_as(
                owner,
                uri("/folders"),
                Some(serde_json::json!({ "parent": dev, "name": "repo" })),
            )
        };

        // Someone else's machine: 404 on each.
        for path in ["/unlock", "/lock"] {
            assert_eq!(
                post_as(other, uri(path), None).await.0,
                StatusCode::NOT_FOUND
            );
        }
        // Locked: New folder is a 423, and the list shows it locked once the machine said so.
        let (status, body) = new_folder().await;
        assert_eq!(status, StatusCode::LOCKED, "{body}");
        assert_eq!(machines.lock_state(laptop), LockState::Locked);

        // Unlock: the challenge, then the passkey's answer, which the machine checks.
        let (status, body) = post_as(owner, uri("/unlock"), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["options"]["publicKey"]["rpId"], "localhost");
        let finish = serde_json::json!({
            "challenge": body["challenge"],
            "credential": soft.sign(&body["options"]),
        });
        let (status, answer) = post_as(owner, uri("/unlock/finish"), Some(finish.clone())).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(answer["state"], "unlocked");
        assert_eq!(answer["for_secs"], 12 * 3600);
        // The same answer again is refused by the machine.
        let (status, _) = post_as(owner, uri("/unlock/finish"), Some(finish)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(matches!(
            machines.lock_state(laptop),
            LockState::Unlocked { .. }
        ));
        assert_eq!(new_folder().await.0, StatusCode::CREATED);

        // Lock now.
        let (status, answer) = post_as(owner, uri("/lock"), None).await;
        assert_eq!(
            (status, &answer["state"]),
            (StatusCode::OK, &serde_json::json!("locked"))
        );
        assert_eq!(machines.lock_state(laptop), LockState::Locked);
        serving.abort();
    }

    /// A server with a public URL: the operator's folder menu is refused, and so is anything else
    /// asked of this computer, a write included, however the chat's folders got stored.
    #[tokio::test]
    async fn without_this_computer_its_disk_serves_nobody() {
        let root = tempfile::tempdir().unwrap();
        let ws = dunce::canonicalize(root.path()).unwrap();
        let db = Db::open_in_memory().unwrap();
        let operator = db
            .call(|conn| Ok(insert_user(conn, "ann@example.com")))
            .await
            .unwrap();
        let machines = Arc::new(Machines::new(db, None));
        assert_eq!(
            machines.this_computer_refusal(operator).await.unwrap(),
            Some(NO_THIS_COMPUTER)
        );

        let req = Request::get("/folders")
            .header(header::HOST, "127.0.0.1:7777")
            .body(Body::empty())
            .unwrap();
        let app = routes()
            .layer(Extension(operator))
            .with_state(Arc::clone(&machines));
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error"], NO_THIS_COMPUTER);

        let folders = vec![ws.to_str().unwrap().to_owned()];
        let write = Op::Run {
            call_id: "c1".to_owned(),
            folders: folders.clone(),
            tool: "write_file".to_owned(),
            arguments: serde_json::json!({ "path": "a.txt", "content": "x" }).to_string(),
            ask: false,
            approved: true,
        };
        for op in [
            write,
            Op::CheckFolders { folders },
            Op::ListFolder { path: None },
        ] {
            match machines.ask(None, op, FOLDER_TIMEOUT).await {
                Ok(Answer::Refused(why)) => assert_eq!(why, NO_THIS_COMPUTER),
                other => panic!("{other:?}"),
            }
        }
        assert!(!ws.join("a.txt").exists());
    }

    /// A machine's program, by its hello's build, against the builds offered.
    #[test]
    fn a_program_is_compared_with_the_build_offered_for_its_target() {
        let download = |target, sha256: &str| Download {
            target,
            file: PathBuf::from("unused"),
            sha256: sha256.to_owned(),
        };
        let both = [
            download(DownloadTarget::LinuxX86_64, "aa"),
            download(DownloadTarget::WindowsX86_64, "bb"),
        ];
        let build = |target: &str, sha256: &str| Build {
            target: target.to_owned(),
            sha256: sha256.to_owned(),
        };
        let cases = [
            ("linux", Some(build("linux-x86_64", "aa")), Program::Same),
            (
                "windows",
                Some(build("windows-x86_64", "bb")),
                Program::Same,
            ),
            ("linux", Some(build("linux-x86_64", "bb")), Program::Differs),
            (
                "windows",
                Some(build("windows-x86_64", "aa")),
                Program::Differs,
            ),
            ("linux", None, Program::Unknown),
            ("windows", None, Program::Unknown),
            // Nothing offered for its target, however it reports.
            (
                "macos",
                Some(build("macos-aarch64", "aa")),
                Program::NoBuild,
            ),
            (
                "linux",
                Some(build("linux-aarch64", "aa")),
                Program::NoBuild,
            ),
            ("macos", None, Program::NoBuild),
        ];
        for (os, build, program) in &cases {
            assert_eq!(
                program_of(os, build.as_ref(), &both),
                *program,
                "{os} {build:?}"
            );
        }
        // A server offering only the Linux build, or none.
        let linux = [download(DownloadTarget::LinuxX86_64, "aa")];
        let windows = Some(build("windows-x86_64", "bb"));
        assert_eq!(
            program_of("windows", windows.as_ref(), &linux),
            Program::NoBuild
        );
        assert_eq!(program_of("windows", None, &linux), Program::NoBuild);
        assert_eq!(program_of("linux", None, &[]), Program::NoBuild);
        // A target's name is its URL's, and starts with its OS.
        for target in DownloadTarget::ALL {
            assert_eq!(serde_json::to_value(target).unwrap(), target.name());
            assert!(target.name().starts_with(&format!("{}-", target.os())));
        }
    }

    /// On a real socket: what a machine's hello says of its program shows while it's online,
    /// compared with the build this server hashed from its downloads, and nothing once offline.
    #[tokio::test]
    async fn a_linked_machine_shows_whether_it_runs_the_build_offered() {
        use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest};

        let db = Db::open_in_memory().unwrap();
        let token = "ab".repeat(32);
        let token_hash = auth::hash_token(&token);
        let id = db
            .call(move |conn| {
                let user = insert_user(conn, "ann@example.com");
                conn.query_row(
                    "INSERT INTO machines (user_id, name, os, token_hash)
                     VALUES (?1, 'Laptop', 'linux', ?2) RETURNING id",
                    params![user.0, token_hash],
                    |row| row.get::<_, i64>(0),
                )
            })
            .await
            .unwrap();
        let downloads = tempfile::tempdir().unwrap();
        std::fs::write(
            downloads.path().join(DownloadTarget::LinuxX86_64.file()),
            "A",
        )
        .unwrap();
        let machines = Arc::new(Machines::new(db, None).with_downloads(downloads.path()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(
            axum::serve(listener, routes().with_state(Arc::clone(&machines))).into_future(),
        );
        let token = token.as_str();
        let open = |build: Option<Build>| async move {
            let mut request = format!("ws://{addr}/machine/link")
                .into_client_request()
                .unwrap();
            let bearer = format!("Bearer {token}").parse().unwrap();
            request.headers_mut().insert(header::AUTHORIZATION, bearer);
            let mut socket = tokio_tungstenite::connect_async(request).await.unwrap().0;
            let hello = FromMachine::Hello {
                models: None,
                shares: vec![],
                lock: LockState::Off,
                build,
            };
            let hello = tungstenite::Message::text(serde_json::to_string(&hello).unwrap());
            socket.send(hello).await.unwrap();
            socket
        };
        let shown = || {
            machines
                .as_linked(Machine {
                    id,
                    name: "Laptop".to_owned(),
                    os: "linux".to_owned(),
                    online: false,
                    offers_models: false,
                    shares: Vec::new(),
                    lock: LockState::Off,
                    model_teams: Vec::new(),
                    mcp: Vec::new(),
                    harnesses: Vec::new(),
                    program: None,
                    last_seen_at: String::new(),
                    created_at: String::new(),
                })
                .program
        };
        // Until the hello has been read.
        let until = |program: Option<Program>| async move {
            let waited = tokio::time::timeout(Duration::from_secs(10), async {
                while shown() != program {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            });
            waited
                .await
                .unwrap_or_else(|_| panic!("never shows {program:?}"));
        };
        assert_eq!(shown(), None);
        // SHA-256 of "A", as `update::this_build` would hash a program holding it.
        let a = "559aead08264d5795d3909718cdd05abd49572e84fe55590eef31a88a08fdffd";
        for (build, program) in [
            (Some(("linux-x86_64", a)), Program::Same),
            (
                Some(("linux-x86_64", &"cd".repeat(32)[..])),
                Program::Differs,
            ),
            (None, Program::Unknown),
        ] {
            let build = build.map(|(target, sha256)| Build {
                target: target.to_owned(),
                sha256: sha256.to_owned(),
            });
            let mut socket = open(build).await;
            until(Some(program)).await;
            socket.close(None).await.unwrap();
            until(None).await;
        }
    }

    /// On a real socket, with a ping every 100 ms and silence ending a link after 400 ms: a link
    /// opens with what its machine offers, and carries a model call's reply, its body in binary
    /// messages. It stays open while the machine answers pings, and closes, putting its machine
    /// offline, when it goes silent or sends a message over `MAX_FROM_MACHINE`.
    #[tokio::test]
    async fn a_link_carries_model_replies_and_closes_when_silent_or_too_big() {
        use director_machine::protocol::{Request, ToMachine};
        use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest};

        let db = Db::open_in_memory().unwrap();
        let token = "ab".repeat(32);
        let token_hash = auth::hash_token(&token);
        let id = db
            .call(move |conn| {
                let user = insert_user(conn, "ann@example.com");
                conn.query_row(
                    "INSERT INTO machines (user_id, name, os, token_hash)
                     VALUES (?1, 'Laptop', 'linux', ?2) RETURNING id",
                    params![user.0, token_hash],
                    |row| row.get::<_, i64>(0),
                )
            })
            .await
            .unwrap();
        let silent_for = Duration::from_millis(400);
        let machines = Arc::new(
            Machines::new(db, None).with_link_times(Duration::from_millis(100), silent_for),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = routes().with_state(Arc::clone(&machines));
        tokio::spawn(axum::serve(listener, app).into_future());
        let token = token.as_str();
        let open_offering = |models: Option<Offered>| async move {
            let mut request = format!("ws://{addr}/machine/link")
                .into_client_request()
                .unwrap();
            let bearer = format!("Bearer {token}").parse().unwrap();
            request.headers_mut().insert(header::AUTHORIZATION, bearer);
            let mut socket = tokio_tungstenite::connect_async(request).await.unwrap().0;
            let hello = serde_json::to_string(&FromMachine::Hello {
                models,
                shares: vec![],
                lock: director_machine::lock::LockState::Off,
                build: None,
            })
            .unwrap();
            socket
                .send(tungstenite::Message::text(hello))
                .await
                .unwrap();
            socket
        };
        let open = || open_offering(None);
        let text = |message: &FromMachine| {
            tungstenite::Message::text(serde_json::to_string(message).unwrap())
        };
        let until = |online: bool| {
            let machines = Arc::clone(&machines);
            async move {
                let waited = tokio::time::timeout(Duration::from_secs(10), async {
                    while machines.is_online(id) != online {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                });
                waited
                    .await
                    .unwrap_or_else(|_| panic!("online is never {online}"));
            }
        };

        // Its hello says what it offers, and a model call's reply crosses the link.
        let offered = Offered { window: Some(8192) };
        let mut socket = open_offering(Some(offered)).await;
        until(true).await;
        assert_eq!(machines.offered(id), Some(offered));
        let call = tokio::spawn({
            let machines = Arc::clone(&machines);
            async move {
                let call = ModelCall::List;
                let mut streamed = machines.stream(id, call, Duration::from_secs(30)).await?;
                let mut body = Vec::new();
                while let Some(bytes) = streamed.chunk().await? {
                    body.extend_from_slice(&bytes);
                }
                Ok::<_, StreamError>((streamed.status, body))
            }
        });
        let request = loop {
            match socket.next().await.unwrap().unwrap() {
                tungstenite::Message::Text(json) => match serde_json::from_str(&json).unwrap() {
                    ToMachine::Request(Request {
                        id,
                        op: Op::Model { .. },
                    }) => break id,
                    other => panic!("{other:?}"),
                },
                tungstenite::Message::Ping(_) => {}
                other => panic!("{other:?}"),
            }
        };
        let head = FromMachine::Head {
            id: request,
            status: 200,
            event_stream: false,
            retry_after_secs: None,
        };
        socket.send(text(&head)).await.unwrap();
        for piece in [&b"{\"data\":"[..], b"[]}"] {
            let frame = protocol::body_frame(request, piece);
            socket
                .send(tungstenite::Message::binary(frame))
                .await
                .unwrap();
        }
        let end = FromMachine::End {
            id: request,
            error: None,
        };
        socket.send(text(&end)).await.unwrap();
        assert_eq!(call.await.unwrap(), Ok((200, b"{\"data\":[]}".to_vec())));

        // A machine that reads its link answers the pings, and stays online past the silence.
        let reading = tokio::spawn(async move { while let Some(Ok(_)) = socket.next().await {} });
        tokio::time::sleep(silent_for * 3).await;
        assert!(machines.is_online(id));
        reading.abort();
        until(false).await;

        // One that doesn't read never answers them: its link is closed once silent.
        let quiet = open().await;
        until(true).await;
        let started = tokio::time::Instant::now();
        until(false).await;
        assert!(
            started.elapsed() >= silent_for / 2,
            "{:?}",
            started.elapsed()
        );
        drop(quiet);

        // A message over the limit closes the link, though the machine answers its pings.
        let (mut sink, mut stream) = open().await.split();
        until(true).await;
        let reading = tokio::spawn(async move { while let Some(Ok(_)) = stream.next().await {} });
        // The most a message may hold is taken, and the link stays.
        let skipped = tungstenite::Message::text("x".repeat(MAX_FROM_MACHINE));
        sink.send(skipped).await.unwrap();
        tokio::time::sleep(silent_for * 2).await;
        assert!(machines.is_online(id));
        let big = "x".repeat(MAX_FROM_MACHINE + 1);
        // Whether the write itself fails depends on when the daemon closes.
        let _ = sink.send(tungstenite::Message::text(big)).await;
        until(false).await;
        reading.abort();
    }

    /// What a machine's MCP servers and harnesses offer is stored as it reports it, held to the
    /// limits, and listed for its owner online or not.
    #[tokio::test]
    async fn a_machines_mcp_and_harness_reports_are_stored_checked_and_listed() {
        use director_machine::harness::{HarnessKind, HarnessModel};
        use director_machine::protocol::McpTool;
        use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest};

        let db = Db::open_in_memory().unwrap();
        let token = "ab".repeat(32);
        let token_hash = auth::hash_token(&token);
        let (user, id) = db
            .call(move |conn| {
                let user = insert_user(conn, "ann@example.com");
                let id = conn.query_row(
                    "INSERT INTO machines (user_id, name, os, token_hash)
                     VALUES (?1, 'Laptop', 'linux', ?2) RETURNING id",
                    params![user.0, token_hash],
                    |row| row.get::<_, i64>(0),
                )?;
                Ok((user, id))
            })
            .await
            .unwrap();
        let machines = Arc::new(Machines::new(db, None));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = routes().with_state(Arc::clone(&machines));
        tokio::spawn(axum::serve(listener, app).into_future());
        let mcp_of = || async {
            let Json(list) = list(State(Arc::clone(&machines)), Extension(user))
                .await
                .unwrap();
            list.machines.into_iter().next().unwrap().mcp
        };
        let harnesses_of = || async {
            let Json(list) = list(State(Arc::clone(&machines)), Extension(user))
                .await
                .unwrap();
            list.machines.into_iter().next().unwrap().harnesses
        };
        // Never reported: none.
        assert!(mcp_of().await.is_empty());
        assert!(harnesses_of().await.is_empty());

        let mut request = format!("ws://{addr}/machine/link")
            .into_client_request()
            .unwrap();
        let bearer = format!("Bearer {token}").parse().unwrap();
        request.headers_mut().insert(header::AUTHORIZATION, bearer);
        let mut socket = tokio_tungstenite::connect_async(request).await.unwrap().0;
        let send = |message: FromMachine| {
            tungstenite::Message::text(serde_json::to_string(&message).unwrap())
        };
        let hello = FromMachine::Hello {
            models: None,
            shares: vec![],
            lock: LockState::Off,
            build: None,
        };
        socket.send(send(hello)).await.unwrap();
        let tool = |name: &str| McpTool {
            name: name.to_owned(),
            description: "Searches.".to_owned(),
            input_schema: serde_json::json!({ "type": "object" }),
        };
        let report = |tools: Vec<McpTool>| FromMachine::Mcp {
            servers: vec![
                McpServer {
                    name: "github".to_owned(),
                    tools,
                    problems: vec![],
                },
                // Not a name a server can have: dropped.
                McpServer {
                    name: "Git Hub".to_owned(),
                    tools: vec![tool("mcp__Git Hub__x")],
                    problems: vec![],
                },
            ],
        };
        let reported = report(vec![tool("mcp__github__search"), tool("mcp__slack__post")]);
        socket.send(send(reported)).await.unwrap();
        let stored = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let mcp = mcp_of().await;
                if !mcp.is_empty() {
                    break mcp;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        let mcp = stored.await.expect("the report was stored within 10 s");
        assert_eq!(mcp.len(), 1);
        assert_eq!(mcp[0].name, "github");
        assert_eq!(mcp[0].tools, ["mcp__github__search"]);
        assert_eq!(
            mcp[0].problems,
            ["mcp__slack__post: dropped: its name isn't one of this server's tools"]
        );
        // A harness report: one per kind, the first; a model with no id dropped.
        let claude = |version: &str| HarnessReport {
            kind: HarnessKind::Claude,
            version: version.to_owned(),
            models: vec![
                HarnessModel {
                    id: "opus".to_owned(),
                    label: "Opus 5.5".to_owned(),
                    efforts: vec!["low".to_owned()],
                },
                HarnessModel {
                    id: String::new(),
                    label: "No id".to_owned(),
                    efforts: vec![],
                },
            ],
            problems: vec![],
            warnings: vec!["a warning".to_owned()],
        };
        let harnesses = FromMachine::Harnesses {
            harnesses: vec![claude("2.1.316"), claude("9.9.9")],
        };
        socket.send(send(harnesses)).await.unwrap();
        let stored = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let harnesses = harnesses_of().await;
                if !harnesses.is_empty() {
                    break harnesses;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        let listed = stored.await.expect("the harnesses were stored within 10 s");
        let mut expected = claude("2.1.316");
        expected.models.pop();
        assert_eq!(listed, [expected.clone()]);
        // A later report replaces it, and it stays listed once the machine is offline.
        socket
            .send(send(report(vec![tool("mcp__github__list")])))
            .await
            .unwrap();
        let replaced = tokio::time::timeout(Duration::from_secs(10), async {
            while mcp_of().await[0].tools != ["mcp__github__list"] {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        replaced.await.expect("the report was replaced within 10 s");
        drop(socket);
        let offline = tokio::time::timeout(Duration::from_secs(10), async {
            while machines.is_online(id) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        offline.await.expect("offline within 10 s");
        assert_eq!(mcp_of().await[0].tools, ["mcp__github__list"]);
        assert_eq!(harnesses_of().await, [expected]);
    }

    /// A machine's reports of its background commands, over its link: the first loses the jobs
    /// it had said started that it doesn't name; an end queues its chat's message, wakes the
    /// chat, and has the machine told to forget it; a job no chat owns is stopped. Removing the
    /// machine loses the job still running.
    #[tokio::test]
    async fn a_machines_job_reports_wake_their_chats_and_are_forgotten() {
        use director_machine::jobs::{JobEnd, JobExit};
        use director_machine::protocol::{Reply, Request, ToMachine};
        use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest};

        let db = Db::open_in_memory().unwrap();
        let token = "cd".repeat(32);
        let token_hash = auth::hash_token(&token);
        let (user, id, session, jobs) = db
            .call(move |conn| {
                let user = insert_user(conn, "ann@example.com");
                let id = conn.query_row(
                    "INSERT INTO machines (user_id, name, os, token_hash)
                     VALUES (?1, 'fedora', 'linux', ?2) RETURNING id",
                    params![user.0, token_hash],
                    |row| row.get::<_, i64>(0),
                )?;
                let session = crate::sessions::create(
                    conn,
                    crate::sessions::tests::owner(conn, user),
                    "t",
                    "a/b",
                    &Default::default(),
                    "openrouter",
                    Default::default(),
                )?
                .id;
                let mut jobs = Vec::new();
                for (command, started) in
                    [("make", true), ("make test", true), ("make docs", false)]
                {
                    let job = crate::jobs::insert(conn, session, Some(id), command)?;
                    if started {
                        crate::jobs::mark_started(conn, job)?;
                    }
                    jobs.push(job);
                }
                Ok((user, id, session, jobs))
            })
            .await
            .unwrap();
        let machines = Arc::new(Machines::new(db.clone(), None));
        let mut woken = machines.take_woken().unwrap();
        assert!(machines.take_woken().is_none(), "taken once");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = routes().with_state(Arc::clone(&machines));
        tokio::spawn(axum::serve(listener, app).into_future());
        let mut request = format!("ws://{addr}/machine/link")
            .into_client_request()
            .unwrap();
        let bearer = format!("Bearer {token}").parse().unwrap();
        request.headers_mut().insert(header::AUTHORIZATION, bearer);
        let mut socket = tokio_tungstenite::connect_async(request).await.unwrap().0;
        let send = |message: FromMachine| {
            tungstenite::Message::text(serde_json::to_string(&message).unwrap())
        };
        let hello = FromMachine::Hello {
            models: None,
            shares: vec![],
            lock: LockState::Off,
            build: None,
        };
        socket.send(send(hello)).await.unwrap();
        let queued = || {
            let db = db.clone();
            async move {
                db.call(move |conn| crate::chat_store::queued(conn, session))
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|queued| (queued.text, queued.from))
                    .collect::<Vec<_>>()
            }
        };
        let next_woken = async |woken: &mut mpsc::UnboundedReceiver<i64>| {
            tokio::time::timeout(Duration::from_secs(10), woken.recv())
                .await
                .expect("a chat is woken within 10 s")
        };
        let job = |n: usize| crate::jobs::call_id(jobs[n]);

        // The first report names the first job alone: the second is lost; the third hasn't
        // started, so it isn't judged.
        let first = vec![Job {
            call_id: job(0),
            ended: None,
        }];
        socket
            .send(send(FromMachine::Jobs { jobs: first }))
            .await
            .unwrap();
        assert_eq!(next_woken(&mut woken).await, Some(session));
        let lost = format!(
            "Job {} (`make test`) on fedora was lost:\n\ndirector-machine on fedora restarted \
             while it ran, so how it ended is unknown.",
            jobs[1]
        );
        assert_eq!(queued().await, [(lost.clone(), Some(session))]);

        // An end, and a job no chat owns.
        let ended = Job {
            call_id: job(0),
            ended: Some(JobEnd {
                how: JobExit::Exited { code: Some(0) },
                after_ms: 2_000,
                output: "stdout:\nok".to_owned(),
            }),
        };
        let stranger = Job {
            call_id: "job-99".to_owned(),
            ended: None,
        };
        socket
            .send(send(FromMachine::Jobs {
                jobs: vec![ended, stranger],
            }))
            .await
            .unwrap();
        assert_eq!(next_woken(&mut woken).await, Some(session));
        let message = format!(
            "Job {} (`make`) on fedora exited with 0 after 2 s:\n\nstdout:\nok",
            jobs[0]
        );
        assert_eq!(
            queued().await,
            [(lost, Some(session)), (message, Some(session))]
        );
        // The machine is told to forget the end, and to stop the stranger.
        let mut asked = Vec::new();
        while asked.len() < 2 {
            let read = tokio::time::timeout(Duration::from_secs(10), socket.next());
            let message = read.await.expect("asked within 10 s").unwrap().unwrap();
            let tungstenite::Message::Text(text) = message else {
                continue;
            };
            let ToMachine::Request(Request { id: request, op }) =
                serde_json::from_str(text.as_str()).unwrap()
            else {
                panic!("a request: {text}");
            };
            let answer = match &op {
                Op::Forget { .. } => Answer::Forgot,
                _ => Answer::Cancelled(true),
            };
            asked.push(op);
            let reply = FromMachine::Reply(Reply {
                id: request,
                answer,
            });
            socket.send(send(reply)).await.unwrap();
        }
        assert!(
            matches!(&asked[0], Op::Forget { call_ids } if *call_ids == [job(0)]),
            "{asked:?}"
        );
        assert!(
            matches!(&asked[1], Op::Cancel { call_id } if call_id == "job-99"),
            "{asked:?}"
        );

        // Removed, the machine's running job is lost too, and the rows go with it.
        remove(State(Arc::clone(&machines)), Extension(user), UrlPath(id))
            .await
            .unwrap();
        assert_eq!(next_woken(&mut woken).await, Some(session));
        let removed = format!(
            "Job {} (`make docs`) on fedora was lost:\n\n{}",
            jobs[2],
            crate::jobs::MACHINE_REMOVED
        );
        assert_eq!(queued().await.last(), Some(&(removed, Some(session))));
        let rows: i64 = db
            .call(|conn| conn.query_row("SELECT COUNT(*) FROM shell_jobs", [], |row| row.get(0)))
            .await
            .unwrap();
        assert_eq!(rows, 0);
    }

    /// A machine's model calls reach the model server it offers and come back as they arrive:
    /// its list, and a completion whose body goes as the server built it. One dropped mid-reply
    /// closes the model server's connection. A machine that offers none refuses them.
    #[tokio::test]
    async fn a_machines_model_calls_reach_its_model_server_and_stream_back() {
        use director_machine::models::ModelServer;
        use tokio::sync::Notify;

        use crate::chat_completions::fake::{FakeEndpoint, Part, Reply as Scripted, sse_bytes};

        const CALL: Duration = Duration::from_secs(30);
        let more = Arc::new(Notify::new());
        let never = Arc::new(Notify::new());
        let fake = FakeEndpoint::start(vec![
            Scripted::json(200, serde_json::json!({ "data": [{ "id": "qwen3:8b" }] })),
            Scripted::stream(vec![
                Part::Bytes(sse_bytes(&[serde_json::json!({ "n": 1 })])),
                Part::Wait(Arc::clone(&more)),
                Part::Bytes(sse_bytes(&[
                    serde_json::json!({ "n": 2 }),
                    serde_json::json!("[DONE]"),
                ])),
            ]),
            Scripted::stream(vec![
                Part::Bytes(sse_bytes(&[serde_json::json!({ "n": 1 })])),
                Part::Wait(never),
            ]),
            Scripted::raw(302, Vec::new()).header("location", "/elsewhere"),
        ])
        .await;
        let machines = Arc::new(Machines::new(Db::open_in_memory().unwrap(), None));
        let root = tempfile::tempdir().unwrap();
        let shared = || Shared::new(dunce::canonicalize(root.path()).unwrap(), Roots::All);
        let server = Arc::new(ModelServer::new(
            fake.base.as_str().trim_end_matches('/').to_owned(),
        ));
        let offered = Offered {
            window: Some(32_768),
        };
        let serving = tokio::spawn({
            let (machines, shared) = (Arc::clone(&machines), shared());
            async move {
                machines
                    .serve_in_process(1, shared, Some((server, offered)), None)
                    .await;
            }
        });
        let bare = tokio::spawn({
            let (machines, shared) = (Arc::clone(&machines), shared());
            async move { machines.serve_in_process(2, shared, None, None).await }
        });
        tokio::time::timeout(Duration::from_secs(10), async {
            while !(machines.is_online(1) && machines.is_online(2)) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("both link");
        assert_eq!(
            (machines.offered(1), machines.offered(2)),
            (Some(offered), None)
        );
        async fn rest(streamed: &mut Streamed<'_>) -> String {
            let mut body = Vec::new();
            while let Some(bytes) = streamed.chunk().await.unwrap() {
                body.extend_from_slice(&bytes);
            }
            String::from_utf8(body).unwrap()
        }

        let mut listed = machines.stream(1, ModelCall::List, CALL).await.unwrap();
        assert_eq!((listed.status, listed.event_stream), (200, false));
        assert!(rest(&mut listed).await.contains("qwen3:8b"));

        let complete = || ModelCall::Complete {
            body: r#"{"model":"qwen3:8b","stream":true}"#.to_owned(),
        };
        let mut streamed = machines.stream(1, complete(), CALL).await.unwrap();
        assert_eq!((streamed.status, streamed.event_stream), (200, true));
        let first = streamed.chunk().await.unwrap().unwrap();
        assert!(String::from_utf8_lossy(&first).contains(r#""n":1"#));
        // The rest comes only once the model server sends it: it streams through.
        more.notify_one();
        let tail = rest(&mut streamed).await;
        assert!(
            tail.contains(r#""n":2"#) && tail.contains("[DONE]"),
            "{tail}"
        );
        {
            let seen = fake.seen();
            assert_eq!(
                (seen[0].method.as_str(), seen[0].path.as_str()),
                ("GET", "/models")
            );
            assert_eq!(
                (seen[1].method.as_str(), seen[1].path.as_str()),
                ("POST", "/chat/completions")
            );
            assert_eq!(
                seen[1].body,
                serde_json::json!({ "model": "qwen3:8b", "stream": true })
            );
        }

        // Dropped mid-reply, the call ends on the machine, which closes its connection.
        let mut dropped = machines.stream(1, complete(), CALL).await.unwrap();
        dropped.chunk().await.unwrap().unwrap();
        drop(dropped);
        tokio::time::timeout(Duration::from_secs(10), async {
            while fake.abandoned() == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the model server sees its connection closed");

        // A redirect isn't followed: it would take the call where the machine's owner didn't.
        let redirected = machines.stream(1, ModelCall::List, CALL).await.unwrap();
        assert_eq!(redirected.status, 302);
        drop(redirected);
        assert_eq!(fake.seen().len(), 4, "nothing asked of /elsewhere");
        // A completion's body must be a JSON object; nothing is sent otherwise.
        let not_an_object = ModelCall::Complete {
            body: "[1]".to_owned(),
        };
        match machines.stream(1, not_an_object, CALL).await.err() {
            Some(StreamError::Refused(why)) => assert!(why.contains("JSON object"), "{why}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(fake.seen().len(), 4);

        // A machine that offers no models refuses the call.
        match machines.stream(2, ModelCall::List, CALL).await.err() {
            Some(StreamError::Refused(why)) => assert!(why.contains("offers no models"), "{why}"),
            other => panic!("{other:?}"),
        }
        serving.abort();
        bare.abort();
    }

    #[test]
    fn an_unanswered_write_is_outcome_unknown_and_an_undelivered_call_not_run() {
        let says = |err, writes| unanswered_tool("Laptop", &err, writes);
        assert!(says(RelayError::NoAnswer, true).starts_with("outcome unknown: Laptop"));
        assert_eq!(
            says(RelayError::NoAnswer, false),
            "Laptop didn't answer in time"
        );
        for (err, writes) in [
            (RelayError::Offline, false),
            (RelayError::Offline, true),
            (RelayError::Busy, false),
            (RelayError::Busy, true),
        ] {
            assert!(says(err, writes).starts_with("not run: Laptop "));
        }
    }
}
