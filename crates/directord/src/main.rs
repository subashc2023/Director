//! directord: the always-on Director daemon. It owns all state; every client (web UI, desktop
//! app, and later the TUI and chat channels) talks to it over HTTP.

mod agent_types;
mod agents;
mod anthropic;
mod auth;
mod budget;
mod chat;
mod chat_completions;
mod chat_store;
mod compaction;
mod context;
mod db;
mod director;
mod families;
mod harness;
mod http;
mod inference;
mod jobs;
mod keys;
mod ledger;
mod load;
mod machines;
mod money;
mod notes;
mod openai;
mod openrouter;
mod orgs;
mod passkeys;
mod pins;
mod pricing;
mod providers;
mod public_limit;
mod relay;
mod secret;
mod sentinel;
mod sentinel_eval;
mod sessions;
mod sse;
mod teams;
mod tiers;
mod timers;
mod tools;
mod visibility;
mod wiki;

use std::collections::HashMap;
use std::env::{self, VarError};
use std::error::Error;
use std::io::IsTerminal;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use reqwest::Url;
use tracing_subscriber::EnvFilter;

type BoxError = Box<dyn Error + Send + Sync>;

/// Read from the working directory only; parent directories are not searched.
const DOTENV_PATH: &str = ".env";
const DEFAULT_ADDR: &str = "127.0.0.1:7777";
const DEFAULT_DATA_DIR: &str = "data";
/// Where `pnpm --filter @director/web build` writes the UI, relative to the repo root.
const DEFAULT_WEB_DIR: &str = "apps/web/build/client";
/// The model new OpenRouter chats start with unless `DIRECTOR_MODEL` names another.
const DEFAULT_MODEL: &str = "anthropic/claude-haiku-5.5";

/// The daemon takes no arguments. Its commands, run by hand: `sentinel-eval`, a paid
/// measurement (`sentinel_eval`), and `passkeys-off <email>`, the way back in for an account
/// that lost its passkeys (`passkeys::turn_off`).
#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let result = match args.split_first() {
        None => run().await,
        Some((command, rest)) if command == "sentinel-eval" => {
            match load_dotenv(Path::new(DOTENV_PATH)) {
                Ok(()) => sentinel_eval::run(rest).await,
                Err(err) => Err(err),
            }
        }
        Some((command, [email])) if command == "passkeys-off" => passkeys_off(email).await,
        Some(_) => Err(
            "takes no arguments, `sentinel-eval <cases.jsonl> [<results.jsonl>]`, or \
                        `passkeys-off <email>`"
                .into(),
        ),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("directord: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), BoxError> {
    // First, so that every setting below can come from `.env`.
    load_dotenv(Path::new(DOTENV_PATH))?;
    let filter = EnvFilter::try_new(env_or("RUST_LOG", "info")?)?;
    // Colors on a terminal only: journald and log files get plain text, which grep can match.
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(std::io::stdout().is_terminal())
        .init();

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

    // Empty is unset, as in a `.env` that lists the variable without a value.
    let public_url = match env_or("DIRECTOR_PUBLIC_URL", "")?.as_str() {
        "" => None,
        raw => Some(Arc::new(
            http::PublicUrl::parse(raw).map_err(|why| format!("DIRECTOR_PUBLIC_URL {why}"))?,
        )),
    };
    match &public_url {
        Some(url) => tracing::info!(
            public_url = url.origin(),
            "reached through a proxy: login cookies are Secure, and this computer serves no folders"
        ),
        None => tracing::info!("no public URL: reached on loopback only"),
    }

    let data_dir =
        PathBuf::from(env::var_os("DIRECTOR_DATA_DIR").unwrap_or(DEFAULT_DATA_DIR.into()));
    std::fs::create_dir_all(&data_dir)
        .map_err(|err| format!("creating data dir {}: {err}", data_dir.display()))?;
    // As the OS resolves it, the form the chats' folders are compared in.
    let data_dir: Arc<Path> = dunce::canonicalize(&data_dir)
        .map_err(|err| format!("resolving data dir {}: {err}", data_dir.display()))?
        .into();
    let db_path = data_dir.join("director.db");
    let db =
        db::Db::open(&db_path).map_err(|err| format!("opening {}: {err}", db_path.display()))?;
    // Before anything is served, so a chat the last run died in says so without a message sent.
    let (repaired, lost) = db
        .call(|conn| {
            let tx = conn.transaction()?;
            let repaired = agents::repair_interrupted(&tx)?;
            let lost = jobs::repair_interrupted(&tx)?;
            tx.commit()?;
            Ok((repaired, lost))
        })
        .await
        .map_err(|err| format!("repairing the chat turns the last run left unfinished: {err}"))?;
    if repaired > 0 {
        tracing::warn!(
            sessions = repaired,
            "repaired the chat turns the last run left unfinished"
        );
    }
    if lost > 0 {
        tracing::warn!(
            jobs = lost,
            "this computer's background commands died with the last run"
        );
    }

    let master_key_path = data_dir.join("secret.key");
    let master = keys::MasterKey::load_or_create(&master_key_path)?;
    let keys = Arc::new(
        keys::Keys::load(db.clone(), master, keys::Keys::read_environment()?)
            .await
            .map_err(|err| format!("reading the saved API keys: {err}"))?,
    );
    for provider in providers::all() {
        for key in provider.keys {
            // Names, never the keys. Keys saved in the app are each team's own.
            tracing::info!(
                key = key.name,
                in_environment = keys.in_environment(key.name),
                "deployment API key"
            );
        }
    }

    let mut bases = HashMap::new();
    for provider in providers::all() {
        bases.insert(provider.id, base_url(provider, |var| env_or(var, ""))?);
    }
    let openrouter = Arc::new(openrouter::OpenRouter::new(
        bases[providers::DEFAULT_PROVIDER]
            .clone()
            .expect("OpenRouter's API root is fixed"),
        Arc::clone(&keys),
    )?);
    let model = env_or("DIRECTOR_MODEL", DEFAULT_MODEL)?;
    tracing::info!(%model, "the model new OpenRouter chats start with");
    // A server with a public URL never offers its own disk to anyone.
    let this_computer = public_url.is_none().then(|| Arc::clone(&data_dir));
    // A release keeps its `director-machine` builds in `downloads/`, beside this program
    // (`scripts/release-linux.sh`); a dev build has none.
    let exe = env::current_exe().map_err(|err| format!("finding this program's path: {err}"))?;
    let downloads = exe
        .parent()
        .expect("a program's path has a folder")
        .join("downloads");
    let machines =
        Arc::new(machines::Machines::new(db.clone(), this_computer).with_downloads(&downloads));
    let offered: Vec<_> = machines
        .downloads()
        .into_iter()
        .map(machines::DownloadTarget::file)
        .collect();
    tracing::info!(folder = %downloads.display(), ?offered, "director-machine builds to download");
    let inference = Arc::new(inference::Inference::new(
        Arc::clone(&keys),
        pricing::PriceBook::new(Arc::clone(&openrouter)),
        model,
        Arc::clone(&machines),
        |provider| bases[provider.id].clone(),
    ));
    let max_turns = max_turns(&env_or("DIRECTOR_MAX_TURNS", "")?)?;
    tracing::info!(max_turns, "chat turns that run at once, across all teams");
    let chat = Arc::new(chat::Chat::new(
        db.clone(),
        Arc::clone(&inference),
        Arc::clone(&openrouter),
        Arc::clone(&machines),
        max_turns,
    ));

    let web_dir = web_dir()?;
    let sign_up = auth::SignUpRule::parse(&env_or("DIRECTOR_SIGNUP", "closed")?)
        .map_err(|why| format!("DIRECTOR_SIGNUP {why}"))?;
    tracing::info!(?sign_up, "sign-up without an invite");
    let accounts = auth::Config {
        secure_cookies: public_url.is_some(),
        sign_up,
    };
    let requests = Arc::new(load::Requests::default());
    let load = load::Sources {
        db: db.clone(),
        chat: Arc::clone(&chat),
        machines: Arc::clone(&machines),
        requests: Arc::clone(&requests),
    };
    let app = http::router(
        http::AppState {
            auth: Arc::new(auth::Auth::new(
                db.clone(),
                Arc::clone(&keys),
                accounts,
                passkeys::Passkeys::new(public_url.as_ref().map(|url| url.origin())),
            )),
            orgs: Arc::new(orgs::Orgs::new(db.clone(), keys)),
            db,
            openrouter,
            chat: Arc::clone(&chat),
            inference,
            machines: Arc::clone(&machines),
            public_url,
            requests,
        },
        web_dir.as_deref(),
    )
    .map_err(|err| format!("reading the web UI's index.html: {err}"))?;

    let signal =
        shutdown_signal().map_err(|err| format!("listening for the signals to stop: {err}"))?;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|err| format!("binding {addr}: {err}"))?;
    tracing::info!(%addr, db = %db_path.display(), "directord listening");
    chat.wake_agents()
        .await
        .map_err(|err| format!("waking the agents with messages waiting: {err}"))?;
    tokio::spawn(Arc::clone(&chat).run_timers());
    tokio::spawn(Arc::clone(&chat).run_woken());
    tokio::spawn(Arc::clone(&machines).follow_jobs_here());
    tokio::spawn(load::every_minute(load));
    serve(listener, app, chat, machines, signal).await?;
    tracing::info!("directord stopped");
    Ok(())
}

/// Serves `app` on `listener` until `signal`, then shuts down: stops the chat's turns and ends
/// its event streams (`Chat::shutdown`), closes machines' links, stops this computer's
/// background commands, and only then waits for the connections, which have all ended or are
/// about to. Until the chat is shut down, requests are
/// still served, and new turns are refused.
async fn serve(
    listener: tokio::net::TcpListener,
    app: axum::Router,
    chat: Arc<chat::Chat>,
    machines: Arc<machines::Machines>,
    signal: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            signal.await;
            tracing::info!("shutting down");
            chat.shutdown().await;
            // Machines' links stay open until closed; close them, and fail the calls waiting.
            machines.close();
            machines.stop_jobs_here().await;
        })
        .await
}

/// Resolves on Ctrl+C, or on SIGTERM on Unix (what systemd and Docker send to stop a service).
/// It listens from the moment it's called, so a failure to listen is a startup error.
#[cfg(unix)]
fn shutdown_signal() -> std::io::Result<impl Future<Output = ()>> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    Ok(async move {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
    })
}

/// Resolves on Ctrl+C. It listens from the moment it's called, so a failure to listen is a
/// startup error.
#[cfg(windows)]
fn shutdown_signal() -> std::io::Result<impl Future<Output = ()>> {
    let mut ctrl_c = tokio::signal::windows::ctrl_c()?;
    Ok(async move {
        ctrl_c.recv().await;
    })
}

/// Loads `path` into the environment without overriding variables that are already set, so a
/// real environment variable always beats the file. A missing file is fine. A malformed one is an
/// error that says where, never what: dotenvy's own message quotes the offending line, which may
/// hold a key.
fn load_dotenv(path: &Path) -> Result<(), BoxError> {
    match dotenvy::from_path(path) {
        Ok(()) => Ok(()),
        Err(err) if err.not_found() => Ok(()),
        Err(dotenvy::Error::LineParse(_, at)) => Err(format!(
            "{} is malformed: a line can't be parsed (at character {at} of it); fix or remove it",
            path.display()
        )
        .into()),
        Err(err) => Err(format!("reading {}: {err}", path.display()).into()),
    }
}

/// `passkeys-off <email>`, run on the server with the daemon's settings: the account signs in
/// with its password alone from now on (`passkeys::turn_off`). The daemon may be running.
async fn passkeys_off(email: &str) -> Result<(), BoxError> {
    load_dotenv(Path::new(DOTENV_PATH))?;
    // Where `run` keeps it. Opening a path with no database would make an empty one.
    let data_dir =
        PathBuf::from(env::var_os("DIRECTOR_DATA_DIR").unwrap_or(DEFAULT_DATA_DIR.into()));
    let db_path = data_dir.join("director.db");
    if !db_path.is_file() {
        return Err(format!(
            "{} doesn't exist; set DIRECTOR_DATA_DIR to the daemon's data directory",
            db_path.display()
        )
        .into());
    }
    let db =
        db::Db::open(&db_path).map_err(|err| format!("opening {}: {err}", db_path.display()))?;
    let lookup = email.to_owned();
    let removed = db
        .call(move |conn| passkeys::turn_off(conn, &lookup))
        .await?;
    let email = email.trim();
    let Some((passkeys, logins)) = removed else {
        return Err(format!("no account has the email {email}").into());
    };
    println!(
        "Removed {passkeys} passkey(s) and {logins} sign-in(s) of {email}: it signs in with its \
         password alone now. Add a passkey again in Settings → Account."
    );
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

/// `provider`'s API root: a fixed one, or what its variable sets (`providers::Base`), as `read`
/// gives it, empty when unset. `None`: the variable is unset or empty, so the provider is off. It
/// must be http(s).
fn base_url(
    provider: &providers::ProviderDef,
    read: impl FnOnce(&str) -> Result<String, BoxError>,
) -> Result<Option<Url>, BoxError> {
    let (raw, source) = match provider.base {
        // Its calls go to each session's machine; a harness's turns run on the chat's.
        providers::Base::Machine | providers::Base::Harness(_) => return Ok(None),
        providers::Base::Fixed(url) => (url.to_owned(), provider.id),
        providers::Base::Variable(var) => {
            let raw = read(var)?;
            // Whether it is set, never the value: a URL can carry credentials.
            tracing::info!(
                provider = provider.id,
                var,
                on = !raw.is_empty(),
                "model server"
            );
            if raw.is_empty() {
                return Ok(None);
            }
            (raw, var)
        }
    };
    match Url::parse(&raw) {
        Ok(url) if matches!(url.scheme(), "http" | "https") => Ok(Some(url)),
        Ok(_) => Err(format!("{source} is not an http(s) URL").into()),
        Err(err) => Err(format!("{source} is not a URL: {err}").into()),
    }
}

/// `DIRECTOR_MAX_TURNS`, as set: chat turns that run at once across all teams, 1 to
/// `MAX_TURNS_LIMIT`. Empty is unset: `chat::DEFAULT_MAX_TURNS`.
fn max_turns(raw: &str) -> Result<usize, BoxError> {
    if raw.is_empty() {
        return Ok(chat::DEFAULT_MAX_TURNS);
    }
    match raw.parse::<usize>() {
        Ok(turns) if (1..=MAX_TURNS_LIMIT).contains(&turns) => Ok(turns),
        _ => Err(format!(
            "DIRECTOR_MAX_TURNS must be a whole number from 1 to {MAX_TURNS_LIMIT}, not {raw:?}"
        )
        .into()),
    }
}

/// The most `DIRECTOR_MAX_TURNS` may be: far past what one process should run, and far under
/// what a semaphore can count.
const MAX_TURNS_LIMIT: usize = 1_000;

/// The value of `name`, or `default` when it's unset. Set but not UTF-8 is an error.
fn env_or(name: &str, default: &str) -> Result<String, BoxError> {
    match env::var(name) {
        Ok(value) => Ok(value),
        Err(VarError::NotPresent) => Ok(default.to_owned()),
        Err(err) => Err(format!("{name}: {err}").into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tests share the process environment, so each uses a variable name no other does.
    #[test]
    fn dotenv_fills_unset_variables_and_never_overrides_set_ones() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(".env");
        // PATH is set in every environment the tests run in.
        let before = env::var("PATH").unwrap();
        std::fs::write(
            &file,
            "PATH=from-the-file\nDIRECTORD_TEST_DOTENV_NEW=\"quoted value\"\n",
        )
        .unwrap();
        load_dotenv(&file).unwrap();
        assert_eq!(env::var("PATH").unwrap(), before);
        assert_eq!(
            env::var("DIRECTORD_TEST_DOTENV_NEW").unwrap(),
            "quoted value"
        );
    }

    #[test]
    fn a_model_server_variable_unset_or_empty_turns_its_provider_off() {
        let ollama = providers::find("ollama").unwrap();
        let set = |value: &str| {
            let value = value.to_owned();
            move |_: &str| -> Result<String, BoxError> { Ok(value) }
        };
        assert_eq!(base_url(ollama, set("")).unwrap(), None);
        let url = base_url(ollama, set("http://models.example:8080/v1")).unwrap();
        assert_eq!(url.unwrap().as_str(), "http://models.example:8080/v1");
        let refused = base_url(ollama, set("ftp://models.example/v1")).unwrap_err();
        assert_eq!(
            refused.to_string(),
            "DIRECTOR_OLLAMA_URL is not an http(s) URL"
        );
        // A fixed root never reads a variable.
        let openai = providers::find("openai").unwrap();
        let fixed = base_url(openai, |_| panic!("read")).unwrap().unwrap();
        assert_eq!(fixed.as_str(), "https://api.openai.com/v1");
    }

    #[test]
    fn max_turns_is_a_whole_number_from_1_to_the_limit_and_unset_when_empty() {
        assert_eq!(max_turns("").unwrap(), chat::DEFAULT_MAX_TURNS);
        assert_eq!(max_turns("1").unwrap(), 1);
        assert_eq!(max_turns("1000").unwrap(), MAX_TURNS_LIMIT);
        for bad in ["0", "1001", "-1", "4.5", "many", " 4"] {
            assert!(max_turns(bad).is_err(), "{bad:?}");
        }
    }

    /// A stop while a turn's model call is held and a browser follows both the chat list and that
    /// chat: the server returns well inside the turns' grace, the turn is stored as stopped by
    /// the shutdown, and both streams end, the chat's after its final `state`.
    #[tokio::test]
    async fn stopping_stops_the_turns_ends_the_streams_and_returns() {
        use std::time::Duration;

        use crate::chat_completions::fake::{FakeEndpoint, Reply};
        use serde_json::{Value, json};
        use tokio::sync::Notify;

        // The price list, which a chat's allowance needs before its first call, then a model call
        // that arrives and is never answered.
        let arrived = Arc::new(Notify::new());
        let arriving = Arc::clone(&arrived);
        let prices = json!({ "data": [{
            "id": "vendor/model",
            "name": "Vendor Model",
            "context_length": 200000,
            "architecture": { "input_modalities": ["text"], "output_modalities": ["text"] },
            "pricing": { "prompt": "0.000001", "completion": "0.000005" },
            "supported_parameters": ["tools"],
        }] });
        let fake = FakeEndpoint::start(vec![
            Reply::json(200, prices),
            Reply::json(200, json!({}))
                .on_request(move || arriving.notify_one())
                .wait_for(Arc::new(Notify::new())),
        ])
        .await;
        let db = db::Db::open_in_memory().unwrap();
        let keys = Arc::new(keys::Keys::for_test(
            db.clone(),
            &[(openrouter::INFERENCE_KEY_VAR, "sk-test")],
        ));
        // OpenRouter's account calls go to an address nothing listens on; its prices, to the fake.
        let openrouter = Arc::new(
            openrouter::OpenRouter::new(
                "http://127.0.0.1:9/api/v1".parse().unwrap(),
                Arc::clone(&keys),
            )
            .unwrap(),
        );
        let price_list = openrouter::OpenRouter::new(fake.base.clone(), Arc::clone(&keys)).unwrap();
        let machines = Arc::new(machines::Machines::new(db.clone(), None));
        let inference = Arc::new(inference::Inference::new(
            Arc::clone(&keys),
            pricing::PriceBook::new(Arc::new(price_list)),
            "vendor/model".to_owned(),
            Arc::clone(&machines),
            |_| Some(fake.base.clone()),
        ));
        let chat = Arc::new(chat::Chat::new(
            db.clone(),
            Arc::clone(&inference),
            Arc::clone(&openrouter),
            Arc::clone(&machines),
            chat::DEFAULT_MAX_TURNS,
        ));
        let accounts = auth::Config {
            secure_cookies: false,
            sign_up: auth::SignUpRule::Closed,
        };
        let state = http::AppState {
            auth: Arc::new(auth::Auth::new(
                db.clone(),
                Arc::clone(&keys),
                accounts,
                passkeys::Passkeys::new(None),
            )),
            orgs: Arc::new(orgs::Orgs::new(db.clone(), keys)),
            db,
            openrouter,
            chat: Arc::clone(&chat),
            inference,
            machines: Arc::clone(&machines),
            public_url: None,
            requests: Arc::default(),
        };
        let app = http::router(state, None).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (stop, stopping) = tokio::sync::oneshot::channel::<()>();
        let signal = async move { stopping.await.expect("the test sends the signal") };
        let watched = Arc::clone(&chat);
        let server = tokio::spawn(serve(listener, app, chat, machines, signal));

        let client = reqwest::Client::new();
        let post = |path: &str, body: Value| {
            client
                .post(format!("{base}{path}"))
                .header("content-type", "application/json")
                .body(body.to_string())
        };
        let signed_up = post(
            "/api/auth/signup",
            json!({ "name": "Ada", "email": "ada@example.com", "password": "correct horse battery" }),
        )
        .send()
        .await
        .unwrap();
        assert_eq!(signed_up.status(), 201);
        let set_cookie = signed_up.headers()["set-cookie"].to_str().unwrap();
        let cookie = set_cookie.split(';').next().unwrap().to_owned();
        let new_session = json!({ "text": "go" });
        let created = post("/api/sessions", new_session)
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(created.status(), 202);
        let created: Value = serde_json::from_str(&created.text().await.unwrap()).unwrap();
        let session = created["session"]["id"].as_i64().unwrap();
        tokio::time::timeout(Duration::from_secs(10), arrived.notified())
            .await
            .expect("the turn's model call arrives within 10 s");

        // Each stream is read to its end in the background.
        let follow = |path: String| {
            let request = client
                .get(format!("{base}{path}"))
                .header("cookie", &cookie);
            tokio::spawn(async move {
                let response = request.send().await.unwrap();
                assert_eq!(response.status(), 200, "{path}");
                response.text().await.unwrap()
            })
        };
        let list = follow("/api/sessions/events".to_owned());
        let one = follow(format!("/api/sessions/{session}/events"));
        // Both streams have sent their first event: the list shows the turn running.
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(watched.streams_open(), 2);
        assert_eq!(watched.turns_now(), (1, 0));

        stop.send(()).unwrap();
        tokio::time::timeout(chat::SHUTDOWN_GRACE + Duration::from_secs(2), server)
            .await
            .expect("the server returns within the turns' grace and 2 s more")
            .unwrap()
            .unwrap();
        let limit = Duration::from_secs(2);
        let list = tokio::time::timeout(limit, list).await.unwrap().unwrap();
        assert!(list.contains("event: sessions"), "{list}");
        let one = tokio::time::timeout(limit, one).await.unwrap().unwrap();
        assert_eq!(watched.streams_open(), 0);
        let last: Value = one
            .lines()
            .rev()
            .find_map(|line| line.strip_prefix("data: "))
            .map(|data| serde_json::from_str(data).unwrap())
            .unwrap_or_else(|| panic!("no state event: {one}"));
        assert_eq!(last["session"]["running"], false, "{one}");
        let notice = last["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["kind"] == "notice")
            .unwrap_or_else(|| panic!("no notice in the final state: {one}"));
        assert!(
            notice["text"]
                .as_str()
                .unwrap()
                .starts_with("Stopped as the server shut down"),
            "{notice}"
        );
    }

    #[test]
    fn a_missing_dotenv_is_fine() {
        let dir = tempfile::tempdir().unwrap();
        load_dotenv(&dir.path().join(".env")).unwrap();
    }

    #[test]
    fn a_malformed_dotenv_is_an_error_that_does_not_quote_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(".env");
        std::fs::write(&file, "BAD KEY=sk-or-v1-leaked-value\n").unwrap();
        let err = load_dotenv(&file).unwrap_err().to_string();
        assert!(err.contains("malformed"), "{err}");
        assert!(
            !err.contains("leaked-value") && !err.contains("BAD KEY"),
            "{err}"
        );
    }
}
