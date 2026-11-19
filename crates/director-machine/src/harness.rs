//! The coding CLIs a machine's owner lets their chats run there (`director-machine harness add`):
//! Claude Code and Codex, each signed in on this machine by the owner, in its own flow
//! (plans/subscription-workers.md). This module stores which program runs for each (`machine.json`'s
//! `harnesses`), asks each what it offers without calling a model (`probe`), and tells the
//! Director server (`FromMachine::Harnesses`). The protocol each CLI speaks is the server's
//! business: the machine never reads a CLI's sign-in, and reports no account detail.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::watch;
use ts_rs::TS;

use crate::shell;

/// How long a probe may take, all its steps together.
pub const PROBE_WAIT: Duration = Duration::from_secs(30);
/// Longest line read from a CLI; a longer one ends what reads it.
pub const MAX_LINE_BYTES: usize = 8 << 20;
/// Most models reported for one harness, and the most effort levels for one model.
const MAX_MODELS: usize = 64;
const MAX_EFFORTS: usize = 10;
/// Longest version, model id, label and effort level reported, in characters.
const MAX_VERSION_CHARS: usize = 40;
const MAX_ID_CHARS: usize = 100;
const MAX_LABEL_CHARS: usize = 100;
const MAX_EFFORT_CHARS: usize = 20;
/// Most problems and warnings reported for one harness, and the longest, in characters.
const MAX_NOTES: usize = 10;
const MAX_NOTE_CHARS: usize = 300;

/// A CLI the machine can run for a chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum HarnessKind {
    Claude,
    Codex,
}

impl HarnessKind {
    pub const ALL: [HarnessKind; 2] = [HarnessKind::Claude, HarnessKind::Codex];

    /// Its name in commands and `machine.json`, and the program looked for on PATH.
    pub fn name(self) -> &'static str {
        match self {
            HarnessKind::Claude => "claude",
            HarnessKind::Codex => "codex",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            HarnessKind::Claude => "Claude Code",
            HarnessKind::Codex => "Codex",
        }
    }

    pub fn parse(name: &str) -> Option<HarnessKind> {
        HarnessKind::ALL
            .into_iter()
            .find(|kind| kind.name() == name)
    }
}

/// One harness as `harness add` stores it in `machine.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HarnessConfig {
    /// The program, as resolved when added: found on PATH, or given with `--program`.
    pub program: PathBuf,
}

/// What a machine tells its server about a harness it offers (`FromMachine::Harnesses`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct HarnessReport {
    pub kind: HarnessKind,
    /// As the CLI reported it ("2.1.316"); empty when it couldn't be asked.
    pub version: String,
    /// Its models, as its own handshake listed them; empty when it couldn't be asked.
    pub models: Vec<HarnessModel>,
    /// Why it can't run now, for its owner: not signed in, the probe timed out, Codex's Windows
    /// sandbox isn't set up. Never the account's name or email.
    pub problems: Vec<String>,
    /// What its owner should know though it runs: Codex's own rules let some commands run
    /// without asking Director. A server too old to know it skips it.
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct HarnessModel {
    /// What the CLI's `--model` / `model` takes: "opus", "gpt-5.6-terra".
    pub id: String,
    pub label: String,
    /// Its effort levels, e.g. ["low", "medium", "high", "xhigh", "max"].
    pub efforts: Vec<String>,
}

/// `reports` held to this module's limits, one per kind (the first): a machine's checks aren't
/// trusted by its server, which calls this on what it reads.
pub fn checked(reports: Vec<HarnessReport>) -> Vec<HarnessReport> {
    let mut by_kind = BTreeMap::new();
    for report in reports {
        by_kind.entry(report.kind).or_insert(HarnessReport {
            kind: report.kind,
            version: cut(&report.version, MAX_VERSION_CHARS),
            models: report
                .models
                .into_iter()
                .filter(|model| !model.id.is_empty() && model.id.chars().count() <= MAX_ID_CHARS)
                .take(MAX_MODELS)
                .map(|model| HarnessModel {
                    label: cut(&model.label, MAX_LABEL_CHARS),
                    efforts: model
                        .efforts
                        .iter()
                        .filter(|effort| effort.chars().count() <= MAX_EFFORT_CHARS)
                        .take(MAX_EFFORTS)
                        .cloned()
                        .collect(),
                    id: model.id,
                })
                .collect(),
            problems: notes(report.problems),
            warnings: notes(report.warnings),
        });
    }
    by_kind.into_values().collect()
}

fn notes(notes: Vec<String>) -> Vec<String> {
    notes
        .iter()
        .take(MAX_NOTES)
        .map(|note| cut(note, MAX_NOTE_CHARS))
        .collect()
}

fn cut(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

/// The harnesses a running program offers, and what the server is told of them.
pub struct Harnesses {
    inner: Mutex<BTreeMap<HarnessKind, Probed>>,
    /// What the Director server is told: `None` until every harness has been probed once.
    reports: watch::Sender<Option<Vec<HarnessReport>>>,
}

struct Probed {
    config: HarnessConfig,
    /// `None` while its first probe runs.
    probe: Option<Probe>,
}

/// What a harness runs as: its program, and for Codex the MCP servers to turn off.
#[derive(Clone, Debug, PartialEq)]
pub struct Runnable {
    pub program: PathBuf,
    pub mcp_off: Vec<String>,
}

impl Harnesses {
    pub fn new() -> Arc<Self> {
        let reports = watch::Sender::new(None);
        Arc::new(Self {
            inner: Mutex::default(),
            reports,
        })
    }

    /// Offers the harnesses `configs` names from now on: one that is new or whose program
    /// changed is probed again, in the background. Spawns on the current tokio runtime.
    pub fn apply(self: &Arc<Self>, configs: &BTreeMap<HarnessKind, HarnessConfig>) {
        let mut inner = self.lock();
        inner.retain(|kind, probed| configs.get(kind) == Some(&probed.config));
        for (kind, config) in configs {
            if inner.contains_key(kind) {
                continue;
            }
            inner.insert(
                *kind,
                Probed {
                    config: config.clone(),
                    probe: None,
                },
            );
            let (harnesses, kind, config) = (Arc::clone(self), *kind, config.clone());
            tokio::spawn(async move {
                let found = probe(kind, &config.program, PROBE_WAIT).await;
                let report = &found.report;
                eprintln!(
                    "director-machine: offering {} {} ({} models)",
                    kind.label(),
                    report.version,
                    report.models.len()
                );
                for note in report.problems.iter().chain(&report.warnings) {
                    eprintln!("director-machine: {}: {note}", kind.label());
                }
                let mut inner = harnesses.lock();
                if let Some(probed) = inner.get_mut(&kind)
                    && probed.config == config
                {
                    probed.probe = Some(found);
                }
                drop(inner);
                harnesses.publish();
            });
        }
        drop(inner);
        self.publish();
    }

    /// Offering `kind` as `program`, as probed already with nothing found: for tests that run
    /// a fake CLI.
    #[cfg(test)]
    pub(crate) fn offering(kind: HarnessKind, program: PathBuf) -> Arc<Self> {
        let harnesses = Self::new();
        let report = HarnessReport {
            kind,
            version: String::new(),
            models: Vec::new(),
            problems: Vec::new(),
            warnings: Vec::new(),
        };
        harnesses.lock().insert(
            kind,
            Probed {
                config: HarnessConfig { program },
                probe: Some(Probe {
                    report,
                    mcp_servers: Vec::new(),
                }),
            },
        );
        harnesses
    }

    pub fn reports(&self) -> watch::Receiver<Option<Vec<HarnessReport>>> {
        self.reports.subscribe()
    }

    /// How `kind` runs, if it's offered here: `None` too while its first probe runs.
    pub fn runnable(&self, kind: HarnessKind) -> Option<Runnable> {
        let inner = self.lock();
        let probed = inner.get(&kind)?;
        Some(Runnable {
            program: probed.config.program.clone(),
            mcp_off: probed.probe.as_ref()?.mcp_servers.clone(),
        })
    }

    /// Tells the server what is offered, once every harness has been probed, if that changed.
    fn publish(&self) {
        let reports: Option<Vec<HarnessReport>> = self
            .lock()
            .values()
            .map(|probed| Some(probed.probe.as_ref()?.report.clone()))
            .collect();
        if let Some(reports) = reports {
            self.reports.send_if_modified(|told| {
                let changed = told.as_ref() != Some(&reports);
                *told = Some(reports);
                changed
            });
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<HarnessKind, Probed>> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// The environment a harness gets: a shell command's (`shell::allowed_env`), and where its CLI
/// keeps its config and sign-in when the owner moved it: the names of folders, not secrets.
pub fn harness_env() -> Vec<(OsString, OsString)> {
    let mut env = shell::allowed_env();
    for name in ["CLAUDE_CONFIG_DIR", "CODEX_HOME"] {
        if let Some(value) = std::env::var_os(name) {
            env.push((name.into(), value));
        }
    }
    env
}

/// What a probe found: the report, and for Codex the MCP servers its own config names, which
/// a harness runs with turned off (`codex_arguments`).
pub struct Probe {
    pub report: HarnessReport,
    pub mcp_servers: Vec<String>,
}

/// Asks the CLI at `program` what it offers, calling no model: its version, models, whether
/// it's signed in, and for Codex whether its sandbox is ready, which MCP servers its config
/// names, and whether its own rules let commands run unasked. Takes `wait` at most
/// (`PROBE_WAIT`).
pub async fn probe(kind: HarnessKind, program: &Path, wait: Duration) -> Probe {
    let mut probe = Probe {
        report: HarnessReport {
            kind,
            version: String::new(),
            models: Vec::new(),
            problems: Vec::new(),
            warnings: Vec::new(),
        },
        mcp_servers: Vec::new(),
    };
    let asked = tokio::time::timeout(wait, async {
        match kind {
            HarnessKind::Claude => probe_claude(program, &mut probe.report).await,
            HarnessKind::Codex => probe_codex(program, &mut probe).await,
        }
    })
    .await;
    let report = &mut probe.report;
    match asked {
        Ok(Ok(())) => {}
        Ok(Err(why)) => report.problems.push(why),
        Err(_) => report.problems.push(format!(
            "{} didn't answer within {} s",
            program.display(),
            wait.as_secs()
        )),
    }
    probe
}

const NOT_SIGNED_IN: &str = "isn't signed in here: sign in as the user director-machine runs as";

async fn probe_claude(program: &Path, report: &mut HarnessReport) -> Result<(), String> {
    // `auth status` prints JSON and exits 1 when signed out, so its output decides, not its code.
    // It pretty-prints: one value over many lines, which `read_all` reads whole.
    let status = Converse::start(program, &["auth", "status"]).await?;
    let signed_in = status
        .read_all()
        .await?
        .iter()
        .any(|value| value["loggedIn"] == true);
    if !signed_in {
        report
            .problems
            .push(format!("Claude Code {NOT_SIGNED_IN} (`claude auth login`)"));
    }
    let mut handshake = Converse::start(
        program,
        &[
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--restricted",
            "--strict-mcp-config",
            "--no-session-persistence",
        ],
    )
    .await?;
    let request = json!({
        "type": "control_request",
        "request_id": "probe",
        "request": {"subtype": "initialize"},
    });
    handshake.write(&request).await?;
    let answer = handshake
        .read_until(|line| line["type"] == "control_response")
        .await?;
    handshake.stop().await;
    read_claude(report, &answer)
}

/// Fills `report` from Claude Code's answer to `initialize`.
fn read_claude(report: &mut HarnessReport, answer: &Value) -> Result<(), String> {
    let response = &answer["response"]["response"];
    if answer["response"]["subtype"] != "success" {
        return Err(format!(
            "Claude Code refused its handshake: {}",
            cut(&answer["response"]["error"].to_string(), MAX_NOTE_CHARS)
        ));
    }
    report.version = response["claude_code_version"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    report.models = response["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|model| {
            Some(HarnessModel {
                id: model["value"].as_str()?.to_owned(),
                label: model["displayName"].as_str().unwrap_or_default().to_owned(),
                efforts: strings(&model["supportedEffortLevels"]),
            })
        })
        .collect();
    Ok(())
}

async fn probe_codex(program: &Path, probe: &mut Probe) -> Result<(), String> {
    let mut server = Converse::start_owned(program, &codex_arguments(&[])).await?;
    let mut requests = vec![
        json!({"id": 1, "method": "initialize",
               "params": {"clientInfo": {"name": "director", "version": env!("CARGO_PKG_VERSION")}}}),
        json!({"method": "initialized"}),
        json!({"id": 2, "method": "model/list", "params": {}}),
        json!({"id": 3, "method": "account/read", "params": {}}),
        json!({"id": 4, "method": "config/read", "params": {}}),
    ];
    if cfg!(windows) {
        requests.push(json!({"id": 5, "method": "windowsSandbox/readiness"}));
    }
    let asked = requests
        .iter()
        .filter(|request| request.get("id").is_some())
        .count();
    for request in &requests {
        server.write(request).await?;
    }
    let mut answers = BTreeMap::new();
    while answers.len() < asked {
        let line = server
            .read_until(|line| line.get("id").is_some() && line.get("method").is_none())
            .await?;
        answers.insert(line["id"].as_u64().unwrap_or_default(), line);
    }
    server.stop().await;
    read_codex(probe, &answers);
    let allowed = codex_allow_rules();
    if allowed > 0 {
        probe.report.warnings.push(format!(
            "Codex's own rules allow {allowed} command pattern(s) to run without asking \
             Director, its policy or its sentinel"
        ));
    }
    Ok(())
}

/// Fills `probe` from Codex's answers, by request id: 1 `initialize`, 2 `model/list`,
/// 3 `account/read`, 4 `config/read`, and 5 `windowsSandbox/readiness` on Windows.
fn read_codex(probe: &mut Probe, answers: &BTreeMap<u64, Value>) {
    if let Some(error) = answers.values().find_map(|answer| answer.get("error")) {
        probe.report.problems.push(format!(
            "Codex refused a question: {}",
            cut(&error.to_string(), MAX_NOTE_CHARS)
        ));
        return;
    }
    let result = |id: u64| {
        answers
            .get(&id)
            .map_or(&Value::Null, |answer| &answer["result"])
    };
    let report = &mut probe.report;
    // "director/0.153.4 (Windows 10.0.26200; x86_64) …": the CLI's version follows the name.
    let agent = result(1)["userAgent"].as_str().unwrap_or_default();
    report.version = agent
        .split_once('/')
        .map(|(_, rest)| rest.split(' ').next().unwrap_or_default().to_owned())
        .unwrap_or_default();
    report.models = result(2)["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|model| model["hidden"] != true)
        .filter_map(|model| {
            Some(HarnessModel {
                id: model["id"].as_str()?.to_owned(),
                label: model["displayName"].as_str().unwrap_or_default().to_owned(),
                efforts: model["supportedReasoningEfforts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|effort| Some(effort["reasoningEffort"].as_str()?.to_owned()))
                    .collect(),
            })
        })
        .collect();
    if result(3)["account"].is_null() {
        report
            .problems
            .push(format!("Codex {NOT_SIGNED_IN} (`codex login`)"));
    }
    // Only names that are bare TOML keys go on a command line; Codex's config allows no others
    // without quoting, which `-c` doesn't take.
    probe.mcp_servers = result(4)["config"]["mcp_servers"]
        .as_object()
        .into_iter()
        .flat_map(|servers| servers.keys())
        .filter(|name| {
            !name.is_empty()
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
        })
        .cloned()
        .collect();
    if answers.contains_key(&5) {
        let status = result(5)["status"].as_str().unwrap_or_default();
        if status != "ready" {
            report.problems.push(format!(
                "Codex's Windows sandbox isn't ready ({status}): start Codex once as the user \
                 director-machine runs as, and set it up there"
            ));
        }
    }
}

/// `codex app-server`'s arguments: plugins, connected apps, hooks and the turn-end notifier off,
/// and the MCP servers named in `mcp_off` (as Codex's own config names them) too.
pub fn codex_arguments(mcp_off: &[String]) -> Vec<String> {
    let mut arguments = vec!["app-server".to_owned()];
    let mut set = |setting: String| {
        arguments.push("-c".to_owned());
        arguments.push(setting);
    };
    for setting in [
        "features.plugins=false",
        "features.apps=false",
        "features.hooks=false",
        "notify=[]",
    ] {
        set(setting.to_owned());
    }
    for name in mcp_off {
        set(format!("mcp_servers.{name}.enabled=false"));
    }
    arguments
}

/// How many "allow" rules Codex's own rule files hold (`$CODEX_HOME/rules/*.rules`): commands
/// matching them run without Codex asking anyone. A count of the text, for a warning only.
fn codex_allow_rules() -> usize {
    let home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join(".codex")));
    let Some(Ok(entries)) = home.map(|home| std::fs::read_dir(home.join("rules"))) else {
        return 0;
    };
    let allow = regex::Regex::new(r#"decision\s*=\s*"allow""#).expect("a valid pattern");
    entries
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "rules"))
        .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
        .map(|text| allow.find_iter(&text).count())
        .sum()
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| Some(item.as_str()?.to_owned()))
        .collect()
}

/// A CLI run for a probe: JSON lines in and out, its whole tree killed when it stops.
struct Converse {
    child: tokio::process::Child,
    tree: shell::Tree,
    input: Option<tokio::process::ChildStdin>,
    output: BufReader<tokio::process::ChildStdout>,
}

impl Converse {
    async fn start(program: &Path, arguments: &[&str]) -> Result<Converse, String> {
        Self::start_owned(
            program,
            &arguments
                .iter()
                .map(|arg| (*arg).to_owned())
                .collect::<Vec<_>>(),
        )
        .await
    }

    async fn start_owned(program: &Path, arguments: &[String]) -> Result<Converse, String> {
        let home = std::env::home_dir().ok_or("there is no home folder to run it in")?;
        let mut command = spawnable(program, arguments, &home);
        command.stderr(Stdio::null());
        let mut child = command
            .spawn()
            .map_err(|err| format!("couldn't start {}: {err}", program.display()))?;
        let tree = match crate::mcp_servers::tree_of(&child) {
            Ok(tree) => tree,
            Err(err) => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                return Err(format!("couldn't start it stoppably: {err}"));
            }
        };
        let (Some(input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
            unreachable!("both were piped");
        };
        Ok(Converse {
            child,
            tree,
            input: Some(input),
            output: BufReader::new(output),
        })
    }

    async fn write(&mut self, message: &Value) -> Result<(), String> {
        let input = self.input.as_mut().ok_or("its input is closed")?;
        let mut line = message.to_string();
        line.push('\n');
        input
            .write_all(line.as_bytes())
            .await
            .map_err(|err| format!("writing to it failed: {err}"))
    }

    /// The next line that parses as JSON and that `wanted` takes; lines that don't parse, or
    /// that it doesn't take, are skipped.
    async fn read_until(&mut self, wanted: impl Fn(&Value) -> bool) -> Result<Value, String> {
        loop {
            let line = read_line(&mut self.output)
                .await?
                .ok_or("it ended without answering")?;
            if let Ok(value) = serde_json::from_slice::<Value>(&line)
                && wanted(&value)
            {
                return Ok(value);
            }
        }
    }

    /// Everything it prints until it exits, closing its input first: each line that parses as
    /// JSON, then the whole output as one value if it parses so.
    async fn read_all(mut self) -> Result<Vec<Value>, String> {
        self.input = None;
        let mut whole = Vec::new();
        let mut values = Vec::new();
        while let Some(line) = read_line(&mut self.output).await? {
            if let Ok(value) = serde_json::from_slice::<Value>(&line) {
                values.push(value);
            }
            whole.extend_from_slice(&line);
            whole.push(b'\n');
            if whole.len() > MAX_LINE_BYTES {
                return Err("it printed more than 8 MiB".to_owned());
            }
        }
        if let Ok(value) = serde_json::from_slice::<Value>(&whole) {
            values.push(value);
        }
        self.stop().await;
        Ok(values)
    }

    /// Closes its input and gives it a moment to exit; then kills its tree.
    async fn stop(mut self) {
        self.input = None;
        if tokio::time::timeout(Duration::from_secs(2), self.child.wait())
            .await
            .is_err()
        {
            self.tree.kill();
            let _ = self.child.wait().await;
        }
    }
}

/// A probe given up on (its time ran out) leaves nothing running: on Unix, killing the child
/// alone would leave what it started.
impl Drop for Converse {
    fn drop(&mut self) {
        self.tree.kill();
    }
}

/// `program` with `arguments`, ready to spawn in `cwd`: piped, the harness environment only, no
/// console window on Windows, its own process group elsewhere, killed if dropped.
pub fn spawnable(program: &Path, arguments: &[String], cwd: &Path) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(program);
    command
        .args(arguments)
        .current_dir(cwd)
        .env_clear()
        .envs(harness_env())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    #[cfg(unix)]
    command.process_group(0);
    command
}

/// One line of `reader` without its newline (and `\r`), or `None` at its end. A line longer than
/// `MAX_LINE_BYTES` is an error: what reads it stops.
pub async fn read_line(
    reader: &mut (impl AsyncBufReadExt + Unpin),
) -> Result<Option<Vec<u8>>, String> {
    let mut line = Vec::new();
    loop {
        let buffer = reader
            .fill_buf()
            .await
            .map_err(|err| format!("reading its output failed: {err}"))?;
        if buffer.is_empty() {
            return Ok((!line.is_empty()).then_some(line));
        }
        let (taken, ended) = match buffer.iter().position(|byte| *byte == b'\n') {
            Some(at) => (at + 1, true),
            None => (buffer.len(), false),
        };
        line.extend_from_slice(&buffer[..taken]);
        reader.consume(taken);
        if line.len() > MAX_LINE_BYTES + 1 {
            return Err("it wrote a line longer than 8 MiB".to_owned());
        }
        if ended {
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            return Ok(Some(line));
        }
    }
}

/// Every line `reader` holds, as `read_line` reads them.
#[cfg(test)]
async fn lines_of(mut reader: impl tokio::io::AsyncRead + Unpin) -> Result<Vec<Vec<u8>>, String> {
    let mut reader = BufReader::new(&mut reader);
    let mut lines = Vec::new();
    while let Some(line) = read_line(&mut reader).await? {
        lines.push(line);
    }
    Ok(lines)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Writes `text` to `path` as an executable script through a `sh` of its own. Written from
    /// this process, it could fail to start with "Text file busy" (ETXTBSY): a child another test
    /// forks while the file is open for writing keeps a copy of that handle until it execs, and
    /// Linux won't run a file open for writing. Nothing forks from the `sh` but its own commands.
    #[cfg(unix)]
    pub(crate) fn write_script(path: &Path, text: &str) {
        use std::io::Write;
        let mut sh = std::process::Command::new("/bin/sh")
            .args(["-c", r#"cat > "$0" && chmod 755 "$0""#])
            .arg(path)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        sh.stdin.take().unwrap().write_all(text.as_bytes()).unwrap();
        assert!(sh.wait().unwrap().success(), "couldn't write {path:?}");
    }

    #[tokio::test]
    async fn lines_are_split_without_their_endings_and_a_long_one_is_refused() {
        let lines = lines_of(&b"one\r\ntwo\n\nlast"[..]).await.unwrap();
        assert_eq!(lines, [&b"one"[..], b"two", b"", b"last"]);
        let long = vec![b'x'; MAX_LINE_BYTES + 2];
        let err = lines_of(&long[..]).await.unwrap_err();
        assert!(err.contains("8 MiB"), "{err}");
    }

    #[test]
    fn reports_are_held_to_the_limits_one_per_kind() {
        let model = |id: &str| HarnessModel {
            id: id.to_owned(),
            label: "L".repeat(500),
            efforts: vec!["low".to_owned(), "x".repeat(50)],
        };
        let report = HarnessReport {
            kind: HarnessKind::Claude,
            version: "9".repeat(100),
            models: vec![model("opus"), model(""), model(&"m".repeat(101))],
            problems: (0..20).map(|n| format!("{n}{}", "p".repeat(400))).collect(),
            warnings: Vec::new(),
        };
        let second = HarnessReport {
            version: "second".to_owned(),
            ..report.clone()
        };
        let checked = checked(vec![report, second]);
        assert_eq!(checked.len(), 1);
        let only = &checked[0];
        assert_eq!(only.version.len(), MAX_VERSION_CHARS);
        assert_eq!(only.models.len(), 1);
        assert_eq!(only.models[0].label.len(), MAX_LABEL_CHARS);
        assert_eq!(only.models[0].efforts, ["low"]);
        assert_eq!(only.problems.len(), MAX_NOTES);
        assert!(
            only.problems
                .iter()
                .all(|p| p.chars().count() == MAX_NOTE_CHARS)
        );
    }

    #[test]
    fn claude_code_reports_its_version_and_models_from_its_handshake() {
        // As Claude Code 2.1.316 answered (`initialize`), cut to two models.
        let answer = json!({"type": "control_response", "response": {
        "subtype": "success", "request_id": "probe", "response": {
            "claude_code_version": "2.1.316",
            "account": {"email": "user@example.com"},
            "models": [
                {"value": "opus", "resolvedModel": "claude-opus-5-5", "displayName": "Opus 5.5",
                 "supportsEffort": true,
                 "supportedEffortLevels": ["low", "medium", "high", "xhigh", "max"]},
                {"value": "claude-haiku-4-5-20251001", "displayName": "Haiku 4.5"},
            ]}}});
        let mut report = empty(HarnessKind::Claude);
        read_claude(&mut report, &answer).unwrap();
        assert_eq!(report.version, "2.1.316");
        assert_eq!(
            report.models,
            [
                HarnessModel {
                    id: "opus".to_owned(),
                    label: "Opus 5.5".to_owned(),
                    efforts: ["low", "medium", "high", "xhigh", "max"]
                        .map(str::to_owned)
                        .into(),
                },
                HarnessModel {
                    id: "claude-haiku-4-5-20251001".to_owned(),
                    label: "Haiku 4.5".to_owned(),
                    efforts: Vec::new(),
                },
            ]
        );
        assert!(!format!("{report:?}").contains("example.com"));
        let refused = json!({"type": "control_response",
            "response": {"subtype": "error", "request_id": "probe", "error": "no"}});
        let err = read_claude(&mut empty(HarnessKind::Claude), &refused).unwrap_err();
        assert!(err.contains("refused its handshake"), "{err}");
    }

    #[test]
    fn codex_reports_its_models_sign_in_sandbox_and_mcp_servers() {
        // As Codex 0.153.4 answered, cut down.
        let answers = |account: Value, sandbox: &str| {
            BTreeMap::from([
                (
                    1,
                    json!({"id": 1, "result": {
                    "userAgent": "director/0.153.4 (Windows 10.0.26200; x86_64) unknown (director; 0.1.0)"}}),
                ),
                (
                    2,
                    json!({"id": 2, "result": {"data": [
                        {"id": "gpt-5.6-luna", "displayName": "GPT-5.6-Luna", "hidden": false,
                         "supportedReasoningEfforts": [{"reasoningEffort": "low"}, {"reasoningEffort": "max"}]},
                        {"id": "secret-model", "displayName": "Hidden", "hidden": true},
                    ]}}),
                ),
                (3, json!({"id": 3, "result": {"account": account}})),
                (
                    4,
                    json!({"id": 4, "result": {"config": {"mcp_servers": {
                    "node_repl": {}, "has space": {}, "a.b": {}}}}}),
                ),
                (5, json!({"id": 5, "result": {"status": sandbox}})),
            ])
        };
        let probed = |answers: &BTreeMap<u64, Value>| {
            let mut probe = Probe {
                report: empty(HarnessKind::Codex),
                mcp_servers: Vec::new(),
            };
            read_codex(&mut probe, answers);
            probe
        };
        let probe = probed(&answers(json!({"type": "chatgpt"}), "ready"));
        assert_eq!(probe.report.version, "0.153.4");
        assert_eq!(probe.report.models.len(), 1);
        assert_eq!(probe.report.models[0].efforts, ["low", "max"]);
        assert!(
            probe.report.problems.is_empty(),
            "{:?}",
            probe.report.problems
        );
        // Only a name a command line can carry is turned off by name.
        assert_eq!(probe.mcp_servers, ["node_repl"]);
        let signed_out = probed(&answers(Value::Null, "notConfigured"));
        let problems = signed_out.report.problems.join(" | ");
        assert!(problems.contains("isn't signed in"), "{problems}");
        assert!(
            problems.contains("sandbox isn't ready (notConfigured)"),
            "{problems}"
        );
        let mut errors = answers(Value::Null, "ready");
        errors.insert(
            2,
            json!({"id": 2, "error": {"code": -32600, "message": "no"}}),
        );
        let refused = probed(&errors);
        assert_eq!(refused.report.problems.len(), 1);
        assert!(refused.report.models.is_empty());
    }

    /// A CLI that never answers: a script that sleeps, whatever it's asked.
    fn hanging_program(dir: &Path) -> PathBuf {
        if cfg!(windows) {
            let path = dir.join("hangs.cmd");
            std::fs::write(&path, "@ping -n 60 127.0.0.1 > nul\r\n").unwrap();
            path
        } else {
            let path = dir.join("hangs");
            #[cfg(unix)]
            write_script(&path, "#!/bin/sh\nsleep 60\n");
            path
        }
    }

    #[tokio::test]
    async fn a_cli_that_never_answers_is_a_problem_once_its_time_is_up() {
        let dir = tempfile::tempdir().unwrap();
        let program = hanging_program(dir.path());
        for kind in HarnessKind::ALL {
            let started = std::time::Instant::now();
            let probe = probe(kind, &program, Duration::from_secs(1)).await;
            assert!(started.elapsed() < Duration::from_secs(10));
            assert_eq!(
                probe.report.problems,
                [format!("{} didn't answer within 1 s", program.display())]
            );
        }
    }

    fn empty(kind: HarnessKind) -> HarnessReport {
        HarnessReport {
            kind,
            version: String::new(),
            models: Vec::new(),
            problems: Vec::new(),
            warnings: Vec::new(),
        }
    }

    #[test]
    fn codex_runs_with_its_plugins_hooks_and_named_mcp_servers_off() {
        assert_eq!(
            codex_arguments(&["node_repl".to_owned()]),
            [
                "app-server",
                "-c",
                "features.plugins=false",
                "-c",
                "features.apps=false",
                "-c",
                "features.hooks=false",
                "-c",
                "notify=[]",
                "-c",
                "mcp_servers.node_repl.enabled=false",
            ]
        );
    }
}
