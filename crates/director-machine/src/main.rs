//! director-machine: lets a Director server work in this computer's folders, and use a model
//! server it reaches. It joins the server once with a code from the web app's Machines page, then
//! keeps a link open to the server (a WebSocket) that requests come over (list a folder, check a
//! chat's folders, run a file tool) and answers each with `protocol::serve`, held to the folders
//! shared here. A model call goes to the model server it offers (`models`), its reply streamed
//! back as it arrives. It makes every connection itself, so the computer needs no open port.
//!
//!     director-machine join <server> <code> [--name <name>]
//!     director-machine share <folder>
//!     director-machine unshare <folder>
//!     director-machine models <url> [--window <tokens>]
//!     director-machine models off
//!     director-machine status
//!     director-machine run
//!     director-machine install
//!     director-machine uninstall
//!
//! `install` starts `run` at login through the OS's service manager (Linux and macOS). `run`
//! exits 0 once the server says the machine was removed, so the service isn't started again.
//!
//! Its config (the server, the machine's token, the shared folders and the model server) is
//! `machine.json` in `%APPDATA%\Director` on Windows and `$XDG_CONFIG_HOME/director` or
//! `~/.config/director` elsewhere, or the file `DIRECTOR_MACHINE_CONFIG` names. Nothing in that
//! folder is ever served.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use director_machine::folders::{self, Roots};
use director_machine::models::{self, ModelServer};
use director_machine::protocol::{
    self, Answer, FromMachine, Join, Joined, ModelCall, Offered, Op, Reply, Request, Sent, Shared,
    ToMachine,
};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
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

/// The link: a WebSocket over TLS, or over plain TCP to this computer.
type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// The largest `--window` taken, in tokens: past any model's, so only a slip is refused.
const MAX_WINDOW: u32 = 10_000_000;

const USAGE: &str = "usage:
  director-machine join <server> <code> [--name <name>]
  director-machine share <folder>
  director-machine unshare <folder>
  director-machine models <url> [--window <tokens>]
  director-machine models off
  director-machine status
  director-machine run
  director-machine install
  director-machine uninstall";

/// `machine.json`. The token is a secret: it is never printed.
#[derive(Serialize, Deserialize)]
struct Config {
    /// The server's origin, as checked by `server_origin`.
    server: String,
    machine_id: i64,
    token: String,
    /// Shared folders, each as the OS resolved it when it was shared.
    roots: Vec<PathBuf>,
    /// The model server offered to the owner's chats; absent from a config written before there
    /// was one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    models: Option<ModelsConfig>,
}

/// `director-machine models`.
#[derive(Serialize, Deserialize)]
struct ModelsConfig {
    /// Its API root, as `models::check_root` stored it.
    url: String,
    /// Its context window in tokens, when the owner said (`--window`).
    window: Option<u32>,
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["join", server, code] => join(server, code, None),
        ["join", server, code, "--name", name] => join(server, code, Some(name)),
        ["share", folder] => share(folder),
        ["unshare", folder] => unshare(folder),
        ["models", "off"] => models_off(),
        ["models", url] => models(url, None),
        ["models", url, "--window", tokens] => models(url, Some(tokens)),
        ["status"] => status(),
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

/// `machine.json`'s path.
fn config_path() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("DIRECTOR_MACHINE_CONFIG") {
        return Ok(PathBuf::from(path));
    }
    let dir = if cfg!(windows) {
        std::env::var_os("APPDATA")
            .map(|dir| PathBuf::from(dir).join("Director"))
            .ok_or("APPDATA isn't set")?
    } else {
        match std::env::var_os("XDG_CONFIG_HOME") {
            Some(dir) => PathBuf::from(dir).join("director"),
            None => std::env::home_dir()
                .ok_or("there is no home folder")?
                .join(".config")
                .join("director"),
        }
    };
    Ok(dir.join("machine.json"))
}

fn load(path: &Path) -> Result<Config, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!(
                "this computer hasn't joined a server ({} doesn't exist); run \
                 `director-machine join <server> <code>` with a code from the Machines page",
                path.display()
            ));
        }
        Err(err) => return Err(format!("reading {}: {err}", path.display())),
    };
    // serde's message names the line and column, never the value.
    serde_json::from_str(&text).map_err(|err| format!("{} is malformed: {err}", path.display()))
}

/// Writes `config` to `path` whole or not at all: a temp file beside it, then a rename. On Unix
/// only its owner can read it; on Windows the folder's permissions apply (`%APPDATA%` is the
/// user's own).
fn save(path: &Path, config: &Config) -> Result<(), String> {
    let dir = path
        .parent()
        .ok_or_else(|| format!("{} has no folder", path.display()))?;
    std::fs::create_dir_all(dir).map_err(|err| format!("creating {}: {err}", dir.display()))?;
    let json = serde_json::to_string_pretty(config).expect("a config always serializes");
    let temp = path.with_extension("json.tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let written = options.open(&temp).and_then(|mut file| {
        use std::io::Write;
        file.write_all(json.as_bytes())?;
        file.sync_all()
    });
    written
        .and_then(|()| std::fs::rename(&temp, path))
        .map_err(|err| format!("writing {}: {err}", path.display()))
}

/// The server's origin from what the user typed: http(s) only, and plain http only to this
/// computer, so the machine's token never crosses a network unencrypted.
fn server_origin(raw: &str) -> Result<String, String> {
    let url = reqwest::Url::parse(raw).map_err(|err| format!("{raw} isn't a URL: {err}"))?;
    let host = url.host_str().ok_or_else(|| format!("{raw} has no host"))?;
    let loopback = host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "[::1]";
    match url.scheme() {
        "https" => {}
        "http" if loopback => {}
        "http" => {
            return Err(format!(
                "{raw} is plain http to another computer, which would send this machine's token \
                 unencrypted; use the server's https address"
            ));
        }
        _ => return Err(format!("{raw} isn't an http(s) URL")),
    }
    Ok(url.origin().ascii_serialization())
}

/// What this computer is called when `--name` isn't given.
fn default_name() -> String {
    let from_env = ["COMPUTERNAME", "HOSTNAME"]
        .iter()
        .find_map(|var| std::env::var(var).ok());
    let from_file = || {
        std::fs::read_to_string("/etc/hostname")
            .ok()
            .map(|name| name.trim().to_owned())
    };
    from_env
        .or_else(from_file)
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| "This machine".to_owned())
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

/// `join`: trades the code for this machine's token, and shares the home folder.
fn join(server: &str, code: &str, name: Option<&str>) -> Result<(), String> {
    let path = config_path()?;
    if path.exists() {
        return Err(format!(
            "this computer has joined a server already ({}); delete that file to join again",
            path.display()
        ));
    }
    let origin = server_origin(server)?;
    let home = std::env::home_dir().ok_or("there is no home folder to share")?;
    let home = folders::resolve_folder(home.to_str().ok_or("the home folder isn't Unicode")?)?;
    let input = Join {
        code: code.trim().to_owned(),
        name: name.map_or_else(default_name, str::to_owned),
        os: std::env::consts::OS.to_owned(),
    };
    let url = format!("{origin}/api/machines/join");
    let joined: Joined = runtime()?.block_on(async {
        let response = client()?
            .post(&url)
            .json_body(&input)
            .timeout(CALL_TIMEOUT)
            .send()
            .await
            .map_err(|err| format!("can't reach {origin}: {err}"))?;
        let status = response.status();
        let body = read_capped(response).await?;
        if !status.is_success() {
            return Err(format!(
                "{origin} refused: {}",
                error_message(status, &body)
            ));
        }
        serde_json::from_slice(&body)
            .map_err(|err| format!("{origin}'s answer isn't a join: {err}"))
    })?;
    let config = Config {
        server: origin.clone(),
        machine_id: joined.machine_id,
        token: joined.token,
        roots: vec![home.clone()],
        models: None,
    };
    save(&path, &config)?;
    println!(
        "Joined {origin} as machine {}, sharing {}.\nStart it with: director-machine run",
        config.machine_id,
        home.display()
    );
    Ok(())
}

fn share(folder: &str) -> Result<(), String> {
    let path = config_path()?;
    let mut config = load(&path)?;
    let root = folders::resolve_folder(folder)?;
    if config.roots.contains(&root) {
        println!("{} is shared already.", root.display());
        return Ok(());
    }
    config.roots.push(root.clone());
    save(&path, &config)?;
    println!(
        "Shared {}; a running director-machine serves it once restarted.",
        root.display()
    );
    Ok(())
}

fn unshare(folder: &str) -> Result<(), String> {
    let path = config_path()?;
    let mut config = load(&path)?;
    // A shared folder may since have been removed, so match it as typed too.
    let resolved = folders::resolve_folder(folder).ok();
    let before = config.roots.len();
    config
        .roots
        .retain(|root| Some(root) != resolved.as_ref() && root.as_path() != Path::new(folder));
    if config.roots.len() == before {
        return Err(format!("{folder} isn't shared"));
    }
    save(&path, &config)?;
    println!("Unshared {folder}; a running director-machine stops serving it once restarted.");
    Ok(())
}

/// `models <url> [--window <tokens>]`: offers the model server at `url` to the owner's chats.
fn models(url: &str, window: Option<&str>) -> Result<(), String> {
    let path = config_path()?;
    let mut config = load(&path)?;
    let (url, warning) = models::check_root(url)?;
    let window = window.map(parse_window).transpose()?;
    if let Some(warning) = warning {
        eprintln!("director-machine: warning: {warning}");
    }
    config.models = Some(ModelsConfig {
        url: url.clone(),
        window,
    });
    save(&path, &config)?;
    let stated = window.map_or_else(String::new, |tokens| {
        format!(", with {tokens} tokens of context")
    });
    println!(
        "Offering {url}{stated} to your chats; a running director-machine offers it once restarted."
    );
    Ok(())
}

/// `--window`'s tokens: a whole number from 1 to `MAX_WINDOW`.
fn parse_window(raw: &str) -> Result<u32, String> {
    match raw.parse::<u32>() {
        Ok(tokens) if (1..=MAX_WINDOW).contains(&tokens) => Ok(tokens),
        _ => Err(format!(
            "--window takes a number of tokens from 1 to {MAX_WINDOW}, not {raw:?}"
        )),
    }
}

fn models_off() -> Result<(), String> {
    let path = config_path()?;
    let mut config = load(&path)?;
    if config.models.take().is_none() {
        println!("No model server is offered.");
        return Ok(());
    }
    save(&path, &config)?;
    println!(
        "Offering no model server; a running director-machine stops offering it once restarted."
    );
    Ok(())
}

fn status() -> Result<(), String> {
    let path = config_path()?;
    let config = load(&path)?;
    println!("Server:  {}", config.server);
    println!("Machine: {}", config.machine_id);
    println!("Config:  {}", path.display());
    if config.roots.is_empty() {
        println!("Shares nothing yet: director-machine share <folder>");
    }
    for root in &config.roots {
        println!("Shares:  {}", root.display());
    }
    match &config.models {
        Some(ModelsConfig { url, window }) => {
            let stated = window.map_or_else(
                || "context window not stated (--window)".to_owned(),
                |tokens| format!("{tokens} tokens of context"),
            );
            println!("Models:  {url} ({stated})");
        }
        None => println!("Offers no models: director-machine models <url>"),
    }
    Ok(())
}

/// `run`: keeps a link open to the server until Ctrl+C, answering each request on its own task,
/// and opens it again whenever it drops.
fn run() -> Result<(), String> {
    let path = config_path()?;
    let config = load(&path)?;
    // Checked again: the file may have been edited since `join`, and the token goes there.
    let link = link_url(&server_origin(&config.server)?);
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
    let shared = Arc::new(Shared::new(data_dir, Roots::Under(config.roots.clone())));
    runtime()?.block_on(serve_server(config, &link, shared, offer))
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
    link: &str,
    shared: Arc<Shared>,
    offer: Option<Offer>,
) -> Result<(), String> {
    let shares: Vec<String> = config
        .roots
        .iter()
        .map(|root| root.display().to_string())
        .collect();
    eprintln!(
        "director-machine: serving {} to {} as machine {}",
        shares.join(", "),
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
    let stopped = loop {
        let opened = tokio::select! {
            opened = open_link(link, &config.token) => opened,
            _ = tokio::signal::ctrl_c() => break Ok(()),
        };
        match opened {
            Ok(socket) => {
                eprintln!("director-machine: linked to {}", config.server);
                reachable = true;
                let opened_at = Instant::now();
                match serve_link(socket, &shared, offer.as_ref(), &mut answering).await {
                    Ended::Stopped => break Ok(()),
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
                break Ok(());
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
            _ = tokio::signal::ctrl_c() => break Ok(()),
        }
        backoff = (backoff * 2).min(MAX_BACKOFF);
    };
    // What a link that dropped left running: shells could run for minutes, so stop them. The
    // rest finish, and their answers go nowhere: the server has reported each as possibly run.
    shared.shells.cancel_all();
    while answering.join_next().await.is_some() {}
    stopped
}

/// How serving a link ended.
enum Ended {
    /// Ctrl+C: the answers to what was running are written, and the link is closed.
    Stopped,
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

/// Serves an open link until it drops or Ctrl+C. It says first what this machine offers
/// (`Hello`). Each request is answered on its own task, and what they send is written as it is
/// ready by a writer of their own, so reading never waits on writing. A model call goes to the
/// model server offered, if there is one, until `Abort` ends it. On Ctrl+C it reads no more, ends
/// the model calls, stops the shells running (they finish as "stopped"), and closes the link
/// once every answer is written.
async fn serve_link(
    socket: Socket,
    shared: &Arc<Shared>,
    offer: Option<&Offer>,
    answering: &mut JoinSet<()>,
) -> Ended {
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
    let hello = FromMachine::Hello {
        models: offer.map(|offer| offer.offered),
    };
    // The writer has room: nothing else is queued yet.
    let _ = out.send(Sent::Message(hello)).await;
    // The model calls running, by request id, for `Abort`.
    let mut calls: HashMap<u64, AbortHandle> = HashMap::new();
    // `None` on Ctrl+C; otherwise why the link dropped.
    let read = async {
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
            let next = tokio::select! {
                next = tokio::time::timeout(SILENT_FOR, stream.next()) => next,
                _ = tokio::signal::ctrl_c() => return None,
            };
            let message = match next {
                Ok(None) | Ok(Some(Ok(Message::Close(_)))) => {
                    return Some("the server closed it".to_owned());
                }
                Ok(Some(Ok(message))) => message,
                Ok(Some(Err(err))) => return Some(err.to_string()),
                Err(_) => {
                    return Some(format!(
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
    let lost = tokio::select! {
        lost = read => lost,
        ended = &mut write => return ended,
    };
    if let Some(why) = lost {
        return Ended::Lost(why);
    }
    for call in calls.values() {
        call.abort();
    }
    shared.shells.cancel_all();
    drop(out);
    // If writing fails now, what is left finishes in `serve_server`, its answers going nowhere.
    let _ = write.await;
    Ended::Stopped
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

/// What a request asked, for the log: never a path's contents.
fn describe(op: &Op) -> String {
    match op {
        Op::ListFolder { .. } => "listed a folder".to_owned(),
        Op::CheckFolders { folders } => format!("checked {} folder(s)", folders.len()),
        Op::Run { tool, .. } => format!("ran {tool}"),
        Op::Cancel { .. } => "stopped a shell".to_owned(),
        Op::LoadContext { folders } => format!("read context in {} folder(s)", folders.len()),
        Op::Model { call } => describe_call(call),
        Op::MakeFolder { .. } => "made a folder".to_owned(),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_server_is_https_or_plain_http_to_this_computer_only() {
        for (raw, origin) in [
            (
                "https://director.example.com/",
                "https://director.example.com",
            ),
            (
                "https://director.example.com:8443/app",
                "https://director.example.com:8443",
            ),
            ("http://127.0.0.1:7777", "http://127.0.0.1:7777"),
            ("http://localhost:7787/", "http://localhost:7787"),
            ("http://[::1]:7777", "http://[::1]:7777"),
        ] {
            assert_eq!(server_origin(raw).as_deref(), Ok(origin), "{raw}");
        }
        for (raw, says) in [
            ("http://director.example.com", "unencrypted"),
            ("http://192.168.1.5:7777", "unencrypted"),
            ("ftp://director.example.com", "isn't an http(s) URL"),
            ("director.example.com", "isn't a URL"),
        ] {
            let err = server_origin(raw).unwrap_err();
            assert!(err.contains(says), "{raw}: {err}");
        }
        // The link is encrypted where the server is.
        assert_eq!(
            link_url("https://director.example.com:8443"),
            "wss://director.example.com:8443/api/machine/link"
        );
        assert_eq!(
            link_url("http://127.0.0.1:7777"),
            "ws://127.0.0.1:7777/api/machine/link"
        );
    }

    #[test]
    fn the_config_round_trips_and_is_replaced_whole() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("machine.json");
        let config = Config {
            server: "http://127.0.0.1:7777".to_owned(),
            machine_id: 3,
            token: "ab".repeat(32),
            roots: vec![dir.path().to_path_buf()],
            models: Some(ModelsConfig {
                url: "http://127.0.0.1:11434/v1".to_owned(),
                window: Some(32_768),
            }),
        };
        save(&path, &config).unwrap();
        let back = load(&path).unwrap();
        let models = back.models.unwrap();
        assert_eq!(
            (back.server, back.machine_id, back.token, back.roots),
            (config.server, 3, config.token, config.roots)
        );
        assert_eq!(
            (models.url.as_str(), models.window),
            ("http://127.0.0.1:11434/v1", Some(32_768))
        );
        assert!(!path.with_extension("json.tmp").exists());
        // A config written before there were model servers reads as offering none.
        std::fs::write(
            &path,
            r#"{"server":"http://127.0.0.1:7777","machine_id":3,"token":"t","roots":[]}"#,
        )
        .unwrap();
        assert!(load(&path).unwrap().models.is_none());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::write(&path, "{").unwrap();
        let err = load(&path).err().unwrap();
        assert!(err.contains("is malformed"), "{err}");
        let err = load(&dir.path().join("none.json")).err().unwrap();
        assert!(err.contains("hasn't joined a server"), "{err}");
    }

    #[test]
    fn a_window_is_a_whole_number_of_tokens_up_to_the_limit() {
        assert_eq!(parse_window("32768"), Ok(32_768));
        assert_eq!(parse_window("10000000"), Ok(MAX_WINDOW));
        for bad in ["0", "10000001", "-1", "32k", "", " 8192"] {
            assert!(parse_window(bad).is_err(), "{bad:?}");
        }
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
    fn backoff_jitter_stays_between_half_and_all_of_the_wait() {
        for _ in 0..100 {
            let wait = jittered(Duration::from_secs(8));
            assert!(wait >= Duration::from_secs(4) && wait <= Duration::from_secs(8));
        }
    }
}
