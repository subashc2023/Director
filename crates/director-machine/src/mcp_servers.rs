//! The MCP servers a machine's owner runs there (`director-machine mcp add`), whose tools their
//! chats on this machine are offered (plans/mcp-on-machines.md). `Servers` starts each as a child
//! process the way shell commands start: the minimal environment plus the server's own `--env`,
//! its whole process tree killed when it stops. It tells the Director server what they offer
//! (`catalog`, under this module's limits), and runs a call (`Op::McpCall`) under the checks
//! `protocol::serve` applies to a `Run`: the config, the lock, and asking first.
//!
//! Only the `director-machine` program uses it, so what a server writes to its stderr goes to
//! that program's log, which stays on the machine.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::sync::{Notify, Semaphore, watch};

use crate::Outcome;
use crate::mcp::{Client, Era, Listed, ListedTool, MODERN};
use crate::protocol::{Answer, McpServer, McpTool, Shared};
use crate::shell::{self, Tree};

/// Most servers a machine runs.
pub const MAX_SERVERS: usize = 16;
/// Most tools a machine offers, from all its servers: each adds its schema to every request of
/// every chat on the machine.
const MAX_TOOLS: usize = 64;
/// Largest input schema offered, serialized.
const MAX_SCHEMA_BYTES: usize = 16 << 10;
/// Longest description offered, in characters; a longer one is cut.
const MAX_DESCRIPTION_CHARS: usize = 2_000;
/// Longest name offered: OpenAI's limit on a tool's name.
const MAX_NAME_CHARS: usize = 64;
/// Most bytes of a machine's tools together, serialized. With its problems (`MAX_PROBLEMS` of
/// `MAX_PROBLEM_CHARS` a server), a report stays under the 2 MB a Director server reads in one
/// message.
const MAX_TOOLS_BYTES: usize = 1_500_000;
/// Most problems reported for one server, and the longest, in characters.
const MAX_PROBLEMS: usize = 10;
const MAX_PROBLEM_CHARS: usize = 300;
/// Most calls to one server at once; more wait their turn.
const MAX_CALLS_PER_SERVER: usize = 4;
/// A server that stopped is started again on the next call, unless it started this recently: one
/// that dies at once isn't started on every call.
pub const RESTART_EVERY: Duration = Duration::from_secs(30);
/// How long a stopping server has to exit once its input is closed, before its tree is killed.
const STOP_WAIT: Duration = Duration::from_secs(2);
/// Longest line of a server's stderr logged as one; a longer one is logged in pieces.
const MAX_LOG_LINE_BYTES: u64 = 2_000;
/// Most cancels kept for calls that haven't started (`Calls::cancel`).
const MAX_EARLY_CANCELS: usize = 64;

/// One server as `mcp add` stores it in `machine.json`. Its `env` may hold secrets: it is never
/// printed or sent anywhere, which is why this has no `Debug`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct McpConfig {
    /// As resolved on PATH when added (`resolve_command`).
    pub command: PathBuf,
    #[serde(default)]
    pub args: Vec<String>,
    /// Added to the minimal environment shell commands get (`shell::allowed_env`).
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Where it runs; the home folder when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
}

/// Whether `name` can name a server: 1 to 20 lowercase letters, digits and `-`. It is part of
/// each of its tools' names (`mcp__<name>__<tool>`), which providers limit.
pub fn check_name(name: &str) -> Result<(), String> {
    let fits = (1..=20).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
    if fits {
        Ok(())
    } else {
        Err(format!(
            "{name:?} can't name an MCP server: use 1 to 20 lowercase letters, digits and -"
        ))
    }
}

/// `command` as the OS finds it: a path, resolved; a bare name, looked up on PATH as a shell
/// would, with PATHEXT's extensions on Windows (`npx` is `npx.cmd` there).
pub fn resolve_command(command: &str) -> Result<PathBuf, String> {
    let given = Path::new(command);
    if given.is_absolute() || given.components().count() > 1 {
        return dunce::canonicalize(given)
            .ok()
            .filter(|path| path.is_file())
            .ok_or_else(|| format!("{command} isn't a file"));
    }
    let names: Vec<String> = if cfg!(windows) && given.extension().is_none() {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_owned())
            .split(';')
            .filter(|extension| !extension.is_empty())
            .map(|extension| format!("{command}{extension}"))
            .collect()
    } else {
        vec![command.to_owned()]
    };
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
        .find(|candidate| runnable(candidate))
        .and_then(|found| dunce::canonicalize(found).ok())
        .ok_or_else(|| format!("{command} isn't on PATH; give its full path"))
}

/// Whether `path` is a file this user may run: on Unix, one with an execute bit.
fn runnable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// The MCP calls running on this machine, by their tool call's id, so Stop and the lock reach
/// them, as `shell::Shells` does for shells.
#[derive(Debug, Default)]
pub struct Calls {
    state: Mutex<CallsState>,
}

#[derive(Debug, Default)]
struct CallsState {
    running: HashMap<String, Arc<Notify>>,
    /// Calls cancelled before they started, newest last: a Stop's `Cancel` can be read before
    /// its `McpCall`.
    early: VecDeque<String>,
}

impl Calls {
    fn lock(&self) -> MutexGuard<'_, CallsState> {
        // Nothing that could panic runs while it is held.
        self.state
            .lock()
            .expect("the MCP calls' lock is never poisoned")
    }

    /// Stops the MCP call running for tool call `call_id`: its server is told to cancel it, and
    /// it answers that it was stopped. False when none runs; then the call, if it comes later,
    /// doesn't start (the last 64 such calls are remembered).
    pub fn cancel(&self, call_id: &str) -> bool {
        let mut state = self.lock();
        if let Some(stop) = state.running.get(call_id) {
            stop.notify_one();
            return true;
        }
        if state.early.len() == MAX_EARLY_CANCELS {
            state.early.pop_front();
        }
        state.early.push_back(call_id.to_owned());
        false
    }

    /// Stops every running MCP call: the program is stopping, or its lock closed.
    pub fn cancel_all(&self) {
        for stop in self.lock().running.values() {
            stop.notify_one();
        }
    }

    /// Notes call `call_id` as running; what stops it is notified. The error is its result: it
    /// was stopped before it started, or runs already.
    fn start(&self, call_id: &str) -> Result<Arc<Notify>, Outcome> {
        let mut state = self.lock();
        if let Some(at) = state.early.iter().position(|id| id == call_id) {
            state.early.remove(at);
            return Err(Outcome::error(
                "not run: stopped by the user before it started",
            ));
        }
        if state.running.contains_key(call_id) {
            return Err(Outcome::error("not run: this call is running already"));
        }
        let stop = Arc::new(Notify::new());
        state.running.insert(call_id.to_owned(), Arc::clone(&stop));
        Ok(stop)
    }

    fn end(&self, call_id: &str) {
        self.lock().running.remove(call_id);
    }
}

/// What a server listed when it last started, or why it lists nothing.
type Listing = Result<Listed, String>;

/// By offered name: the server's name and its own name for the tool.
type Offered = HashMap<String, (String, String)>;

/// The tools to offer from what each server listed, under this module's limits, for the
/// Director server (`FromMachine::Mcp`), and what each offered name calls. Servers come in name
/// order, and their tools in the order listed, so the first 64 are the ones offered.
fn catalog<'a>(
    listings: impl IntoIterator<Item = (&'a str, &'a Listing)>,
) -> (Vec<McpServer>, Offered) {
    let mut servers = Vec::new();
    let mut offered = Offered::new();
    let mut admitted = Admitted::default();
    for (name, listing) in listings {
        let mut report = McpServer {
            name: name.to_owned(),
            tools: Vec::new(),
            problems: Vec::new(),
        };
        match listing {
            Err(why) => report.problems.push(why.clone()),
            Ok(listed) => {
                report.problems.extend(listed.problems.iter().cloned());
                for tool in &listed.tools {
                    let checked = offer(name, tool).and_then(|offered_tool| {
                        admitted.admit(&offered_tool).map(|()| offered_tool)
                    });
                    match checked {
                        Ok(offered_tool) => {
                            let target = (name.to_owned(), tool.name.clone());
                            offered.insert(offered_tool.name.clone(), target);
                            report.tools.push(offered_tool);
                        }
                        Err(why) => report
                            .problems
                            .push(format!("{}: skipped: {why}", tool.name)),
                    }
                }
            }
        }
        cap_problems(&mut report.problems);
        servers.push(report);
    }
    (servers, offered)
}

/// A report as received (`FromMachine::Mcp`), held to the limits `catalog` applies, since a
/// receiver doesn't trust the sender's checks. A server whose name can't be one, one past the
/// first 16, or a second of a name is dropped. A tool is dropped, with a problem saying so, when
/// its name isn't one of its server's (`mcp__<server>__` and allowed characters, within 64), its
/// schema isn't one providers take, or it is past the limits on a machine's tools together.
/// Descriptions and problems are cut.
pub fn checked(servers: Vec<McpServer>) -> Vec<McpServer> {
    let mut kept: Vec<McpServer> = Vec::new();
    let mut admitted = Admitted::default();
    for mut server in servers {
        let repeated = kept.iter().any(|other| other.name == server.name);
        if check_name(&server.name).is_err() || kept.len() == MAX_SERVERS || repeated {
            continue;
        }
        let prefix = format!("mcp__{}__", server.name);
        for mut tool in std::mem::take(&mut server.tools) {
            cut_description(&mut tool.description);
            let named = tool.name.len() > prefix.len()
                && tool.name.len() <= MAX_NAME_CHARS
                && tool.name.starts_with(&prefix)
                && tool
                    .name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-');
            let fits = if named {
                check_schema(&tool.input_schema).and_then(|()| admitted.admit(&tool))
            } else {
                Err("its name isn't one of this server's tools".to_owned())
            };
            match fits {
                Ok(()) => server.tools.push(tool),
                Err(why) => server
                    .problems
                    .push(format!("{}: dropped: {why}", tool.name)),
            }
        }
        cap_problems(&mut server.problems);
        kept.push(server);
    }
    kept
}

/// The tools a report holds so far, for the limits on a machine's tools together.
#[derive(Default)]
struct Admitted {
    names: std::collections::HashSet<String>,
    bytes: usize,
}

impl Admitted {
    /// Takes `tool` if the report has room for it and no tool of its name.
    fn admit(&mut self, tool: &McpTool) -> Result<(), String> {
        if self.names.len() == MAX_TOOLS {
            return Err(format!("this machine offers {MAX_TOOLS} MCP tools at most"));
        }
        if self.names.contains(&tool.name) {
            return Err(format!(
                "it is offered as {}, the name of a tool before it",
                tool.name
            ));
        }
        let size = serde_json::to_string(tool)
            .expect("a tool always serializes")
            .len();
        if self.bytes + size > MAX_TOOLS_BYTES {
            return Err(format!(
                "this machine's MCP tools would be over {} MB together",
                MAX_TOOLS_BYTES as f64 / 1e6
            ));
        }
        self.bytes += size;
        self.names.insert(tool.name.clone());
        Ok(())
    }
}

/// `tool` of server `server` as offered: `mcp__<server>__<tool>`, its name's characters outside
/// `[A-Za-z0-9_-]` (which providers refuse) made `_`, its description cut. Why not, when its name
/// is too long or its schema isn't one providers take.
fn offer(server: &str, tool: &ListedTool) -> Result<McpTool, String> {
    if tool.name.is_empty() {
        return Err("it has no name".to_owned());
    }
    let mapped: String = tool
        .name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let name = format!("mcp__{server}__{mapped}");
    if name.len() > MAX_NAME_CHARS {
        return Err(format!(
            "offered as {name}, its name would be over {MAX_NAME_CHARS} characters"
        ));
    }
    check_schema(&tool.input_schema)?;
    let mut description = tool.description.clone().unwrap_or_default();
    cut_description(&mut description);
    Ok(McpTool {
        name,
        description,
        input_schema: tool.input_schema.clone(),
    })
}

/// Why `schema` isn't one providers take as a tool's input: not of type object, or too large.
fn check_schema(schema: &Value) -> Result<(), String> {
    if schema.get("type").and_then(Value::as_str) != Some("object") {
        return Err("its input schema isn't of type object, which models' APIs require".to_owned());
    }
    let size = schema.to_string().len();
    if size > MAX_SCHEMA_BYTES {
        return Err(format!(
            "its input schema is {} KB, over {} KB",
            size.div_ceil(1024),
            MAX_SCHEMA_BYTES >> 10
        ));
    }
    Ok(())
}

/// Cuts `description` to `MAX_DESCRIPTION_CHARS`, saying so.
fn cut_description(description: &mut String) {
    if let Some((end, _)) = description.char_indices().nth(MAX_DESCRIPTION_CHARS) {
        description.truncate(end);
        description.push_str(" [cut]");
    }
}

/// Keeps the first `MAX_PROBLEMS` of `problems`, the last saying how many more there were, each
/// cut to `MAX_PROBLEM_CHARS`.
fn cap_problems(problems: &mut Vec<String>) {
    if problems.len() > MAX_PROBLEMS {
        let more = problems.len() - (MAX_PROBLEMS - 1);
        problems.truncate(MAX_PROBLEMS - 1);
        problems.push(format!("and {more} more"));
    }
    for problem in problems {
        if let Some((end, _)) = problem.char_indices().nth(MAX_PROBLEM_CHARS) {
            problem.truncate(end);
            problem.push_str(" [cut]");
        }
    }
}

/// The MCP servers running here, and the tools they offer.
pub struct Servers {
    probe_wait: Duration,
    restart_every: Duration,
    inner: Mutex<Inner>,
    /// What the Director server is told: `None` until every server has been started once.
    catalog: watch::Sender<Option<Vec<McpServer>>>,
}

#[derive(Default)]
struct Inner {
    /// By name, as configured.
    servers: BTreeMap<String, Arc<Server>>,
    /// By offered name: the server and its own name for the tool.
    tools: HashMap<String, (Arc<Server>, String)>,
}

/// A configured server.
struct Server {
    name: String,
    config: McpConfig,
    /// Its process while it runs, held across a start, so a call waits for one.
    slot: tokio::sync::Mutex<Slot>,
    /// What it listed last; `None` until its first start ended.
    listing: Mutex<Option<Listing>>,
    /// Calls at once (`MAX_CALLS_PER_SERVER`).
    calls: Semaphore,
    /// Removed from the config: it isn't started again.
    removed: AtomicBool,
}

#[derive(Default)]
struct Slot {
    running: Option<Running>,
    /// When it last started.
    started: Option<Instant>,
}

/// A server's process and the connection to it.
struct Running {
    client: Arc<Client>,
    child: tokio::process::Child,
    tree: Tree,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Nothing that could panic runs while one is held.
    mutex
        .lock()
        .expect("an MCP servers' lock is never poisoned")
}

impl Servers {
    /// None running yet (`apply`). `probe_wait` is `mcp::PROBE_WAIT` and `restart_every`
    /// `RESTART_EVERY`, but in tests.
    pub fn new(probe_wait: Duration, restart_every: Duration) -> Arc<Self> {
        Arc::new(Self {
            probe_wait,
            restart_every,
            inner: Mutex::default(),
            catalog: watch::Sender::new(None),
        })
    }

    /// Runs the servers `configs` names from now on: one that is new or changed starts (a changed
    /// one after its old process stops), and one that is gone stops. A name that can't name a
    /// server, or one past the first 16, is skipped, saying so in the log. Spawns on the current
    /// tokio runtime.
    pub fn apply(self: &Arc<Self>, configs: &BTreeMap<String, McpConfig>) {
        let mut wanted = BTreeMap::new();
        for (name, config) in configs {
            if let Err(why) = check_name(name) {
                eprintln!("director-machine: {why}; it isn't started");
            } else if wanted.len() == MAX_SERVERS {
                eprintln!(
                    "director-machine: the MCP server {name} isn't started: a machine runs \
                     {MAX_SERVERS} at most"
                );
            } else {
                wanted.insert(name, config);
            }
        }
        let mut inner = lock(&self.inner);
        let gone: Vec<String> = inner
            .servers
            .iter()
            .filter(|(name, server)| {
                wanted
                    .get(name)
                    .is_none_or(|config| **config != server.config)
            })
            .map(|(name, _)| name.clone())
            .collect();
        for name in gone {
            if let Some(server) = inner.servers.remove(&name) {
                server.removed.store(true, Ordering::SeqCst);
                tokio::spawn(async move { server.stop().await });
            }
        }
        for (name, config) in wanted {
            if inner.servers.contains_key(name) {
                continue;
            }
            let server = Arc::new(Server {
                name: name.clone(),
                config: config.clone(),
                slot: tokio::sync::Mutex::default(),
                listing: Mutex::new(None),
                calls: Semaphore::new(MAX_CALLS_PER_SERVER),
                removed: AtomicBool::new(false),
            });
            inner.servers.insert(name.clone(), Arc::clone(&server));
            let servers = Arc::clone(self);
            tokio::spawn(async move {
                server
                    .slot
                    .lock()
                    .await
                    .start(&server, servers.probe_wait)
                    .await;
                servers.publish();
            });
        }
        drop(inner);
        self.publish();
    }

    /// What the Director server is to be told, as it changes: `None` until every server has been
    /// started once.
    pub fn catalog(&self) -> watch::Receiver<Option<Vec<McpServer>>> {
        self.catalog.subscribe()
    }

    /// Answers `Op::McpCall`, as `protocol::serve` answers a `Run`: refused while the config
    /// doesn't parse, `NeedsUnlock` while the machine is locked, refused for a tool this machine
    /// doesn't offer now or arguments that aren't a JSON object, `PolicyAsks` when `ask` and not
    /// `approved` (an MCP tool has no protected paths); else the call runs until it ends or
    /// `Op::Cancel` or the lock stops it.
    pub async fn serve_call(
        &self,
        shared: &Shared,
        call_id: &str,
        tool: &str,
        arguments: &str,
        ask: bool,
        approved: bool,
    ) -> Answer {
        let serving = match shared.serving() {
            Ok(serving) => serving,
            Err(why) => return Answer::Refused(why),
        };
        let locked = serving.limits.lock.as_ref();
        if locked.is_some_and(|lock| !lock.is_open(Instant::now())) {
            return Answer::NeedsUnlock;
        }
        let Some((server, name)) = lock(&self.inner).tools.get(tool).cloned() else {
            return Answer::Refused(format!(
                "this machine doesn't offer {tool} now: its MCP server was removed or changed"
            ));
        };
        let arguments = match serde_json::from_str(arguments) {
            Ok(Value::Object(arguments)) => arguments,
            Ok(_) => return Answer::Refused(format!("{tool}'s arguments must be a JSON object")),
            Err(err) => return Answer::Refused(format!("invalid arguments for {tool}: {err}")),
        };
        if ask && !approved {
            return Answer::PolicyAsks;
        }
        let stop = match shared.mcp_calls.start(call_id) {
            Ok(stop) => stop,
            Err(outcome) => return Answer::Ran(outcome),
        };
        let outcome = self.call(&server, &name, arguments, &stop).await;
        shared.mcp_calls.end(call_id);
        Answer::Ran(outcome)
    }

    /// Calls `server`'s tool `name`, starting the server again first if it stopped.
    async fn call(
        &self,
        server: &Server,
        name: &str,
        arguments: Map<String, Value>,
        stop: &Notify,
    ) -> Outcome {
        let stopped = stop.notified();
        tokio::pin!(stopped);
        let _turn = tokio::select! {
            turn = server.calls.acquire() => turn.expect("the semaphore is never closed"),
            () = &mut stopped => {
                return Outcome::error("not run: stopped by the user before it started");
            }
        };
        // A start isn't cut short by a Stop: half a start would leave a process behind.
        let client = server.client(self.probe_wait, self.restart_every).await;
        self.publish();
        let client = match client {
            Ok(client) => client,
            Err(why) => return Outcome::error(format!("not run: {why}")),
        };
        let outcome = client.call_tool(name, arguments, &mut stopped).await;
        if client.take_list_changed() && client.closed().is_none() {
            *lock(&server.listing) = Some(client.list_tools().await);
            self.publish();
        }
        outcome
    }

    /// Stops every server: the program is exiting.
    pub async fn stop_all(&self) {
        let servers = std::mem::take(&mut lock(&self.inner).servers);
        let mut stopping = tokio::task::JoinSet::new();
        for server in servers.into_values() {
            server.removed.store(true, Ordering::SeqCst);
            stopping.spawn(async move { server.stop().await });
        }
        while stopping.join_next().await.is_some() {}
    }

    /// Makes the catalog from what each server listed last, once every server has started once,
    /// and tells the Director server if it changed.
    fn publish(&self) {
        let mut inner = lock(&self.inner);
        let listings: Option<Vec<(String, Listing)>> = inner
            .servers
            .iter()
            .map(|(name, server)| Some((name.clone(), lock(&server.listing).clone()?)))
            .collect();
        let Some(listings) = listings else {
            return;
        };
        let (report, offered) = catalog(
            listings
                .iter()
                .map(|(name, listing)| (name.as_str(), listing)),
        );
        inner.tools = offered
            .into_iter()
            .filter_map(|(offered, (server, tool))| {
                let server = Arc::clone(inner.servers.get(&server)?);
                Some((offered, (server, tool)))
            })
            .collect();
        self.catalog.send_if_modified(|current| {
            if current.as_ref() == Some(&report) {
                return false;
            }
            *current = Some(report);
            true
        });
    }
}

impl Server {
    /// The connection to it, started again first if it stopped, unless it started less than
    /// `restart_every` ago. The error says why there is none, for the model.
    async fn client(
        &self,
        probe_wait: Duration,
        restart_every: Duration,
    ) -> Result<Arc<Client>, String> {
        let mut slot = self.slot.lock().await;
        if let Some(running) = &slot.running
            && running.client.closed().is_none()
        {
            return Ok(Arc::clone(&running.client));
        }
        let why = match slot.running.take() {
            Some(running) => {
                let why = running.client.closed().unwrap_or_default();
                running.stop().await;
                format!("the MCP server {} stopped ({why})", self.name)
            }
            None => match lock(&self.listing).as_ref() {
                Some(Err(why)) => format!("the MCP server {} isn't running: {why}", self.name),
                _ => format!("the MCP server {} isn't running", self.name),
            },
        };
        if self.removed.load(Ordering::SeqCst) {
            return Err(format!("the MCP server {} was removed", self.name));
        }
        if let Some(started) = slot.started
            && started.elapsed() < restart_every
        {
            let wait = restart_every - started.elapsed();
            return Err(format!(
                "{why}; it is started again at most once every {} s, so try again in {} s",
                restart_every.as_secs(),
                wait.as_secs() + 1
            ));
        }
        slot.start(self, probe_wait).await;
        match &slot.running {
            Some(running) => Ok(Arc::clone(&running.client)),
            None => match lock(&self.listing).as_ref() {
                Some(Err(why)) => Err(format!(
                    "the MCP server {} didn't start again: {why}",
                    self.name
                )),
                _ => Err(format!("the MCP server {} didn't start again", self.name)),
            },
        }
    }

    /// Stops its process, waiting for a start under way to end first.
    async fn stop(&self) {
        if let Some(running) = self.slot.lock().await.running.take() {
            running.stop().await;
            eprintln!("director-machine: stopped the MCP server {}", self.name);
        }
    }
}

impl Slot {
    /// Starts `server` and lists its tools; `server.listing` then says what it offers, or why
    /// nothing. One removed meanwhile isn't started.
    async fn start(&mut self, server: &Server, probe_wait: Duration) {
        if server.removed.load(Ordering::SeqCst) {
            return;
        }
        self.started = Some(Instant::now());
        let listing = match launch(&server.name, &server.config, probe_wait).await {
            Ok(running) => match running.client.list_tools().await {
                Ok(listed) => {
                    let speaks = match running.client.era() {
                        Era::Modern => MODERN,
                        Era::Legacy(version) => version.as_str(),
                    };
                    eprintln!(
                        "director-machine: started the MCP server {}, which speaks MCP {speaks}, \
                         offering {} tool(s)",
                        server.name,
                        listed.tools.len()
                    );
                    self.running = Some(running);
                    Ok(listed)
                }
                Err(why) => {
                    running.stop().await;
                    Err(why)
                }
            },
            Err(why) => Err(format!("didn't start: {why}")),
        };
        if let Err(why) = &listing {
            eprintln!("director-machine: the MCP server {}: {why}", server.name);
        }
        *lock(&server.listing) = Some(listing);
    }
}

impl Running {
    /// Closes its input, its cue to exit, then kills its tree: at once if it doesn't exit within
    /// `STOP_WAIT`, else whatever it left running. A call still running fails.
    async fn stop(self) {
        let Running {
            client,
            mut child,
            tree,
        } = self;
        // The writer closes its input once no call holds the client either.
        drop(client);
        if tokio::time::timeout(STOP_WAIT, child.wait()).await.is_err() {
            tree.kill();
            let _ = child.wait().await;
        }
        tree.kill();
    }
}

/// Starts server `name` as `config` says, and opens the connection to it. The error says why it
/// can't be used, for its owner.
async fn launch(name: &str, config: &McpConfig, probe_wait: Duration) -> Result<Running, String> {
    let cwd = match &config.cwd {
        Some(cwd) => cwd.clone(),
        None => std::env::home_dir().ok_or("there is no home folder to run it in")?,
    };
    let mut command = tokio::process::Command::new(&config.command);
    command
        .args(&config.args)
        .current_dir(&cwd)
        .env_clear()
        .envs(shell::allowed_env())
        .envs(&config.env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Should this task be dropped mid-start, the process goes with it.
        .kill_on_drop(true);
    // No console window pops up on the machine; elsewhere, its own process group, which the kill
    // takes whole.
    #[cfg(windows)]
    command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command
        .spawn()
        .map_err(|err| format!("couldn't start {}: {err}", config.command.display()))?;
    let tree = match tree_of(&child) {
        Ok(tree) => tree,
        Err(err) => {
            // Without its tree it couldn't be stopped: don't let it run.
            let _ = child.start_kill();
            let _ = child.wait().await;
            return Err(format!("couldn't start it stoppably: {err}"));
        }
    };
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        unreachable!("all three were piped");
    };
    tokio::spawn(log_stderr(name.to_owned(), stderr));
    match Client::connect(stdout, stdin, probe_wait).await {
        Ok(client) => Ok(Running {
            client: Arc::new(client),
            child,
            tree,
        }),
        Err(why) => {
            tree.kill();
            let _ = child.wait().await;
            Err(why)
        }
    }
}

#[cfg(windows)]
pub(crate) fn tree_of(child: &tokio::process::Child) -> io::Result<Tree> {
    let process = child
        .raw_handle()
        .ok_or_else(|| io::Error::other("it exited at once"))?;
    Tree::holding(process)
}

#[cfg(unix)]
pub(crate) fn tree_of(child: &tokio::process::Child) -> io::Result<Tree> {
    let pid = child
        .id()
        .ok_or_else(|| io::Error::other("it exited at once"))?;
    Tree::led_by(pid)
}

/// Writes what server `name` writes to its stderr to this program's log, line by line.
async fn log_stderr(name: String, stderr: tokio::process::ChildStderr) {
    let mut stderr = BufReader::new(stderr);
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = (&mut stderr)
            .take(MAX_LOG_LINE_BYTES)
            .read_until(b'\n', &mut line)
            .await;
        if !matches!(read, Ok(read) if read > 0) {
            return;
        }
        let text = String::from_utf8_lossy(line.trim_ascii_end());
        if !text.is_empty() {
            eprintln!("director-machine: MCP server {name}: {text}");
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::folders::Roots;
    use crate::lock::LockState;
    use crate::protocol::{self, Limits, Op};

    /// Every test's waits end within this.
    const LIMIT: Duration = Duration::from_secs(30);

    async fn within<T>(future: impl Future<Output = T>) -> T {
        tokio::time::timeout(LIMIT, future)
            .await
            .expect("the test finished in time")
    }

    /// `examples/fake_mcp.rs`, which `cargo test` builds beside this test binary.
    fn fake_mcp() -> PathBuf {
        let exe = std::env::current_exe().unwrap();
        let path = exe
            .parent()
            .and_then(Path::parent)
            .unwrap()
            .join("examples")
            .join(format!("fake_mcp{}", std::env::consts::EXE_SUFFIX));
        assert!(
            path.is_file(),
            "{} is missing: run these tests with `cargo test -p director-machine`, which builds \
             the examples",
            path.display()
        );
        path
    }

    fn config(env: &[(&str, &str)]) -> McpConfig {
        McpConfig {
            command: fake_mcp(),
            args: Vec::new(),
            env: env
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
            cwd: None,
        }
    }

    fn configs(servers: &[(&str, &McpConfig)]) -> BTreeMap<String, McpConfig> {
        servers
            .iter()
            .map(|(name, config)| ((*name).to_owned(), (*config).clone()))
            .collect()
    }

    /// The catalog once every server has started and it differs from `last`.
    async fn next_catalog(
        catalog: &mut watch::Receiver<Option<Vec<McpServer>>>,
        last: Option<&[McpServer]>,
    ) -> Vec<McpServer> {
        let changed = catalog.wait_for(|now| now.is_some() && now.as_deref() != last);
        within(changed).await.unwrap().clone().unwrap()
    }

    fn shared() -> (tempfile::TempDir, Shared) {
        let dir = tempfile::tempdir().unwrap();
        let shared = Shared::new(dunce::canonicalize(dir.path()).unwrap(), Roots::All);
        (dir, shared)
    }

    async fn call(
        servers: &Servers,
        shared: &Shared,
        call_id: &str,
        tool: &str,
        arguments: Value,
    ) -> Answer {
        let arguments = arguments.to_string();
        within(servers.serve_call(shared, call_id, tool, &arguments, false, false)).await
    }

    fn output(answer: Answer) -> Outcome {
        match answer {
            Answer::Ran(outcome) => outcome,
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn a_server_starts_lists_and_runs_a_call_asking_first_when_asked_to() {
        let servers = Servers::new(crate::mcp::PROBE_WAIT, Duration::ZERO);
        let mut catalog = servers.catalog();
        servers.apply(&configs(&[("fake", &config(&[]))]));
        let listed = next_catalog(&mut catalog, None).await;
        let names: Vec<&str> = listed[0]
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect();
        assert_eq!(
            names,
            [
                "mcp__fake__echo",
                "mcp__fake__env",
                "mcp__fake__pid",
                "mcp__fake__slow",
                "mcp__fake__crash",
                "mcp__fake__dotted_name"
            ]
        );
        assert!(listed[0].problems.is_empty(), "{:?}", listed[0].problems);
        let (_dir, shared) = shared();
        let ran = output(
            call(
                &servers,
                &shared,
                "c1",
                "mcp__fake__echo",
                json!({ "text": "hi" }),
            )
            .await,
        );
        assert_eq!(ran, Outcome::ok("hi".to_owned()));
        // The server's own name for a tool whose name was mapped.
        let ran = output(call(&servers, &shared, "c2", "mcp__fake__dotted_name", json!({})).await);
        assert_eq!(ran, Outcome::ok("dotted".to_owned()));
        // Asked to ask: nothing runs until approved.
        let asking = servers.serve_call(
            &shared,
            "c3",
            "mcp__fake__echo",
            r#"{"text":"a"}"#,
            true,
            false,
        );
        assert!(matches!(within(asking).await, Answer::PolicyAsks));
        let approved = servers.serve_call(
            &shared,
            "c3",
            "mcp__fake__echo",
            r#"{"text":"a"}"#,
            true,
            true,
        );
        assert_eq!(output(within(approved).await), Outcome::ok("a".to_owned()));
        // What it doesn't offer, or arguments that aren't an object, are refused.
        for (tool, arguments, says) in [
            ("mcp__fake__nope", "{}", "doesn't offer"),
            ("mcp__fake__echo", "[]", "must be a JSON object"),
            ("mcp__fake__echo", "{", "invalid arguments"),
        ] {
            match within(servers.serve_call(&shared, "c4", tool, arguments, false, true)).await {
                Answer::Refused(why) => assert!(why.contains(says), "{why}"),
                other => panic!("{other:?}"),
            }
        }
        // The server's own disk refuses MCP calls whatever they name.
        let op = Op::McpCall {
            call_id: "c5".to_owned(),
            tool: "mcp__fake__echo".to_owned(),
            arguments: "{}".to_owned(),
            ask: false,
            approved: true,
        };
        assert!(
            matches!(protocol::serve(op, &shared), Answer::Refused(why) if why.contains("owner's machines"))
        );
        servers.stop_all().await;
    }

    /// A command that isn't an MCP server (this test program, listing its tests and exiting) is
    /// reported as not started, saying why, and offers nothing.
    #[tokio::test]
    async fn a_command_that_isnt_a_server_is_reported_as_not_started() {
        let servers = Servers::new(crate::mcp::PROBE_WAIT, Duration::ZERO);
        let mut catalog = servers.catalog();
        let not_mcp = McpConfig {
            command: std::env::current_exe().unwrap(),
            args: vec!["--list".to_owned()],
            env: BTreeMap::new(),
            cwd: None,
        };
        servers.apply(&configs(&[("notmcp", &not_mcp)]));
        let listed = next_catalog(&mut catalog, None).await;
        assert!(listed[0].tools.is_empty());
        assert_eq!(
            listed[0].problems,
            ["didn't start: it stopped before it answered (its output closed)"]
        );
        servers.stop_all().await;
    }

    #[tokio::test]
    async fn the_server_gets_its_env_and_none_of_this_programs_other_variables() {
        let servers = Servers::new(crate::mcp::PROBE_WAIT, Duration::ZERO);
        let mut catalog = servers.catalog();
        servers.apply(&configs(&[("fake", &config(&[("FAKE_TOKEN", "t0k")]))]));
        next_catalog(&mut catalog, None).await;
        let (_dir, shared) = shared();
        let env = |name: &str| json!({ "name": name });
        let ran = output(call(&servers, &shared, "c1", "mcp__fake__env", env("FAKE_TOKEN")).await);
        assert_eq!(ran.output, "t0k");
        // Cargo gives this test process variables of its own; they don't reach the server.
        assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
        let ran = output(
            call(
                &servers,
                &shared,
                "c2",
                "mcp__fake__env",
                env("CARGO_MANIFEST_DIR"),
            )
            .await,
        );
        assert_eq!(ran.output, "(unset)");
        servers.stop_all().await;
    }

    #[tokio::test]
    async fn a_server_that_crashed_starts_again_on_the_next_call_but_not_too_often() {
        let (_dir, shared) = shared();
        for restart_every in [Duration::ZERO, Duration::from_secs(3600)] {
            let servers = Servers::new(crate::mcp::PROBE_WAIT, restart_every);
            let mut catalog = servers.catalog();
            servers.apply(&configs(&[("fake", &config(&[]))]));
            next_catalog(&mut catalog, None).await;
            let first = output(call(&servers, &shared, "c1", "mcp__fake__pid", json!({})).await);
            let crashed =
                output(call(&servers, &shared, "c2", "mcp__fake__crash", json!({})).await);
            assert!(
                crashed.is_error && crashed.output.contains("whether the call ran is unknown"),
                "{crashed:?}"
            );
            let again = output(call(&servers, &shared, "c3", "mcp__fake__pid", json!({})).await);
            if restart_every.is_zero() {
                assert!(!again.is_error, "{again:?}");
                assert_ne!(again.output, first.output, "a new process");
            } else {
                assert!(
                    again.is_error && again.output.contains("at most once every 3600 s"),
                    "{again:?}"
                );
            }
            servers.stop_all().await;
        }
    }

    #[tokio::test]
    async fn a_config_change_restarts_what_changed_and_stops_what_was_removed() {
        let dir = tempfile::tempdir().unwrap();
        let exited = dir.path().join("b-exited");
        let exit_file = exited.to_str().unwrap();
        let (a, b) = (config(&[]), config(&[("FAKE_MCP_EXIT_FILE", exit_file)]));
        let servers = Servers::new(crate::mcp::PROBE_WAIT, Duration::ZERO);
        let mut catalog = servers.catalog();
        servers.apply(&configs(&[("a", &a), ("b", &b)]));
        let first = next_catalog(&mut catalog, None).await;
        assert_eq!(first.len(), 2);
        let (_shared_dir, shared) = shared();
        let pid =
            async |tool: &str| output(call(&servers, &shared, "c", tool, json!({})).await).output;
        let (a_pid, b_pid) = (pid("mcp__a__pid").await, pid("mcp__b__pid").await);
        // b changes: it starts again; a doesn't.
        let mut changed_b = b.clone();
        changed_b.args.push("--changed".to_owned());
        servers.apply(&configs(&[("a", &a), ("b", &changed_b)]));
        let deadline = Instant::now() + LIMIT;
        while !exited.exists() {
            assert!(Instant::now() < deadline, "the old b didn't exit");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let deadline = Instant::now() + LIMIT;
        let new_b = loop {
            let answer = call(&servers, &shared, "c", "mcp__b__pid", json!({})).await;
            if let Answer::Ran(outcome) = answer
                && !outcome.is_error
            {
                break outcome.output;
            }
            assert!(Instant::now() < deadline, "the new b didn't start");
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_ne!(new_b, b_pid);
        assert_eq!(pid("mcp__a__pid").await, a_pid);
        // b is removed: it stops, and its tools are offered no more.
        std::fs::remove_file(&exited).unwrap();
        servers.apply(&configs(&[("a", &a)]));
        // b's restart listed the same tools, so the catalog didn't change until now.
        let last = next_catalog(&mut catalog, Some(&first)).await;
        assert_eq!(
            last.iter()
                .map(|server| server.name.as_str())
                .collect::<Vec<_>>(),
            ["a"]
        );
        let deadline = Instant::now() + LIMIT;
        while !exited.exists() {
            assert!(Instant::now() < deadline, "the removed b didn't exit");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(matches!(
            call(&servers, &shared, "c", "mcp__b__pid", json!({})).await,
            Answer::Refused(_)
        ));
        servers.stop_all().await;
    }

    /// Stop, the lock closing, and a lock that is closed: a call stops, or never starts.
    #[tokio::test]
    async fn stop_and_the_lock_stop_a_running_call_and_a_locked_machine_runs_none() {
        let servers = Servers::new(crate::mcp::PROBE_WAIT, Duration::ZERO);
        let mut catalog = servers.catalog();
        servers.apply(&configs(&[("fake", &config(&[]))]));
        next_catalog(&mut catalog, None).await;
        let (_dir, shared) = shared();
        let (lock, mut soft, _) = protocol::tests::locked(12);
        shared.reload(
            Roots::All,
            Limits {
                shell: true,
                lock: Some(lock),
            },
        );
        let slow = json!({ "seconds": 60 });
        assert!(matches!(
            call(&servers, &shared, "c1", "mcp__fake__slow", slow.clone()).await,
            Answer::NeedsUnlock
        ));
        assert!(matches!(
            protocol::tests::unlock(&shared, &mut soft),
            Answer::Lock(LockState::Unlocked { .. })
        ));
        for stopper in ["cancel", "lock"] {
            let started = Instant::now();
            let running = servers.serve_call(
                &shared,
                "c2",
                "mcp__fake__slow",
                r#"{"seconds":60}"#,
                false,
                false,
            );
            let stopping = async {
                tokio::time::sleep(Duration::from_millis(300)).await;
                let op = match stopper {
                    "cancel" => Op::Cancel {
                        call_id: "c2".to_owned(),
                    },
                    _ => Op::Lock,
                };
                protocol::serve(op, &shared)
            };
            let (ran, stopped) = within(async { tokio::join!(running, stopping) }).await;
            let ran = output(ran);
            assert!(
                ran.is_error && ran.output.starts_with("stopped by the user"),
                "{stopper}: {ran:?}"
            );
            assert!(started.elapsed() < Duration::from_secs(10), "{stopper}");
            match stopper {
                "cancel" => assert!(matches!(stopped, Answer::Cancelled(true))),
                _ => assert!(matches!(stopped, Answer::Lock(LockState::Locked))),
            }
        }
        // Locked again by the last: nothing runs.
        assert!(matches!(
            call(&servers, &shared, "c3", "mcp__fake__echo", json!({})).await,
            Answer::NeedsUnlock
        ));
        // A Stop read before its call keeps the call from starting.
        assert!(matches!(
            protocol::tests::unlock(&shared, &mut soft),
            Answer::Lock(LockState::Unlocked { .. })
        ));
        assert!(matches!(
            protocol::serve(
                Op::Cancel {
                    call_id: "c4".to_owned()
                },
                &shared
            ),
            Answer::Cancelled(false)
        ));
        let early = output(
            call(
                &servers,
                &shared,
                "c4",
                "mcp__fake__echo",
                json!({ "text": "x" }),
            )
            .await,
        );
        assert_eq!(
            early,
            Outcome::error("not run: stopped by the user before it started")
        );
        servers.stop_all().await;
    }

    #[test]
    fn tools_are_offered_under_mapped_names_within_the_limits() {
        let tool = |name: &str, schema: Value| ListedTool {
            name: name.to_owned(),
            description: Some("d".repeat(MAX_DESCRIPTION_CHARS + 1)),
            input_schema: schema,
        };
        let object = json!({ "type": "object" });
        let big = json!({ "type": "object", "description": "x".repeat(MAX_SCHEMA_BYTES) });
        let listed: Listing = Ok(Listed {
            tools: vec![
                tool("admin.tools.list", object.clone()),
                tool("admin_tools_list", object.clone()),
                tool(&"n".repeat(60), object.clone()),
                tool("array", json!({ "type": "array" })),
                tool("big", big),
            ],
            problems: vec!["a tool it lists can't be read: missing field".to_owned()],
        });
        let many: Listing = Ok(Listed {
            tools: (0..MAX_TOOLS)
                .map(|i| tool(&format!("t{i}"), object.clone()))
                .collect(),
            problems: Vec::new(),
        });
        let failed: Listing = Err("it didn't start: no such file".to_owned());
        let (servers, offered) = catalog([("a", &listed), ("b", &many), ("c", &failed)]);
        let a = &servers[0];
        assert_eq!(a.tools.len(), 1);
        assert_eq!(a.tools[0].name, "mcp__a__admin_tools_list");
        assert_eq!(
            offered["mcp__a__admin_tools_list"],
            ("a".to_owned(), "admin.tools.list".to_owned())
        );
        assert!(a.tools[0].description.ends_with(" [cut]"));
        assert_eq!(
            a.tools[0].description.chars().count(),
            MAX_DESCRIPTION_CHARS + 6
        );
        let says = |problem: &str, text: &str| assert!(problem.contains(text), "{problem}");
        says(&a.problems[0], "can't be read");
        says(
            &a.problems[1],
            "admin_tools_list: skipped: it is offered as mcp__a__admin_tools_list",
        );
        says(&a.problems[2], "over 64 characters");
        says(&a.problems[3], "isn't of type object");
        says(
            &a.problems[4],
            "big: skipped: its input schema is 17 KB, over 16 KB",
        );
        // 64 a machine: b's last is skipped.
        assert_eq!(servers[1].tools.len(), MAX_TOOLS - 1);
        says(
            &servers[1].problems[0],
            "t63: skipped: this machine offers 64 MCP tools at most",
        );
        assert_eq!(servers[2].problems, ["it didn't start: no such file"]);
        assert_eq!(offered.len(), MAX_TOOLS);
    }

    /// What a Director server receives is held to the limits again, whatever the machine sent.
    #[test]
    fn a_received_report_is_held_to_the_same_limits() {
        let object = json!({ "type": "object" });
        let tool = |name: &str, schema: &Value| McpTool {
            name: name.to_owned(),
            description: "d".repeat(MAX_DESCRIPTION_CHARS + 50),
            input_schema: schema.clone(),
        };
        let server = |name: &str, tools: Vec<McpTool>, problems: usize| McpServer {
            name: name.to_owned(),
            tools,
            problems: vec!["p".repeat(MAX_PROBLEM_CHARS + 100); problems],
        };
        let gh = vec![
            tool("mcp__gh__search", &object),
            tool("mcp__other__x", &object),
            tool("mcp__gh__a.b", &object),
            tool("mcp__gh__", &object),
            tool("mcp__gh__search", &object),
            tool("mcp__gh__list", &json!({ "type": "array" })),
        ];
        let mut received = vec![
            server("gh", gh, 0),
            server("Bad Name", vec![tool("mcp__Bad Name__x", &object)], 0),
            server("gh", Vec::new(), 0),
            server("noisy", Vec::new(), MAX_PROBLEMS + 2),
        ];
        received.extend((0..20).map(|i| server(&format!("s{i}"), Vec::new(), 0)));
        let kept = checked(received);
        assert_eq!(kept.len(), MAX_SERVERS);
        assert_eq!(
            (kept[0].name.as_str(), kept[1].name.as_str()),
            ("gh", "noisy")
        );
        let gh = &kept[0];
        assert_eq!(gh.tools.len(), 1);
        assert_eq!(gh.tools[0].name, "mcp__gh__search");
        assert_eq!(
            gh.tools[0].description.chars().count(),
            MAX_DESCRIPTION_CHARS + 6
        );
        let reasons: Vec<&str> = gh.problems.iter().map(String::as_str).collect();
        assert_eq!(
            reasons,
            [
                "mcp__other__x: dropped: its name isn't one of this server's tools",
                "mcp__gh__a.b: dropped: its name isn't one of this server's tools",
                "mcp__gh__: dropped: its name isn't one of this server's tools",
                "mcp__gh__search: dropped: it is offered as mcp__gh__search, the name of a tool \
                 before it",
                "mcp__gh__list: dropped: its input schema isn't of type object, which models' \
                 APIs require",
            ]
        );
        let noisy = &kept[1].problems;
        assert_eq!(noisy.len(), MAX_PROBLEMS);
        assert_eq!(noisy[MAX_PROBLEMS - 1], "and 3 more");
        assert_eq!(noisy[0].chars().count(), MAX_PROBLEM_CHARS + 6);
        // Many large tools: past the bytes a report may hold, the rest are dropped.
        let schema = json!({ "type": "object", "description": "x".repeat(MAX_SCHEMA_BYTES - 64) });
        let large: Vec<McpTool> = (0..MAX_TOOLS)
            .map(|i| McpTool {
                // Control characters are 6 bytes each, escaped.
                description: char::from(1u8).to_string().repeat(MAX_DESCRIPTION_CHARS),
                ..tool(&format!("mcp__big__t{i}"), &schema)
            })
            .collect();
        let big = &checked(vec![server("big", large, 0)])[0];
        assert!(
            big.tools.len() < MAX_TOOLS && big.tools.len() > MAX_TOOLS / 2,
            "{}",
            big.tools.len()
        );
        assert!(
            big.problems[0].contains("over 1.5 MB together"),
            "{}",
            big.problems[0]
        );
        let bytes = serde_json::to_string(&big.tools).unwrap().len();
        assert!(bytes <= MAX_TOOLS_BYTES + MAX_TOOLS, "{bytes}");
    }

    #[test]
    fn names_and_commands_are_checked_when_added() {
        for good in ["github", "a", "my-server-2", &"x".repeat(20)] {
            assert_eq!(check_name(good), Ok(()), "{good}");
        }
        for bad in ["", "GitHub", "my_server", "a.b", &"x".repeat(21)] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
        // A bare name is found on PATH, a path is resolved, and neither may be missing.
        let shell = if cfg!(windows) { "cmd" } else { "sh" };
        let found = resolve_command(shell).unwrap();
        assert!(
            found.is_absolute() && found.is_file(),
            "{}",
            found.display()
        );
        let exe = std::env::current_exe().unwrap();
        assert_eq!(
            resolve_command(exe.to_str().unwrap()).unwrap(),
            dunce::canonicalize(&exe).unwrap()
        );
        assert!(
            resolve_command("no-such-command-here")
                .unwrap_err()
                .contains("isn't on PATH")
        );
        assert!(
            resolve_command("./no/such/file")
                .unwrap_err()
                .contains("isn't a file")
        );
    }
}
