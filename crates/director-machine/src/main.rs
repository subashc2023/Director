//! director-machine: lets a Director server work in this computer's folders, and use a model
//! server it reaches. It joins the server once with a code from the web app's Machines page, then
//! keeps a link open to the server (a WebSocket) that requests come over (list a folder, check a
//! chat's folders, run a file tool) and answers each with `protocol::serve`, held to the folders
//! shared here. A model call goes to the model server it offers (`models`), its reply streamed
//! back as it arrives. It makes every connection itself, so the computer needs no open port.
//!
//!     director-machine join <server> <code> [--name <name>] [--share <folder>]...
//!     director-machine share [<folder>...]
//!     director-machine unshare <folder>...
//!     director-machine models <url> [--window <tokens>]
//!     director-machine models off
//!     director-machine shell on|off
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
//! folder is ever served. A running `run` applies a change to its shares within 2 seconds
//! (`ConfigWatch`); the server, the token and the model server need a restart.

use std::collections::HashMap;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use director_machine::folders::{self, Roots, SharedFolder};
use director_machine::models::{self, ModelServer};
use director_machine::protocol::{
    self, Answer, FromMachine, Join, Joined, Limits, ModelCall, Offered, Op, Reply, Request, Sent,
    Shared, ToMachine,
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
  director-machine join <server> <code> [--name <name>] [--share <folder>]...
  director-machine share [<folder>...]
  director-machine unshare <folder>...
  director-machine models <url> [--window <tokens>]
  director-machine models off
  director-machine shell on|off
  director-machine status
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
}

fn shell_on() -> bool {
    true
}

fn is_on(shell: &bool) -> bool {
    *shell
}

impl Config {
    /// What the owner set on this machine, for `Shared`.
    fn limits(&self) -> Limits {
        Limits { shell: self.shell }
    }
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
    };
    let mut flags = flags.iter();
    while let Some(&flag) = flags.next() {
        match (flag, flags.next()) {
            ("--name", Some(&name)) if parsed.name.is_none() => parsed.name = Some(name),
            ("--share", Some(&folder)) => parsed.shares.push(folder),
            _ => return Err(USAGE.to_owned()),
        }
    }
    Ok(parsed)
}

/// `join`: asks what to share (`join_shares`), then trades the code for this machine's token.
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
    let config = Config {
        server: origin.clone(),
        machine_id: joined.machine_id,
        token: joined.token,
        roots,
        models: None,
        shell: true,
    };
    save(&path, &config)?;
    println!(
        "Joined {origin} as machine {}, sharing {}.\nStart it with: director-machine run",
        config.machine_id,
        listed(&config.roots)
    );
    Ok(())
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
    Ok(())
}

/// `run`: keeps a link open to the server until Ctrl+C, answering each request on its own task,
/// and opens it again whenever it drops.
fn run() -> Result<(), String> {
    let path = config_path()?;
    // Before reading: a change made while it is read is seen by the first check.
    let stamp = stamp_of(&path);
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
    let shared = Arc::new(Shared::with_limits(
        data_dir,
        Roots::Under(config.roots.clone()),
        config.limits(),
    ));
    let watch = ConfigWatch::new(path, stamp, &config);
    runtime()?.block_on(serve_server(config, &link, shared, offer, watch))
}

/// A running program's view of `machine.json`. It notices a change (the file's modified time
/// or size) and serves the shares in it from the next request on (`Shared::reload`); while the
/// file doesn't parse, it serves nothing (`Shared::refuse_all`) rather than the shares the owner
/// may have meant to remove. The server, the token and the model server belong to the link, so
/// a change to them only says to restart.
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

    /// If the file changed since it was last read, applies it to `shared` and returns what is
    /// served now, for the server; `None` when nothing changed. While the file can't be used it
    /// is read again each time, since fixing its permissions changes neither its time nor its
    /// size. Reads the filesystem.
    fn check(&mut self, shared: &Shared) -> Option<Vec<SharedFolder>> {
        let stamp = stamp_of(&self.path);
        if stamp == self.stamp && self.broken.is_none() {
            return None;
        }
        self.stamp = stamp;
        match load(&self.path) {
            // Said already.
            Err(why) if self.broken.as_ref() == Some(&why) => return None,
            Ok(config) => {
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
                shared.reload(Roots::Under(config.roots.clone()), config.limits());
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
    link: &str,
    shared: Arc<Shared>,
    offer: Option<Offer>,
    mut watch: ConfigWatch,
) -> Result<(), String> {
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
                match serve_link(socket, &shared, offer.as_ref(), &mut answering, &mut watch).await
                {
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

/// Serves an open link until it drops or Ctrl+C. It says first what this machine shares and
/// offers (`Hello`). Each request is answered on its own task, and what they send is written as
/// it is ready by a writer of their own, so reading never waits on writing. A model call goes to
/// the model server offered, if there is one, until `Abort` ends it. Every `CHECK_CONFIG_EVERY`
/// it looks for a change to the config (`watch`), and tells the server what it shares after one
/// (`Changed`). On Ctrl+C it reads no more, ends the model calls, stops the shells running (they
/// finish as "stopped"), and closes the link once every answer is written.
async fn serve_link(
    socket: Socket,
    shared: &Arc<Shared>,
    offer: Option<&Offer>,
    answering: &mut JoinSet<()>,
    watch: &mut ConfigWatch,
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
    // A change made while the link was down: the hello says what is served now.
    watch.check(shared);
    let hello = FromMachine::Hello {
        models: offer.map(|offer| offer.offered),
        shares: watch.shares.clone(),
    };
    // The writer has room: nothing else is queued yet.
    let _ = out.send(Sent::Message(hello)).await;
    // The model calls running, by request id, for `Abort`.
    let mut calls: HashMap<u64, AbortHandle> = HashMap::new();
    let mut check_config = tokio::time::interval_at(
        tokio::time::Instant::now() + CHECK_CONFIG_EVERY,
        CHECK_CONFIG_EVERY,
    );
    check_config.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // `None` on Ctrl+C; otherwise why the link dropped.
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
            let next = tokio::select! {
                next = tokio::time::timeout_at(heard + SILENT_FOR, stream.next()) => next,
                _ = check_config.tick() => {
                    if let Some(shares) = watch.check(shared) {
                        // An error means the link dropped: the next one's hello says it.
                        let _ = out.send(Sent::Message(FromMachine::Changed { shares })).await;
                    }
                    continue;
                }
                _ = tokio::signal::ctrl_c() => return None,
            };
            let message = match next {
                Ok(None) | Ok(Some(Ok(Message::Close(_)))) => {
                    return Some("the server closed it".to_owned());
                }
                Ok(Some(Ok(message))) => {
                    heard = tokio::time::Instant::now();
                    message
                }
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
            shell: false,
        };
        save(&path, &config).unwrap();
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("\"shell\": false")
        );
        let back = load(&path).unwrap();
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
        // ... and before there was a shell switch, as the shell on.
        let old = load(&path).unwrap();
        assert!(old.models.is_none() && old.shell);
        // On, the switch isn't written, so the file reads the same in an older program.
        save(&path, &old).unwrap();
        assert!(!std::fs::read_to_string(&path).unwrap().contains("shell"));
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
            }
        );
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
        assert_eq!(watch.check(&shared), None);
        assert!(matches!(listed(&b), Answer::Folders(Ok(_))));

        // `unshare b`: the next request in it is refused, with no restart.
        config.roots = vec![a.clone()];
        save(&path, &config).unwrap();
        assert_eq!(watch.check(&shared), Some(vec![SharedFolder::of(&a)]));
        assert!(matches!(listed(&b), Answer::Folders(Err(why)) if why.contains("isn't shared")));
        assert!(matches!(listed(&a), Answer::Folders(Ok(_))));
        assert_eq!(watch.check(&shared), None);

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
        assert!(watch.check(&shared).is_some());
        assert!(matches!(shell(), Answer::Refused(why) if why == protocol::SHELL_OFF));
        config.shell = true;
        save(&path, &config).unwrap();
        assert!(watch.check(&shared).is_some());
        assert!(matches!(shell(), Answer::Ran(_)));

        // A hand edit that doesn't parse serves nothing, saying so without the file's path.
        std::fs::write(&path, "{").unwrap();
        assert_eq!(watch.check(&shared), Some(vec![]));
        assert!(matches!(listed(&a), Answer::Folders(Err(why)) if why == CONFIG_BROKEN));
        // Fixed, it serves again.
        save(&path, &config).unwrap();
        assert_eq!(watch.check(&shared), Some(vec![SharedFolder::of(&a)]));
        assert!(matches!(listed(&a), Answer::Folders(Ok(_))));
        // Gone, it serves nothing.
        std::fs::remove_file(&path).unwrap();
        assert_eq!(watch.check(&shared), Some(vec![]));
        assert!(matches!(listed(&a), Answer::Folders(Err(why)) if why == CONFIG_BROKEN));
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
        assert_eq!(watch.check(&shared), Some(vec![]));
        assert_eq!(watch.check(&shared), None);
        // Fixed without changing its time or size, as a permission fix would be: served again.
        std::fs::write(&path, &good).unwrap();
        set_time(&path);
        assert_eq!(watch.check(&shared), Some(vec![SharedFolder::of(&a)]));
        assert_eq!(watch.check(&shared), None);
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
