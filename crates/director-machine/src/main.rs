//! director-machine: lets a Director server work in this computer's folders. It joins the
//! server once with a code from the web app's Machines page, then polls the server for requests
//! (list a folder, check a chat's folders, run a file tool) and answers each with
//! `protocol::serve`, held to the folders shared here. It makes every connection itself, so the
//! computer needs no open port.
//!
//!     director-machine join <server> <code> [--name <name>]
//!     director-machine share <folder>
//!     director-machine unshare <folder>
//!     director-machine status
//!     director-machine run
//!
//! Its config (the server, the machine's token and the shared folders) is `machine.json` in
//! `%APPDATA%\Director` on Windows and `$XDG_CONFIG_HOME/director` or `~/.config/director`
//! elsewhere, or the file `DIRECTOR_MACHINE_CONFIG` names. Nothing in that folder is ever served.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use director_machine::folders::{self, Roots};
use director_machine::protocol::{self, Answer, Join, Joined, Op, Reply, Request, Shared};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::task::JoinSet;

/// A poll waits up to 25 s on the server; this leaves room for a slow network.
const POLL_TIMEOUT: Duration = Duration::from_secs(40);
/// Joining, and each reply.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest wait between polls after failures.
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// Most bytes read from one answer of the server's. A poll carries at most 64 requests, and a
/// write's content is what a model wrote.
const MAX_BODY_BYTES: usize = 64 << 20;
/// Times a reply is sent before giving up on it (the server stops waiting after 60 s anyway).
const REPLY_ATTEMPTS: u32 = 3;

const USAGE: &str = "usage:
  director-machine join <server> <code> [--name <name>]
  director-machine share <folder>
  director-machine unshare <folder>
  director-machine status
  director-machine run";

/// `machine.json`. The token is a secret: it is never printed.
#[derive(Serialize, Deserialize)]
struct Config {
    /// The server's origin, as checked by `server_origin`.
    server: String,
    machine_id: i64,
    token: String,
    /// Shared folders, each as the OS resolved it when it was shared.
    roots: Vec<PathBuf>,
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["join", server, code] => join(server, code, None),
        ["join", server, code, "--name", name] => join(server, code, Some(name)),
        ["share", folder] => share(folder),
        ["unshare", folder] => unshare(folder),
        ["status"] => status(),
        ["run"] => run(),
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
    Ok(())
}

/// `run`: polls the server until Ctrl+C, answering each request on its own task.
fn run() -> Result<(), String> {
    let path = config_path()?;
    let config = load(&path)?;
    let dir = path.parent().ok_or("the config file has no folder")?;
    let data_dir =
        dunce::canonicalize(dir).map_err(|err| format!("resolving {}: {err}", dir.display()))?;
    let shared = Arc::new(Shared::new(data_dir, Roots::Under(config.roots.clone())));
    runtime()?.block_on(serve_server(config, shared))
}

/// Why a poll failed.
enum PollError {
    /// The token was refused: the machine was removed. Polling again won't help.
    Refused,
    /// Anything else: wait, then poll again.
    Retry(String),
}

async fn serve_server(config: Config, shared: Arc<Shared>) -> Result<(), String> {
    let client = client()?;
    let polls = format!("{}/api/machine/requests", config.server);
    let replies: Arc<str> = format!("{}/api/machine/replies", config.server).into();
    let token: Arc<str> = config.token.into();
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
    let mut answering = JoinSet::new();
    let mut backoff = Duration::from_secs(1);
    let mut reachable = true;
    let stopped = loop {
        while let Some(done) = answering.try_join_next() {
            if let Err(err) = done {
                eprintln!("director-machine: answering a request failed: {err}");
            }
        }
        let polled = tokio::select! {
            polled = poll(&client, &polls, &token) => polled,
            _ = tokio::signal::ctrl_c() => break Ok(()),
        };
        match polled {
            Ok(requests) => {
                if !reachable {
                    eprintln!("director-machine: reached {} again", config.server);
                    reachable = true;
                }
                backoff = Duration::from_secs(1);
                for raw in requests {
                    let (client, replies, token, shared) = (
                        client.clone(),
                        Arc::clone(&replies),
                        Arc::clone(&token),
                        Arc::clone(&shared),
                    );
                    answering.spawn(async move {
                        answer(&client, &replies, &token, shared, raw).await;
                    });
                }
            }
            Err(PollError::Refused) => {
                break Err(format!(
                    "{} refused this machine's token: it was removed on the Machines page. Join \
                     again with a new code.",
                    config.server
                ));
            }
            Err(PollError::Retry(why)) => {
                if reachable {
                    eprintln!("director-machine: {why}; retrying, up to every 30 s");
                    reachable = false;
                }
                let wait = jittered(backoff);
                tokio::select! {
                    () = tokio::time::sleep(wait) => {}
                    _ = tokio::signal::ctrl_c() => break Ok(()),
                }
                backoff = (backoff * 2).min(MAX_BACKOFF);
            }
        }
    };
    // Shells could run for minutes: stop them, so they answer "stopped". Let the rest finish and
    // send their answers.
    shared.shells.cancel_all();
    while answering.join_next().await.is_some() {}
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

async fn poll(client: &reqwest::Client, url: &str, token: &str) -> Result<Vec<Value>, PollError> {
    let response = client
        .get(url)
        .bearer_auth(token)
        .timeout(POLL_TIMEOUT)
        .send()
        .await
        .map_err(|err| PollError::Retry(format!("can't reach the server: {err}")))?;
    let status = response.status();
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(PollError::Refused);
    }
    let body = read_capped(response).await.map_err(PollError::Retry)?;
    if !status.is_success() {
        return Err(PollError::Retry(format!(
            "the server answered {}",
            error_message(status, &body)
        )));
    }
    // Each request is read on its own, so one this build doesn't know is refused, not fatal.
    #[derive(Deserialize)]
    struct Polled {
        requests: Vec<Value>,
    }
    serde_json::from_slice::<Polled>(&body)
        .map(|polled| polled.requests)
        .map_err(|err| PollError::Retry(format!("the server's answer isn't a poll: {err}")))
}

/// Serves one request and sends its answer. A request this build can't read is answered
/// `Refused`; a request whose serving panicked gets no answer, so the server reports that it
/// may have run.
async fn answer(client: &reqwest::Client, url: &str, token: &str, shared: Arc<Shared>, raw: Value) {
    let id = raw.get("id").and_then(Value::as_u64);
    let (id, answer) = match (id, serde_json::from_value::<Request>(raw)) {
        (_, Ok(request)) => {
            let what = describe(&request.op);
            let started = Instant::now();
            let served =
                tokio::task::spawn_blocking(move || protocol::serve(request.op, &shared)).await;
            match served {
                Ok(answer) => {
                    eprintln!(
                        "director-machine: {what} ({} ms)",
                        started.elapsed().as_millis()
                    );
                    (request.id, answer)
                }
                Err(err) => {
                    eprintln!("director-machine: {what} failed: {err}");
                    return;
                }
            }
        }
        (Some(id), Err(err)) => (
            id,
            Answer::Refused(format!(
                "this machine can't read that request ({err}); update director-machine there"
            )),
        ),
        (None, Err(err)) => {
            eprintln!("director-machine: a request without an id: {err}");
            return;
        }
    };
    send_reply(client, url, token, &Reply { id, answer }).await;
}

/// What a request asked, for the log: never a path's contents.
fn describe(op: &Op) -> String {
    match op {
        Op::ListFolder { .. } => "listed a folder".to_owned(),
        Op::CheckFolders { folders } => format!("checked {} folder(s)", folders.len()),
        Op::Run { tool, .. } => format!("ran {tool}"),
        Op::Cancel { .. } => "stopped a shell".to_owned(),
        Op::LoadContext { folders } => format!("read context in {} folder(s)", folders.len()),
    }
}

/// Sends `reply`, trying again after a network error. A reply is safe to repeat: the server
/// takes the first and answers 404 to the rest, as it does once it has stopped waiting.
async fn send_reply(client: &reqwest::Client, url: &str, token: &str, reply: &Reply) {
    let mut wait = Duration::from_secs(1);
    for attempt in 1..=REPLY_ATTEMPTS {
        let sent = client
            .post(url)
            .bearer_auth(token)
            .json_body(reply)
            .timeout(CALL_TIMEOUT)
            .send()
            .await;
        match sent {
            Ok(response) if response.status().is_success() => return,
            Ok(response) if response.status() == reqwest::StatusCode::NOT_FOUND => {
                if attempt == 1 {
                    eprintln!(
                        "director-machine: the server had stopped waiting for request {}",
                        reply.id
                    );
                }
                return;
            }
            Ok(response) => {
                let status = response.status();
                let body = read_capped(response).await.unwrap_or_default();
                eprintln!(
                    "director-machine: the server refused the answer to request {}: {}",
                    reply.id,
                    error_message(status, &body)
                );
                return;
            }
            Err(err) if attempt < REPLY_ATTEMPTS => {
                eprintln!("director-machine: sending an answer failed ({err}); retrying");
                tokio::time::sleep(jittered(wait)).await;
                wait *= 2;
            }
            Err(err) => {
                eprintln!(
                    "director-machine: gave up sending the answer to request {}: {err}",
                    reply.id
                );
            }
        }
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
fn error_message(status: reqwest::StatusCode, body: &[u8]) -> String {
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
        };
        save(&path, &config).unwrap();
        let back = load(&path).unwrap();
        assert_eq!(
            (back.server, back.machine_id, back.token, back.roots),
            (config.server, 3, config.token, config.roots)
        );
        assert!(!path.with_extension("json.tmp").exists());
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
    fn backoff_jitter_stays_between_half_and_all_of_the_wait() {
        for _ in 0..100 {
            let wait = jittered(Duration::from_secs(8));
            assert!(wait >= Duration::from_secs(4) && wait <= Duration::from_secs(8));
        }
    }
}
