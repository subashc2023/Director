//! MCP servers' tools for the owner's chats on this machine (plans/mcp-on-machines.md). This is
//! the client: it talks to one MCP server over a pair of byte streams (the server's stdin and
//! stdout), one JSON-RPC message per line, and uses three things of MCP: which version the server
//! speaks, its tools, and calling one, with cancel.
//!
//! It speaks both eras of the spec, and tells them apart as the spec's stdio binding says:
//! - **Modern** (2026-07-28): no handshake; every request carries the version in its `_meta`.
//! - **Legacy** (2025-11-25 and earlier): an `initialize` handshake first.
//!
//! It sends `server/discover` first. A discover result, or a modern error (-32020 to -32022),
//! means a modern server. Any other error, or no answer within the probe's wait, means a legacy
//! one, which `initialize` then opens. A modern server slow to start (an `npx` download) answers
//! the probe after the wait and refuses `initialize`: that late answer still counts.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};

use crate::Outcome;
use crate::lines::{self, LineError};

/// The modern revision this client speaks.
pub const MODERN: &str = "2026-07-28";
/// The legacy revisions it speaks, newest first; `initialize` asks for the first. Their tools and
/// results differ only in parts the older ones lack (audio, resource links, structured content).
const LEGACY: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
/// The errors only a modern server answers with: a header mismatch, a missing client capability,
/// an unsupported version.
const MODERN_ERRORS: [i64; 3] = [-32020, -32021, -32022];
/// How long the probe waits before taking a server for a legacy one.
pub const PROBE_WAIT: Duration = Duration::from_secs(5);
/// How long `initialize` and each page of `tools/list` may take.
const LIST_WAIT: Duration = Duration::from_secs(30);
/// How long a tool call may take.
pub const CALL_WAIT: Duration = Duration::from_secs(300);
/// Longest message read from a server, in bytes. A longer one closes the connection: what it
/// answered can't be known without reading it.
pub const MAX_LINE_BYTES: usize = 16 << 20;
/// Most pages of `tools/list` read; past that, the list is taken to be endless.
const MAX_PAGES: usize = 32;
/// Messages waiting to be written to the server.
const OUTGOING: usize = 64;
/// How long a failed write waits for the server's output to close: a server that exited fails
/// both, whichever is noticed first, and its output closing says so better.
const OUTPUT_CLOSE_WAIT: Duration = Duration::from_secs(1);

/// Which era a server speaks, as the probe found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Era {
    Modern,
    /// With the revision its `initialize` answered.
    Legacy(String),
}

/// A tool as a server lists it: the parts the model is offered.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListedTool {
    pub name: String,
    pub description: Option<String>,
    pub input_schema: Value,
}

/// A server's tools: those that can be read, and why any can't.
#[derive(Clone, Debug, Default)]
pub struct Listed {
    pub tools: Vec<ListedTool>,
    pub problems: Vec<String>,
}

/// A JSON-RPC error a server answered with.
#[derive(Debug)]
struct RpcError {
    code: i64,
    message: String,
    data: Option<Value>,
}

/// Why a request got no result.
#[derive(Debug)]
enum Failure {
    Rpc(RpcError),
    /// The connection closed first, for this reason.
    Closed(String),
    TimedOut(Duration),
    Stopped,
}

impl Failure {
    fn say(&self) -> String {
        match self {
            Failure::Rpc(error) => format!("it answered error {}: {}", error.code, error.message),
            Failure::Closed(why) => format!("it stopped before answering ({why})"),
            Failure::TimedOut(wait) => format!("no answer within {} s", wait.as_secs()),
            Failure::Stopped => "stopped".to_owned(),
        }
    }
}

/// A request's answer as read: its result, or the error the server answered with.
type Response = Result<Value, RpcError>;

/// What the client and its reader and writer share.
#[derive(Default)]
struct State {
    /// The requests waiting for an answer, by id.
    pending: HashMap<u64, oneshot::Sender<Response>>,
    /// Why the connection closed, once it has: nothing more is answered.
    closed: Option<String>,
    /// A legacy server said its tools changed (`Client::take_list_changed`).
    list_changed: bool,
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    // Nothing that could panic runs while it is held.
    state
        .lock()
        .expect("the MCP client's state is never poisoned")
}

/// Closes the connection for `why`: every request waiting fails, and so does every later one.
fn close(state: &Mutex<State>, why: String) {
    let mut state = lock(state);
    state.closed.get_or_insert(why);
    // Dropping a request's sender is its answer: the connection closed.
    state.pending.clear();
}

/// The connection, before its era is known.
struct Conn {
    /// Lines for the writer. The reader holds only a weak copy, so dropping the client closes
    /// the server's input, which is its cue to exit.
    out: mpsc::Sender<String>,
    state: Arc<Mutex<State>>,
    next_id: AtomicU64,
}

/// A connection to one MCP server.
pub struct Client {
    conn: Conn,
    era: Era,
}

impl Client {
    /// Opens a connection to the server reading `writer` and writing `reader`, and finds its era
    /// (`probe_wait`: `PROBE_WAIT`, shorter in tests). The error says why it can't be used, for
    /// its owner. Spawns its reader and writer on the current tokio runtime.
    pub async fn connect<R, W>(reader: R, writer: W, probe_wait: Duration) -> Result<Client, String>
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (out, lines) = mpsc::channel(OUTGOING);
        let state = Arc::new(Mutex::new(State::default()));
        let (reading, read_ended) = oneshot::channel();
        tokio::spawn(write_lines(writer, lines, Arc::clone(&state), read_ended));
        tokio::spawn(read_lines(
            reader,
            Arc::clone(&state),
            out.downgrade(),
            reading,
        ));
        let conn = Conn {
            out,
            state,
            next_id: AtomicU64::new(1),
        };
        let era = conn.probe(probe_wait).await?;
        Ok(Client { conn, era })
    }

    pub fn era(&self) -> &Era {
        &self.era
    }

    /// Why the connection closed, once it has.
    pub fn closed(&self) -> Option<String> {
        lock(&self.conn.state).closed.clone()
    }

    /// Whether a legacy server said its tools changed (`notifications/tools/list_changed`) since
    /// this was last asked. A modern server says so only over `subscriptions/listen`, which this
    /// client doesn't open.
    pub fn take_list_changed(&self) -> bool {
        std::mem::take(&mut lock(&self.conn.state).list_changed)
    }

    /// The server's tools, every page of them. The error says why they can't be listed.
    pub async fn list_tools(&self) -> Result<Listed, String> {
        let mut listed = Listed::default();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut params = Map::new();
            if let Some(cursor) = cursor.take() {
                params.insert("cursor".to_owned(), cursor.into());
            }
            let mut result = self
                .request("tools/list", params, LIST_WAIT, std::future::pending())
                .await
                .map_err(|failure| format!("listing its tools failed: {}", failure.say()))?;
            if let Some(kind) = result_type(&result).filter(|kind| *kind != "complete") {
                return Err(format!(
                    "it answered tools/list with a result of type {kind:?}"
                ));
            }
            let Some(Value::Array(tools)) = result.get_mut("tools").map(Value::take) else {
                return Err("its tools/list answer has no list of tools".to_owned());
            };
            for tool in tools {
                match serde_json::from_value::<ListedTool>(tool) {
                    Ok(tool) => listed.tools.push(tool),
                    Err(err) => listed
                        .problems
                        .push(format!("a tool it lists can't be read: {err}")),
                }
            }
            match result.get("nextCursor").and_then(Value::as_str) {
                Some(next) => cursor = Some(next.to_owned()),
                None => return Ok(listed),
            }
        }
        Err(format!("its tool list goes on past {MAX_PAGES} pages"))
    }

    /// Calls the tool the server names `name` with `arguments`, until it answers, `CALL_WAIT`
    /// passes, or `stop` completes; giving up, it tells the server to cancel the call. The
    /// result is for the model (`outcome`).
    pub async fn call_tool(
        &self,
        name: &str,
        arguments: Map<String, Value>,
        stop: impl Future<Output = ()>,
    ) -> Outcome {
        let mut params = Map::new();
        params.insert("name".to_owned(), name.into());
        params.insert("arguments".to_owned(), Value::Object(arguments));
        match self.request("tools/call", params, CALL_WAIT, stop).await {
            Ok(result) => outcome(&result),
            Err(Failure::Stopped) => {
                Outcome::error("stopped by the user: the MCP server was told to cancel the call")
            }
            Err(Failure::TimedOut(wait)) => Outcome::error(format!(
                "no answer within {} minutes: the MCP server was told to cancel the call",
                wait.as_secs() / 60
            )),
            Err(Failure::Rpc(error)) => Outcome::error(format!(
                "the MCP server refused the call (error {}): {}",
                error.code, error.message
            )),
            Err(Failure::Closed(why)) => Outcome::error(format!(
                "the MCP server stopped before it answered ({why}); whether the call ran is unknown"
            )),
        }
    }

    /// Request `method` with `params`, carrying the version in `_meta` to a modern server.
    async fn request(
        &self,
        method: &str,
        mut params: Map<String, Value>,
        wait: Duration,
        stop: impl Future<Output = ()>,
    ) -> Result<Value, Failure> {
        if self.era == Era::Modern {
            params.insert("_meta".to_owned(), meta());
        }
        self.conn
            .request(method, Value::Object(params), wait, stop)
            .await
    }
}

impl Conn {
    /// The server's era, found as the module comment says, or why it can't be used.
    async fn probe(&self, wait: Duration) -> Result<Era, String> {
        let mut params = Map::new();
        params.insert("_meta".to_owned(), meta());
        let (id, mut discovered) = self
            .send("server/discover", Value::Object(params))
            .await
            .map_err(|failure| failure.say())?;
        // No cancel is sent on giving up: a legacy server may take any message before
        // `initialize` badly.
        let late = match tokio::time::timeout(wait, &mut discovered).await {
            Ok(answer) => match self.received(answer) {
                Ok(result) if is_discover_result(&result) => return discovered_era(&result),
                Err(Failure::Rpc(error)) if MODERN_ERRORS.contains(&error.code) => {
                    return Err(refused_modern(&error));
                }
                Err(Failure::Closed(why)) => {
                    return Err(format!("it stopped before it answered ({why})"));
                }
                // Any other answer: legacy.
                Ok(_) | Err(_) => None,
            },
            Err(_) => Some(discovered),
        };
        let legacy = self.initialize().await;
        // Answers come in order: a slow modern server's discover result is read before its
        // refusal of `initialize`.
        if legacy.is_err()
            && let Some(mut late) = late
            && let Ok(Ok(result)) = late.try_recv()
            && is_discover_result(&result)
        {
            return discovered_era(&result);
        }
        lock(&self.state).pending.remove(&id);
        legacy
    }

    /// The legacy handshake: `initialize`, then `notifications/initialized`.
    async fn initialize(&self) -> Result<Era, String> {
        let params = json!({
            "protocolVersion": LEGACY[0],
            "capabilities": {},
            "clientInfo": client_info(),
        });
        let result = self
            .request("initialize", params, LIST_WAIT, std::future::pending())
            .await
            .map_err(|failure| {
                format!(
                    "it answered neither server/discover nor initialize: {}",
                    failure.say()
                )
            })?;
        let version = result.get("protocolVersion").and_then(Value::as_str);
        let Some(version) = version.filter(|version| LEGACY.contains(version)) else {
            return Err(format!(
                "it answered initialize with MCP {}, which this director-machine doesn't speak",
                version.unwrap_or("of no version")
            ));
        };
        let initialized = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        if self.out.send(initialized.to_string()).await.is_err() {
            return Err(Failure::Closed(self.closed_reason()).say());
        }
        Ok(Era::Legacy(version.to_owned()))
    }

    /// Request `method` with `params`, until it is answered, `wait` passes, or `stop` completes.
    /// Giving up, it tells the server to cancel it.
    async fn request(
        &self,
        method: &str,
        params: Value,
        wait: Duration,
        stop: impl Future<Output = ()>,
    ) -> Result<Value, Failure> {
        let (id, answer) = self.send(method, params).await?;
        tokio::select! {
            answer = answer => self.received(answer),
            () = tokio::time::sleep(wait) => {
                self.give_up(id, "timed out").await;
                Err(Failure::TimedOut(wait))
            }
            () = stop => {
                self.give_up(id, "stopped by the user").await;
                Err(Failure::Stopped)
            }
        }
    }

    /// Sends request `method`; its answer comes on the receiver.
    async fn send(
        &self,
        method: &str,
        params: Value,
    ) -> Result<(u64, oneshot::Receiver<Response>), Failure> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (answer, answered) = oneshot::channel();
        {
            let mut state = lock(&self.state);
            if let Some(why) = &state.closed {
                return Err(Failure::Closed(why.clone()));
            }
            state.pending.insert(id, answer);
        }
        let line = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        if self.out.send(line.to_string()).await.is_err() {
            lock(&self.state).pending.remove(&id);
            return Err(Failure::Closed(self.closed_reason()));
        }
        Ok((id, answered))
    }

    /// Stops waiting for request `id` and tells the server to cancel it. A late answer is
    /// dropped by the reader.
    async fn give_up(&self, id: u64, reason: &str) {
        lock(&self.state).pending.remove(&id);
        let cancel = json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": id, "reason": reason },
        });
        // Closed: there is nothing left to cancel.
        let _ = self.out.send(cancel.to_string()).await;
    }

    fn received(
        &self,
        answer: Result<Response, oneshot::error::RecvError>,
    ) -> Result<Value, Failure> {
        match answer {
            Ok(Ok(result)) => Ok(result),
            Ok(Err(error)) => Err(Failure::Rpc(error)),
            Err(_) => Err(Failure::Closed(self.closed_reason())),
        }
    }

    fn closed_reason(&self) -> String {
        lock(&self.state)
            .closed
            .clone()
            .unwrap_or_else(|| "its input closed".to_owned())
    }
}

/// What every modern request carries in `_meta`: this client declares no capabilities, so a
/// server can't ask it for input (elicitation) or a model (sampling).
fn meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": MODERN,
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": client_info(),
    })
}

fn client_info() -> Value {
    json!({ "name": "director-machine", "version": env!("CARGO_PKG_VERSION") })
}

fn result_type(result: &Value) -> Option<&str> {
    result.get("resultType").and_then(Value::as_str)
}

/// Whether `result` is a `DiscoverResult`, which lists the versions a server speaks. A legacy
/// server that answers an unknown method with an empty result isn't one.
fn is_discover_result(result: &Value) -> bool {
    result.get("supportedVersions").is_some_and(Value::is_array)
}

/// The era a discover result means: modern, if it lists the version this client speaks.
fn discovered_era(result: &Value) -> Result<Era, String> {
    let supported = &result["supportedVersions"];
    let speaks = supported
        .as_array()
        .is_some_and(|versions| versions.iter().any(|version| *version == MODERN));
    if speaks {
        Ok(Era::Modern)
    } else {
        Err(no_common_version(supported))
    }
}

/// Why a modern server's error to the probe means it can't be used: it doesn't speak this
/// client's version, or it needs a capability this client lacks.
fn refused_modern(error: &RpcError) -> String {
    let data = error.data.as_ref();
    match error.code {
        -32022 => no_common_version(data.map_or(&Value::Null, |data| &data["supported"])),
        -32021 => format!(
            "it needs client capabilities director-machine doesn't have: {}",
            data.map_or(&Value::Null, |data| &data["requiredCapabilities"])
        ),
        code => format!(
            "it refused server/discover (error {code}): {}",
            error.message
        ),
    }
}

fn no_common_version(supported: &Value) -> String {
    format!(
        "it speaks MCP {supported}, and this director-machine speaks {MODERN} and {}; a newer \
         director-machine may speak its version",
        LEGACY.join(", ")
    )
}

/// A `tools/call` result for the model. Text parts are joined, and an embedded text resource
/// is its text. What the model can't take is named instead: an image or audio by its type and
/// size, a resource link by its URI. `structuredContent` is used only when there's no text, which
/// the spec says should carry the same data. A result that asks for input (`input_required`) or
/// is of an unknown type is an error.
fn outcome(result: &Value) -> Outcome {
    match result_type(result) {
        None | Some("complete") => {}
        Some("input_required") => {
            return Outcome::error("the tool asked for input, which Director can't give yet");
        }
        Some(other) => {
            return Outcome::error(format!(
                "the MCP server answered with a result of type {other:?}, which Director can't read"
            ));
        }
    }
    let mut parts = Vec::new();
    let mut has_text = false;
    for part in result
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let field = |name: &str| part.get(name).and_then(Value::as_str);
        let text = match field("type") {
            Some("text") => {
                has_text = true;
                field("text").unwrap_or_default().to_owned()
            }
            Some(kind @ ("image" | "audio")) => {
                not_shown(field("mimeType").unwrap_or(kind), field("data"))
            }
            Some("resource_link") => field("uri").unwrap_or_default().to_owned(),
            Some("resource") => {
                let resource = &part["resource"];
                let field = |name: &str| resource.get(name).and_then(Value::as_str);
                match field("text") {
                    Some(text) => {
                        has_text = true;
                        text.to_owned()
                    }
                    None => format!(
                        "{} {}",
                        field("uri").unwrap_or_default(),
                        not_shown(field("mimeType").unwrap_or("binary"), field("blob"))
                    ),
                }
            }
            other => format!("[{} content, not shown]", other.unwrap_or("untyped")),
        };
        parts.push(text);
    }
    if !has_text && let Some(structured) = result.get("structuredContent") {
        parts.push(structured.to_string());
    }
    let output = if parts.is_empty() {
        "(no output)".to_owned()
    } else {
        parts.join("\n")
    };
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        Outcome::error(output)
    } else {
        Outcome::ok(output)
    }
}

/// `[image/png, 12 KB, not shown]`, its size read from the length of its base64 data.
fn not_shown(kind: &str, base64: Option<&str>) -> String {
    let bytes = base64.map_or(0, |data| data.trim_end_matches('=').len() * 3 / 4);
    format!("[{kind}, {} KB, not shown]", bytes.div_ceil(1024))
}

/// Writes each line given, ending it with a newline. Once every sender is gone (the client was
/// dropped), it closes the server's input. A write that fails closes the connection, unless the
/// reader closes it first (`read_ended`), within `OUTPUT_CLOSE_WAIT`.
async fn write_lines<W: AsyncWrite + Unpin>(
    mut writer: W,
    mut lines: mpsc::Receiver<String>,
    state: Arc<Mutex<State>>,
    read_ended: oneshot::Receiver<()>,
) {
    while let Some(mut line) = lines.recv().await {
        line.push('\n');
        let written = async {
            writer.write_all(line.as_bytes()).await?;
            writer.flush().await
        };
        if let Err(err) = written.await {
            let _ = tokio::time::timeout(OUTPUT_CLOSE_WAIT, read_ended).await;
            close(&state, format!("writing to it failed: {err}"));
            return;
        }
    }
    // Whether it takes the close no longer matters.
    let _ = writer.shutdown().await;
}

/// Reads the server's messages until its output ends: answers to requests go to whoever waits
/// for them, a legacy server's requests are answered, and its tool list changing is noted. Then
/// it closes the connection and drops `ended`, which the writer may be waiting for.
async fn read_lines<R: AsyncRead + Unpin>(
    reader: R,
    state: Arc<Mutex<State>>,
    out: mpsc::WeakSender<String>,
    ended: oneshot::Sender<()>,
) {
    let mut reader = BufReader::new(reader);
    let why = loop {
        let line = match lines::read_line(&mut reader, MAX_LINE_BYTES).await {
            Ok(Some(line)) => line,
            Ok(None) => break "its output closed".to_owned(),
            Err(LineError::TooLong) => {
                break format!("it sent a message over {} MB", MAX_LINE_BYTES >> 20);
            }
            Err(LineError::Read(why)) => break why,
        };
        // A line that isn't JSON is skipped: some servers print a banner there, against the spec.
        let Ok(Value::Object(mut message)) = serde_json::from_slice(line.trim_ascii()) else {
            continue;
        };
        let method = message.get("method").and_then(Value::as_str);
        let id = message.get("id").filter(|id| !id.is_null());
        match (method, id) {
            // A legacy server's request (a modern server sends none): `ping`, or one this client
            // declared no capability for.
            (Some(method), Some(id)) => {
                let reply = if method == "ping" {
                    json!({ "jsonrpc": "2.0", "id": id, "result": {} })
                } else {
                    json!({ "jsonrpc": "2.0", "id": id, "error": {
                        "code": -32601,
                        "message": format!("director-machine doesn't support {method}"),
                    } })
                };
                // Never waits: a full queue means the server isn't reading, so it can't be
                // waiting for this either.
                if let Some(out) = out.upgrade() {
                    let _ = out.try_send(reply.to_string());
                }
            }
            (Some("notifications/tools/list_changed"), None) => lock(&state).list_changed = true,
            // Progress, log messages and the rest: nothing here shows them.
            (Some(_), None) => {}
            (None, Some(id)) => {
                let Some(id) = id.as_u64() else { continue };
                let response = match (message.remove("result"), message.remove("error")) {
                    (Some(result), None) => Ok(result),
                    (None, Some(error)) => Err(RpcError {
                        code: error
                            .get("code")
                            .and_then(Value::as_i64)
                            .unwrap_or_default(),
                        message: error
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        data: error.get("data").cloned(),
                    }),
                    _ => continue,
                };
                // Nobody waits for one given up on.
                if let Some(waiting) = lock(&state).pending.remove(&id) {
                    let _ = waiting.send(response);
                }
            }
            (None, None) => {}
        }
    };
    close(&state, why);
    drop(ended);
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncBufReadExt, DuplexStream, ReadHalf, WriteHalf};

    use super::*;

    /// Every test's waits end within this.
    const LIMIT: Duration = Duration::from_secs(20);

    async fn within<T>(future: impl Future<Output = T>) -> T {
        tokio::time::timeout(LIMIT, future)
            .await
            .expect("the test finished in time")
    }

    type Messages = Arc<std::sync::Mutex<Vec<Value>>>;

    /// A fake MCP server on the other end of in-memory streams: `answer` gets each message the
    /// client sends and returns the lines to write back, raw, so a test can send what servers get
    /// wrong. Returns the client's ends and every message the fake got.
    fn fake(
        mut answer: impl FnMut(&Value) -> Vec<String> + Send + 'static,
    ) -> (ReadHalf<DuplexStream>, WriteHalf<DuplexStream>, Messages) {
        let (client, server) = tokio::io::duplex(1 << 16);
        let got: Messages = Arc::default();
        let seen = Arc::clone(&got);
        tokio::spawn(async move {
            let (read, mut write) = tokio::io::split(server);
            let mut lines = BufReader::new(read).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let message: Value = serde_json::from_str(&line).expect("the client sends JSON");
                seen.lock().unwrap().push(message.clone());
                for reply in answer(&message) {
                    if write.write_all(reply.as_bytes()).await.is_err()
                        || write.write_all(b"\n").await.is_err()
                    {
                        return;
                    }
                }
            }
        });
        let (read, write) = tokio::io::split(client);
        (read, write, got)
    }

    fn result(id: &Value, result: Value) -> String {
        json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string()
    }

    fn error(id: &Value, code: i64, data: Value) -> String {
        json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": "no", "data": data } })
            .to_string()
    }

    fn discover_result() -> Value {
        json!({ "resultType": "complete", "supportedVersions": [MODERN], "capabilities": { "tools": {} } })
    }

    fn echo_tool() -> Value {
        json!({ "name": "echo", "description": "Echoes.", "inputSchema": { "type": "object" } })
    }

    /// Answers `tools/list` with the echo tool and `tools/call` with its text.
    fn tools(message: &Value) -> Option<String> {
        let id = &message["id"];
        match message["method"].as_str()? {
            "tools/list" => Some(result(id, json!({ "tools": [echo_tool()] }))),
            "tools/call" => {
                let text = message["params"]["arguments"]["text"].clone();
                Some(result(
                    id,
                    json!({ "content": [{ "type": "text", "text": text }] }),
                ))
            }
            _ => None,
        }
    }

    fn methods(got: &Messages) -> Vec<String> {
        got.lock()
            .unwrap()
            .iter()
            .map(|message| message["method"].as_str().unwrap_or("(answer)").to_owned())
            .collect()
    }

    fn args(text: &str) -> Map<String, Value> {
        let mut arguments = Map::new();
        arguments.insert("text".to_owned(), text.into());
        arguments
    }

    #[tokio::test]
    async fn a_modern_server_answers_the_probe_and_every_request_carries_the_version() {
        let (read, write, got) = fake(|message| {
            if message["method"] == "server/discover" {
                return vec![result(&message["id"], discover_result())];
            }
            tools(message).into_iter().collect()
        });
        let client = within(Client::connect(read, write, PROBE_WAIT))
            .await
            .unwrap();
        assert_eq!(client.era(), &Era::Modern);
        let listed = within(client.list_tools()).await.unwrap();
        assert_eq!(listed.tools[0].name, "echo");
        let ran = within(client.call_tool("echo", args("hi"), std::future::pending())).await;
        assert_eq!(ran, Outcome::ok("hi".to_owned()));
        assert_eq!(
            methods(&got),
            ["server/discover", "tools/list", "tools/call"]
        );
        for message in got.lock().unwrap().iter() {
            let meta = &message["params"]["_meta"];
            assert_eq!(meta["io.modelcontextprotocol/protocolVersion"], MODERN);
            assert_eq!(
                meta["io.modelcontextprotocol/clientCapabilities"],
                json!({})
            );
            assert_eq!(
                meta["io.modelcontextprotocol/clientInfo"]["name"],
                "director-machine"
            );
        }
    }

    /// A legacy server answers the probe with any error but a modern one, or not at all; the
    /// client then opens it with `initialize`, and sends no `_meta` after.
    #[tokio::test]
    async fn a_legacy_server_falls_back_to_initialize_whatever_its_error_or_silence() {
        for probe in [Some(-32601), Some(-32602), Some(-32000), None] {
            let (read, write, got) = fake(move |message| {
                let id = &message["id"];
                match message["method"].as_str() {
                    Some("server/discover") => probe
                        .map(|code| error(id, code, Value::Null))
                        .into_iter()
                        .collect(),
                    Some("initialize") => vec![result(
                        id,
                        json!({
                            "protocolVersion": "2025-06-18", "capabilities": { "tools": {} },
                            "serverInfo": { "name": "old", "version": "1" },
                        }),
                    )],
                    _ => tools(message).into_iter().collect(),
                }
            });
            let client = within(Client::connect(read, write, Duration::from_millis(200)))
                .await
                .unwrap();
            assert_eq!(
                client.era(),
                &Era::Legacy("2025-06-18".to_owned()),
                "{probe:?}"
            );
            let ran = within(client.call_tool("echo", args("hi"), std::future::pending())).await;
            assert_eq!(ran, Outcome::ok("hi".to_owned()));
            assert_eq!(
                methods(&got),
                [
                    "server/discover",
                    "initialize",
                    "notifications/initialized",
                    "tools/call"
                ],
                "{probe:?}"
            );
            let got = got.lock().unwrap();
            assert_eq!(got[1]["params"]["protocolVersion"], "2025-11-25");
            assert_eq!(got[1]["params"]["clientInfo"]["name"], "director-machine");
            assert!(got[3]["params"].get("_meta").is_none());
        }
    }

    #[tokio::test]
    async fn a_modern_error_to_the_probe_never_falls_back() {
        for (code, data, says) in [
            (
                -32022,
                json!({ "supported": ["2027-01-01"], "requested": MODERN }),
                "2027-01-01",
            ),
            (
                -32021,
                json!({ "requiredCapabilities": { "elicitation": {} } }),
                "elicitation",
            ),
        ] {
            let (read, write, got) =
                fake(move |message| vec![error(&message["id"], code, data.clone())]);
            let why = within(Client::connect(read, write, PROBE_WAIT))
                .await
                .err()
                .unwrap();
            assert!(why.contains(says), "{why}");
            assert_eq!(methods(&got), ["server/discover"]);
        }
        // A discover result that doesn't list this client's version is refused too.
        let (read, write, _) = fake(|message| {
            vec![result(
                &message["id"],
                json!({ "supportedVersions": ["2027-01-01"] }),
            )]
        });
        let why = within(Client::connect(read, write, PROBE_WAIT))
            .await
            .err()
            .unwrap();
        assert!(why.contains("2027-01-01") && why.contains(MODERN), "{why}");
    }

    /// A modern server too slow to answer the probe in time (an `npx` download) answers it late
    /// and refuses `initialize`: it is modern.
    #[tokio::test]
    async fn a_modern_server_that_answers_the_probe_late_is_modern() {
        let (read, write, _) = fake(|message| {
            let id = &message["id"];
            match message["method"].as_str() {
                // It reads both once it starts: the probe first.
                Some("initialize") => vec![
                    result(&json!(1), discover_result()),
                    error(id, -32601, Value::Null),
                ],
                _ => tools(message).into_iter().collect(),
            }
        });
        let client = within(Client::connect(read, write, Duration::from_millis(100)))
            .await
            .unwrap();
        assert_eq!(client.era(), &Era::Modern);
        assert_eq!(within(client.list_tools()).await.unwrap().tools.len(), 1);
    }

    #[tokio::test]
    async fn every_page_of_tools_is_listed_and_an_unreadable_tool_is_a_problem() {
        let (read, write, got) = fake(|message| {
            let id = &message["id"];
            if message["method"] == "server/discover" {
                return vec![result(id, discover_result())];
            }
            let page = match message["params"]["cursor"].as_str() {
                None => json!({ "tools": [echo_tool(), { "name": "bad" }], "nextCursor": "p2" }),
                Some("p2") => {
                    json!({ "tools": [{ "name": "two", "inputSchema": { "type": "object" } }], "nextCursor": null })
                }
                Some(other) => panic!("cursor {other}"),
            };
            vec![result(id, page)]
        });
        let client = within(Client::connect(read, write, PROBE_WAIT))
            .await
            .unwrap();
        let listed = within(client.list_tools()).await.unwrap();
        let names: Vec<&str> = listed.tools.iter().map(|tool| tool.name.as_str()).collect();
        assert_eq!(names, ["echo", "two"]);
        assert_eq!(listed.tools[1].description, None);
        assert_eq!(listed.problems.len(), 1);
        assert!(
            listed.problems[0].contains("inputSchema"),
            "{:?}",
            listed.problems
        );
        assert_eq!(got.lock().unwrap()[2]["params"]["cursor"], "p2");
    }

    #[test]
    fn a_result_is_its_text_with_what_the_model_cant_see_named() {
        let image = "A".repeat(16_384); // 12 KB once decoded
        let result = json!({
            "content": [
                { "type": "text", "text": "one" },
                { "type": "image", "data": image, "mimeType": "image/png" },
                { "type": "audio", "data": "AAAA", "mimeType": "audio/wav" },
                { "type": "resource_link", "uri": "file:///a.rs", "name": "a.rs" },
                { "type": "resource", "resource": { "uri": "file:///b.rs", "text": "two" } },
                { "type": "resource", "resource": { "uri": "file:///c.bin", "blob": "AAAA" } },
                { "type": "hologram" },
            ],
            "structuredContent": { "unused": true },
        });
        assert_eq!(
            outcome(&result),
            Outcome::ok(
                "one\n[image/png, 12 KB, not shown]\n[audio/wav, 1 KB, not shown]\nfile:///a.rs\n\
                 two\nfile:///c.bin [binary, 1 KB, not shown]\n[hologram content, not shown]"
                    .to_owned()
            )
        );
        // Structured content only without text; an error stays one.
        let structured = json!({ "resultType": "complete", "content": [], "structuredContent": { "t": 22.5 }, "isError": true });
        assert_eq!(outcome(&structured), Outcome::error(r#"{"t":22.5}"#));
        assert_eq!(outcome(&json!({})), Outcome::ok("(no output)".to_owned()));
        let asks = outcome(&json!({ "resultType": "input_required", "inputRequests": {} }));
        assert_eq!(
            asks,
            Outcome::error("the tool asked for input, which Director can't give yet")
        );
        assert!(outcome(&json!({ "resultType": "later" })).is_error);
    }

    /// A legacy server may ask things of its client: `ping` is answered, the rest refused; and it
    /// may say its tools changed.
    #[tokio::test]
    async fn a_legacy_servers_requests_are_answered_and_a_list_change_is_seen() {
        let (read, write, got) = fake(|message| {
            let id = &message["id"];
            match message["method"].as_str() {
                Some("server/discover") => vec![error(id, -32601, Value::Null)],
                Some("initialize") => vec![result(id, json!({ "protocolVersion": "2025-11-25", "capabilities": {} }))],
                Some("tools/list") => vec![
                    json!({ "jsonrpc": "2.0", "id": "p1", "method": "ping" }).to_string(),
                    json!({ "jsonrpc": "2.0", "id": 9, "method": "sampling/createMessage", "params": {} }).to_string(),
                    json!({ "jsonrpc": "2.0", "method": "notifications/tools/list_changed" }).to_string(),
                    result(id, json!({ "tools": [] })),
                ],
                _ => vec![],
            }
        });
        let client = within(Client::connect(read, write, PROBE_WAIT))
            .await
            .unwrap();
        assert!(!client.take_list_changed());
        within(client.list_tools()).await.unwrap();
        // Said before the list's answer, so read by now; and once only.
        assert!(client.take_list_changed());
        assert!(!client.take_list_changed());
        let deadline = tokio::time::Instant::now() + LIMIT;
        while got.lock().unwrap().len() < 6 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "{:?}",
                methods(&got)
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let got = got.lock().unwrap();
        assert_eq!(
            got[4],
            json!({ "jsonrpc": "2.0", "id": "p1", "result": {} })
        );
        assert_eq!(got[5]["id"], 9);
        assert_eq!(got[5]["error"]["code"], -32601);
    }

    #[tokio::test]
    async fn a_stopped_call_is_cancelled_at_the_server() {
        let (read, write, got) = fake(|message| match message["method"].as_str() {
            Some("server/discover") => vec![result(&message["id"], discover_result())],
            // It never answers a call.
            _ => vec![],
        });
        let client = within(Client::connect(read, write, PROBE_WAIT))
            .await
            .unwrap();
        let stop = tokio::time::sleep(Duration::from_millis(100));
        let ran = within(client.call_tool("slow", Map::new(), stop)).await;
        assert!(
            ran.is_error && ran.output.starts_with("stopped by the user"),
            "{ran:?}"
        );
        let deadline = tokio::time::Instant::now() + LIMIT;
        while got.lock().unwrap().len() < 3 {
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let got = got.lock().unwrap();
        assert_eq!(got[2]["method"], "notifications/cancelled");
        assert_eq!(got[2]["params"]["requestId"], got[1]["id"]);
    }

    /// A message over the cap closes the connection: the call waiting fails, and so does the next.
    #[tokio::test]
    async fn a_message_over_the_cap_closes_the_connection() {
        let (read, write, _) = fake(|message| match message["method"].as_str() {
            Some("server/discover") => vec![result(&message["id"], discover_result())],
            Some("tools/call") => vec!["x".repeat(MAX_LINE_BYTES + 1)],
            _ => vec![],
        });
        let client = within(Client::connect(read, write, PROBE_WAIT))
            .await
            .unwrap();
        let ran = within(client.call_tool("big", Map::new(), std::future::pending())).await;
        assert!(ran.is_error && ran.output.contains("over 16 MB"), "{ran:?}");
        assert!(client.closed().unwrap().contains("over 16 MB"));
        let again = within(client.list_tools()).await.unwrap_err();
        assert!(again.contains("over 16 MB"), "{again}");
    }

    /// A server that exited before the probe was written fails the write and closes its output;
    /// the write is noticed first here, as under load: the reason is still its output closing.
    /// One that only stopped reading is reported as the write failing.
    #[tokio::test]
    async fn a_server_that_exited_before_the_first_write_is_reported_as_its_output_closing() {
        let (client_end, server_end) = tokio::io::duplex(1 << 16);
        drop(server_end);
        let (read, write) = tokio::io::split(client_end);
        let why = within(Client::connect(read, write, PROBE_WAIT))
            .await
            .err()
            .unwrap();
        assert_eq!(why, "it stopped before it answered (its output closed)");
        let (input, server_input) = tokio::io::duplex(1 << 16);
        let (output, _server_output) = tokio::io::duplex(1 << 16);
        drop(server_input);
        let why = within(Client::connect(output, input, PROBE_WAIT))
            .await
            .err()
            .unwrap();
        assert_eq!(
            why,
            "it stopped before it answered (writing to it failed: broken pipe)"
        );
    }

    /// The server exiting mid-call: the call fails saying whether it ran is unknown.
    #[tokio::test]
    async fn a_server_that_exits_mid_call_fails_the_call() {
        let (client_end, server_end) = tokio::io::duplex(1 << 16);
        tokio::spawn(async move {
            let (read, mut write) = tokio::io::split(server_end);
            let mut lines = BufReader::new(read).lines();
            let discover: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            let answer = result(&discover["id"], discover_result()) + "\n";
            write.write_all(answer.as_bytes()).await.unwrap();
            // The call comes; it exits, dropping both streams.
            let _ = lines.next_line().await;
        });
        let (read, write) = tokio::io::split(client_end);
        let client = within(Client::connect(read, write, PROBE_WAIT))
            .await
            .unwrap();
        let ran = within(client.call_tool("echo", Map::new(), std::future::pending())).await;
        assert!(
            ran.is_error && ran.output.contains("whether the call ran is unknown"),
            "{ran:?}"
        );
    }
}
