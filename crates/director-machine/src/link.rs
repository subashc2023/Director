//! `run`: the link to the server, and what answers each request that comes over it.

use crate::config::{Config, ModelsConfig, config_path, load, server_origin};
use crate::free::{self, FreeNow};
use crate::service;
use crate::share::{listed, listed_shares};
use crate::{CALL_TIMEOUT, MAX_BODY_BYTES, client, error_message, own_path, runtime};
use director_machine::folders::{Roots, SharedFolder};
use director_machine::harness::Harnesses;
use director_machine::lock::LockState;
use director_machine::mcp_servers::{self, Servers};
use director_machine::models::{self, ModelServer};
use director_machine::protocol::{
    self, Answer, Build, FromMachine, Hardware, ModelCall, Offered, Op, Reply, Request, Sent,
    Shared, ToMachine,
};
use director_machine::{harness_runs, mcp};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use shutdown::watch_for_shutdown;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use tokio::net::TcpStream;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc, watch};
use tokio::task::{AbortHandle, JoinSet};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderValue, StatusCode, header};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use update::{Updating, start_update};

mod shutdown;
mod update;

/// Longest wait before opening the link again after failures.
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// The server pings the link every 30 s. A link nothing has come over for this long is taken to
/// be dead (a network that dropped it without a word), and opened again.
const SILENT_FOR: Duration = Duration::from_secs(75);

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

/// `run`: keeps a link open to the server until Ctrl+C, SIGTERM or SIGHUP, answering each request
/// on its own task, and opens it again whenever it drops. After an update (`Op::Update`) it stops
/// as on Ctrl+C, then starts the new program in its place (`update::restart`), or under the
/// Windows task exits for the task's script to (`service::UPDATED_EXIT`).
pub(crate) fn run() -> Result<(), String> {
    // Before anything it starts, which then is in the task's job too.
    #[cfg(windows)]
    if service::under_task() {
        service::hold_task_job()?;
    }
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
    let watch = ConfigWatch::new(path.clone(), stamp, &config);
    let exe = own_path()?;
    let build = match director_machine::update::this_build(&exe) {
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
    let runtime = runtime()?;
    let hardware = runtime.block_on(crate::hardware::read());
    let (free_now, free) = watch::channel(None);
    let started = Started {
        link,
        offer,
        build,
        hardware,
        free,
        exe,
        download: format!(
            "{origin}/api/machine/download/{}",
            director_machine::update::target()
        ),
        token: config.token.clone(),
        client: client()?,
        updating: Arc::default(),
        shutdown: Arc::default(),
    };
    let after = runtime.block_on(async {
        watch_for_shutdown(&started.shutdown);
        tokio::spawn(free::keep_checking(
            path,
            config.clone(),
            free::CHECK_EVERY,
            free_now,
        ));
        let servers = Servers::new(mcp::PROBE_WAIT, mcp_servers::RESTART_EVERY);
        servers.apply(&config.mcp);
        let harnesses = Harnesses::new();
        harnesses.apply(&config.harnesses);
        serve_server(config, &started, shared, watch, servers, harnesses).await
    });
    // The runtime is gone before a restart: its threads end, and nothing it ran is left.
    drop(runtime);
    match after {
        After::Exit => Ok(()),
        After::Restart => {
            // A program started from here would be outside the script's loop, so nothing would
            // start it again after a failure.
            if service::under_task() {
                eprintln!("director-machine: exiting for the task to start the new program");
                std::process::exit(service::UPDATED_EXIT);
            }
            eprintln!(
                "director-machine: starting the new program, {}",
                started.exe.display()
            );
            let err = director_machine::update::restart(&started.exe);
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
    /// What the computer has, read once here, which each link's hello says.
    hardware: Hardware,
    /// Whether the machine is free now (`free::keep_checking`); `None` until first checked.
    free: watch::Receiver<Option<FreeNow>>,
    /// This program's own file, as found at startup: once an update has replaced it, the OS may
    /// name the running program's file differently (Linux adds " (deleted)").
    exe: PathBuf,
    /// Where an update comes from: the server's build for this target, which `token` opens.
    download: String,
    token: String,
    client: reqwest::Client,
    updating: Arc<Updating>,
    /// Told when the program is asked to stop (`watch_for_shutdown`).
    shutdown: Arc<Notify>,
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
pub(crate) fn link_url(origin: &str) -> String {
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
            () = started.shutdown.notified() => break After::Exit,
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
            () = started.shutdown.notified() => break After::Exit,
        }
        backoff = (backoff * 2).min(MAX_BACKOFF);
    };
    stop_everything(&shared, &mut answering, &servers).await;
    after
}

/// What a stopping program leaves running: shells and MCP calls could run for minutes, so stop
/// them. The rest finish, and their answers go nowhere: the server has reported each as possibly
/// run. Background commands stop too, and are waited for: on Unix nothing else would kill what
/// they started. The server finds them gone from the next link's first report. Everything the
/// program started is gone when this returns.
async fn stop_everything(shared: &Arc<Shared>, answering: &mut JoinSet<()>, servers: &Servers) {
    shared.stop_all();
    let jobs = Arc::clone(&shared.jobs);
    let _ = tokio::task::spawn_blocking(move || jobs.stop_all()).await;
    while answering.join_next().await.is_some() {}
    servers.stop_all().await;
}

/// How serving a link ended.
enum Ended {
    /// Told to stop (`shutdown_signal`): the answers to what was running are written, and the
    /// link is closed.
    Stopped,
    /// An update put the new program in place: as for a stop, then it starts.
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
/// offers (`Hello`), whether it is free (`Free`, again whenever that changes), then what its MCP
/// servers offer once they have all started (`Mcp`), and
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
    let room = Arc::new(Semaphore::new(MAX_ANSWERING));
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
        hardware: Some(started.hardware.clone()),
    };
    // The writer has room: nothing else is queued yet.
    let _ = out.send(Sent::Message(hello)).await;
    let mut free = started.free.clone();
    if let Some(now) = free.borrow_and_update().clone() {
        let _ = out.send(Sent::Message(free_message(now))).await;
    }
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
    // `Stopped` on a stop signal, `Updated` once an update is in place; otherwise why the link
    // dropped.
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
                Ok(()) = free.changed() => {
                    if let Some(now) = free.borrow_and_update().clone() {
                        // An error means the link dropped: the next one sends it.
                        let _ = out.send(Sent::Message(free_message(now))).await;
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
                    protocol::end_if_locked(shared, Instant::now());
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
                () = started.shutdown.notified() => return Ok(Ended::Stopped),
            };
            let message = match next {
                Ok(None) | Ok(Some(Ok(Message::Close(_)))) => {
                    return Err("the server closed it".to_owned());
                }
                Ok(Some(Ok(message))) => {
                    heard = tokio::time::Instant::now();
                    // Pings included: the lock's window may have ended since the last.
                    protocol::end_if_locked(shared, Instant::now());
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
                    let (room, request) = match admit(&room, request) {
                        Ok(admitted) => admitted,
                        Err(refused) => {
                            answering.spawn(async move {
                                let _ = out.send(Sent::Message(FromMachine::Reply(*refused))).await;
                            });
                            continue;
                        }
                    };
                    let shared = Arc::clone(shared);
                    answering.spawn(async move {
                        let _room = room;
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

/// Requests a link answers at once. Past it the rest are refused at once, each with its op's
/// refusal, so a server can't make this program hold any number of them (each up to
/// `MAX_BODY_BYTES`) and the threads that serve them.
const MAX_ANSWERING: usize = 64;
const TOO_MANY: &str = "this machine is answering 64 requests already; try again when one ends";

/// Room for `request` among those being answered (`MAX_ANSWERING`), held until its answer is
/// sent; otherwise its refusal, to send at once.
fn admit(
    room: &Arc<Semaphore>,
    request: Request,
) -> Result<(OwnedSemaphorePermit, Request), Box<Reply>> {
    match Arc::clone(room).try_acquire_owned() {
        Ok(permit) => Ok((permit, request)),
        Err(_) => Err(Box::new(Reply {
            id: request.id,
            answer: protocol::refusal(request.op, TOO_MANY.to_owned()),
        })),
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

fn free_message(now: FreeNow) -> FromMachine {
    FromMachine::Free {
        free: now.free,
        why: now.why,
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
        Op::LoadContext { folders, .. } => format!("read context in {} folder(s)", folders.len()),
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
        Op::Transcripts => "listed transcripts".to_owned(),
        Op::ReadTranscript { .. } => "read a transcript".to_owned(),
    }
}

fn describe_call(call: &ModelCall) -> String {
    match call {
        ModelCall::List => "listed the models".to_owned(),
        ModelCall::Complete { .. } => "made a model call".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{LockConfig, save};
    use crate::soft;
    use crate::support::{folders, text};
    use director_machine::lock::AccountPasskey;
    use std::collections::BTreeMap;

    /// A link answers `MAX_ANSWERING` requests at once; the next is refused at once with its
    /// op's own refusal, and an answer sent makes room again.
    #[test]
    fn a_link_answers_so_many_requests_at_once_and_refuses_the_rest() {
        let room = Arc::new(Semaphore::new(MAX_ANSWERING));
        let request = |id| Request {
            id,
            op: Op::ListFolder { path: None },
        };
        let mut held: Vec<OwnedSemaphorePermit> = (0..MAX_ANSWERING as u64)
            .map(|id| {
                admit(&room, request(id))
                    .map(|(permit, _)| permit)
                    .ok()
                    .unwrap()
            })
            .collect();
        let Err(refused) = admit(&room, request(99)) else {
            panic!("one past the limit was taken");
        };
        assert_eq!(refused.id, 99);
        assert!(
            matches!(&refused.answer, Answer::Folders(Err(why)) if why == TOO_MANY),
            "{:?}",
            refused.answer
        );
        assert!(TOO_MANY.contains(&MAX_ANSWERING.to_string()));
        held.pop();
        assert!(admit(&room, request(100)).is_ok());
    }

    /// MCP servers for a config that has none: applying it starts and stops nothing, so it needs
    /// no runtime.
    fn no_mcp() -> Arc<Servers> {
        Servers::new(mcp::PROBE_WAIT, mcp_servers::RESTART_EVERY)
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
            free: crate::free::FreeRules::default(),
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
                scratch: None,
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

        let (soft, passkey) = soft::SoftPasskey::enroll(server);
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
            free: crate::free::FreeRules::default(),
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
                    scratch: None,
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

        // Unlocked again, a background command runs past the window's end: the end stops it,
        // as Lock now would, and once. A write to a harness waits for an unlock like the rest.
        let Answer::Challenge(Ok(challenge)) = protocol::serve(Op::UnlockStart, &shared) else {
            panic!("a challenge");
        };
        let signed = soft.sign(&serde_json::to_value(&challenge.options).unwrap());
        let finish = Op::UnlockFinish {
            challenge: challenge.id,
            credential: Box::new(serde_json::from_value(signed).unwrap()),
        };
        protocol::serve(finish, &shared);
        let started = protocol::serve(
            Op::Run {
                call_id: "long".to_owned(),
                folders: vec![text(&a).to_owned()],
                tool: "shell_start".to_owned(),
                arguments: r#"{"command":"sleep 60"}"#.to_owned(),
                ask: false,
                approved: true,
                scratch: None,
            },
            &shared,
        );
        assert!(matches!(started, Answer::Ran(_)), "{started:?}");
        assert_eq!(shared.jobs.running(), 1);
        let ended = Instant::now() + Duration::from_secs(12 * 3600);
        protocol::end_if_locked(&shared, ended - Duration::from_secs(1));
        assert_eq!(shared.jobs.running(), 1, "still open");
        protocol::end_if_locked(&shared, ended);
        let stopping = Instant::now();
        while shared.jobs.running() > 0 {
            assert!(
                stopping.elapsed() < Duration::from_secs(10),
                "it didn't stop"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let harness_write = Op::HarnessWrite {
            harness: 1,
            line: Some("go on".to_owned()),
        };
        assert!(matches!(
            protocol::serve(harness_write, &shared),
            Answer::NeedsUnlock
        ));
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
            free: crate::free::FreeRules::default(),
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
            free: crate::free::FreeRules::default(),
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

    /// What the program run by `a_stop_signal_leaves_nothing_the_program_started_running` does:
    /// serves `dir/work`, starts a background command that has a child, says the child's id, and
    /// waits to be stopped as `serve_server` does.
    #[cfg(unix)]
    fn serve_until_stopped(dir: &Path) {
        let work = dunce::canonicalize(dir.join("work")).unwrap();
        let shared = Arc::new(Shared::new(
            dir.join("data"),
            Roots::Under(vec![work.clone()]),
        ));
        let job = Op::Run {
            call_id: "job-1".to_owned(),
            folders: vec![text(&work).to_owned()],
            tool: "shell_start".to_owned(),
            arguments: serde_json::json!({ "command": "sleep 300 & echo $! > pid.txt; wait" })
                .to_string(),
            ask: false,
            approved: true,
            scratch: None,
        };
        assert!(matches!(protocol::serve(job, &shared), Answer::Ran(_)));
        let deadline = Instant::now() + Duration::from_secs(30);
        let pid = loop {
            match std::fs::read_to_string(work.join("pid.txt")) {
                Ok(pid) if !pid.trim().is_empty() => break pid.trim().to_owned(),
                _ => {
                    assert!(Instant::now() < deadline, "the job wrote no pid");
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        };
        runtime().unwrap().block_on(async {
            let stop = Arc::default();
            watch_for_shutdown(&stop);
            // Said once the signals are listened for: the test sends one on seeing it.
            println!("grandchild {pid}");
            std::io::Write::flush(&mut std::io::stdout()).unwrap();
            let waiting = tokio::time::timeout(Duration::from_secs(60), stop.notified());
            assert!(waiting.await.is_ok(), "no stop signal came within 60 s");
            stop_everything(&shared, &mut JoinSet::new(), &no_mcp()).await;
        });
    }

    /// The program told SIGTERM (`launchctl bootout`, logging out) stops like Ctrl+C: what it
    /// started, which leads a process group of its own and so isn't signalled by the OS, is gone
    /// once it has exited. The test runs itself again as that program (`SHUTDOWN_DIR` names the
    /// folder it works in).
    #[cfg(unix)]
    #[test]
    fn a_stop_signal_leaves_nothing_the_program_started_running() {
        use std::io::{BufRead, BufReader};
        use std::process::{Command, Stdio};

        const SHUTDOWN_DIR: &str = "DIRECTOR_TEST_SHUTDOWN_DIR";
        const LIMIT: Duration = Duration::from_secs(30);

        if let Some(dir) = std::env::var_os(SHUTDOWN_DIR) {
            serve_until_stopped(Path::new(&dir));
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("work")).unwrap();
        let name = module_path!().split_once("::").unwrap().1;
        let mut program = Command::new(std::env::current_exe().unwrap())
            .args([
                &format!("{name}::a_stop_signal_leaves_nothing_the_program_started_running"),
                "--exact",
                "--nocapture",
            ])
            .env(SHUTDOWN_DIR, dir.path())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let (lines_tx, lines) = std::sync::mpsc::channel();
        let stdout = program.stdout.take().unwrap();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let _ = lines_tx.send(line);
            }
        });
        let deadline = Instant::now() + LIMIT;
        let grandchild: libc::pid_t = loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match lines.recv_timeout(left) {
                Ok(line) => {
                    if let Some(pid) = line.strip_prefix("grandchild ") {
                        break pid.parse().unwrap();
                    }
                }
                Err(_) => {
                    let _ = program.kill();
                    panic!("the program didn't start its command within 30 s");
                }
            }
        };
        let gone = |pid: libc::pid_t| {
            // SAFETY: signal 0 only checks that the process exists.
            let missing = unsafe { libc::kill(pid, 0) == -1 };
            missing && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        };
        assert!(!gone(grandchild), "the command's child isn't running");

        // SAFETY: signals the program this test started and still holds.
        unsafe { libc::kill(program.id() as libc::pid_t, libc::SIGTERM) };
        let deadline = Instant::now() + LIMIT;
        let status = loop {
            if let Some(status) = program.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = program.kill();
                // SAFETY: the id is of the process this test started.
                unsafe { libc::kill(grandchild, libc::SIGKILL) };
                panic!("the program didn't exit within 30 s of SIGTERM");
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        // A zombie awaiting its reaper still answers `kill`: it is given a moment.
        let deadline = Instant::now() + LIMIT;
        while !gone(grandchild) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let left = !gone(grandchild);
        if left {
            // SAFETY: the id is of the process this test started.
            unsafe { libc::kill(grandchild, libc::SIGKILL) };
        }
        assert!(status.success(), "the program exited with {status}");
        assert!(
            !left,
            "the command's child still runs after the program exited"
        );
    }
}
