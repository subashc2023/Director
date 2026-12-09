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
//!     director-machine free [--always | [--on-power] [--idle <minutes>] [--gpu-below <percent>] [--model-idle]]
//!     director-machine mcp add <name> [--env KEY=VALUE]... [--cwd <folder>] -- <command> [<arg>...]
//!     director-machine mcp remove <name>
//!     director-machine harness add claude|codex [--program <path>]
//!     director-machine harness remove claude|codex
//!     director-machine status
//!     director-machine version
//!     director-machine run
//!     director-machine install [--own-user]
//!     director-machine uninstall
//!
//! `install` starts `run` at login through the OS's service manager (Linux, macOS, and Windows
//! through a per-user scheduled task). With `--own-user` (Linux, with sudo) it runs as a user of
//! its own instead, at boot, granted only the shares (`own_user`). `run` exits 0 once the server
//! says the machine was removed, so the service isn't started again.
//! Asked from the Machines page, `run` replaces itself with the server's build and restarts in
//! place (`update`); `version` says which build it is.
//! `free` sets when this machine is free to take queued work (`free`), which `run` tells its
//! server.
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
mod free;
mod hardware;
mod link;
mod own_user;
mod service;
mod setup;
mod share;
mod status;
#[cfg(test)]
mod support;

use crate::account::{join, lock_off, lock_on, parse_join};
use crate::free::{free, parse_free};
use crate::link::run;
use crate::service::{install, uninstall};
use crate::setup::{
    harness_add, harness_remove, mcp_add, mcp_remove, models, models_off, parse_mcp_add, set_shell,
};
use crate::share::{share, unshare};
use crate::status::{status, version};
use serde::Serialize;
use serde_json::Value;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;
use tokio_tungstenite::tungstenite::http::StatusCode;

/// Joining, and opening the link.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Most bytes read from one answer of the server's, or one message on the link. A write's content
/// is what a model wrote.
const MAX_BODY_BYTES: usize = 64 << 20;

const USAGE: &str = "usage:
  director-machine join <server> <code> [--name <name>] [--share <folder>]... [--no-lock]
  director-machine share [<folder>...]
  director-machine unshare <folder>...
  director-machine models <url> [--window <tokens>]
  director-machine models off
  director-machine shell on|off
  director-machine lock on [--hours <1-72>]
  director-machine lock off
  director-machine free [--always | [--on-power] [--idle <minutes>] [--gpu-below <percent>] [--model-idle]]
  director-machine mcp add <name> [--env KEY=VALUE]... [--cwd <folder>] -- <command> [<arg>...]
  director-machine mcp remove <name>
  director-machine harness add claude|codex [--program <path>]
  director-machine harness remove claude|codex
  director-machine status
  director-machine version
  director-machine run
  director-machine install [--own-user]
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
        ["free", ref rest @ ..] => parse_free(rest).and_then(free),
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
        ["install", "--own-user"] => own_user::install(),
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
