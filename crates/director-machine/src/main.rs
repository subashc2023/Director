//! director-machine: lets a Director server work in this computer's folders, and use a model
//! server it reaches. It joins the server once with a code from the web app's Machines page, then
//! keeps a link open to the server (a WebSocket) that requests come over (list a folder, check a
//! chat's folders, run a file tool) and answers each with `protocol::serve`, held to the folders
//! shared here. A model call goes to the model server it offers (`models`), its reply streamed
//! back as it arrives. It makes every connection itself, so the computer needs no open port.
//!
//!     director-machine join <server> <code> [--name <name>] [--share <folder>]... [--no-lock]
//!     director-machine share [<folder>...]
//!     director-machine unshare <folder>...
//!     director-machine models <url> [--window <tokens>]
//!     director-machine models off
//!     director-machine shell on|off
//!     director-machine lock on [--hours <1-72>]
//!     director-machine lock off
//!     director-machine mcp add <name> [--env KEY=VALUE]... [--cwd <folder>] -- <command> [<arg>...]
//!     director-machine mcp remove <name>
//!     director-machine harness add claude|codex [--program <path>]
//!     director-machine harness remove claude|codex
//!     director-machine status
//!     director-machine version
//!     director-machine run
//!     director-machine install
//!     director-machine uninstall
//!
//! `install` starts `run` at login through the OS's service manager (Linux and macOS). `run`
//! exits 0 once the server says the machine was removed, so the service isn't started again.
//! Asked from the Machines page, `run` replaces itself with the server's build and restarts in
//! place (`update`); `version` says which build it is.
//! `mcp add` sets up an MCP server that `run` runs here, whose tools the owner's chats on this
//! machine are offered (`mcp_servers`). `harness add` offers the owner's chats Claude Code or
//! Codex, signed in here by the owner (`harness`).
//!
//! Its config (the server, the machine's token, the shared folders, the model server, the MCP
//! servers and the harnesses) is `machine.json` in `%APPDATA%\Director` on Windows and `$XDG_CONFIG_HOME/director`
//! or `~/.config/director` elsewhere, or the file `DIRECTOR_MACHINE_CONFIG` names. Nothing in
//! that folder is ever served. A running `run` applies a change to its shares, shell, lock, MCP
//! servers and harnesses within 2 seconds (`ConfigWatch`); the server, the token and the model server need
//! a restart.

mod account;
mod config;
mod setup;
mod share;
mod status;
#[cfg(test)]
mod support;

use crate::account::{join, lock_off, lock_on, parse_join};
use crate::config::{Config, ModelsConfig, config_path, load, server_origin};
use crate::setup::{
    harness_add, harness_remove, mcp_add, mcp_remove, models, models_off, parse_mcp_add, set_shell,
};
use crate::share::{listed, listed_shares, share, unshare};
use crate::status::{status, version};
use director_machine::folders::{Roots, SharedFolder};
use director_machine::harness::Harnesses;
use director_machine::lock::LockState;
use director_machine::mcp_servers::{self, Servers};
use director_machine::models::{self, ModelServer};
use director_machine::protocol::{
    self, Answer, Build, FromMachine, ModelCall, Offered, Op, Reply, Request, Sent, Shared,
    ToMachine,
};
use director_machine::{harness_runs, mcp, update};
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};
use tokio::net::TcpStream;
use tokio::sync::{Notify, mpsc};
use tokio::task::{AbortHandle, JoinSet};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderValue, StatusCode, header};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

/// Joining, and opening the link.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest wait before opening the link again after failures.
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// The server pings the link every 30 s. A link nothing has come over for this long is taken to
/// be dead (a network that dropped it without a word), and opened again.
const SILENT_FOR: Duration = Duration::from_secs(75);
/// Most bytes read from one answer of the server's, or one message on the link. A write's content
/// is what a model wrote.
const MAX_BODY_BYTES: usize = 64 << 20;
/// Answers waiting to be written to the link; a task with one to write waits for room.
const OUTGOING: usize = 64;
/// How often a running program looks for a change to its config (`ConfigWatch`).
const CHECK_CONFIG_EVERY: Duration = Duration::from_secs(2);
/// What a server is told while the config doesn't parse. The details, which name the file's
/// path, stay in this program's log.
const CONFIG_BROKEN: &str = "director-machine can't read its config (machine.json) on this \
                             machine, so it serves nothing until that's fixed there";

/// The link: a WebSocket over TLS, or over plain TCP to this computer.
type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

const USAGE: &str = "usage:
  director-machine join <server> <code> [--name <name>] [--share <folder>]... [--no-lock]
  director-machine share [<folder>...]
  director-machine unshare <folder>...
  director-machine models <url> [--window <tokens>]
  director-machine models off
  director-machine shell on|off
  director-machine lock on [--hours <1-72>]
  director-machine lock off
  director-machine mcp add <name> [--env KEY=VALUE]... [--cwd <folder>] -- <command> [<arg>...]
  director-machine mcp remove <name>
  director-machine harness add claude|codex [--program <path>]
  director-machine harness remove claude|codex
  director-machine status
  director-machine version
  director-machine run
  director-machine install
  director-machine uninstall";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["join", ref rest @ ..] => parse_join(rest).and_then(join),
        ["share", ref folders @ ..] => share(folders),
        ["unshare", ref folders @ ..] if !folders.is_empty() => unshare(folders),
        ["models", "off"] => models_off(),
        ["shell", "on"] => set_shell(true),
        ["shell", "off"] => set_shell(false),
        ["lock", "on"] => lock_on(None),
        ["lock", "on", "--hours", hours] => lock_on(Some(hours)),
        ["lock", "off"] => lock_off(),
        ["models", url] => models(url, None),
        ["models", url, "--window", tokens] => models(url, Some(tokens)),
        ["mcp", "add", ref rest @ ..] => parse_mcp_add(rest).and_then(mcp_add),
        ["mcp", "remove", name] => mcp_remove(name),
        ["harness", "add", kind] => harness_add(kind, None),
        ["harness", "add", kind, "--program", program] => harness_add(kind, Some(program)),
        ["harness", "remove", kind] => harness_remove(kind),
        ["status"] => status(),
        ["version"] => version(),
        ["run"] => run(),
        ["install"] => install(),
        ["uninstall"] => uninstall(),
        _ => Err(USAGE.to_owned()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("director-machine: {err}");
            ExitCode::FAILURE
        }
    }
}

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .build()
        .map_err(|err| format!("starting the HTTP client: {err}"))
}

fn runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Runtime::new().map_err(|err| format!("starting the runtime: {err}"))
}

/// This program's own file.
fn own_path() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|err| format!("finding this program's own path: {err}"))
}

/// `run`: keeps a link open to the server until Ctrl+C, answering each request on its own task,
/// and opens it again whenever it drops. After an update (`Op::Update`) it stops as on Ctrl+C,
/// then starts the new program in its place (`update::restart`).
fn run() -> Result<(), String> {
    let path = config_path()?;
    // Before reading: a change made while it is read is seen by the first check.
    let stamp = stamp_of(&path);
    let config = load(&path)?;
    // Checked again: the file may have been edited since `join`, and the token goes there.
    let origin = server_origin(&config.server)?;
    let link = link_url(&origin);
    let offer = match &config.models {
        Some(ModelsConfig { url, window }) => {
            // Checked again too: `status` prints it, and it is where conversations go.
            let (url, _) = models::check_root(url)?;
            Some(Offer {
                server: Arc::new(ModelServer::new(url)),
                offered: Offered { window: *window },
            })
        }
        None => None,
    };
    let dir = path.parent().ok_or("the config file has no folder")?;
    let data_dir =
        dunce::canonicalize(dir).map_err(|err| format!("resolving {}: {err}", dir.display()))?;
    let shared = Arc::new(Shared::with_limits(
        data_dir,
        Roots::Under(config.roots.clone()),
        config.limits()?,
    ));
    let watch = ConfigWatch::new(path, stamp, &config);
    let exe = own_path()?;
    let build = match update::this_build(&exe) {
        Ok(build) => Some(build),
        Err(err) => {
            eprintln!(
                "director-machine: can't read this program's own file {} ({err}), so its \
                 server can't update it",
                exe.display()
            );
            None
        }
    };
    let started = Started {
        link,
        offer,
        build,
        exe,
        download: format!("{origin}/api/machine/download/{}", update::target()),
        token: config.token.clone(),
        client: client()?,
        updating: Arc::default(),
    };
    // The runtime is gone before a restart: its threads end, and nothing it ran is left.
    let after = runtime()?.block_on(async {
        let servers = Servers::new(mcp::PROBE_WAIT, mcp_servers::RESTART_EVERY);
        servers.apply(&config.mcp);
        let harnesses = Harnesses::new();
        harnesses.apply(&config.harnesses);
        serve_server(config, &started, shared, watch, servers, harnesses).await
    });
    match after {
        After::Exit => Ok(()),
        After::Restart => {
            eprintln!(
                "director-machine: starting the new program, {}",
                started.exe.display()
            );
            let err = update::restart(&started.exe);
            Err(format!("starting the new program failed: {err}"))
        }
    }
}

/// What `run` starts with that stays the same until the program restarts.
struct Started {
    /// The link's address (`link_url`).
    link: String,
    /// The model server this machine offers, if any.
    offer: Option<Offer>,
    /// This program's build, which each link's hello says; `None` if its file couldn't be read.
    build: Option<Build>,
    /// This program's own file, as found at startup: once an update has replaced it, the OS may
    /// name the running program's file differently (Linux adds " (deleted)").
    exe: PathBuf,
    /// Where an update comes from: the server's build for this target, which `token` opens.
    download: String,
    token: String,
    client: reqwest::Client,
    updating: Arc<Updating>,
}

/// What `run` does once it stops serving.
enum After {
    Exit,
    /// Start the new program an update put in place.
    Restart,
}

/// A running program's view of `machine.json`. It notices a change (the file's modified time
/// or size) and serves the shares in it from the next request on (`Shared::reload`), and runs
/// the MCP servers in it (`Servers::apply`); while the file doesn't parse, it serves nothing
/// (`Shared::refuse_all`) rather than the shares the owner may have meant to remove. The server,
/// the token and the model server belong to the link, so a change to them only says to restart.
struct ConfigWatch {
    path: PathBuf,
    /// The file's modified time and size when it was last read; `None`: it couldn't be.
    stamp: Option<(SystemTime, u64)>,
    /// What is served now, as the server is told in `Hello` and `Changed`.
    shares: Vec<SharedFolder>,
    /// Why the file couldn't be used when last read, while that lasts.
    broken: Option<String>,
    /// What the program started with.
    started: Config,
}

impl ConfigWatch {
    /// Watching `path`, whose `stamp` was taken just before `started` was read from it.
    fn new(path: PathBuf, stamp: Option<(SystemTime, u64)>, started: &Config) -> Self {
        Self {
            path,
            stamp,
            shares: started
                .roots
                .iter()
                .map(|root| SharedFolder::of(root))
                .collect(),
            broken: None,
            started: started.clone(),
        }
    }

    /// If the file changed since it was last read, applies it to `shared` and `servers` and
    /// returns what is served now, for the server; `None` when nothing changed. While the file
    /// can't be used it is read again each time, since fixing its permissions changes neither
    /// its time nor its size. Reads the filesystem.
    fn check(
        &mut self,
        shared: &Shared,
        servers: &Arc<Servers>,
        harnesses: &Arc<Harnesses>,
    ) -> Option<Vec<SharedFolder>> {
        let stamp = stamp_of(&self.path);
        if stamp == self.stamp && self.broken.is_none() {
            return None;
        }
        self.stamp = stamp;
        let read =
            load(&self.path).and_then(|config| config.limits().map(|limits| (config, limits)));
        match read {
            // Said already.
            Err(why) if self.broken.as_ref() == Some(&why) => return None,
            Ok((config, limits)) => {
                self.broken = None;
                let started = &self.started;
                if (&config.server, &config.token, &config.models)
                    != (&started.server, &started.token, &started.models)
                {
                    eprintln!(
                        "director-machine: the server, token or model server in {} changed; \
                         restart director-machine to use the new one",
                        self.path.display()
                    );
                }
                shared.reload(Roots::Under(config.roots.clone()), limits);
                servers.apply(&config.mcp);
                harnesses.apply(&config.harnesses);
                self.shares = config
                    .roots
                    .iter()
                    .map(|root| SharedFolder::of(root))
                    .collect();
                eprintln!(
                    "director-machine: {} changed; serving {}",
                    self.path.display(),
                    listed_shares(&self.shares)
                );
            }
            Err(why) => {
                eprintln!("director-machine: {why}; serving nothing until it's fixed");
                shared.refuse_all(CONFIG_BROKEN.to_owned());
                self.shares = Vec::new();
                self.broken = Some(why);
            }
        }
        Some(self.shares.clone())
    }
}

/// `path`'s modified time and size, when it can be read.
fn stamp_of(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// The model server this machine offers, and what the server is told of it.
struct Offer {
    server: Arc<ModelServer>,
    offered: Offered,
}

/// The link's address: the server's origin, with `ws` for `http` and `wss` for `https`.
fn link_url(origin: &str) -> String {
    let address = match origin.strip_prefix("http") {
        Some(rest) => format!("ws{rest}"),
        None => origin.to_owned(),
    };
    format!("{address}/api/machine/link")
}

/// Why the link couldn't be opened.
enum LinkError {
    /// The token was refused: the machine was removed. Trying again won't help.
    Refused,
    /// Anything else: wait, then try again.
    Retry(String),
}

async fn serve_server(
    config: Config,
    started: &Started,
    shared: Arc<Shared>,
    mut watch: ConfigWatch,
    servers: Arc<Servers>,
    harnesses: Arc<Harnesses>,
) -> After {
    eprintln!(
        "director-machine: serving {} to {} as machine {}",
        listed(&config.roots),
        config.server,
        config.machine_id
    );
    if let Some(models) = &config.models {
        eprintln!(
            "director-machine: offering the model server at {}",
            models.url
        );
    }
    let mut answering = JoinSet::new();
    let mut backoff = Duration::from_secs(1);
    let mut reachable = true;
    let after = loop {
        // An update can finish while the link is down: it came over the one that dropped.
        let opened = tokio::select! {
            opened = open_link(&started.link, &config.token) => opened,
            () = started.updating.installed.notified() => break After::Restart,
            _ = tokio::signal::ctrl_c() => break After::Exit,
        };
        match opened {
            Ok(socket) => {
                eprintln!("director-machine: linked to {}", config.server);
                reachable = true;
                let opened_at = Instant::now();
                let served = serve_link(
                    socket,
                    &shared,
                    started,
                    &servers,
                    &harnesses,
                    &mut answering,
                    &mut watch,
                );
                match served.await {
                    Ended::Stopped => break After::Exit,
                    Ended::Updated => break After::Restart,
                    Ended::Lost(why) => {
                        eprintln!("director-machine: the link dropped ({why}); opening it again");
                    }
                }
                // A link that drops soon after it opened waits as a failure does, so a server
                // that keeps closing it isn't asked again at once.
                if opened_at.elapsed() >= MAX_BACKOFF {
                    backoff = Duration::from_secs(1);
                }
            }
            Err(LinkError::Refused) => {
                // Not an error to exit with: a service manager would only start it again, and
                // be refused again.
                eprintln!(
                    "director-machine: {} refused this machine's token: it was removed on the \
                     Machines page. Join again with a new code.",
                    config.server
                );
                break After::Exit;
            }
            Err(LinkError::Retry(why)) => {
                if reachable {
                    eprintln!("director-machine: {why}; retrying, up to every 30 s");
                    reachable = false;
                }
            }
        }
        tokio::select! {
            () = tokio::time::sleep(jittered(backoff)) => {}
            () = started.updating.installed.notified() => break After::Restart,
            _ = tokio::signal::ctrl_c() => break After::Exit,
        }
        backoff = (backoff * 2).min(MAX_BACKOFF);
    };
    // What a link that dropped left running: shells and MCP calls could run for minutes, so stop
    // them. The rest finish, and their answers go nowhere: the server has reported each as
    // possibly run. Background commands stop too, and are waited for: on Unix nothing else would
    // kill what they started. The server finds them gone from the next link's first report.
    shared.stop_all();
    let jobs = Arc::clone(&shared.jobs);
    let _ = tokio::task::spawn_blocking(move || jobs.stop_all()).await;
    while answering.join_next().await.is_some() {}
    servers.stop_all().await;
    after
}

/// How serving a link ended.
enum Ended {
    /// Ctrl+C: the answers to what was running are written, and the link is closed.
    Stopped,
    /// An update put the new program in place: as for Ctrl+C, then it starts.
    Updated,
    /// It dropped, for this reason.
    Lost(String),
}

/// Opens the link with the machine's token, which goes in a header that is never logged.
async fn open_link(url: &str, token: &str) -> Result<Socket, LinkError> {
    let mut request = url
        .into_client_request()
        .map_err(|err| LinkError::Retry(format!("{url} isn't a link's address: {err}")))?;
    let mut bearer = HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|_| LinkError::Retry("the token in the config file is malformed".to_owned()))?;
    bearer.set_sensitive(true);
    request.headers_mut().insert(header::AUTHORIZATION, bearer);
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_BODY_BYTES))
        .max_frame_size(Some(MAX_BODY_BYTES));
    // Without Nagle's delay: a model's reply comes in many small messages.
    let opening =
        tokio_tungstenite::connect_async_tls_with_config(request, Some(config), true, None);
    match tokio::time::timeout(CALL_TIMEOUT, opening).await {
        Ok(Ok((socket, _))) => Ok(socket),
        Ok(Err(tungstenite::Error::Http(response)))
            if response.status() == StatusCode::UNAUTHORIZED =>
        {
            Err(LinkError::Refused)
        }
        Ok(Err(tungstenite::Error::Http(response))) => {
            let body = response.body().as_deref().unwrap_or_default();
            Err(LinkError::Retry(format!(
                "the server answered {}",
                error_message(response.status(), body)
            )))
        }
        Ok(Err(err)) => Err(LinkError::Retry(format!("can't reach the server: {err}"))),
        Err(_) => Err(LinkError::Retry(format!(
            "can't reach the server: no answer within {} s",
            CALL_TIMEOUT.as_secs()
        ))),
    }
}

/// Serves an open link until it drops or Ctrl+C. It says first what this machine shares and
/// offers (`Hello`), then what its MCP servers offer once they have all started (`Mcp`), and
/// again whenever that changes, and which background commands it runs and how those the server
/// hasn't forgotten ended (`Jobs`), at once and whenever that changes. Each request is answered
/// on its own task, and what they send is written as it is ready by a writer of their own, so
/// reading never waits on writing. A model call goes to the model server offered, if there is
/// one, until `Abort` ends it; an MCP call goes to `servers`. Every `CHECK_CONFIG_EVERY` it looks
/// for a change to the config (`watch`), and tells the server what it shares after one
/// (`Changed`). An update (`Op::Update`) runs on a task of its own (`start_update`). On Ctrl+C,
/// or once an update is in place, it reads no more, ends the model calls, stops the shells, MCP
/// calls, harnesses, kernels and terminals running (`Shared::stop_all`), and closes the link once
/// every answer is written.
async fn serve_link(
    socket: Socket,
    shared: &Arc<Shared>,
    started: &Started,
    servers: &Arc<Servers>,
    harnesses: &Arc<Harnesses>,
    answering: &mut JoinSet<()>,
    watch: &mut ConfigWatch,
) -> Ended {
    let offer = started.offer.as_ref();
    let (mut sink, mut stream) = socket.split();
    let (out, mut outgoing) = mpsc::channel::<Sent>(OUTGOING);
    // Ends when every sender is gone: `out`, and each answering task's copy.
    let write = async move {
        while let Some(sent) = outgoing.recv().await {
            let message = match sent {
                Sent::Message(message) => Message::text(
                    serde_json::to_string(&message).expect("a message always serializes"),
                ),
                Sent::Body { id, bytes } => Message::binary(protocol::body_frame(id, &bytes)),
            };
            if let Err(err) = sink.send(message).await {
                return Ended::Lost(format!("writing to it failed: {err}"));
            }
        }
        // Whether the server takes the close no longer matters.
        let _ = sink.close().await;
        Ended::Stopped
    };
    tokio::pin!(write);
    // A change made while the link was down: the hello says what is served now.
    watch.check(shared, servers, harnesses);
    let hello = FromMachine::Hello {
        models: offer.map(|offer| offer.offered),
        shares: watch.shares.clone(),
        lock: lock_state(shared),
        build: started.build.clone(),
    };
    // The writer has room: nothing else is queued yet.
    let _ = out.send(Sent::Message(hello)).await;
    let mut catalog = servers.catalog();
    if let Some(listed) = catalog.borrow_and_update().clone() {
        let _ = out
            .send(Sent::Message(FromMachine::Mcp { servers: listed }))
            .await;
    }
    let mut offered = harnesses.reports();
    if let Some(reports) = offered.borrow_and_update().clone() {
        let _ = out
            .send(Sent::Message(FromMachine::Harnesses { harnesses: reports }))
            .await;
    }
    // Before any request is read, so the server's first look at this link's jobs predates every
    // job it starts on it.
    let mut jobs = shared.jobs.watch();
    jobs.borrow_and_update();
    let snapshot = FromMachine::Jobs {
        jobs: shared.jobs.snapshot(),
    };
    let _ = out.send(Sent::Message(snapshot)).await;
    // The model calls running, by request id, for `Abort`.
    let mut calls: HashMap<u64, AbortHandle> = HashMap::new();
    // The harnesses running, by request id, for `Abort` and the link's end.
    let mut runs: HashMap<u64, AbortHandle> = HashMap::new();
    let mut check_config = tokio::time::interval_at(
        tokio::time::Instant::now() + CHECK_CONFIG_EVERY,
        CHECK_CONFIG_EVERY,
    );
    check_config.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // `Stopped` on Ctrl+C, `Updated` once an update is in place; otherwise why the link dropped.
    let read = async {
        // When the server was last heard from: the silence allowed runs from here, not from
        // each config check.
        let mut heard = tokio::time::Instant::now();
        loop {
            while let Some(done) = answering.try_join_next() {
                // A model call ended by `Abort` is cancelled, not failed.
                if let Err(err) = done
                    && !err.is_cancelled()
                {
                    eprintln!("director-machine: answering a request failed: {err}");
                }
            }
            calls.retain(|_, call| !call.is_finished());
            runs.retain(|_, run| !run.is_finished());
            let next = tokio::select! {
                next = tokio::time::timeout_at(heard + SILENT_FOR, stream.next()) => next,
                Ok(()) = catalog.changed() => {
                    if let Some(listed) = catalog.borrow_and_update().clone() {
                        // An error means the link dropped: the next one sends it.
                        let mcp = FromMachine::Mcp { servers: listed };
                        let _ = out.send(Sent::Message(mcp)).await;
                    }
                    continue;
                }
                Ok(()) = offered.changed() => {
                    if let Some(reports) = offered.borrow_and_update().clone() {
                        // An error means the link dropped: the next one sends it.
                        let message = FromMachine::Harnesses { harnesses: reports };
                        let _ = out.send(Sent::Message(message)).await;
                    }
                    continue;
                }
                Ok(()) = jobs.changed() => {
                    jobs.borrow_and_update();
                    // An error means the link dropped: the next one sends it.
                    let snapshot = FromMachine::Jobs { jobs: shared.jobs.snapshot() };
                    let _ = out.send(Sent::Message(snapshot)).await;
                    continue;
                }
                _ = check_config.tick() => {
                    if let Some(shares) = watch.check(shared, servers, harnesses) {
                        // An error means the link dropped: the next one's hello says it.
                        let changed = FromMachine::Changed {
                            shares,
                            lock: lock_state(shared),
                        };
                        let _ = out.send(Sent::Message(changed)).await;
                    }
                    continue;
                }
                () = started.updating.installed.notified() => return Ok(Ended::Updated),
                _ = tokio::signal::ctrl_c() => return Ok(Ended::Stopped),
            };
            let message = match next {
                Ok(None) | Ok(Some(Ok(Message::Close(_)))) => {
                    return Err("the server closed it".to_owned());
                }
                Ok(Some(Ok(message))) => {
                    heard = tokio::time::Instant::now();
                    message
                }
                Ok(Some(Err(err))) => return Err(err.to_string()),
                Err(_) => {
                    return Err(format!(
                        "nothing came over it for {} s",
                        SILENT_FOR.as_secs()
                    ));
                }
            };
            let text = match message {
                Message::Text(text) => text,
                Message::Binary(_) => {
                    eprintln!("director-machine: skipped a binary message from the server");
                    continue;
                }
                // Pings are answered by the WebSocket library; any message shows the link is up.
                Message::Ping(_) | Message::Pong(_) | Message::Frame(_) | Message::Close(_) => {
                    continue;
                }
            };
            let out = out.clone();
            match read_message(text.as_str()) {
                Read::Request(Request {
                    id,
                    op: Op::Model { call },
                }) if offer.is_some() => {
                    let server = Arc::clone(&offer.expect("checked above").server);
                    let what = describe_call(&call);
                    let call = answering.spawn(async move {
                        let started = Instant::now();
                        server.forward(id, call, &out).await;
                        eprintln!(
                            "director-machine: {what} ({} ms)",
                            started.elapsed().as_millis()
                        );
                    });
                    calls.insert(id, call);
                }
                Read::Request(Request {
                    id,
                    op:
                        Op::McpCall {
                            call_id,
                            tool,
                            arguments,
                            ask,
                            approved,
                        },
                }) => {
                    let (shared, servers) = (Arc::clone(shared), Arc::clone(servers));
                    answering.spawn(async move {
                        let started = Instant::now();
                        let answer = servers
                            .serve_call(&shared, &call_id, &tool, &arguments, ask, approved)
                            .await;
                        eprintln!(
                            "director-machine: ran {tool} ({} ms)",
                            started.elapsed().as_millis()
                        );
                        // An error means the link dropped: the server reports the call as
                        // possibly run.
                        let reply = FromMachine::Reply(Reply { id, answer });
                        let _ = out.send(Sent::Message(reply)).await;
                    });
                }
                Read::Request(Request {
                    id,
                    op: Op::Harness { folders, launch },
                }) => {
                    let (shared, harnesses) = (Arc::clone(shared), Arc::clone(harnesses));
                    let what = launch.kind().label();
                    let run = answering.spawn(async move {
                        let started = Instant::now();
                        harness_runs::serve_run(&shared, &harnesses, id, folders, *launch, &out)
                            .await;
                        eprintln!(
                            "director-machine: {what} ended ({} s)",
                            started.elapsed().as_secs()
                        );
                    });
                    runs.insert(id, run);
                }
                Read::Request(Request {
                    id,
                    op: Op::Update { sha256, force },
                }) => start_update(id, sha256, force, shared, started, out),
                Read::Request(request) => {
                    let shared = Arc::clone(shared);
                    answering.spawn(async move {
                        let Some(reply) = answer(request, shared).await else {
                            return;
                        };
                        // An error means the link dropped: the server reports the request as
                        // possibly run.
                        let _ = out.send(Sent::Message(FromMachine::Reply(reply))).await;
                    });
                }
                Read::Abort(id) => {
                    if let Some(call) = calls.remove(&id) {
                        call.abort();
                        eprintln!("director-machine: ended a model call the server gave up on");
                    } else if let Some(run) = runs.remove(&id) {
                        // Its process tree is killed as its task is dropped.
                        run.abort();
                        eprintln!("director-machine: stopped a harness the server ended");
                    }
                }
                Read::Refused(reply) => {
                    answering.spawn(async move {
                        let _ = out.send(Sent::Message(FromMachine::Reply(reply))).await;
                    });
                }
                Read::Skipped => {}
            }
        }
    };
    let ended = tokio::select! {
        read = read => Ok(read),
        ended = &mut write => Err(ended),
    };
    // A harness doesn't outlive its link, however it ends: nobody could answer what it asks, and
    // a server that links again starts another.
    for run in runs.values() {
        run.abort();
    }
    let stopped = match ended {
        Ok(Ok(stopped)) => stopped,
        Ok(Err(why)) => return Ended::Lost(why),
        Err(ended) => return ended,
    };
    for call in calls.values() {
        call.abort();
    }
    // Before the answers are flushed: a cell or a terminal's wait would hold its answer, and so
    // the link, for as long as it runs.
    shared.stop_all();
    drop(out);
    // If writing fails now, what is left finishes in `serve_server`, its answers going nowhere.
    let _ = write.await;
    stopped
}

/// An update in progress, whichever link it came over: one at a time, and once one is in place
/// the program restarts, even if the link it came over has dropped since.
#[derive(Default)]
struct Updating {
    running: AtomicBool,
    /// Told once the new program is in place.
    installed: Notify,
}

/// Answers `Op::Update` `id`: refused, `NeedsUnlock` or `Busy` at once (`update::refusal`), or
/// else the new build is fetched and put in place on a task of its own (`update::install`),
/// which a dropped link doesn't stop. Its answer goes to `out`; once it's in place,
/// `Updating::installed` tells the program to restart.
fn start_update(
    id: u64,
    sha256: String,
    force: bool,
    shared: &Shared,
    started: &Started,
    out: mpsc::Sender<Sent>,
) {
    let reply = move |answer| Sent::Message(FromMachine::Reply(Reply { id, answer }));
    let refused = if started.updating.running.swap(true, Ordering::SeqCst) {
        Some(Answer::Refused(
            "an update is running on this machine already".to_owned(),
        ))
    } else {
        let refused = update::refusal(shared, force);
        if refused.is_some() {
            started.updating.running.store(false, Ordering::SeqCst);
        }
        refused
    };
    if let Some(answer) = refused {
        tokio::spawn(async move {
            let _ = out.send(reply(answer)).await;
        });
        return;
    }
    eprintln!("director-machine: updating to {sha256}");
    let want = Build {
        target: update::target(),
        sha256,
    };
    let download = started
        .client
        .get(&started.download)
        .bearer_auth(&started.token);
    let (exe, updating) = (started.exe.clone(), Arc::clone(&started.updating));
    // Not on `answering`: a Ctrl+C mid-download shouldn't wait for it, and the runtime's end
    // drops it.
    tokio::spawn(async move {
        let installed = update::install(download, &exe, &want).await;
        let answer = match installed {
            Ok(()) => {
                eprintln!("director-machine: the new program is in place; restarting");
                Answer::Updated
            }
            Err(why) => {
                eprintln!("director-machine: the update failed: {why}");
                Answer::Refused(why)
            }
        };
        let in_place = matches!(answer, Answer::Updated);
        // An error means the link dropped: the server reports the update as possibly done.
        let _ = out.send(reply(answer)).await;
        if in_place {
            updating.installed.notify_one();
        } else {
            updating.running.store(false, Ordering::SeqCst);
        }
    });
}

/// The systemd user unit and the launchd agent `install` writes.
const UNIT_NAME: &str = "director-machine.service";
const AGENT_LABEL: &str = "com.director.machine";
const NOT_HERE: &str = "install is for Linux and macOS; on Windows, put a shortcut to \
                        `director-machine.exe run` in the Startup folder (shell:startup)";

/// `install`: starts `run` at login with the config in use now, through the OS's own service
/// manager: a systemd user unit on Linux, a launchd agent on macOS. Either restarts it after a
/// failure, and not after a removed machine's exit (0).
fn install() -> Result<(), String> {
    let config = config_path()?;
    // Something to run: a machine that has joined.
    load(&config)?;
    let config = dunce::canonicalize(&config)
        .map_err(|err| format!("resolving {}: {err}", config.display()))?;
    let exe = std::env::current_exe()
        .and_then(dunce::canonicalize)
        .map_err(|err| format!("finding this program's own path: {err}"))?;
    let (exe, config) = (plain_path(&exe)?, plain_path(&config)?);
    match std::env::consts::OS {
        "linux" => {
            let unit = systemd_dir()?.join(UNIT_NAME);
            write_file(&unit, &systemd_unit(exe, config))?;
            command("systemctl", &["--user", "daemon-reload"])?;
            command("systemctl", &["--user", "enable", "--now", UNIT_NAME])?;
            println!(
                "Installed {}: director-machine runs now and at each login, and restarts after a \
                 failure.\nIts log: journalctl --user -u director-machine\nOn a computer nobody \
                 signs in to, also run once: loginctl enable-linger $USER",
                unit.display()
            );
            Ok(())
        }
        "macos" => {
            let plist = agent_path()?;
            let log = home()?.join("Library/Logs/director-machine.log");
            write_file(&plist, &launchd_plist(exe, config, plain_path(&log)?))?;
            let domain = format!("gui/{}", user_id()?);
            // Loaded already, from an earlier install: it is replaced.
            let _ = command(
                "launchctl",
                &["bootout", &format!("{domain}/{AGENT_LABEL}")],
            );
            command("launchctl", &["bootstrap", &domain, plain_path(&plist)?])?;
            println!(
                "Installed {}: director-machine runs now and at each login, and restarts after a \
                 failure.\nIts log: {}",
                plist.display(),
                log.display()
            );
            Ok(())
        }
        _ => Err(NOT_HERE.to_owned()),
    }
}

/// `uninstall`: stops it and undoes `install`.
fn uninstall() -> Result<(), String> {
    match std::env::consts::OS {
        "linux" => {
            let unit = systemd_dir()?.join(UNIT_NAME);
            if !unit.exists() {
                return Err(format!(
                    "it isn't installed: {} doesn't exist",
                    unit.display()
                ));
            }
            command("systemctl", &["--user", "disable", "--now", UNIT_NAME])?;
            remove_file(&unit)?;
            command("systemctl", &["--user", "daemon-reload"])?;
            println!("Uninstalled {}.", unit.display());
            Ok(())
        }
        "macos" => {
            let plist = agent_path()?;
            if !plist.exists() {
                return Err(format!(
                    "it isn't installed: {} doesn't exist",
                    plist.display()
                ));
            }
            let domain = format!("gui/{}", user_id()?);
            // Not loaded (stopped by hand already): nothing to stop.
            let _ = command(
                "launchctl",
                &["bootout", &format!("{domain}/{AGENT_LABEL}")],
            );
            remove_file(&plist)?;
            println!("Uninstalled {}.", plist.display());
            Ok(())
        }
        _ => Err(NOT_HERE.to_owned()),
    }
}

/// The unit `install` writes on Linux: `run` with the config at `config`, restarted 10 s after a
/// failure.
fn systemd_unit(exe: &str, config: &str) -> String {
    // `$` starts a variable in a command line only.
    let exe = systemd_quote(&exe.replace('$', "$$"));
    let config = systemd_quote(&format!("DIRECTOR_MACHINE_CONFIG={config}"));
    format!(
        "[Unit]\n\
         Description=Director machine: serves this computer to a Director server\n\
         \n\
         [Service]\n\
         ExecStart={exe} run\n\
         Environment={config}\n\
         Restart=on-failure\n\
         RestartSec=10\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n"
    )
}

/// `value` as one quoted word in a unit file: `\` and `"` escaped, `%` (a specifier) doubled.
fn systemd_quote(value: &str) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    format!("\"{escaped}\"")
}

/// The agent `install` writes on macOS: `run` with the config at `config`, its output in `log`,
/// started again only after an exit that isn't 0.
fn launchd_plist(exe: &str, config: &str, log: &str) -> String {
    let [exe, config, log] = [exe, config, log].map(xml_escape);
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{AGENT_LABEL}</string>
	<key>ProgramArguments</key>
	<array>
		<string>{exe}</string>
		<string>run</string>
	</array>
	<key>EnvironmentVariables</key>
	<dict>
		<key>DIRECTOR_MACHINE_CONFIG</key>
		<string>{config}</string>
	</dict>
	<key>RunAtLoad</key>
	<true/>
	<key>KeepAlive</key>
	<dict>
		<key>SuccessfulExit</key>
		<false/>
	</dict>
	<key>StandardOutPath</key>
	<string>{log}</string>
	<key>StandardErrorPath</key>
	<string>{log}</string>
</dict>
</plist>
"#
    )
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// `path` as text a unit file or a plist can hold: Unicode, with no control characters (a line
/// break would end a unit file's line).
fn plain_path(path: &Path) -> Result<&str, String> {
    path.to_str()
        .filter(|text| !text.chars().any(char::is_control))
        .ok_or_else(|| {
            format!(
                "{} isn't plain Unicode text, which the service's file must hold",
                path.display()
            )
        })
}

fn home() -> Result<PathBuf, String> {
    std::env::home_dir().ok_or_else(|| "there is no home folder".to_owned())
}

/// Where systemd looks for a user's own units.
fn systemd_dir() -> Result<PathBuf, String> {
    Ok(match std::env::var_os("XDG_CONFIG_HOME") {
        Some(dir) => PathBuf::from(dir),
        None => home()?.join(".config"),
    }
    .join("systemd")
    .join("user"))
}

fn agent_path() -> Result<PathBuf, String> {
    Ok(home()?
        .join("Library/LaunchAgents")
        .join(format!("{AGENT_LABEL}.plist")))
}

/// This user's id, as launchd names their session's domain.
fn user_id() -> Result<String, String> {
    let output = std::process::Command::new("id")
        .arg("-u")
        .output()
        .map_err(|err| format!("running id: {err}"))?;
    let id = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if output.status.success() && !id.is_empty() {
        Ok(id)
    } else {
        Err("`id -u` gave no user id".to_owned())
    }
}

/// Runs `program` with `args`; its error output says why it failed.
fn command(program: &str, args: &[&str]) -> Result<(), String> {
    let output = std::process::Command::new(program)
        .args(args)
        .output()
        .map_err(|err| format!("running {program}: {err}"))?;
    if output.status.success() {
        return Ok(());
    }
    Err(format!(
        "`{program} {}` failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr).trim()
    ))
}

fn write_file(path: &Path, text: &str) -> Result<(), String> {
    let dir = path
        .parent()
        .ok_or_else(|| format!("{} has no folder", path.display()))?;
    std::fs::create_dir_all(dir).map_err(|err| format!("creating {}: {err}", dir.display()))?;
    std::fs::write(path, text).map_err(|err| format!("writing {}: {err}", path.display()))
}

fn remove_file(path: &Path) -> Result<(), String> {
    std::fs::remove_file(path).map_err(|err| format!("removing {}: {err}", path.display()))
}

/// Between half and all of `wait`, so many machines that lost the server don't all come back
/// at once.
fn jittered(wait: Duration) -> Duration {
    let mut byte = [0u8; 1];
    // Without randomness, the full wait still works.
    let half = getrandom::fill(&mut byte).map_or(0, |()| u32::from(byte[0]));
    wait / 2 + wait / 2 * half / 255
}

/// A message from the server, read.
enum Read {
    Request(Request),
    Abort(u64),
    /// A request this build can't read: the answer that says so.
    Refused(Reply),
    /// Anything else this build can't read, logged.
    Skipped,
}

fn read_message(text: &str) -> Read {
    let raw: Value = match serde_json::from_str(text) {
        Ok(raw) => raw,
        Err(err) => {
            eprintln!("director-machine: skipped a message from the server that isn't JSON: {err}");
            return Read::Skipped;
        }
    };
    let id = raw.get("id").and_then(Value::as_u64);
    let is_request = raw.get("type").and_then(Value::as_str) == Some("request");
    match serde_json::from_value::<ToMachine>(raw) {
        Ok(ToMachine::Request(request)) => Read::Request(request),
        Ok(ToMachine::Abort { id }) => Read::Abort(id),
        Err(err) => match id.filter(|_| is_request) {
            Some(id) => Read::Refused(Reply {
                id,
                answer: Answer::Refused(format!(
                    "this machine can't read that request ({err}); update director-machine there"
                )),
            }),
            None => {
                eprintln!("director-machine: skipped a message from the server: {err}");
                Read::Skipped
            }
        },
    }
}

/// Serves `request` on this disk and returns its answer. One whose serving panicked gets none,
/// so the server reports that it may have run.
async fn answer(request: Request, shared: Arc<Shared>) -> Option<Reply> {
    let what = describe(&request.op);
    let started = Instant::now();
    let served = tokio::task::spawn_blocking(move || protocol::serve(request.op, &shared)).await;
    match served {
        Ok(answer) => {
            eprintln!(
                "director-machine: {what} ({} ms)",
                started.elapsed().as_millis()
            );
            Some(Reply {
                id: request.id,
                answer,
            })
        }
        Err(err) => {
            eprintln!("director-machine: {what} failed: {err}");
            None
        }
    }
}

/// How `shared`'s lock stands now; `Off` while it serves nothing (a config that doesn't parse),
/// since every request then says why itself.
fn lock_state(shared: &Shared) -> LockState {
    shared.serving().map_or(LockState::Off, |serving| {
        serving.limits.lock_state(Instant::now())
    })
}

/// What a request asked, for the log: never a path's contents.
fn describe(op: &Op) -> String {
    match op {
        Op::ListFolder { .. } => "listed a folder".to_owned(),
        Op::CheckFolders { folders } => format!("checked {} folder(s)", folders.len()),
        Op::Run { tool, .. } | Op::McpCall { tool, .. } => format!("ran {tool}"),
        Op::Cancel { .. } => "stopped a call".to_owned(),
        Op::Forget { call_ids } => format!("forgot {} ended job(s)", call_ids.len()),
        Op::LoadContext { folders } => format!("read context in {} folder(s)", folders.len()),
        Op::Model { call } => describe_call(call),
        Op::Harness { launch, .. } => format!("ran {}", launch.kind().label()),
        Op::HarnessWrite { .. } => "wrote to a harness".to_owned(),
        Op::MakeFolder { .. } => "made a folder".to_owned(),
        Op::UnlockStart => "started an unlock".to_owned(),
        Op::UnlockFinish { .. } => "checked an unlock".to_owned(),
        Op::Lock => "locked".to_owned(),
        Op::ReadText { .. } => "read a file as input".to_owned(),
        Op::Python { .. } => "ran a Python cell".to_owned(),
        Op::EndSessions { .. } => "ended a chat's sessions".to_owned(),
        Op::Terminal { .. } => "typed into a terminal".to_owned(),
        Op::Update { .. } => "updated".to_owned(),
    }
}

fn describe_call(call: &ModelCall) -> String {
    match call {
        ModelCall::List => "listed the models".to_owned(),
        ModelCall::Complete { .. } => "made a model call".to_owned(),
    }
}

/// The response's body, refusing one over `MAX_BODY_BYTES`.
async fn read_capped(mut response: reqwest::Response) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| format!("reading the server's answer: {err}"))?
    {
        if body.len() + chunk.len() > MAX_BODY_BYTES {
            return Err(format!(
                "the server's answer is over {} MB",
                MAX_BODY_BYTES >> 20
            ));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// `status`, with the server's `{ "error": ... }` message when it sent one.
fn error_message(status: StatusCode, body: &[u8]) -> String {
    let message = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|json| json.get("error")?.as_str().map(str::to_owned));
    match message {
        Some(message) => format!("{status}: {message}"),
        None => status.to_string(),
    }
}

/// `RequestBuilder::json` needs reqwest's `json` feature, which this build leaves off.
trait JsonBody {
    fn json_body(self, value: &impl Serialize) -> Self;
}

impl JsonBody for reqwest::RequestBuilder {
    fn json_body(self, value: &impl Serialize) -> Self {
        let body = serde_json::to_vec(value).expect("protocol types always serialize");
        self.header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body)
    }
}

/// The library's software passkey: its own tests build it, this program's tests compile it here.
/// Declared out here, not in `tests`: a path from there would go through a `src/tests` folder,
/// which Linux needs to exist.
#[cfg(test)]
#[path = "lock/soft.rs"]
mod soft;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{LockConfig, save};
    use crate::support::{folders, text};
    use director_machine::lock::AccountPasskey;
    use std::collections::BTreeMap;

    /// MCP servers for a config that has none: applying it starts and stops nothing, so it needs
    /// no runtime.
    fn no_mcp() -> Arc<Servers> {
        Servers::new(mcp::PROBE_WAIT, mcp_servers::RESTART_EVERY)
    }

    #[test]
    fn the_unit_runs_this_program_with_its_config_and_restarts_it_after_a_failure() {
        let unit = systemd_unit(
            "/home/ann/bin/director-machine",
            "/home/ann/.config/director/machine.json",
        );
        assert!(
            unit.contains("\nExecStart=\"/home/ann/bin/director-machine\" run\n"),
            "{unit}"
        );
        assert!(
            unit.contains(
                "\nEnvironment=\"DIRECTOR_MACHINE_CONFIG=/home/ann/.config/director/machine.json\"\n"
            ),
            "{unit}"
        );
        assert!(
            unit.contains("\nRestart=on-failure\nRestartSec=10\n"),
            "{unit}"
        );
        assert!(unit.contains("\nWantedBy=default.target\n"), "{unit}");
        // A path's quotes, backslashes, specifiers and (in the command) variables stay literal.
        let odd = systemd_unit(r#"/opt/my "odd" \dir/100%/$HOME/dm"#, "/c/50%/$x.json");
        assert!(
            odd.contains(r#"ExecStart="/opt/my \"odd\" \\dir/100%%/$$HOME/dm" run"#),
            "{odd}"
        );
        assert!(
            odd.contains(r#"Environment="DIRECTOR_MACHINE_CONFIG=/c/50%%/$x.json""#),
            "{odd}"
        );
    }

    #[test]
    fn the_agent_runs_this_program_with_its_config_and_restarts_it_only_after_a_failure() {
        let plist = launchd_plist(
            "/Users/ann/bin/director-machine",
            "/Users/ann/.config/director/machine.json",
            "/Users/ann/Library/Logs/director-machine.log",
        );
        for part in [
            "<key>Label</key>\n\t<string>com.director.machine</string>",
            "<string>/Users/ann/bin/director-machine</string>\n\t\t<string>run</string>",
            "<key>DIRECTOR_MACHINE_CONFIG</key>\n\t\t<string>/Users/ann/.config/director/machine.json</string>",
            "<key>RunAtLoad</key>\n\t<true/>",
            "<key>SuccessfulExit</key>\n\t\t<false/>",
            "<key>StandardErrorPath</key>\n\t<string>/Users/ann/Library/Logs/director-machine.log</string>",
        ] {
            assert!(plist.contains(part), "{part}\n{plist}");
        }
        let odd = launchd_plist("/Apps/R&D <x>/dm", "/c/'q'.json", "/l");
        assert!(
            odd.contains("<string>/Apps/R&amp;D &lt;x&gt;/dm</string>"),
            "{odd}"
        );
        assert!(
            odd.contains("<string>/c/&apos;q&apos;.json</string>"),
            "{odd}"
        );
        // A path a unit file or a plist can't hold is refused.
        assert!(plain_path(Path::new("/a/line\nbreak")).is_err());
        assert_eq!(plain_path(Path::new("/plain/path")), Ok("/plain/path"));
    }

    #[test]
    fn a_running_program_serves_its_configs_shares_within_a_check() {
        let (dir, [a, b, _]) = folders();
        let path = dir.path().join("machine.json");
        let mut config = Config {
            server: "http://127.0.0.1:7777".to_owned(),
            machine_id: 3,
            token: "ab".repeat(32),
            roots: vec![a.clone(), b.clone()],
            models: None,
            shell: true,
            lock: None,
            mcp: BTreeMap::new(),
            harnesses: BTreeMap::new(),
        };
        save(&path, &config).unwrap();
        let shared = Shared::new(dir.path().join("data"), Roots::Under(config.roots.clone()));
        let mut watch = ConfigWatch::new(path.clone(), stamp_of(&path), &config);
        let listed = |folder: &Path| {
            protocol::serve(
                Op::ListFolder {
                    path: Some(text(folder).to_owned()),
                },
                &shared,
            )
        };
        // Unchanged: nothing to apply or tell.
        assert_eq!(watch.check(&shared, &no_mcp(), &Harnesses::new()), None);
        assert!(matches!(listed(&b), Answer::Folders(Ok(_))));

        // `unshare b`: the next request in it is refused, with no restart.
        config.roots = vec![a.clone()];
        save(&path, &config).unwrap();
        assert_eq!(
            watch.check(&shared, &no_mcp(), &Harnesses::new()),
            Some(vec![SharedFolder::of(&a)])
        );
        assert!(matches!(listed(&b), Answer::Folders(Err(why)) if why.contains("isn't shared")));
        assert!(matches!(listed(&a), Answer::Folders(Ok(_))));
        assert_eq!(watch.check(&shared, &no_mcp(), &Harnesses::new()), None);

        // `shell off`: the next shell call is refused, with no restart; `shell on` undoes it.
        let shell = || {
            let op = Op::Run {
                call_id: "c1".to_owned(),
                folders: vec![text(&a).to_owned()],
                tool: "shell".to_owned(),
                arguments: r#"{"command":"echo ran"}"#.to_owned(),
                ask: false,
                approved: true,
            };
            protocol::serve(op, &shared)
        };
        assert!(matches!(shell(), Answer::Ran(_)));
        config.shell = false;
        save(&path, &config).unwrap();
        assert!(watch.check(&shared, &no_mcp(), &Harnesses::new()).is_some());
        assert!(matches!(shell(), Answer::Refused(why) if why == protocol::SHELL_OFF));
        config.shell = true;
        save(&path, &config).unwrap();
        assert!(watch.check(&shared, &no_mcp(), &Harnesses::new()).is_some());
        assert!(matches!(shell(), Answer::Ran(_)));

        // A hand edit that doesn't parse serves nothing, saying so without the file's path.
        std::fs::write(&path, "{").unwrap();
        assert_eq!(
            watch.check(&shared, &no_mcp(), &Harnesses::new()),
            Some(vec![])
        );
        assert!(matches!(listed(&a), Answer::Folders(Err(why)) if why == CONFIG_BROKEN));
        // Fixed, it serves again.
        save(&path, &config).unwrap();
        assert_eq!(
            watch.check(&shared, &no_mcp(), &Harnesses::new()),
            Some(vec![SharedFolder::of(&a)])
        );
        assert!(matches!(listed(&a), Answer::Folders(Ok(_))));
        // Gone, it serves nothing.
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            watch.check(&shared, &no_mcp(), &Harnesses::new()),
            Some(vec![])
        );
        assert!(matches!(listed(&a), Answer::Folders(Err(why)) if why == CONFIG_BROKEN));
    }

    /// One of the account's passkeys for `server`, as `GET /api/machine/passkeys` lists it, and
    /// the authenticator that holds it.
    fn account_passkey(server: &str) -> (AccountPasskey, soft::SoftPasskey) {
        use base64::Engine as _;
        use webauthn_rs::prelude::{Url, Uuid, WebauthnBuilder};

        let url = Url::parse(server).unwrap();
        let webauthn = WebauthnBuilder::new(url.domain().unwrap(), &url)
            .unwrap()
            .build()
            .unwrap();
        let (options, state) = webauthn
            .start_passkey_registration(Uuid::new_v4(), "ann@example.com", "Ann", None)
            .unwrap();
        let soft = soft::SoftPasskey::new(server);
        let answer = soft.register(&serde_json::to_value(&options).unwrap());
        let passkey = webauthn
            .finish_passkey_registration(&serde_json::from_value(answer).unwrap(), &state)
            .unwrap();
        let id = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(passkey.cred_id());
        assert_eq!(id, soft.id());
        let pinned = AccountPasskey {
            name: "Phone".to_owned(),
            created_at: "2026-11-15T00:00:00.000Z".to_owned(),
            passkey,
        };
        (pinned, soft)
    }

    /// A config with a lock serves locked from the start, and a change to its lock relocks it
    /// without a restart.
    #[test]
    fn a_configs_lock_holds_from_the_first_request() {
        let (dir, [a, _, _]) = folders();
        let path = dir.path().join("machine.json");
        let server = "http://localhost:7777";
        let (pinned, mut soft) = account_passkey(server);
        let mut config = Config {
            server: server.to_owned(),
            machine_id: 3,
            token: "ab".repeat(32),
            roots: vec![a.clone()],
            models: None,
            shell: true,
            lock: Some(LockConfig {
                hours: 12,
                passkeys: vec![pinned],
                pinned_at: 0,
            }),
            mcp: BTreeMap::new(),
            harnesses: BTreeMap::new(),
        };
        save(&path, &config).unwrap();
        let back = load(&path).unwrap();
        let limits = back.limits().unwrap();
        assert!(limits.lock.is_some());
        let shared = Shared::with_limits(
            dir.path().join("data"),
            Roots::Under(vec![a.clone()]),
            limits,
        );
        let write = || {
            protocol::serve(
                Op::Run {
                    call_id: "c1".to_owned(),
                    folders: vec![text(&a).to_owned()],
                    tool: "write_file".to_owned(),
                    arguments: r#"{"path":"a.txt","content":"x"}"#.to_owned(),
                    ask: false,
                    approved: true,
                },
                &shared,
            )
        };
        assert!(matches!(write(), Answer::NeedsUnlock));
        assert_eq!(lock_state(&shared), LockState::Locked);
        // The pinned passkey opens it.
        let Answer::Challenge(Ok(challenge)) = protocol::serve(Op::UnlockStart, &shared) else {
            panic!("a challenge");
        };
        let signed = soft.sign(&serde_json::to_value(&challenge.options).unwrap());
        let finish = Op::UnlockFinish {
            challenge: challenge.id,
            credential: Box::new(serde_json::from_value(signed).unwrap()),
        };
        assert!(matches!(
            protocol::serve(finish, &shared),
            Answer::Lock(LockState::Unlocked { .. })
        ));
        assert!(matches!(write(), Answer::Ran(_)));
        protocol::serve(Op::Lock, &shared);
        assert!(matches!(write(), Answer::NeedsUnlock));
        // `lock off`, with no restart: it runs.
        let mut watch = ConfigWatch::new(path.clone(), stamp_of(&path), &back);
        config.lock = None;
        save(&path, &config).unwrap();
        assert!(watch.check(&shared, &no_mcp(), &Harnesses::new()).is_some());
        assert!(matches!(write(), Answer::Ran(_)));
        assert_eq!(lock_state(&shared), LockState::Off);
    }

    /// A lock the program can't make (here, with no passkey) is a config it can't use: it
    /// serves nothing rather than serving unlocked.
    #[test]
    fn a_lock_that_cant_be_made_serves_nothing() {
        let (dir, [a, _, _]) = folders();
        let path = dir.path().join("machine.json");
        let mut config = Config {
            server: "http://localhost:7777".to_owned(),
            machine_id: 3,
            token: "ab".repeat(32),
            roots: vec![a.clone()],
            models: None,
            shell: true,
            lock: None,
            mcp: BTreeMap::new(),
            harnesses: BTreeMap::new(),
        };
        save(&path, &config).unwrap();
        let shared = Shared::new(dir.path().join("data"), Roots::Under(vec![a.clone()]));
        let mut watch = ConfigWatch::new(path.clone(), stamp_of(&path), &config);
        config.lock = Some(LockConfig {
            hours: 12,
            passkeys: vec![],
            pinned_at: 0,
        });
        assert!(
            config
                .limits()
                .unwrap_err()
                .contains("at least one passkey")
        );
        save(&path, &config).unwrap();
        assert_eq!(
            watch.check(&shared, &no_mcp(), &Harnesses::new()),
            Some(vec![])
        );
        let listed = protocol::serve(
            Op::ListFolder {
                path: Some(text(&a).to_owned()),
            },
            &shared,
        );
        assert!(matches!(listed, Answer::Folders(Err(why)) if why == CONFIG_BROKEN));
        // Its lock, when there is one, is written; with none, nothing is.
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains("\"lock\""), "{written}");
        config.lock = None;
        save(&path, &config).unwrap();
        assert!(!std::fs::read_to_string(&path).unwrap().contains("lock"));
    }

    #[test]
    fn a_config_that_cant_be_used_is_read_again_until_it_can() {
        let (dir, [a, _, _]) = folders();
        let path = dir.path().join("machine.json");
        let config = Config {
            server: "http://127.0.0.1:7777".to_owned(),
            machine_id: 3,
            token: "ab".repeat(32),
            roots: vec![a.clone()],
            models: None,
            shell: true,
            lock: None,
            mcp: BTreeMap::new(),
            harnesses: BTreeMap::new(),
        };
        save(&path, &config).unwrap();
        let shared = Shared::new(dir.path().join("data"), Roots::Under(vec![a.clone()]));
        let mut watch = ConfigWatch::new(path.clone(), stamp_of(&path), &config);
        let good = std::fs::read(&path).unwrap();
        // Broken, at another time: noticed, and said once.
        let mut bad = good.clone();
        bad[0] = b'x';
        std::fs::write(&path, &bad).unwrap();
        let when = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let set_time = |path: &Path| {
            std::fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(when)
                .unwrap();
        };
        set_time(&path);
        assert_eq!(
            watch.check(&shared, &no_mcp(), &Harnesses::new()),
            Some(vec![])
        );
        assert_eq!(watch.check(&shared, &no_mcp(), &Harnesses::new()), None);
        // Fixed without changing its time or size, as a permission fix would be: served again.
        std::fs::write(&path, &good).unwrap();
        set_time(&path);
        assert_eq!(
            watch.check(&shared, &no_mcp(), &Harnesses::new()),
            Some(vec![SharedFolder::of(&a)])
        );
        assert_eq!(watch.check(&shared, &no_mcp(), &Harnesses::new()), None);
    }

    #[test]
    fn backoff_jitter_stays_between_half_and_all_of_the_wait() {
        for _ in 0..100 {
            let wait = jittered(Duration::from_secs(8));
            assert!(wait >= Duration::from_secs(4) && wait <= Duration::from_secs(8));
        }
    }
}
