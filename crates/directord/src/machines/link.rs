//! A machine's link: the WebSocket it opens to the daemon, what it says first, and the reports it
//! sends over it.

use axum::extract::State;
use axum::extract::ws::Message;
use axum::extract::ws::WebSocket;
use axum::extract::ws::WebSocketUpgrade;
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::http::header;
use axum::response::Response;
use director_machine::folders::SharedFolder;
use director_machine::harness;
use director_machine::harness::HarnessKind;
use director_machine::harness::HarnessReport;
use director_machine::lock::LockState;
use director_machine::mcp_servers;
use director_machine::protocol;
use director_machine::protocol::Build;
use director_machine::protocol::FromMachine;
use director_machine::protocol::Hardware;
use director_machine::protocol::McpServer;
use director_machine::protocol::Offered;
use director_machine::protocol::Sent;
use futures_util::stream::SplitSink;
use futures_util::stream::SplitStream;
use rusqlite::Connection;
use rusqlite::params;
use std::sync::Arc;
use std::time::Duration;

use super::Machines;
use super::NOW;
use crate::auth;
use crate::db::Db;
use crate::http::ApiError;
use crate::providers::NotReady;
use crate::relay::Link;
use futures_util::SinkExt;
use futures_util::StreamExt;
use rusqlite::OptionalExtension;

/// Most bytes in one message from a machine. An answer is a tool's output (cut to 20,000
/// characters), a folder listing, a chat's instruction files, or a file read whole as input,
/// which the machine keeps within `protocol::MAX_READ_TEXT_ANSWER_BYTES`.
const MAX_FROM_MACHINE: usize = 8 << 20;

/// How long a link that is ending waits for the machine to take its close.
const CLOSE_WAIT: Duration = Duration::from_secs(5);

/// Writes what `link` takes to the machine, and a ping every `ping_every`, until the link ends
/// here or a write fails. A link that ends here (the machine was removed, or the daemon is
/// stopping) is closed with a close message.
async fn write_link(
    link: &Link<'_>,
    mut sink: SplitSink<WebSocket, Message>,
    ping_every: Duration,
) {
    let start = tokio::time::Instant::now() + ping_every;
    let mut ping = tokio::time::interval_at(start, ping_every);
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let messages = tokio::select! {
            taken = link.next() => match taken {
                Some(taken) => taken
                    .iter()
                    .map(|written| {
                        let json = serde_json::to_string(written)
                            .expect("a message to a machine always serializes");
                        Message::text(json)
                    })
                    .collect(),
                None => break,
            },
            _ = ping.tick() => vec![Message::Ping(Default::default())],
        };
        for message in messages {
            if let Err(err) = sink.send(message).await {
                tracing::info!(error = %err, "writing to a machine's link failed");
                return;
            }
        }
    }
    // Waiting on a machine that doesn't read would hold up removing it.
    let _ = tokio::time::timeout(CLOSE_WAIT, sink.close()).await;
}

/// The next message from a machine's link: `None` when it closed, failed (a message over
/// `MAX_FROM_MACHINE` among the reasons), or nothing came for `silent_for`.
async fn next_message(
    stream: &mut SplitStream<WebSocket>,
    machine: i64,
    silent_for: Duration,
) -> Option<Message> {
    match tokio::time::timeout(silent_for, stream.next()).await {
        Ok(Some(Ok(Message::Close(_)))) | Ok(None) => None,
        Ok(Some(Ok(message))) => Some(message),
        Ok(Some(Err(err))) => {
            tracing::info!(machine_id = machine, error = %err, "a machine's link failed");
            None
        }
        Err(_) => {
            tracing::warn!(
                machine_id = machine,
                "nothing came over a machine's link for {} s; closing it",
                silent_for.as_secs()
            );
            None
        }
    }
}

/// What a machine's hello says (`FromMachine::Hello`).
struct Hello {
    offered: Option<Offered>,
    shares: Vec<SharedFolder>,
    lock: LockState,
    build: Option<Build>,
    hardware: Option<Hardware>,
}

/// What machine `machine` offers and shares, how its lock stands and which program it runs, from
/// the `Hello` its link must begin with; `None` when it begins with anything else, or closes
/// first.
async fn read_hello(
    stream: &mut SplitStream<WebSocket>,
    machine: i64,
    silent_for: Duration,
) -> Option<Hello> {
    let Message::Text(text) = next_message(stream, machine, silent_for).await? else {
        tracing::warn!(
            machine_id = machine,
            "a machine's link didn't begin with its hello"
        );
        return None;
    };
    match serde_json::from_str(text.as_str()) {
        Ok(FromMachine::Hello {
            models,
            shares,
            lock,
            build,
            hardware,
        }) => Some(Hello {
            offered: models,
            shares,
            lock,
            build,
            hardware,
        }),
        _ => {
            tracing::warn!(
                machine_id = machine,
                "a machine's link didn't begin with its hello"
            );
            None
        }
    }
}

/// Reads what machine `machine` writes to its link until it closes, fails, or goes silent
/// (`next_message`): what its MCP servers and harnesses offer is stored (`store_mcp`,
/// `store_harnesses`), its background commands
/// are taken (`Machines::take_jobs`), each report before the next message is read, and the rest
/// goes to the relay: answers, and model calls' responses. A message this build can't read is
/// logged and skipped, so a newer machine keeps its link.
async fn read_link(machines: &Arc<Machines>, machine: i64, mut stream: SplitStream<WebSocket>) {
    let (relay, db) = (&machines.relay, &machines.db);
    // The machine sends its first report of its jobs before it reads any request.
    let mut first_jobs = true;
    while let Some(message) = next_message(&mut stream, machine, machines.silent_for).await {
        let sent = match message {
            Message::Text(text) => match serde_json::from_str::<FromMachine>(text.as_str()) {
                Ok(FromMachine::Mcp { servers }) => {
                    store_mcp(db, machine, servers).await;
                    continue;
                }
                Ok(FromMachine::Harnesses { harnesses }) => {
                    store_harnesses(db, machine, harnesses).await;
                    continue;
                }
                // Whether it is free for tickets, by its own rules (`plans/work-queue.md`, 4).
                Ok(FromMachine::Free { free, why }) => {
                    relay.set_free(machine, free, why);
                    machines.free_changed.notify_one();
                    continue;
                }
                Ok(FromMachine::Jobs { jobs }) => {
                    let first = std::mem::replace(&mut first_jobs, false);
                    machines.take_jobs(Some(machine), jobs, first).await;
                    continue;
                }
                Ok(message) => Sent::Message(message),
                Err(err) => {
                    tracing::warn!(
                        machine_id = machine,
                        error = %err,
                        "skipped a message from a machine that this build can't read"
                    );
                    continue;
                }
            },
            Message::Binary(frame) => match protocol::read_body_frame(&frame) {
                Some((id, bytes)) => Sent::Body {
                    id,
                    bytes: bytes.to_vec(),
                },
                None => {
                    tracing::warn!(
                        machine_id = machine,
                        "skipped a binary message from a machine too short to name its call"
                    );
                    continue;
                }
            },
            // Pings are answered by the WebSocket library; either kind shows the link is alive.
            Message::Ping(_) | Message::Pong(_) | Message::Close(_) => continue,
        };
        if !relay.receive(machine, sent).await {
            tracing::info!(
                machine_id = machine,
                "a message from a machine no call waits for: answered already, or given up on"
            );
        }
    }
}

/// Keeps `servers` as what machine `machine`'s MCP servers offer, held to the limits the machine
/// applies (`mcp_servers::checked`): a machine's checks aren't trusted.
async fn store_mcp(db: &Db, machine: i64, servers: Vec<McpServer>) {
    let servers = mcp_servers::checked(servers);
    let tools: usize = servers.iter().map(|server| server.tools.len()).sum();
    let json = serde_json::to_string(&servers).expect("MCP servers always serialize");
    let stored = db
        .call(move |conn| {
            conn.execute(
                "UPDATE machines SET mcp_json = ?1 WHERE id = ?2",
                params![json, machine],
            )
        })
        .await;
    match stored {
        Ok(_) => tracing::info!(
            machine_id = machine,
            servers = servers.len(),
            tools,
            "a machine's MCP servers reported"
        ),
        Err(err) => tracing::error!(
            machine_id = machine,
            error = %err,
            "storing what a machine's MCP servers offer failed"
        ),
    }
}

/// The MCP servers machine `id` last reported, with their tools (`read_mcp`); none for a machine
/// that is gone.
pub fn mcp_servers(conn: &Connection, id: i64) -> rusqlite::Result<Vec<McpServer>> {
    let json = conn
        .prepare_cached("SELECT mcp_json FROM machines WHERE id = ?1")?
        .query_row([id], |row| row.get(0))
        .optional()?
        .flatten();
    Ok(read_mcp(id, json))
}

/// The MCP servers machine `machine` last reported, from its `mcp_json`: none before its first
/// report. What doesn't read (which only a bug here could write) is logged and taken as none.
pub(super) fn read_mcp(machine: i64, json: Option<String>) -> Vec<McpServer> {
    let Some(json) = json else {
        return Vec::new();
    };
    serde_json::from_str(&json).unwrap_or_else(|err| {
        tracing::error!(
            machine_id = machine,
            error = %err,
            "a machine's stored MCP servers can't be read"
        );
        Vec::new()
    })
}

/// Whether a chat on machine `id` may run its turns in `kind` there: its last report offers it,
/// with no problems. Whether it's online is the turn's to find out.
pub fn harness_ready(
    conn: &Connection,
    id: i64,
    kind: HarnessKind,
) -> rusqlite::Result<Result<(), NotReady>> {
    let (label, name) = (kind.label(), kind.name());
    Ok(
        match harnesses(conn, id)?
            .iter()
            .find(|report| report.kind == kind)
        {
            None => Err(NotReady::NoHarness { label, name }),
            Some(report) if !report.problems.is_empty() => Err(NotReady::HarnessProblem { label }),
            Some(_) => Ok(()),
        },
    )
}

/// The coding CLIs machine `id` last reported (`read_harnesses`); none for a machine that is
/// gone.
pub fn harnesses(conn: &Connection, id: i64) -> rusqlite::Result<Vec<HarnessReport>> {
    let json = conn
        .prepare_cached("SELECT harnesses_json FROM machines WHERE id = ?1")?
        .query_row([id], |row| row.get(0))
        .optional()?
        .flatten();
    Ok(read_harnesses(id, json))
}

/// Keeps `reports` as the coding CLIs machine `machine` offers, held to the limits the machine
/// applies (`harness::checked`): a machine's checks aren't trusted.
async fn store_harnesses(db: &Db, machine: i64, reports: Vec<HarnessReport>) {
    let reports = harness::checked(reports);
    let offered = reports.len();
    let json = serde_json::to_string(&reports).expect("harness reports always serialize");
    let stored = db
        .call(move |conn| {
            conn.execute(
                "UPDATE machines SET harnesses_json = ?1 WHERE id = ?2",
                params![json, machine],
            )
        })
        .await;
    match stored {
        Ok(_) => tracing::info!(
            machine_id = machine,
            harnesses = offered,
            "a machine's harnesses reported"
        ),
        Err(err) => tracing::error!(
            machine_id = machine,
            error = %err,
            "storing what a machine's harnesses offer failed"
        ),
    }
}

/// The coding CLIs machine `machine` last reported, from its `harnesses_json`: none before its
/// first report. What doesn't read (which only a bug here could write) is logged and taken as
/// none.
pub(super) fn read_harnesses(machine: i64, json: Option<String>) -> Vec<HarnessReport> {
    let Some(json) = json else {
        return Vec::new();
    };
    serde_json::from_str(&json).unwrap_or_else(|err| {
        tracing::error!(
            machine_id = machine,
            error = %err,
            "a machine's stored harnesses can't be read"
        );
        Vec::new()
    })
}

fn unauthorized() -> ApiError {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        "this machine's token isn't valid: it was removed, or never joined; join it again",
    )
}

/// `GET /api/machine/link`, with the machine's token (`Authorization: Bearer`), checked before the
/// upgrade: then a WebSocket the machine keeps open while it runs (`Machines::serve_link`). The
/// daemon writes requests to it and the machine writes their answers (`protocol::ToMachine`,
/// `FromMachine`). It takes no login cookie, so a web page can't open it for a signed-in user (a
/// browser can't set this header on a WebSocket). A newer link replaces the machine's older one.
/// 401 for a token that is wrong or whose machine was removed.
pub(super) async fn link(
    State(machines): State<Arc<Machines>>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let machine = machines.authenticate(&headers).await?;
    Ok(upgrade
        .max_message_size(MAX_FROM_MACHINE)
        .max_frame_size(MAX_FROM_MACHINE)
        .on_upgrade(move |socket| async move { machines.serve_link(machine, socket).await }))
}

impl Machines {
    /// Serves machine `machine`'s link until it closes, goes silent for `SILENT_FOR`, or the link
    /// ends here (the machine was removed, or the daemon is stopping). Its first message says
    /// what it offers (`Hello`); only then is it online. Requests go out as the relay hands them
    /// over, with a ping every `PING_EVERY`, and what the machine sends is read on its own task,
    /// so neither direction waits on the other. The machine is marked seen when its link closes.
    async fn serve_link(self: &Arc<Self>, machine: i64, socket: WebSocket) {
        let (sink, mut stream) = socket.split();
        let Some(hello) = read_hello(&mut stream, machine, self.silent_for).await else {
            return;
        };
        let link = self.relay.open(machine, hello.offered);
        tracing::info!(
            machine_id = machine,
            offers_models = hello.offered.is_some(),
            shares = hello.shares.len(),
            build = hello.build.as_ref().map(|build| &build.sha256[..]),
            "machine linked"
        );
        self.relay.set_shares(machine, hello.shares);
        self.relay.set_lock(machine, hello.lock);
        self.relay.set_build(machine, hello.build);
        self.relay.set_hardware(machine, hello.hardware);
        self.free_changed.notify_one();
        tokio::select! {
            () = write_link(&link, sink, self.ping_every) => {}
            () = read_link(self, machine, stream) => {}
        }
        drop(link);
        self.free_changed.notify_one();
        let seen = self
            .db
            .call(move |conn| {
                conn.execute(
                    &format!("UPDATE machines SET last_seen_at = {NOW} WHERE id = ?1"),
                    [machine],
                )
            })
            .await;
        if let Err(err) = seen {
            tracing::error!(machine_id = machine, error = %err, "marking a machine seen failed");
        }
        tracing::info!(machine_id = machine, "machine's link closed");
    }

    /// The machine whose token the request carries (`Authorization: Bearer <token>`). Marks it
    /// seen: its link is opening.
    pub(super) async fn authenticate(&self, headers: &HeaderMap) -> Result<i64, ApiError> {
        let token = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .filter(|token| auth::is_token_shaped(token));
        let Some(token) = token else {
            return Err(unauthorized());
        };
        let token_hash = auth::hash_token(token);
        let machine = self
            .db
            .call(move |conn| {
                let id: Option<i64> = conn
                    .query_row(
                        "SELECT id FROM machines WHERE token_hash = ?1",
                        [&token_hash],
                        |row| row.get(0),
                    )
                    .optional()?;
                if let Some(id) = id {
                    conn.execute(
                        &format!("UPDATE machines SET last_seen_at = {NOW} WHERE id = ?1"),
                        [id],
                    )?;
                }
                Ok(id)
            })
            .await?;
        machine.ok_or_else(unauthorized)
    }

    /// Whether the request carries a join code (`Authorization: Bearer <code>`) that's neither
    /// used nor expired. The code stays usable.
    pub(super) async fn join_code_is_live(&self, headers: &HeaderMap) -> Result<bool, ApiError> {
        let code = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .filter(|code| auth::is_token_shaped(code));
        let Some(code) = code else {
            return Ok(false);
        };
        let code_hash = auth::hash_token(code);
        let live = self
            .db
            .call(move |conn| {
                conn.query_row(
                    &format!(
                        "SELECT EXISTS (SELECT 1 FROM machine_join_codes
                                        WHERE code_hash = ?1 AND expires_at > {NOW})"
                    ),
                    [&code_hash],
                    |row| row.get(0),
                )
            })
            .await?;
        Ok(live)
    }
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::http::{Method, StatusCode};
    use base64::Engine;
    use serde_json::{Value, json};

    use director_machine::protocol::ModelCall;

    use super::*;
    use crate::auth;
    use crate::auth::UserId;
    use crate::db::Db;
    use crate::http::router;
    use crate::http::test_support::{
        EMAIL, HOST, add_passkey, json_of, send_with, sign_up_as, test_state,
    };
    use crate::machines::Machines;
    use crate::machines::list;
    use crate::machines::remove;
    use crate::machines::routes;
    use crate::relay::StreamError;
    use crate::relay::Streamed;
    use crate::sessions::tests::insert_user;
    use axum::Extension;
    use axum::Json;
    use axum::extract::Path as UrlPath;
    use axum::extract::State;
    use axum::http::header;
    use director_machine::folders::Roots;
    use director_machine::harness::HarnessReport;
    use director_machine::jobs::Job;
    use director_machine::lock::LockState;
    use director_machine::protocol;
    use director_machine::protocol::Answer;
    use director_machine::protocol::FromMachine;
    use director_machine::protocol::McpServer;
    use director_machine::protocol::Offered;
    use director_machine::protocol::Op;
    use director_machine::protocol::Shared;
    use futures_util::SinkExt;
    use futures_util::StreamExt;
    use rusqlite::params;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::mpsc;

    /// On a real socket, with a ping every 100 ms and silence ending a link after 400 ms: a link
    /// opens with what its machine offers, and carries a model call's reply, its body in binary
    /// messages. It stays open while the machine answers pings, and closes, putting its machine
    /// offline, when it goes silent or sends a message over `MAX_FROM_MACHINE`.
    #[tokio::test]
    async fn a_link_carries_model_replies_and_closes_when_silent_or_too_big() {
        use director_machine::protocol::{Request, ToMachine};
        use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest};

        let db = Db::open_in_memory().unwrap();
        let token = "ab".repeat(32);
        let token_hash = auth::hash_token(&token);
        let id = db
            .call(move |conn| {
                let user = insert_user(conn, "ann@example.com");
                conn.query_row(
                    "INSERT INTO machines (user_id, name, os, token_hash)
                     VALUES (?1, 'Laptop', 'linux', ?2) RETURNING id",
                    params![user.0, token_hash],
                    |row| row.get::<_, i64>(0),
                )
            })
            .await
            .unwrap();
        let silent_for = Duration::from_millis(400);
        let machines = Arc::new(
            Machines::new(db, None).with_link_times(Duration::from_millis(100), silent_for),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = routes().with_state(Arc::clone(&machines));
        tokio::spawn(axum::serve(listener, app).into_future());
        let token = token.as_str();
        let open_offering = |models: Option<Offered>| async move {
            let mut request = format!("ws://{addr}/machine/link")
                .into_client_request()
                .unwrap();
            let bearer = format!("Bearer {token}").parse().unwrap();
            request.headers_mut().insert(header::AUTHORIZATION, bearer);
            let mut socket = tokio_tungstenite::connect_async(request).await.unwrap().0;
            let hello = serde_json::to_string(&FromMachine::Hello {
                models,
                shares: vec![],
                lock: director_machine::lock::LockState::Off,
                build: None,
                hardware: None,
            })
            .unwrap();
            socket
                .send(tungstenite::Message::text(hello))
                .await
                .unwrap();
            socket
        };
        let open = || open_offering(None);
        let text = |message: &FromMachine| {
            tungstenite::Message::text(serde_json::to_string(message).unwrap())
        };
        let until = |online: bool| {
            let machines = Arc::clone(&machines);
            async move {
                let waited = tokio::time::timeout(Duration::from_secs(10), async {
                    while machines.is_online(id) != online {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                });
                waited
                    .await
                    .unwrap_or_else(|_| panic!("online is never {online}"));
            }
        };

        // Its hello says what it offers, and a model call's reply crosses the link.
        let offered = Offered { window: Some(8192) };
        let mut socket = open_offering(Some(offered)).await;
        until(true).await;
        assert_eq!(machines.offered(id), Some(offered));
        let call = tokio::spawn({
            let machines = Arc::clone(&machines);
            async move {
                let call = ModelCall::List;
                let mut streamed = machines.stream(id, call, Duration::from_secs(30)).await?;
                let mut body = Vec::new();
                while let Some(bytes) = streamed.chunk().await? {
                    body.extend_from_slice(&bytes);
                }
                Ok::<_, StreamError>((streamed.status, body))
            }
        });
        let request = loop {
            match socket.next().await.unwrap().unwrap() {
                tungstenite::Message::Text(json) => match serde_json::from_str(&json).unwrap() {
                    ToMachine::Request(Request {
                        id,
                        op: Op::Model { .. },
                    }) => break id,
                    other => panic!("{other:?}"),
                },
                tungstenite::Message::Ping(_) => {}
                other => panic!("{other:?}"),
            }
        };
        let head = FromMachine::Head {
            id: request,
            status: 200,
            event_stream: false,
            retry_after_secs: None,
        };
        socket.send(text(&head)).await.unwrap();
        for piece in [&b"{\"data\":"[..], b"[]}"] {
            let frame = protocol::body_frame(request, piece);
            socket
                .send(tungstenite::Message::binary(frame))
                .await
                .unwrap();
        }
        let end = FromMachine::End {
            id: request,
            error: None,
        };
        socket.send(text(&end)).await.unwrap();
        assert_eq!(call.await.unwrap(), Ok((200, b"{\"data\":[]}".to_vec())));

        // A machine that reads its link answers the pings, and stays online past the silence.
        let reading = tokio::spawn(async move { while let Some(Ok(_)) = socket.next().await {} });
        tokio::time::sleep(silent_for * 3).await;
        assert!(machines.is_online(id));
        reading.abort();
        until(false).await;

        // One that doesn't read never answers them: its link is closed once silent.
        let quiet = open().await;
        until(true).await;
        let started = tokio::time::Instant::now();
        until(false).await;
        assert!(
            started.elapsed() >= silent_for / 2,
            "{:?}",
            started.elapsed()
        );
        drop(quiet);

        // A message over the limit closes the link, though the machine answers its pings.
        let (mut sink, mut stream) = open().await.split();
        until(true).await;
        let reading = tokio::spawn(async move { while let Some(Ok(_)) = stream.next().await {} });
        // The most a message may hold is taken, and the link stays.
        let skipped = tungstenite::Message::text("x".repeat(MAX_FROM_MACHINE));
        sink.send(skipped).await.unwrap();
        tokio::time::sleep(silent_for * 2).await;
        assert!(machines.is_online(id));
        let big = "x".repeat(MAX_FROM_MACHINE + 1);
        // Whether the write itself fails depends on when the daemon closes.
        let _ = sink.send(tungstenite::Message::text(big)).await;
        until(false).await;
        reading.abort();
    }

    /// What a machine has, and whether it is free for tickets by its own rules, show on its
    /// owner's list while it is linked (`plans/work-queue.md`, 4): free while it hasn't said, as
    /// an older program never does, and offline once unlinked.
    #[tokio::test]
    async fn a_machines_hardware_and_whether_it_is_free_show_while_it_is_linked() {
        use director_machine::protocol::{Gpu, Hardware};
        use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest};

        let db = Db::open_in_memory().unwrap();
        let token = "cd".repeat(32);
        let token_hash = auth::hash_token(&token);
        let (user, id) = db
            .call(move |conn| {
                let user = insert_user(conn, "ann@example.com");
                let id = conn.query_row(
                    "INSERT INTO machines (user_id, name, os, token_hash)
                     VALUES (?1, 'TOWER', 'windows', ?2) RETURNING id",
                    params![user.0, token_hash],
                    |row| row.get::<_, i64>(0),
                )?;
                Ok((user, id))
            })
            .await
            .unwrap();
        let machines = Arc::new(Machines::new(db, None));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = routes().with_state(Arc::clone(&machines));
        tokio::spawn(axum::serve(listener, app).into_future());
        let shown = || async {
            let Json(list) = list(State(Arc::clone(&machines)), Extension(user))
                .await
                .unwrap();
            let machine = list.machines.into_iter().next().unwrap();
            (machine.free, machine.not_free, machine.hardware)
        };
        assert_eq!(shown().await, (false, Some("offline".into()), None));

        let mut request = format!("ws://{addr}/machine/link")
            .into_client_request()
            .unwrap();
        let bearer = format!("Bearer {token}").parse().unwrap();
        request.headers_mut().insert(header::AUTHORIZATION, bearer);
        let mut socket = tokio_tungstenite::connect_async(request).await.unwrap().0;
        let send = |message: FromMachine| {
            tungstenite::Message::text(serde_json::to_string(&message).unwrap())
        };
        let hardware = Hardware {
            os: "windows".into(),
            cpu: "Ryzen 9".into(),
            cores: 32,
            memory_bytes: 64 << 30,
            gpus: vec![Gpu {
                name: "RTX 4090".into(),
                memory_bytes: 24 << 30,
            }],
        };
        let hello = FromMachine::Hello {
            models: None,
            shares: vec![],
            lock: LockState::Off,
            build: None,
            hardware: Some(hardware),
        };
        socket.send(send(hello)).await.unwrap();
        let watched = Arc::clone(&machines);
        let until = |want: bool| {
            let watched = Arc::clone(&watched);
            async move {
                tokio::time::timeout(Duration::from_secs(10), async {
                    while watched.is_free(id) != want || watched.hardware(id).is_none() {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .expect("the link's news arrives");
            }
        };
        // Linked and silent on its rules, as an older program is: free.
        until(true).await;
        let (free, not_free, hardware) = shown().await;
        assert_eq!((free, not_free), (true, None));
        assert_eq!(
            hardware.map(|h| (h.cores, h.gpus[0].name.clone(), h.gpus[0].memory_bytes)),
            Some((32, "RTX 4090".to_owned(), 24 << 30))
        );
        let busy = FromMachine::Free {
            free: false,
            why: Some("GPU at 85%".into()),
        };
        socket.send(send(busy)).await.unwrap();
        until(false).await;
        assert_eq!(
            (shown().await.0, shown().await.1),
            (false, Some("GPU at 85%".into()))
        );
    }

    /// What a machine's MCP servers and harnesses offer is stored as it reports it, held to the
    /// limits, and listed for its owner online or not.
    #[tokio::test]
    async fn a_machines_mcp_and_harness_reports_are_stored_checked_and_listed() {
        use director_machine::harness::{HarnessKind, HarnessModel};
        use director_machine::protocol::McpTool;
        use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest};

        let db = Db::open_in_memory().unwrap();
        let token = "ab".repeat(32);
        let token_hash = auth::hash_token(&token);
        let (user, id) = db
            .call(move |conn| {
                let user = insert_user(conn, "ann@example.com");
                let id = conn.query_row(
                    "INSERT INTO machines (user_id, name, os, token_hash)
                     VALUES (?1, 'Laptop', 'linux', ?2) RETURNING id",
                    params![user.0, token_hash],
                    |row| row.get::<_, i64>(0),
                )?;
                Ok((user, id))
            })
            .await
            .unwrap();
        let machines = Arc::new(Machines::new(db, None));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = routes().with_state(Arc::clone(&machines));
        tokio::spawn(axum::serve(listener, app).into_future());
        let mcp_of = || async {
            let Json(list) = list(State(Arc::clone(&machines)), Extension(user))
                .await
                .unwrap();
            list.machines.into_iter().next().unwrap().mcp
        };
        let harnesses_of = || async {
            let Json(list) = list(State(Arc::clone(&machines)), Extension(user))
                .await
                .unwrap();
            list.machines.into_iter().next().unwrap().harnesses
        };
        // Never reported: none.
        assert!(mcp_of().await.is_empty());
        assert!(harnesses_of().await.is_empty());

        let mut request = format!("ws://{addr}/machine/link")
            .into_client_request()
            .unwrap();
        let bearer = format!("Bearer {token}").parse().unwrap();
        request.headers_mut().insert(header::AUTHORIZATION, bearer);
        let mut socket = tokio_tungstenite::connect_async(request).await.unwrap().0;
        let send = |message: FromMachine| {
            tungstenite::Message::text(serde_json::to_string(&message).unwrap())
        };
        let hello = FromMachine::Hello {
            models: None,
            shares: vec![],
            lock: LockState::Off,
            build: None,
            hardware: None,
        };
        socket.send(send(hello)).await.unwrap();
        let tool = |name: &str| McpTool {
            name: name.to_owned(),
            description: "Searches.".to_owned(),
            input_schema: serde_json::json!({ "type": "object" }),
        };
        let report = |tools: Vec<McpTool>| FromMachine::Mcp {
            servers: vec![
                McpServer {
                    name: "github".to_owned(),
                    tools,
                    problems: vec![],
                },
                // Not a name a server can have: dropped.
                McpServer {
                    name: "Git Hub".to_owned(),
                    tools: vec![tool("mcp__Git Hub__x")],
                    problems: vec![],
                },
            ],
        };
        let reported = report(vec![tool("mcp__github__search"), tool("mcp__slack__post")]);
        socket.send(send(reported)).await.unwrap();
        let stored = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let mcp = mcp_of().await;
                if !mcp.is_empty() {
                    break mcp;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        let mcp = stored.await.expect("the report was stored within 10 s");
        assert_eq!(mcp.len(), 1);
        assert_eq!(mcp[0].name, "github");
        assert_eq!(mcp[0].tools, ["mcp__github__search"]);
        assert_eq!(
            mcp[0].problems,
            ["mcp__slack__post: dropped: its name isn't one of this server's tools"]
        );
        // A harness report: one per kind, the first; a model with no id dropped.
        let claude = |version: &str| HarnessReport {
            kind: HarnessKind::Claude,
            version: version.to_owned(),
            models: vec![
                HarnessModel {
                    id: "opus".to_owned(),
                    label: "Opus 5.5".to_owned(),
                    efforts: vec!["low".to_owned()],
                },
                HarnessModel {
                    id: String::new(),
                    label: "No id".to_owned(),
                    efforts: vec![],
                },
            ],
            problems: vec![],
            warnings: vec!["a warning".to_owned()],
        };
        let harnesses = FromMachine::Harnesses {
            harnesses: vec![claude("2.1.316"), claude("9.9.9")],
        };
        socket.send(send(harnesses)).await.unwrap();
        let stored = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let harnesses = harnesses_of().await;
                if !harnesses.is_empty() {
                    break harnesses;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        let listed = stored.await.expect("the harnesses were stored within 10 s");
        let mut expected = claude("2.1.316");
        expected.models.pop();
        assert_eq!(listed, [expected.clone()]);
        // A later report replaces it, and it stays listed once the machine is offline.
        socket
            .send(send(report(vec![tool("mcp__github__list")])))
            .await
            .unwrap();
        let replaced = tokio::time::timeout(Duration::from_secs(10), async {
            while mcp_of().await[0].tools != ["mcp__github__list"] {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        replaced.await.expect("the report was replaced within 10 s");
        drop(socket);
        let offline = tokio::time::timeout(Duration::from_secs(10), async {
            while machines.is_online(id) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        offline.await.expect("offline within 10 s");
        assert_eq!(mcp_of().await[0].tools, ["mcp__github__list"]);
        assert_eq!(harnesses_of().await, [expected]);
    }

    /// A machine's reports of its background commands, over its link: the first loses the jobs
    /// it had said started that it doesn't name; an end queues its chat's message, wakes the
    /// chat, and has the machine told to forget it; a job no chat owns is stopped. Removing the
    /// machine loses the job still running.
    #[tokio::test]
    async fn a_machines_job_reports_wake_their_chats_and_are_forgotten() {
        use director_machine::jobs::{JobEnd, JobExit};
        use director_machine::protocol::{Reply, Request, ToMachine};
        use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest};

        let db = Db::open_in_memory().unwrap();
        let token = "cd".repeat(32);
        let token_hash = auth::hash_token(&token);
        let (user, id, session, jobs) = db
            .call(move |conn| {
                let user = insert_user(conn, "ann@example.com");
                let id = conn.query_row(
                    "INSERT INTO machines (user_id, name, os, token_hash)
                     VALUES (?1, 'fedora', 'linux', ?2) RETURNING id",
                    params![user.0, token_hash],
                    |row| row.get::<_, i64>(0),
                )?;
                let session = crate::sessions::create(
                    conn,
                    crate::sessions::tests::owner(conn, user),
                    "t",
                    "a/b",
                    &Default::default(),
                    "openrouter",
                    Default::default(),
                )?
                .id;
                let mut jobs = Vec::new();
                for (command, started) in
                    [("make", true), ("make test", true), ("make docs", false)]
                {
                    let job = crate::jobs::insert(conn, session, Some(id), command)?;
                    if started {
                        crate::jobs::mark_started(conn, job)?;
                    }
                    jobs.push(job);
                }
                Ok((user, id, session, jobs))
            })
            .await
            .unwrap();
        let machines = Arc::new(Machines::new(db.clone(), None));
        let mut woken = machines.take_woken().unwrap();
        assert!(machines.take_woken().is_none(), "taken once");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = routes().with_state(Arc::clone(&machines));
        tokio::spawn(axum::serve(listener, app).into_future());
        let mut request = format!("ws://{addr}/machine/link")
            .into_client_request()
            .unwrap();
        let bearer = format!("Bearer {token}").parse().unwrap();
        request.headers_mut().insert(header::AUTHORIZATION, bearer);
        let mut socket = tokio_tungstenite::connect_async(request).await.unwrap().0;
        let send = |message: FromMachine| {
            tungstenite::Message::text(serde_json::to_string(&message).unwrap())
        };
        let hello = FromMachine::Hello {
            models: None,
            shares: vec![],
            lock: LockState::Off,
            build: None,
            hardware: None,
        };
        socket.send(send(hello)).await.unwrap();
        let queued = || {
            let db = db.clone();
            async move {
                db.call(move |conn| crate::chat_store::queued(conn, session))
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|queued| (queued.text, queued.from))
                    .collect::<Vec<_>>()
            }
        };
        let next_woken = async |woken: &mut mpsc::UnboundedReceiver<i64>| {
            tokio::time::timeout(Duration::from_secs(10), woken.recv())
                .await
                .expect("a chat is woken within 10 s")
        };
        let job = |n: usize| crate::jobs::call_id(jobs[n]);

        // The first report names the first job alone: the second is lost; the third hasn't
        // started, so it isn't judged.
        let first = vec![Job {
            call_id: job(0),
            ended: None,
        }];
        socket
            .send(send(FromMachine::Jobs { jobs: first }))
            .await
            .unwrap();
        assert_eq!(next_woken(&mut woken).await, Some(session));
        let lost = format!(
            "Job {} (`make test`) on fedora was lost:\n\ndirector-machine on fedora restarted \
             while it ran, so how it ended is unknown.",
            jobs[1]
        );
        assert_eq!(queued().await, [(lost.clone(), Some(session))]);

        // An end, and a job no chat owns.
        let ended = Job {
            call_id: job(0),
            ended: Some(JobEnd {
                how: JobExit::Exited { code: Some(0) },
                after_ms: 2_000,
                output: "stdout:\nok".to_owned(),
            }),
        };
        let stranger = Job {
            call_id: "job-99".to_owned(),
            ended: None,
        };
        socket
            .send(send(FromMachine::Jobs {
                jobs: vec![ended, stranger],
            }))
            .await
            .unwrap();
        assert_eq!(next_woken(&mut woken).await, Some(session));
        let message = format!(
            "Job {} (`make`) on fedora exited with 0 after 2 s:\n\nstdout:\nok",
            jobs[0]
        );
        assert_eq!(
            queued().await,
            [(lost, Some(session)), (message, Some(session))]
        );
        // The machine is told to forget the end, and to stop the stranger.
        let mut asked = Vec::new();
        while asked.len() < 2 {
            let read = tokio::time::timeout(Duration::from_secs(10), socket.next());
            let message = read.await.expect("asked within 10 s").unwrap().unwrap();
            let tungstenite::Message::Text(text) = message else {
                continue;
            };
            let ToMachine::Request(Request { id: request, op }) =
                serde_json::from_str(text.as_str()).unwrap()
            else {
                panic!("a request: {text}");
            };
            let answer = match &op {
                Op::Forget { .. } => Answer::Forgot,
                _ => Answer::Cancelled(true),
            };
            asked.push(op);
            let reply = FromMachine::Reply(Reply {
                id: request,
                answer,
            });
            socket.send(send(reply)).await.unwrap();
        }
        assert!(
            matches!(&asked[0], Op::Forget { call_ids } if *call_ids == [job(0)]),
            "{asked:?}"
        );
        assert!(
            matches!(&asked[1], Op::Cancel { call_id } if call_id == "job-99"),
            "{asked:?}"
        );

        // Removed, the machine's running job is lost too, and the rows go with it.
        remove(State(Arc::clone(&machines)), Extension(user), UrlPath(id))
            .await
            .unwrap();
        assert_eq!(next_woken(&mut woken).await, Some(session));
        let removed = format!(
            "Job {} (`make docs`) on fedora was lost:\n\n{}",
            jobs[2],
            crate::jobs::MACHINE_REMOVED
        );
        assert_eq!(queued().await.last(), Some(&(removed, Some(session))));
        let rows: i64 = db
            .call(|conn| conn.query_row("SELECT COUNT(*) FROM shell_jobs", [], |row| row.get(0)))
            .await
            .unwrap();
        assert_eq!(rows, 0);
    }

    /// A machine's model calls reach the model server it offers and come back as they arrive:
    /// its list, and a completion whose body goes as the server built it. One dropped mid-reply
    /// closes the model server's connection. A machine that offers none refuses them.
    #[tokio::test]
    async fn a_machines_model_calls_reach_its_model_server_and_stream_back() {
        use director_machine::models::ModelServer;
        use tokio::sync::Notify;

        use crate::chat_completions::fake::{FakeEndpoint, Part, Reply as Scripted, sse_bytes};

        const CALL: Duration = Duration::from_secs(30);
        let more = Arc::new(Notify::new());
        let never = Arc::new(Notify::new());
        let fake = FakeEndpoint::start(vec![
            Scripted::json(200, serde_json::json!({ "data": [{ "id": "qwen3:8b" }] })),
            Scripted::stream(vec![
                Part::Bytes(sse_bytes(&[serde_json::json!({ "n": 1 })])),
                Part::Wait(Arc::clone(&more)),
                Part::Bytes(sse_bytes(&[
                    serde_json::json!({ "n": 2 }),
                    serde_json::json!("[DONE]"),
                ])),
            ]),
            Scripted::stream(vec![
                Part::Bytes(sse_bytes(&[serde_json::json!({ "n": 1 })])),
                Part::Wait(never),
            ]),
            Scripted::raw(302, Vec::new()).header("location", "/elsewhere"),
        ])
        .await;
        let machines = Arc::new(Machines::new(Db::open_in_memory().unwrap(), None));
        let root = tempfile::tempdir().unwrap();
        let shared = || Shared::new(dunce::canonicalize(root.path()).unwrap(), Roots::All);
        let server = Arc::new(ModelServer::new(
            fake.base.as_str().trim_end_matches('/').to_owned(),
        ));
        let offered = Offered {
            window: Some(32_768),
        };
        let serving = tokio::spawn({
            let (machines, shared) = (Arc::clone(&machines), shared());
            async move {
                machines
                    .serve_in_process(1, shared, Some((server, offered)), None)
                    .await;
            }
        });
        let bare = tokio::spawn({
            let (machines, shared) = (Arc::clone(&machines), shared());
            async move { machines.serve_in_process(2, shared, None, None).await }
        });
        tokio::time::timeout(Duration::from_secs(10), async {
            while !(machines.is_online(1) && machines.is_online(2)) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("both link");
        assert_eq!(
            (machines.offered(1), machines.offered(2)),
            (Some(offered), None)
        );
        async fn rest(streamed: &mut Streamed<'_>) -> String {
            let mut body = Vec::new();
            while let Some(bytes) = streamed.chunk().await.unwrap() {
                body.extend_from_slice(&bytes);
            }
            String::from_utf8(body).unwrap()
        }

        let mut listed = machines.stream(1, ModelCall::List, CALL).await.unwrap();
        assert_eq!((listed.status, listed.event_stream), (200, false));
        assert!(rest(&mut listed).await.contains("qwen3:8b"));

        let complete = || ModelCall::Complete {
            body: r#"{"model":"qwen3:8b","stream":true}"#.to_owned(),
        };
        let mut streamed = machines.stream(1, complete(), CALL).await.unwrap();
        assert_eq!((streamed.status, streamed.event_stream), (200, true));
        let first = streamed.chunk().await.unwrap().unwrap();
        assert!(String::from_utf8_lossy(&first).contains(r#""n":1"#));
        // The rest comes only once the model server sends it: it streams through.
        more.notify_one();
        let tail = rest(&mut streamed).await;
        assert!(
            tail.contains(r#""n":2"#) && tail.contains("[DONE]"),
            "{tail}"
        );
        {
            let seen = fake.seen();
            assert_eq!(
                (seen[0].method.as_str(), seen[0].path.as_str()),
                ("GET", "/models")
            );
            assert_eq!(
                (seen[1].method.as_str(), seen[1].path.as_str()),
                ("POST", "/chat/completions")
            );
            assert_eq!(
                seen[1].body,
                serde_json::json!({ "model": "qwen3:8b", "stream": true })
            );
        }

        // Dropped mid-reply, the call ends on the machine, which closes its connection.
        let mut dropped = machines.stream(1, complete(), CALL).await.unwrap();
        dropped.chunk().await.unwrap().unwrap();
        drop(dropped);
        tokio::time::timeout(Duration::from_secs(10), async {
            while fake.abandoned() == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the model server sees its connection closed");

        // A redirect isn't followed: it would take the call where the machine's owner didn't.
        let redirected = machines.stream(1, ModelCall::List, CALL).await.unwrap();
        assert_eq!(redirected.status, 302);
        drop(redirected);
        assert_eq!(fake.seen().len(), 4, "nothing asked of /elsewhere");
        // A completion's body must be a JSON object; nothing is sent otherwise.
        let not_an_object = ModelCall::Complete {
            body: "[1]".to_owned(),
        };
        match machines.stream(1, not_an_object, CALL).await.err() {
            Some(StreamError::Refused(why)) => assert!(why.contains("JSON object"), "{why}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(fake.seen().len(), 4);

        // A machine that offers no models refuses the call.
        match machines.stream(2, ModelCall::List, CALL).await.err() {
            Some(StreamError::Refused(why)) => assert!(why.contains("offers no models"), "{why}"),
            other => panic!("{other:?}"),
        }
        serving.abort();
        bare.abort();
    }

    #[tokio::test]
    async fn a_machine_joins_once_and_links_with_its_token_alone() {
        use director_machine::folders::SharedFolder;
        use director_machine::lock::LockState;
        use director_machine::protocol::{FromMachine, Op, Reply, ToMachine};
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest};

        let state = test_state();
        let db = state.db.clone();
        // No cookie layer: the owner's requests carry the login, a machine's never do.
        let app = router(state, None).unwrap();
        // Served on a real socket too: a link is a WebSocket, which needs a connection to upgrade.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(axum::serve(listener, app.clone()).into_future());
        let cookie = sign_up_as(&app, EMAIL).await;
        async fn as_owner(
            app: &Router,
            cookie: &str,
            method: Method,
            uri: &str,
            body: Option<Value>,
        ) -> (StatusCode, String) {
            let (status, _, body) =
                send_with(app, method, uri, HOST, &[("cookie", cookie)], body).await;
            (status, body)
        }
        async fn as_machine(
            app: &Router,
            headers: &[(&str, &str)],
            method: Method,
            uri: &str,
            body: Option<Value>,
        ) -> (StatusCode, String) {
            let (status, _, body) = send_with(app, method, uri, HOST, headers, body).await;
            (status, body)
        }
        async fn new_code(app: &Router, cookie: &str) -> String {
            let uri = "/api/machines/join-codes";
            let (status, body) = as_owner(app, cookie, Method::POST, uri, None).await;
            assert_eq!(status, StatusCode::CREATED, "{body}");
            json_of(&body)["code"].as_str().unwrap().to_owned()
        }
        async fn join(app: &Router, code: &str) -> (StatusCode, String) {
            let input = json!({ "code": code, "name": " Laptop ", "os": "linux" });
            as_machine(app, &[], Method::POST, "/api/machines/join", Some(input)).await
        }
        async fn listed(app: &Router, cookie: &str) -> Value {
            let (status, body) = as_owner(app, cookie, Method::GET, "/api/machines", None).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            json_of(&body)["machines"].clone()
        }

        // A join code works once, with no login, and gives the machine a token the server
        // keeps only hashed.
        let code = new_code(&app, &cookie).await;
        let (status, body) = join(&app, &code).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let joined = json_of(&body);
        let id = joined["machine_id"].as_i64().unwrap();
        let token = joined["token"].as_str().unwrap().to_owned();
        assert_eq!(
            join(&app, &code).await.0,
            StatusCode::UNAUTHORIZED,
            "used up"
        );
        let stored: String = db
            .call(|conn| conn.query_row("SELECT token_hash FROM machines", [], |r| r.get(0)))
            .await
            .unwrap();
        assert_eq!(stored, auth::hash_token(&token));
        // An expired code is refused too.
        let late = new_code(&app, &cookie).await;
        db.call(|conn| {
            conn.execute(
                "UPDATE machine_join_codes SET expires_at = '2000-01-01T00:00:00.000Z'",
                [],
            )
        })
        .await
        .unwrap();
        assert_eq!(
            join(&app, &late).await.0,
            StatusCode::UNAUTHORIZED,
            "expired"
        );

        // A link takes the machine's token and nothing else, checked before any upgrade: not a
        // login, not a wrong token.
        let bearer = format!("Bearer {token}");
        let wrong = format!("Bearer {}", "ab".repeat(32));
        let machine = [("authorization", bearer.as_str())];
        let open = |headers: Vec<(&'static str, String)>| async move {
            let mut request = format!("ws://{addr}/api/machine/link")
                .into_client_request()
                .unwrap();
            for (name, value) in headers {
                request.headers_mut().insert(name, value.parse().unwrap());
            }
            tokio_tungstenite::connect_async(request).await
        };
        for headers in [
            vec![],
            vec![("authorization", wrong.clone())],
            vec![("cookie", cookie.clone())],
        ] {
            match open(headers.clone()).await {
                Err(tungstenite::Error::Http(response)) => {
                    assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{headers:?}");
                }
                other => panic!("{headers:?}: {:?}", other.map(|(_, response)| response)),
            }
        }
        // And its token opens nothing an owner's login does.
        let (status, _) = as_machine(&app, &machine, Method::GET, "/api/machines", None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        // Its owner's passkeys, for its lock, take its token, and a login opens nothing there.
        let passkeys = "/api/machine/passkeys";
        let (status, body) = as_machine(&app, &machine, Method::GET, passkeys, None).await;
        assert_eq!((status, json_of(&body)), (StatusCode::OK, json!([])));
        let soft = add_passkey(&app, &cookie).await;
        let (status, body) = as_machine(&app, &machine, Method::GET, passkeys, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let pins = json_of(&body);
        assert_eq!(pins[0]["name"], "Soft");
        let pinned: director_machine::lock::AccountPasskey =
            serde_json::from_value(pins[0].clone()).unwrap();
        assert_eq!(
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(pinned.passkey.cred_id()),
            soft.id()
        );
        // A passkey still waiting isn't pinned.
        db.call(|conn| {
            conn.execute(
                "INSERT INTO passkeys (user_id, name, credential_id, passkey, waiting_since)
                 VALUES (1, 'Waiting', x'09', '{}', '2026-01-01T00:00:00.000Z')",
                [],
            )
        })
        .await
        .unwrap();
        let (_, body) = as_machine(&app, &machine, Method::GET, passkeys, None).await;
        assert_eq!(json_of(&body).as_array().unwrap().len(), 1, "{body}");
        let (status, _) = as_owner(&app, &cookie, Method::GET, passkeys, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let wrong = [("authorization", wrong.as_str())];
        let (status, _) = as_machine(&app, &wrong, Method::GET, passkeys, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        // Linked, it is online, and the folder menu's request reaches it and comes back with its
        // answer.
        let (mut link, _) = open(vec![("authorization", bearer.clone())]).await.unwrap();
        // Online once it has said what it offers, as its first message.
        let home = SharedFolder {
            path: "/home/ann".to_owned(),
            whole_drive: false,
        };
        let hello = serde_json::to_string(&FromMachine::Hello {
            models: None,
            shares: vec![
                home.clone(),
                SharedFolder {
                    path: "/".to_owned(),
                    whole_drive: true,
                },
            ],
            lock: LockState::Off,
            build: Some(director_machine::protocol::Build {
                target: "linux-x86_64".to_owned(),
                sha256: "ab".repeat(32),
            }),
            hardware: None,
        })
        .unwrap();
        assert_eq!(listed(&app, &cookie).await[0]["program"], json!(null));
        link.send(tungstenite::Message::text(hello)).await.unwrap();
        for _ in 0..500 {
            if listed(&app, &cookie).await[0]["online"] == true {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        // This server offers no builds, so there's nothing to compare its program with.
        assert_eq!(listed(&app, &cookie).await[0]["program"], "no_build");
        // Its owner sees what it shares, whole drives tagged, and what it shares after a change.
        assert_eq!(
            listed(&app, &cookie).await[0]["shares"],
            json!([{ "path": "/home/ann", "whole_drive": false },
                   { "path": "/", "whole_drive": true }])
        );
        let changed = serde_json::to_string(&FromMachine::Changed {
            shares: vec![home],
            lock: LockState::Off,
        })
        .unwrap();
        link.send(tungstenite::Message::text(changed))
            .await
            .unwrap();
        for _ in 0..500 {
            if listed(&app, &cookie).await[0]["shares"]
                .as_array()
                .unwrap()
                .len()
                == 1
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(
            listed(&app, &cookie).await[0]["shares"],
            json!([{ "path": "/home/ann", "whole_drive": false }])
        );
        let listing = tokio::spawn({
            let (app, cookie) = (app.clone(), cookie.clone());
            async move {
                let uri = format!("/api/machines/{id}/folders?path=%2Fw");
                as_owner(&app, &cookie, Method::GET, &uri, None).await
            }
        });
        let request = loop {
            match link.next().await.unwrap().unwrap() {
                tungstenite::Message::Text(text) => match serde_json::from_str(&text).unwrap() {
                    ToMachine::Request(request) => break request,
                    other => panic!("{other:?}"),
                },
                tungstenite::Message::Ping(_) | tungstenite::Message::Pong(_) => {}
                other => panic!("{other:?}"),
            }
        };
        assert!(
            matches!(&request.op, Op::ListFolder { path: Some(p) } if p == "/w"),
            "{request:?}"
        );
        let reply = |id: u64| {
            let reply: Reply = serde_json::from_value(json!({ "id": id, "answer": "folders",
                "value": { "Ok": { "path": "/w", "folders": ["src"], "truncated": false } } }))
            .unwrap();
            let json = serde_json::to_string(&FromMachine::Reply(reply)).unwrap();
            tungstenite::Message::text(json)
        };
        // An answer to a request the machine wasn't sent is skipped, and the link stays open.
        link.send(reply(request.id + 1)).await.unwrap();
        link.send(reply(request.id)).await.unwrap();
        let (status, body) = listing.await.unwrap();
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(json_of(&body)["folders"], json!(["src"]));

        // Its owner sees it online and can rename it.
        let uri = format!("/api/machines/{id}");
        let rename = json!({ "name": "Work laptop" });
        let (status, body) = as_owner(&app, &cookie, Method::PATCH, &uri, Some(rename)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let listed_now = listed(&app, &cookie).await;
        assert_eq!(
            (
                &listed_now[0]["name"],
                &listed_now[0]["os"],
                &listed_now[0]["online"]
            ),
            (&json!("Work laptop"), &json!("linux"), &json!(true))
        );
        // And say what it's for, its name left as it is: trimmed, at most 500 characters.
        let about = json!({ "about": "  Builds and GPU work.  " });
        let (status, body) = as_owner(&app, &cookie, Method::PATCH, &uri, Some(about)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            (&json_of(&body)["name"], &json_of(&body)["about"]),
            (&json!("Work laptop"), &json!("Builds and GPU work."))
        );
        let long = json!({ "about": "x".repeat(501) });
        let (status, body) = as_owner(&app, &cookie, Method::PATCH, &uri, Some(long)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(
            listed(&app, &cookie).await[0]["about"],
            "Builds and GPU work."
        );

        // Someone else's machine is a 404 on every route, the About included. They have a chat whose model runs on
        // it, and one whose model runs on this one, as a teammate's can.
        let (theirs, on_theirs, on_mine): (i64, i64, i64) = db
            .call(move |conn| {
                conn.execute(
                    "INSERT INTO users (id, email, name, password_hash) VALUES (99, 'b@x', 'B', 'x')",
                    [],
                )?;
                let home = crate::teams::ensure_personal(conn, UserId(99), false)?.id;
                let theirs = conn.query_row(
                    "INSERT INTO machines (user_id, name, os, token_hash) VALUES (99, 'Theirs', 'linux', 'h')
                     RETURNING id",
                    [],
                    |r| r.get(0),
                )?;
                let chat = |machine: i64| {
                    conn.query_row(
                        "INSERT INTO chat_sessions
                             (title, model, provider, model_machine_id, user_id, team_id)
                         VALUES ('c', 'qwen3:8b', 'machine', ?1, 99, ?2) RETURNING id",
                        [machine, home],
                        |r| r.get(0),
                    )
                };
                Ok((theirs, chat(theirs)?, chat(id)?))
            })
            .await
            .unwrap();
        let model_machine = |chat: i64| {
            let db = db.clone();
            async move {
                db.call(move |conn| {
                    conn.query_row(
                        "SELECT provider, model_machine_id FROM chat_sessions WHERE id = ?1",
                        [chat],
                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?)),
                    )
                })
                .await
                .unwrap()
            }
        };
        for (method, uri) in [
            (Method::GET, format!("/api/machines/{theirs}/folders")),
            (Method::PATCH, format!("/api/machines/{theirs}")),
            (Method::DELETE, format!("/api/machines/{theirs}")),
        ] {
            let body = json!({ "name": "Mine now" });
            let (status, _) = as_owner(&app, &cookie, method.clone(), &uri, Some(body)).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}");
        }
        let about = json!({ "about": "Mine now." });
        let uri_theirs = format!("/api/machines/{theirs}");
        let (status, _) = as_owner(&app, &cookie, Method::PATCH, &uri_theirs, Some(about)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            model_machine(on_theirs).await,
            ("machine".to_owned(), Some(theirs)),
            "a refused removal changes no chat"
        );

        // Removed, its link is closed and its token stops working at once. Every chat whose model
        // ran on it, whoever's, keeps its provider and needs another model.
        let (status, body) = as_owner(&app, &cookie, Method::DELETE, &uri, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        assert_eq!(model_machine(on_mine).await, ("machine".to_owned(), None));
        let closed = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                match link.next().await {
                    Some(Ok(tungstenite::Message::Close(_))) | Some(Err(_)) | None => break,
                    Some(Ok(_)) => {}
                }
            }
        });
        closed.await.expect("the link is closed");
        match open(vec![("authorization", bearer.clone())]).await {
            Err(tungstenite::Error::Http(response)) => {
                assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            }
            other => panic!("{:?}", other.map(|(_, response)| response)),
        }
        assert_eq!(listed(&app, &cookie).await, json!([]));
    }
}
