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

use std::collections::{BTreeMap, HashMap};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use director_machine::folders::{self, Roots, SharedFolder};
use director_machine::harness::{self, HarnessConfig, HarnessKind, Harnesses};
use director_machine::harness_runs;
use director_machine::lock::{self as lock, AccountPasskey, Lock, LockState};
use director_machine::mcp;
use director_machine::mcp_servers::{self, McpConfig, Servers};
use director_machine::models::{self, ModelServer};
use director_machine::protocol::{
    self, Answer, Build, FromMachine, Join, Joined, Limits, ModelCall, Offered, Op, Reply, Request,
    Sent, Shared, ToMachine,
};
use director_machine::update;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::Value;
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

/// The largest `--window` taken, in tokens: past any model's, so only a slip is refused.
const MAX_WINDOW: u32 = 10_000_000;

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

/// `machine.json`. The token is a secret: it is never printed.
#[derive(Clone, Serialize, Deserialize)]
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
    /// `director-machine shell on|off`. Written only when off, so a config with the shell on
    /// reads the same in an older program; that older program ignores it when off, though.
    #[serde(default = "shell_on", skip_serializing_if = "is_on")]
    shell: bool,
    /// `director-machine lock on`: the passkeys pinned at the computer, and how long an unlock
    /// lasts. An older program ignores it: downgrading drops the lock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lock: Option<LockConfig>,
    /// `director-machine mcp add`, by name. An older program ignores it, running none.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    mcp: BTreeMap<String, McpConfig>,
    /// `director-machine harness add`, by kind. An older program ignores it, offering none.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    harnesses: BTreeMap<HarnessKind, HarnessConfig>,
}

/// `director-machine lock on`.
#[derive(Clone, Serialize, Deserialize)]
struct LockConfig {
    /// How long an unlock lasts: 1 to 72.
    hours: u32,
    /// The account's passkeys as the server listed them when the lock was turned on.
    passkeys: Vec<AccountPasskey>,
    /// When `lock on` pinned them, in Unix milliseconds: pinning again locks a running machine,
    /// even with the same passkeys and hours (`Lock::is_same`).
    pinned_at: u64,
}

fn shell_on() -> bool {
    true
}

fn is_on(shell: &bool) -> bool {
    *shell
}

impl Config {
    /// What the owner set on this machine, for `Shared`; why not, when its lock can't be made.
    fn limits(&self) -> Result<Limits, String> {
        let lock = match &self.lock {
            Some(lock) => Some(Arc::new(
                Lock::new(
                    &self.server,
                    pinned(&lock.passkeys),
                    lock.hours,
                    lock.pinned_at,
                )
                .map_err(|why| format!("the lock in the config can't be used: {why}"))?,
            )),
            None => None,
        };
        Ok(Limits {
            shell: self.shell,
            lock,
        })
    }
}

/// The public keys of `passkeys`, for `Lock::new`.
fn pinned(passkeys: &[AccountPasskey]) -> Vec<webauthn_rs::prelude::Passkey> {
    passkeys
        .iter()
        .map(|pinned| pinned.passkey.clone())
        .collect()
}

/// `director-machine models`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct ModelsConfig {
    /// Its API root, as `models::check_root` stored it.
    url: String,
    /// Its context window in tokens, when the owner said (`--window`).
    window: Option<u32>,
}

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
    // On Unix the file that is replaced keeps its owner and mode: an isolated machine's config
    // is root's, readable by the program's own user (docs/machine-isolation.md), and a command
    // run as root mustn't take that away. A new file is its owner's alone.
    #[cfg(unix)]
    let kept = std::fs::metadata(path).ok().map(|meta| {
        use std::os::unix::fs::MetadataExt;
        (meta.uid(), meta.gid(), meta.mode() & 0o777)
    });
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let written = options.open(&temp).and_then(|mut file| {
        use std::io::Write;
        #[cfg(unix)]
        if let Some((uid, gid, mode)) = kept {
            use std::os::unix::fs::PermissionsExt;
            std::os::unix::fs::fchown(&file, Some(uid), Some(gid))?;
            file.set_permissions(std::fs::Permissions::from_mode(mode))?;
        }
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

/// `join`'s arguments: `<server> <code> [--name <name>] [--share <folder>]...`.
#[derive(Debug, PartialEq)]
struct JoinArgs<'a> {
    server: &'a str,
    code: &'a str,
    name: Option<&'a str>,
    /// `--share`, as typed, in order: may be given any number of times.
    shares: Vec<&'a str>,
    /// Whether to turn the lock on (`--no-lock` turns it off).
    lock: bool,
}

fn parse_join<'a>(args: &[&'a str]) -> Result<JoinArgs<'a>, String> {
    let [server, code, ref flags @ ..] = *args else {
        return Err(USAGE.to_owned());
    };
    let mut parsed = JoinArgs {
        server,
        code,
        name: None,
        shares: Vec::new(),
        lock: true,
    };
    let mut flags = flags.iter();
    while let Some(&flag) = flags.next() {
        if flag == "--no-lock" && parsed.lock {
            parsed.lock = false;
            continue;
        }
        match (flag, flags.next()) {
            ("--name", Some(&name)) if parsed.name.is_none() => parsed.name = Some(name),
            ("--share", Some(&folder)) => parsed.shares.push(folder),
            _ => return Err(USAGE.to_owned()),
        }
    }
    Ok(parsed)
}

/// `join`: asks what to share (`join_shares`), then trades the code for this machine's token,
/// then turns the lock on unless `--no-lock` (`pin_lock`). A lock that can't be turned on is
/// skipped, saying why.
fn join(args: JoinArgs) -> Result<(), String> {
    let path = config_path()?;
    if path.exists() {
        return Err(format!(
            "this computer has joined a server already ({}); delete that file to join again",
            path.display()
        ));
    }
    let origin = server_origin(args.server)?;
    // Before the code is used: it works once, so a typo here mustn't waste it.
    let roots = join_shares(&args.shares, std::io::stdin().is_terminal())?;
    let input = Join {
        code: args.code.trim().to_owned(),
        name: args.name.map_or_else(default_name, str::to_owned),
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
    let mut config = Config {
        server: origin.clone(),
        machine_id: joined.machine_id,
        token: joined.token,
        roots,
        models: None,
        shell: true,
        lock: None,
        mcp: BTreeMap::new(),
        harnesses: BTreeMap::new(),
    };
    // Saved before anything else can fail: the code is used up, and the token is the machine's.
    save(&path, &config)?;
    println!(
        "Joined {origin} as machine {}, sharing {}.",
        config.machine_id,
        listed(&config.roots)
    );
    if !args.lock {
        println!("No lock (--no-lock). Turn it on later with: director-machine lock on");
    } else {
        match pin_lock(&mut config, lock::DEFAULT_HOURS) {
            Ok(names) => {
                save(&path, &config)?;
                println!("{names}");
            }
            Err(why) => {
                println!("Skipped the lock: {why}. Turn it on later with: director-machine lock on")
            }
        }
    }
    println!("Start it with: director-machine run");
    Ok(())
}

/// `lock on [--hours <1-72>]`: pins the account's passkeys and locks the machine. Run at the
/// computer, where the server is trusted for this moment as it is when joining. Without
/// `--hours`, a lock that is on keeps its hours.
fn lock_on(hours: Option<&str>) -> Result<(), String> {
    let path = config_path()?;
    let mut config = load(&path)?;
    let hours = match hours {
        Some(hours) => parse_hours(hours)?,
        None => config
            .lock
            .as_ref()
            .map_or(lock::DEFAULT_HOURS, |lock| lock.hours),
    };
    let names = pin_lock(&mut config, hours)?;
    save(&path, &config)?;
    println!("{names}");
    println!("A running director-machine locks within 2 seconds.");
    Ok(())
}

/// `lock off`: chats use the machine without unlocking it again.
fn lock_off() -> Result<(), String> {
    let path = config_path()?;
    let mut config = load(&path)?;
    if config.lock.take().is_none() {
        println!("The lock is off already.");
        return Ok(());
    }
    save(&path, &config)?;
    println!(
        "The lock is off: chats use this machine without unlocking it. A running \
         director-machine applies it within 2 seconds."
    );
    Ok(())
}

/// Sets `config`'s lock to the passkeys the server lists for this machine's account now, open
/// for `hours` per unlock, once a lock made from them checks out. What to tell the owner: the
/// passkeys pinned, by name, for them to recognize. Not saved.
fn pin_lock(config: &mut Config, hours: u32) -> Result<String, String> {
    let passkeys = account_passkeys(config)?;
    if passkeys.is_empty() {
        return Err("the account has no passkey yet; add one in Settings → Account".to_owned());
    }
    let pinned_at = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(|_| "this computer's clock is set before 1970".to_owned())?
        .as_millis() as u64;
    // Checked before it's kept: a lock the program can't make would stop it serving.
    Lock::new(&config.server, pinned(&passkeys), hours, pinned_at)?;
    let names: Vec<String> = passkeys
        .iter()
        .map(|pinned| format!("  {} (added {})", pinned.name, pinned.created_at))
        .collect();
    config.lock = Some(LockConfig {
        hours,
        passkeys,
        pinned_at,
    });
    Ok(format!(
        "Locked. Chats can't use this machine until one of these passkeys unlocks it from the \
         web, for {hours} hours at a time. Check they're yours:\n{}",
        names.join("\n")
    ))
}

/// The passkeys of the account `config`'s token belongs to, as the server lists them
/// (`GET /api/machine/passkeys`).
fn account_passkeys(config: &Config) -> Result<Vec<AccountPasskey>, String> {
    let origin = server_origin(&config.server)?;
    let url = format!("{origin}/api/machine/passkeys");
    let mut bearer = reqwest::header::HeaderValue::from_str(&format!("Bearer {}", config.token))
        .map_err(|_| "the token in the config file is malformed".to_owned())?;
    bearer.set_sensitive(true);
    runtime()?.block_on(async {
        let response = client()?
            .get(&url)
            .header(reqwest::header::AUTHORIZATION, bearer)
            .timeout(CALL_TIMEOUT)
            .send()
            .await
            .map_err(|err| format!("can't reach {origin}: {err}"))?;
        let status = response.status();
        let body = read_capped(response).await?;
        if !status.is_success() {
            return Err(format!(
                "{origin} didn't list the account's passkeys: {}",
                error_message(status, &body)
            ));
        }
        serde_json::from_slice(&body)
            .map_err(|err| format!("{origin}'s list of passkeys can't be read: {err}"))
    })
}

/// `--hours`: a whole number from 1 to 72.
fn parse_hours(raw: &str) -> Result<u32, String> {
    match raw.parse::<u32>() {
        Ok(hours) if (1..=lock::MAX_HOURS).contains(&hours) => Ok(hours),
        _ => Err(format!(
            "--hours takes a whole number from 1 to {}, not {raw:?}",
            lock::MAX_HOURS
        )),
    }
}

/// What `join` shares: the `--share` folders; else, on a terminal, what the owner picks from
/// the list (Enter alone: the home folder); else the home folder, as before there was a list.
fn join_shares(given: &[&str], terminal: bool) -> Result<Vec<PathBuf>, String> {
    if !given.is_empty() {
        return resolve_all(given);
    }
    let home = resolved_home()?;
    if !terminal {
        return Ok(vec![home]);
    }
    let choices = choices(home.clone(), local_drives());
    ask_shares(
        &choices,
        &[],
        &[home],
        "Numbers or folder paths, separated by spaces [1]:",
    )
}

/// `share [<folder>...]`: shares the folders, all or none. With none, shows the list, marking
/// what is shared, and on a terminal asks what to add.
fn share(given: &[&str]) -> Result<(), String> {
    let path = config_path()?;
    let mut config = load(&path)?;
    let picked = if given.is_empty() {
        let choices = choices(resolved_home()?, local_drives());
        if !std::io::stdin().is_terminal() {
            print_choices(&choices, &config.roots);
            println!("Share any of them, or another folder: director-machine share <folder>...");
            return Ok(());
        }
        ask_shares(
            &choices,
            &config.roots,
            &[],
            "Numbers or folder paths to share, separated by spaces (Enter: none):",
        )?
    } else {
        resolve_all(given)?
    };
    let added: Vec<PathBuf> = picked
        .into_iter()
        .filter(|root| !config.roots.contains(root))
        .collect();
    if added.is_empty() {
        println!("Nothing new to share.");
        return Ok(());
    }
    config.roots.extend(added.iter().cloned());
    save(&path, &config)?;
    println!(
        "Shared {}; a running director-machine serves {} within 2 seconds.",
        listed(&added),
        if added.len() == 1 { "it" } else { "them" }
    );
    Ok(())
}

/// `unshare <folder>...`: stops sharing the folders, all or none (`remove_shares`).
fn unshare(given: &[&str]) -> Result<(), String> {
    let path = config_path()?;
    let mut config = load(&path)?;
    config.roots = remove_shares(&config.roots, given)?;
    save(&path, &config)?;
    println!(
        "Unshared {}; a running director-machine stops serving {} within 2 seconds.",
        given.join(", "),
        if given.len() == 1 { "it" } else { "them" }
    );
    Ok(())
}

/// `roots` without each of `given`, matched as it resolves or as typed (a shared folder may
/// since have been removed). Refused, changing nothing, if any of them isn't shared.
fn remove_shares(roots: &[PathBuf], given: &[&str]) -> Result<Vec<PathBuf>, String> {
    let mut kept = roots.to_vec();
    for folder in given {
        let resolved = folders::resolve_folder(folder).ok();
        let before = kept.len();
        kept.retain(|root| Some(root) != resolved.as_ref() && root.as_path() != Path::new(folder));
        if kept.len() == before {
            return Err(format!("{folder} isn't shared, so nothing was unshared"));
        }
    }
    Ok(kept)
}

/// Each of `given` as `folders::resolve_folder` resolves it, each once; the first that doesn't
/// resolve refuses them all.
fn resolve_all(given: &[&str]) -> Result<Vec<PathBuf>, String> {
    let mut roots = Vec::with_capacity(given.len());
    for folder in given {
        let root = folders::resolve_folder(folder)?;
        if !roots.contains(&root) {
            roots.push(root);
        }
    }
    Ok(roots)
}

/// The home folder of the user this runs as, resolved.
fn resolved_home() -> Result<PathBuf, String> {
    let home = std::env::home_dir().ok_or("there is no home folder")?;
    folders::resolve_folder(home.to_str().ok_or("the home folder isn't Unicode")?)
}

/// A line of the list `join` and `share` offer: a folder, and what sharing it reaches.
#[derive(Debug, PartialEq)]
struct Choice {
    path: PathBuf,
    reaches: &'static str,
}

const HOME_REACHES: &str = "your home folder: documents, browser data, SSH keys";
const DRIVE_WITH_HOME_REACHES: &str =
    "whole drive: your home folder, other programs and their data";
const DRIVE_REACHES: &str = "whole drive";

/// `home`, then each of `drives`, each saying what sharing it reaches.
fn choices(home: PathBuf, drives: Vec<PathBuf>) -> Vec<Choice> {
    let drives = drives.into_iter().map(|drive| Choice {
        reaches: if home.starts_with(&drive) {
            DRIVE_WITH_HOME_REACHES
        } else {
            DRIVE_REACHES
        },
        path: drive,
    });
    std::iter::once(Choice {
        path: home.clone(),
        reaches: HOME_REACHES,
    })
    .chain(drives)
    .collect()
}

/// This computer's local drives, resolved: on Windows its fixed and removable drives (not
/// network drives, which a machine can't share, nor a card reader with no card); elsewhere `/`.
#[cfg(windows)]
fn local_drives() -> Vec<PathBuf> {
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
    use windows_sys::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOVABLE};

    // SAFETY: no arguments; it returns a bit mask of the drive letters in use.
    let letters = unsafe { GetLogicalDrives() };
    (b'A'..=b'Z')
        .filter(|letter| letters & (1 << (letter - b'A')) != 0)
        .filter_map(|letter| {
            let root = format!("{}:\\", char::from(letter));
            let wide: Vec<u16> = root.encode_utf16().chain([0]).collect();
            // SAFETY: a NUL-terminated UTF-16 string that outlives the call, which only reads it.
            let kind = unsafe { GetDriveTypeW(wide.as_ptr()) };
            if kind != DRIVE_FIXED && kind != DRIVE_REMOVABLE {
                return None;
            }
            folders::resolve_folder(&root).ok()
        })
        .collect()
}

#[cfg(not(windows))]
fn local_drives() -> Vec<PathBuf> {
    vec![PathBuf::from("/")]
}

/// Prints `choices`, numbered from 1, marking those in `shared`.
fn print_choices(choices: &[Choice], shared: &[PathBuf]) {
    let width = choices
        .iter()
        .map(|choice| choice.path.display().to_string().chars().count())
        .max()
        .unwrap_or(0);
    for (number, choice) in (1..).zip(choices) {
        let path = choice.path.display().to_string();
        let mark = if shared.contains(&choice.path) {
            "  (shared)"
        } else {
            ""
        };
        println!("  {number:>2}  {path:<width$}  {}{mark}", choice.reaches);
    }
}

/// Shows `choices`, marking those in `shared`, and asks `question` until the answer parses
/// (`parse_answer`, with `default` for Enter alone). Refused at the end of input.
fn ask_shares(
    choices: &[Choice],
    shared: &[PathBuf],
    default: &[PathBuf],
    question: &str,
) -> Result<Vec<PathBuf>, String> {
    println!("Share which folders? Chats' file tools and shell work in what you share.");
    print_choices(choices, shared);
    let stdin = std::io::stdin();
    loop {
        print!("{question} ");
        std::io::stdout()
            .flush()
            .map_err(|err| format!("writing the question: {err}"))?;
        let mut line = String::new();
        let read = stdin
            .read_line(&mut line)
            .map_err(|err| format!("reading the answer: {err}"))?;
        if read == 0 {
            return Err("no answer came, so nothing changed".to_owned());
        }
        match parse_answer(&line, choices, default) {
            Ok(picked) => return Ok(picked),
            Err(why) => eprintln!("{why}"),
        }
    }
}

/// The folders `answer` names: numbers from `choices` (counting from 1) and folder paths,
/// separated by spaces, a path with spaces in double quotes; each folder once, in the order
/// given. Blank, it is `default`. A number off the list, or a folder `folders::resolve_folder`
/// refuses, refuses the whole answer.
fn parse_answer(
    answer: &str,
    choices: &[Choice],
    default: &[PathBuf],
) -> Result<Vec<PathBuf>, String> {
    let words = split_words(answer)?;
    if words.is_empty() {
        return Ok(default.to_vec());
    }
    let mut picked = Vec::with_capacity(words.len());
    for word in words {
        let path = match word.parse::<usize>() {
            Ok(number) => number
                .checked_sub(1)
                .and_then(|at| choices.get(at))
                .map(|choice| choice.path.clone())
                .ok_or_else(|| {
                    format!(
                        "{number} isn't on the list, which goes 1 to {}",
                        choices.len()
                    )
                })?,
            Err(_) => folders::resolve_folder(&word)?,
        };
        if !picked.contains(&path) {
            picked.push(path);
        }
    }
    Ok(picked)
}

/// `text` split at whitespace, a double-quoted part kept whole and its quotes dropped. An
/// unclosed quote is refused.
fn split_words(text: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let (mut quoted, mut in_word) = (false, false);
    for c in text.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                in_word = true;
            }
            c if c.is_whitespace() && !quoted => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            c => {
                word.push(c);
                in_word = true;
            }
        }
    }
    if quoted {
        return Err("a quote isn't closed".to_owned());
    }
    if in_word {
        words.push(word);
    }
    Ok(words)
}

/// `roots` for a message: comma-separated, whole drives marked.
fn listed(roots: &[PathBuf]) -> String {
    let shares: Vec<SharedFolder> = roots.iter().map(|root| SharedFolder::of(root)).collect();
    listed_shares(&shares)
}

fn listed_shares(shares: &[SharedFolder]) -> String {
    if shares.is_empty() {
        return "nothing".to_owned();
    }
    let named: Vec<String> = shares
        .iter()
        .map(|share| match share.whole_drive {
            true => format!("{} (whole drive)", share.path),
            false => share.path.clone(),
        })
        .collect();
    named.join(", ")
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

/// `shell on|off`: whether chats may run commands here at all, whatever the server asks.
fn set_shell(on: bool) -> Result<(), String> {
    let path = config_path()?;
    let mut config = load(&path)?;
    let state = if on { "on" } else { "off" };
    if config.shell == on {
        println!("The shell is {state} already.");
        return Ok(());
    }
    config.shell = on;
    save(&path, &config)?;
    let what = if on {
        "chats may run commands here again"
    } else {
        "chats' shell calls are refused here; the file tools still work"
    };
    println!(
        "The shell is {state}: {what}. A running director-machine applies it within 2 seconds."
    );
    Ok(())
}

/// `mcp add`'s arguments: `<name> [--env KEY=VALUE]... [--cwd <folder>] -- <command> [<arg>...]`.
#[derive(Debug, PartialEq)]
struct McpAddArgs<'a> {
    name: &'a str,
    /// `--env`, split at its first `=`: may be given any number of times.
    env: Vec<(&'a str, &'a str)>,
    cwd: Option<&'a str>,
    command: &'a str,
    args: Vec<&'a str>,
}

fn parse_mcp_add<'a>(args: &[&'a str]) -> Result<McpAddArgs<'a>, String> {
    let [name, ref rest @ ..] = *args else {
        return Err(USAGE.to_owned());
    };
    let Some(split) = rest.iter().position(|arg| *arg == "--") else {
        return Err(USAGE.to_owned());
    };
    let [command, ref command_args @ ..] = rest[split + 1..] else {
        return Err(USAGE.to_owned());
    };
    let mut parsed = McpAddArgs {
        name,
        env: Vec::new(),
        cwd: None,
        command,
        args: command_args.to_vec(),
    };
    let mut flags = rest[..split].iter();
    while let Some(&flag) = flags.next() {
        match (flag, flags.next()) {
            ("--env", Some(&pair)) => {
                // The value may be a secret: the error doesn't repeat it.
                let (key, value) = pair
                    .split_once('=')
                    .filter(|(key, _)| !key.is_empty())
                    .ok_or("--env takes KEY=VALUE, with a name before the =")?;
                parsed.env.push((key, value));
            }
            ("--cwd", Some(&cwd)) if parsed.cwd.is_none() => parsed.cwd = Some(cwd),
            _ => return Err(USAGE.to_owned()),
        }
    }
    Ok(parsed)
}

/// `mcp add`: sets up the MCP server `name`, replacing one of that name.
fn mcp_add(args: McpAddArgs) -> Result<(), String> {
    mcp_servers::check_name(args.name)?;
    let path = config_path()?;
    let mut config = load(&path)?;
    if !config.mcp.contains_key(args.name) && config.mcp.len() >= mcp_servers::MAX_SERVERS {
        return Err(format!(
            "this machine runs {} MCP servers at most; remove one first",
            mcp_servers::MAX_SERVERS
        ));
    }
    let command = mcp_servers::resolve_command(args.command)?;
    let cwd = args.cwd.map(folders::resolve_folder).transpose()?;
    let server = McpConfig {
        command,
        args: args.args.iter().map(|arg| (*arg).to_owned()).collect(),
        env: args
            .env
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect(),
        cwd,
    };
    let shown = shown_command(&server);
    let replaced = config.mcp.insert(args.name.to_owned(), server).is_some();
    save(&path, &config)?;
    println!(
        "{} the MCP server {}: {shown}. A running director-machine starts it within 2 seconds. \
         Your chats on this machine ask you before each call to its tools, until you allow them \
         in a chat's Config.",
        if replaced { "Replaced" } else { "Added" },
        args.name
    );
    Ok(())
}

/// `mcp remove <name>`.
fn mcp_remove(name: &str) -> Result<(), String> {
    let path = config_path()?;
    let mut config = load(&path)?;
    if config.mcp.remove(name).is_none() {
        return Err(format!("no MCP server is named {name}"));
    }
    save(&path, &config)?;
    println!(
        "Removed the MCP server {name}. A running director-machine stops it within 2 seconds, \
         and your chats are told its tools are gone."
    );
    Ok(())
}

/// `harness add <kind> [--program <path>]`: offers Claude Code or Codex to the owner's chats on
/// this machine, running the program found on PATH, or `program`. Asks it what it offers first,
/// and says so, so a CLI that isn't signed in is caught here.
fn harness_add(kind: &str, program: Option<&str>) -> Result<(), String> {
    let kind = HarnessKind::parse(kind).ok_or(USAGE)?;
    let program = mcp_servers::resolve_command(program.unwrap_or(kind.name()))?;
    let path = config_path()?;
    let mut config = load(&path)?;
    let probed = runtime()?.block_on(harness::probe(kind, &program, harness::PROBE_WAIT));
    let replaced = config
        .harnesses
        .insert(
            kind,
            HarnessConfig {
                program: program.clone(),
            },
        )
        .is_some();
    save(&path, &config)?;
    println!(
        "{} {} {} at {}. A running director-machine offers it within 2 seconds. The Director \
         can hire workers on it; each command it runs goes through your chats' rules first.",
        if replaced { "Replaced" } else { "Added" },
        kind.label(),
        probed.report.version,
        program.display()
    );
    print_notes(&probed.report);
    Ok(())
}

/// `harness remove <kind>`.
fn harness_remove(kind: &str) -> Result<(), String> {
    let kind = HarnessKind::parse(kind).ok_or(USAGE)?;
    let path = config_path()?;
    let mut config = load(&path)?;
    if config.harnesses.remove(&kind).is_none() {
        return Err(format!("{} isn't offered here", kind.label()));
    }
    save(&path, &config)?;
    println!(
        "Removed {}. A running director-machine stops offering it within 2 seconds.",
        kind.label()
    );
    Ok(())
}

fn print_notes(report: &harness::HarnessReport) {
    for problem in &report.problems {
        println!("         Problem: {problem}");
    }
    for warning in &report.warnings {
        println!("         Warning: {warning}");
    }
}

/// A server's command line for `status` and `mcp add`: never its `--env` values.
fn shown_command(server: &McpConfig) -> String {
    let mut shown = server.command.display().to_string();
    for arg in &server.args {
        shown.push(' ');
        shown.push_str(arg);
    }
    shown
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
    for share in config.roots.iter().map(|root| SharedFolder::of(root)) {
        let whole = if share.whole_drive {
            " (whole drive)"
        } else {
            ""
        };
        println!("Shares:  {}{whole}", share.path);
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
    if config.shell {
        println!("Shell:   on (director-machine shell off turns it off)");
    } else {
        println!("Shell:   off (director-machine shell on turns it on)");
    }
    match &config.lock {
        Some(LockConfig {
            hours, passkeys, ..
        }) => {
            let names: Vec<&str> = passkeys.iter().map(|pinned| pinned.name.as_str()).collect();
            println!(
                "Lock:    on, {hours} h per unlock, opened by {}",
                names.join(", ")
            );
        }
        None => println!("Lock:    off (director-machine lock on turns it on)"),
    }
    if config.mcp.is_empty() {
        println!("MCP:     none (director-machine mcp add <name> -- <command>)");
    }
    for (name, server) in &config.mcp {
        let mut line = format!("MCP:     {name}: {}", shown_command(server));
        if !server.env.is_empty() {
            let names: Vec<&str> = server.env.keys().map(String::as_str).collect();
            line.push_str(&format!(" (env: {})", names.join(", ")));
        }
        if let Some(cwd) = &server.cwd {
            line.push_str(&format!(" in {}", cwd.display()));
        }
        println!("{line}");
    }
    if config.harnesses.is_empty() {
        println!("Harness: none (director-machine harness add claude|codex)");
    } else {
        let runtime = runtime()?;
        for (kind, harness) in &config.harnesses {
            let probed =
                runtime.block_on(harness::probe(*kind, &harness.program, harness::PROBE_WAIT));
            println!(
                "Harness: {} {} at {}",
                kind.label(),
                probed.report.version,
                harness.program.display()
            );
            print_notes(&probed.report);
        }
    }
    Ok(())
}

/// `version`: this program's version, target and SHA-256 (`update::version_line`). It reads no
/// config, so it runs on a computer that hasn't joined, and on a new file before it's swapped in.
fn version() -> Result<(), String> {
    let exe = own_path()?;
    let build =
        update::this_build(&exe).map_err(|err| format!("reading {}: {err}", exe.display()))?;
    println!("{}", update::version_line(&build));
    Ok(())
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
    stop_running(&shared);
    let jobs = Arc::clone(&shared.jobs);
    let _ = tokio::task::spawn_blocking(move || jobs.stop_all()).await;
    while answering.join_next().await.is_some() {}
    servers.stop_all().await;
    after
}

/// Stops what runs for the server's chats here, short of background commands: the program is
/// stopping. Harnesses, kernels and terminals are ended outright too: an exit would end them
/// anyway, but a restart (`exec`) keeps the process and its children, and the new program
/// wouldn't know them.
fn stop_running(shared: &Shared) {
    shared.shells.cancel_all();
    shared.mcp_calls.cancel_all();
    shared.harness_runs.cancel_all();
    shared.sessions.end_all();
    shared.terminals.end_all();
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
/// calls, harnesses, kernels and terminals running (`stop_running`), and closes the link once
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
    stop_running(shared);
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

    /// MCP servers for a config that has none: applying it starts and stops nothing, so it needs
    /// no runtime.
    fn no_mcp() -> Arc<Servers> {
        Servers::new(mcp::PROBE_WAIT, mcp_servers::RESTART_EVERY)
    }

    #[test]
    fn mcp_add_takes_env_and_a_folder_before_the_command_and_its_arguments_after() {
        let parsed = parse_mcp_add(&[
            "github",
            "--env",
            "TOKEN=a=b",
            "--cwd",
            "~/w",
            "--env",
            "EMPTY=",
            "--",
            "npx",
            "-y",
            "--env",
            "pkg",
        ]);
        assert_eq!(
            parsed,
            Ok(McpAddArgs {
                name: "github",
                env: vec![("TOKEN", "a=b"), ("EMPTY", "")],
                cwd: Some("~/w"),
                command: "npx",
                args: vec!["-y", "--env", "pkg"],
            })
        );
        for bad in [
            &["github", "npx"][..],
            &["github", "--"],
            &["--", "npx"],
            &["github", "--cwd", "a", "--cwd", "b", "--", "npx"],
            &["github", "--env", "--", "npx"],
            &["github", "--port", "1", "--", "npx"],
        ] {
            assert_eq!(parse_mcp_add(bad), Err(USAGE.to_owned()), "{bad:?}");
        }
        // A value with no name is refused without repeating it: it may be a secret.
        for bad in ["SECRET", "=SECRET"] {
            let err = parse_mcp_add(&["github", "--env", bad, "--", "npx"]).unwrap_err();
            assert!(
                err.contains("KEY=VALUE") && !err.contains("SECRET"),
                "{err}"
            );
        }
    }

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
            shell: false,
            lock: None,
            mcp: BTreeMap::from([(
                "github".to_owned(),
                McpConfig {
                    command: PathBuf::from("/usr/bin/npx"),
                    args: vec!["-y".to_owned(), "github-mcp".to_owned()],
                    env: BTreeMap::from([("GITHUB_TOKEN".to_owned(), "t".to_owned())]),
                    cwd: None,
                },
            )]),
            harnesses: BTreeMap::new(),
        };
        save(&path, &config).unwrap();
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("\"shell\": false")
        );
        let back = load(&path).unwrap();
        assert!(back.mcp == config.mcp);
        let models = back.models.unwrap();
        assert!(!back.shell);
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
        // ... and before there was a shell switch, as the shell on; before MCP and harnesses, as
        // running and offering none.
        let old = load(&path).unwrap();
        assert!(old.models.is_none() && old.shell && old.mcp.is_empty());
        assert!(old.harnesses.is_empty());
        // On, the switch isn't written, nor are no MCP servers or harnesses, so the file reads
        // the same in an older program.
        save(&path, &old).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(
            !saved.contains("shell") && !saved.contains("mcp") && !saved.contains("harnesses"),
            "{saved}"
        );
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

    /// Folders `a`, `b` and `with space` in a temporary directory, resolved.
    fn folders() -> (tempfile::TempDir, [PathBuf; 3]) {
        let dir = tempfile::tempdir().unwrap();
        let made = ["a", "b", "with space"].map(|name| {
            std::fs::create_dir(dir.path().join(name)).unwrap();
            dunce::canonicalize(dir.path().join(name)).unwrap()
        });
        (dir, made)
    }

    fn text(path: &Path) -> &str {
        path.to_str().unwrap()
    }

    #[test]
    fn join_takes_a_name_and_any_number_of_shares() {
        let parsed = parse_join(&[
            "https://d.example",
            "c0de",
            "--share",
            "/a",
            "--name",
            "Laptop",
            "--share",
            "/b",
        ])
        .unwrap();
        assert_eq!(
            parsed,
            JoinArgs {
                server: "https://d.example",
                code: "c0de",
                name: Some("Laptop"),
                shares: vec!["/a", "/b"],
                lock: true,
            }
        );
        assert!(!parse_join(&["s", "c", "--no-lock"]).unwrap().lock);
        assert_eq!(parse_join(&["s", "c"]).unwrap().shares, Vec::<&str>::new());
        for bad in [
            &["s"][..],
            &["s", "c", "--share"],
            &["s", "c", "--name", "a", "--name", "b"],
            &["s", "c", "extra"],
            &["s", "c", "--nope", "x"],
        ] {
            assert!(parse_join(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn join_shares_what_it_is_given_else_the_home_folder() {
        let (_dir, [a, b, _]) = folders();
        // Each given folder, once, as resolved; neither a terminal nor anything to ask.
        let given = format!("{}/../b", text(&a));
        assert_eq!(
            join_shares(&[text(&a), &given, text(&b)], false),
            Ok(vec![a.clone(), b.clone()])
        );
        // One that doesn't resolve refuses them all, before any code is used.
        let missing = format!("{}/nope", text(&a));
        assert!(join_shares(&[text(&a), &missing], false).is_err());
        // Without a terminal or --share: the home folder, as before.
        assert_eq!(join_shares(&[], false), Ok(vec![resolved_home().unwrap()]));
    }

    #[test]
    fn the_list_says_what_each_choice_reaches() {
        let root = std::env::home_dir()
            .unwrap()
            .ancestors()
            .last()
            .unwrap()
            .to_path_buf();
        let home = resolved_home().unwrap();
        let elsewhere = PathBuf::from(if cfg!(windows) { r"Q:\" } else { "/elsewhere" });
        let listed = choices(home.clone(), vec![root.clone(), elsewhere.clone()]);
        assert_eq!(
            listed,
            [
                Choice {
                    path: home,
                    reaches: HOME_REACHES
                },
                Choice {
                    path: root,
                    reaches: DRIVE_WITH_HOME_REACHES
                },
                Choice {
                    path: elsewhere,
                    reaches: DRIVE_REACHES
                },
            ]
        );
        // The drives offered, each a root: C:\ on Windows (where a network drive isn't one),
        // `/` elsewhere.
        let drives = local_drives();
        let first = if cfg!(windows) { r"C:\" } else { "/" };
        assert!(drives.contains(&PathBuf::from(first)), "{drives:?}");
        assert!(drives.iter().all(|drive| drive.parent().is_none()));
    }

    #[test]
    fn an_answer_is_numbers_and_folders_or_enter_for_the_default() {
        let (_dir, [a, b, spaced]) = folders();
        let choices = [
            Choice {
                path: a.clone(),
                reaches: HOME_REACHES,
            },
            Choice {
                path: b.clone(),
                reaches: DRIVE_REACHES,
            },
        ];
        let answer = |text: &str| parse_answer(text, &choices, std::slice::from_ref(&a));
        assert_eq!(answer("2"), Ok(vec![b.clone()]));
        assert_eq!(answer(" 2  1\n"), Ok(vec![b.clone(), a.clone()]));
        // A typed folder, a quoted one with a space, and the same folder twice.
        let typed = format!("1 \"{}\" {} 1", text(&spaced), text(&b));
        assert_eq!(
            answer(&typed),
            Ok(vec![a.clone(), spaced.clone(), b.clone()])
        );
        // Enter alone: the default.
        assert_eq!(answer("\n"), Ok(vec![a.clone()]));
        for (bad, says) in [
            ("0", "isn't on the list"),
            ("3", "isn't on the list, which goes 1 to 2"),
            ("1 nope", "not an absolute path"),
            ("\"unclosed", "quote isn't closed"),
        ] {
            let err = answer(bad).unwrap_err();
            assert!(err.contains(says), "{bad}: {err}");
        }
        let missing = format!("{}/nope", text(&a));
        assert!(answer(&missing).unwrap_err().contains("does not exist"));
    }

    #[test]
    fn unsharing_is_all_or_none() {
        let (dir, [a, b, spaced]) = folders();
        let roots = vec![a.clone(), b.clone(), spaced.clone()];
        assert_eq!(
            remove_shares(&roots, &[text(&a), text(&spaced)]),
            Ok(vec![b.clone()])
        );
        // A folder removed since it was shared is matched as typed.
        std::fs::remove_dir(&b).unwrap();
        assert_eq!(
            remove_shares(&roots, &[text(&b)]),
            Ok(vec![a.clone(), spaced.clone()])
        );
        // One that isn't shared, or the same one twice, changes nothing.
        let other = dir.path().to_str().unwrap();
        for given in [[text(&a), other], [text(&a), text(&a)]] {
            let err = remove_shares(&roots, &given).unwrap_err();
            assert!(err.contains("nothing was unshared"), "{err}");
        }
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
                policy_asks_apart: false,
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
                    policy_asks_apart: false,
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

    #[test]
    fn hours_are_a_whole_number_from_1_to_72() {
        assert_eq!(parse_hours("1"), Ok(1));
        assert_eq!(parse_hours("72"), Ok(72));
        for bad in ["0", "73", "-1", "12h", "", " 12"] {
            assert!(parse_hours(bad).is_err(), "{bad:?}");
        }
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

    /// An isolated machine's config is root's and the program's user may only read it; a
    /// command run as root replaces it keeping that (its owner too, which needs root to test:
    /// the walkthrough's container run checks it).
    #[cfg(unix)]
    #[test]
    fn a_config_that_is_replaced_keeps_its_mode() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("machine.json");
        let mut config = Config {
            server: "http://127.0.0.1:7777".to_owned(),
            machine_id: 3,
            token: "ab".repeat(32),
            roots: vec![],
            models: None,
            shell: true,
            lock: None,
            mcp: BTreeMap::new(),
            harnesses: BTreeMap::new(),
        };
        save(&path, &config).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        config.shell = false;
        save(&path, &config).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o640);
        assert!(!load(&path).unwrap().shell);
    }

    #[test]
    fn backoff_jitter_stays_between_half_and_all_of_the_wait() {
        for _ in 0..100 {
            let wait = jittered(Duration::from_secs(8));
            assert!(wait >= Duration::from_secs(4) && wait <= Duration::from_secs(8));
        }
    }
}
