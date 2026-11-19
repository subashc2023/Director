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

mod folders;
mod link;
mod lock;
#[cfg(test)]
mod testing;
mod update;

pub use folders::NewFolder;
use folders::*;
use link::*;
pub use link::{harness_ready, harnesses, mcp_servers};
use lock::*;
#[cfg(test)]
pub use testing::{FakeCli, StandIn};
pub use update::DownloadTarget;
use update::*;

/// How often the daemon pings a machine's link: the traffic keeps it open through NATs and
/// proxies, and the answers show the machine is still there.
const PING_EVERY: Duration = Duration::from_secs(30);
/// A link nothing has come over for this long (two pings unanswered) is closed, and its machine
/// is offline.
const SILENT_FOR: Duration = Duration::from_secs(75);
/// How long the folder menu and a folder change wait for a machine to list or check folders.
pub const FOLDER_TIMEOUT: Duration = Duration::from_secs(10);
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

#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct MachineUpdate {
    /// 1 to 100 characters, trimmed.
    pub name: String,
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

    /// What machine `id` offers, while its link is open.
    pub fn offered(&self, id: i64) -> Option<Offered> {
        self.relay.offered(id)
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
