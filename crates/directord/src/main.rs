//! directord: the always-on Director daemon. It owns all state; every client (web UI, desktop
//! app, and later the TUI and chat channels) talks to it over HTTP.

mod auth;
mod chat;
mod chat_completions;
mod chat_store;
mod db;
mod http;
mod money;
mod openrouter;
mod projects;
mod secret;
mod sessions;
mod tools;

use std::env::{self, VarError};
use std::error::Error;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use reqwest::Url;
use tracing_subscriber::EnvFilter;

type BoxError = Box<dyn Error + Send + Sync>;

const DEFAULT_ADDR: &str = "127.0.0.1:7777";
const DEFAULT_DATA_DIR: &str = "data";
/// Where `pnpm --filter @director/web build` writes the UI, relative to the repo root.
const DEFAULT_WEB_DIR: &str = "apps/web/build/client";
/// The model the Director thinks with unless `DIRECTOR_MODEL` names another.
const DEFAULT_MODEL: &str = "anthropic/claude-haiku-5.5";

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("directord: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), BoxError> {
    let filter = EnvFilter::try_new(env_or("RUST_LOG", "info")?)?;
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let addr: SocketAddr = env_or("DIRECTOR_ADDR", DEFAULT_ADDR)?
        .parse()
        .map_err(|err| format!("DIRECTOR_ADDR: {err}"))?;
    if !addr.ip().is_loopback() {
        return Err(format!(
            "DIRECTOR_ADDR={addr} is not a loopback address; the daemon serves plain HTTP and \
             only loopback is supported"
        )
        .into());
    }

    let data_dir =
        PathBuf::from(env::var_os("DIRECTOR_DATA_DIR").unwrap_or(DEFAULT_DATA_DIR.into()));
    std::fs::create_dir_all(&data_dir)
        .map_err(|err| format!("creating data dir {}: {err}", data_dir.display()))?;
    let db_path = data_dir.join("director.db");
    let db =
        db::Db::open(&db_path).map_err(|err| format!("opening {}: {err}", db_path.display()))?;

    let openrouter = Arc::new(openrouter::OpenRouter::from_env()?);
    let model = env_or("DIRECTOR_MODEL", DEFAULT_MODEL)?;
    let key = secret::Secret::from_env("OPENROUTER_API_KEY")?;
    tracing::info!(%model, openrouter_key_set = key.is_some(), "the Director's model");
    let completions = chat_completions::ChatCompletions::new(
        Url::parse(openrouter::BASE_URL).expect("a constant URL"),
        key,
        model,
    );
    let chat = Arc::new(chat::Chat::new(
        db.clone(),
        Arc::new(completions),
        Arc::clone(&openrouter),
    ));

    let web_dir = web_dir()?;
    let app = http::router(
        http::AppState {
            auth: Arc::new(auth::Auth::new(db.clone())),
            db,
            openrouter,
            chat: Arc::clone(&chat),
        },
        web_dir.as_deref(),
    )
    .map_err(|err| format!("reading the web UI's index.html: {err}"))?;

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|err| format!("binding {addr}: {err}"))?;
    tracing::info!(%addr, db = %db_path.display(), "directord listening");
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            tokio::signal::ctrl_c()
                .await
                .expect("failed to listen for Ctrl+C");
        })
        .await?;
    chat.shutdown().await;
    Ok(())
}

/// The built web UI to serve: `DIRECTOR_WEB_DIR` if set (it must contain index.html), else
/// the repo's build output if present, else none (API only, e.g. while Vite serves the UI).
fn web_dir() -> Result<Option<PathBuf>, BoxError> {
    if let Some(dir) = env::var_os("DIRECTOR_WEB_DIR") {
        let dir = PathBuf::from(dir);
        if !dir.join("index.html").is_file() {
            return Err(format!("DIRECTOR_WEB_DIR={} has no index.html", dir.display()).into());
        }
        tracing::info!(web_dir = %dir.display(), "serving web UI");
        return Ok(Some(dir));
    }
    let dir = PathBuf::from(DEFAULT_WEB_DIR);
    if dir.join("index.html").is_file() {
        tracing::info!(web_dir = %dir.display(), "serving web UI");
        Ok(Some(dir))
    } else {
        tracing::info!("no web UI build at {DEFAULT_WEB_DIR}; serving the API only");
        Ok(None)
    }
}

/// The value of `name`, or `default` when it's unset. Set but not UTF-8 is an error.
fn env_or(name: &str, default: &str) -> Result<String, BoxError> {
    match env::var(name) {
        Ok(value) => Ok(value),
        Err(VarError::NotPresent) => Ok(default.to_owned()),
        Err(err) => Err(format!("{name}: {err}").into()),
    }
}
