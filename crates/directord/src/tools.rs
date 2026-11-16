//! The Director's tools: what the model may ask the daemon to do. The model's output is
//! untrusted, so a call is parsed into a typed `Tool` once (`Tool::parse`); a bad call becomes
//! an error result the model can read and correct, never a failed turn.
//!
//! To add a tool: a variant, an entry in `specs`, an arm in `Tool::parse`, and an arm in the
//! chat's `run_tool`.

use std::collections::BTreeMap;

use director_machine::Outcome;
use director_machine::file_tools::{self, FileTool, Pattern};
use director_machine::shell::{self, ShellCall};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ts_rs::TS;

use crate::chat_completions::ToolSpec;
use crate::chat_store;
use crate::db::Db;
use crate::money::UsdNanos;
use crate::openrouter::{Balance, Budget, KeyStatus, OpenRouter, OpenRouterError, PeriodSpend};
use crate::sessions::Role;
use crate::teams::Team;

/// Longest unknown tool name echoed back to the model, in characters.
const MAX_ECHOED_NAME_CHARS: usize = 64;

/// A validated tool call, grouped by how it runs.
#[derive(Debug, PartialEq)]
pub enum Tool {
    /// Reads the OpenRouter balance and this key's spend and limits (see `get_budget`). It only
    /// reads, so it runs outside any transaction: if the daemon dies before its result is stored,
    /// running it again is harmless.
    GetBudget,
    /// Evaluates arithmetic (see `calculate`). Reads and changes nothing.
    Calculate { expression: String },
    /// Works on a file or directory in the session's folders, on the machine that holds them
    /// (`director_machine::protocol::serve`).
    File(FileTool),
    /// Runs a command in one of the session's folders, on the machine that holds them. Stop
    /// stops it (`Op::Cancel`).
    Shell(ShellCall),
    /// Hires an agent, or briefs one the caller hired (`chat::Chat::delegate`). Its arguments are
    /// checked here; what they name, there.
    Delegate(Delegation),
    /// Shows the caller's machines, models, budget and agents (`chat::Chat::overview`).
    Overview,
    /// Searches what compaction took out of the chat's own conversation (`history_search`).
    /// Reads only.
    HistorySearch { pattern: Pattern, limit: usize },
    /// Reads the chat's own conversation from an entry on (`history_read`). Reads only.
    HistoryRead { from: i64, limit: usize },
}

/// Most entries `history_search` lists, and its default.
const MAX_HISTORY_HITS: usize = 50;
const DEFAULT_HISTORY_HITS: usize = 20;
/// Most entries `history_read` returns, and its default.
const MAX_HISTORY_READ: usize = 100;
const DEFAULT_HISTORY_READ: usize = 20;

/// Longest brief, in characters, as long as a user's message.
const MAX_BRIEF_CHARS: usize = 20_000;

/// A `delegate` call.
#[derive(Debug, PartialEq)]
pub struct Delegation {
    /// What the agent is told: not blank, at most 20,000 characters, as written.
    pub brief: String,
    pub to: Hire,
}

/// Whom a `delegate` call briefs.
#[derive(Debug, PartialEq)]
pub enum Hire {
    New(NewAgent),
    /// One of the caller's agents, with a new budget when one is given.
    Agent {
        id: i64,
        budget: Option<UsdNanos>,
    },
}

/// A new agent, each choice left out being the caller's own.
#[derive(Debug, PartialEq)]
pub struct NewAgent {
    pub role: Role,
    pub title: Option<String>,
    /// A machine's name, or `agents::THIS_COMPUTER`.
    pub machine: Option<String>,
    pub folders: Option<Vec<String>>,
    pub model: Option<ModelChoice>,
    pub budget: UsdNanos,
}

/// A model as `overview` lists it: its provider, its id, and for a machine's model the machine.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelChoice {
    pub provider: String,
    pub model: String,
    #[serde(default)]
    pub on: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DelegateArguments {
    brief: String,
    agent: Option<i64>,
    role: Option<String>,
    title: Option<String>,
    machine: Option<String>,
    folders: Option<Vec<String>>,
    model: Option<ModelChoice>,
    budget_usd: Option<f64>,
}

impl DelegateArguments {
    fn check(self) -> Result<Delegation, String> {
        if self.brief.trim().is_empty() {
            return Err("brief must not be blank".into());
        }
        if self.brief.chars().count() > MAX_BRIEF_CHARS {
            return Err(format!(
                "brief must be at most {MAX_BRIEF_CHARS} characters"
            ));
        }
        let budget = self
            .budget_usd
            .map(|usd| match UsdNanos::from_usd(usd) {
                Ok(budget) if budget > UsdNanos::ZERO => Ok(budget),
                _ => Err("budget_usd must be more than 0".to_owned()),
            })
            .transpose()?;
        let to = match self.agent {
            Some(id) => {
                let new_only = [
                    self.role.is_some(),
                    self.title.is_some(),
                    self.machine.is_some(),
                    self.folders.is_some(),
                    self.model.is_some(),
                ];
                if new_only.contains(&true) {
                    return Err("with agent, give only brief and budget_usd".into());
                }
                Hire::Agent { id, budget }
            }
            None => Hire::New(NewAgent {
                role: match self.role.as_deref() {
                    None | Some("worker") => Role::Worker,
                    Some("manager") => Role::Manager,
                    Some(_) => return Err("role must be worker or manager".into()),
                },
                title: self.title.filter(|title| !title.trim().is_empty()),
                machine: self.machine,
                folders: self.folders,
                model: self.model,
                budget: budget.ok_or("budget_usd is needed to hire an agent")?,
            }),
        };
        Ok(Delegation {
            brief: self.brief,
            to,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArguments {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CalculateArguments {
    expression: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HistorySearchArguments {
    pattern: String,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryReadArguments {
    from: i64,
    limit: Option<usize>,
}

/// What a session does when the model calls a tool. A new session allows every tool.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum Policy {
    /// Run the call.
    #[default]
    Allow,
    /// Stop the turn until the user allows or denies the call.
    Ask,
    /// Give the call an error result. The tool stays offered to the model.
    Deny,
}

/// A group of tools a session shows to the model or hides as one. Every tool is in exactly one.
struct Toolset {
    id: &'static str,
    label: &'static str,
    tools: &'static [&'static str],
    /// Offered only while the session holds a folder.
    needs_folder: bool,
    /// Offered only to an agent that hires: a foreman or a manager (`agents::hires`).
    hirers_only: bool,
}

/// In offer order: `specs` lists the tools in the same order.
const TOOLSETS: &[Toolset] = &[
    Toolset {
        id: "usage",
        label: "Usage",
        tools: &["get_budget"],
        needs_folder: false,
        hirers_only: false,
    },
    Toolset {
        id: "calculator",
        label: "Calculator",
        tools: &["calculate"],
        needs_folder: false,
        hirers_only: false,
    },
    Toolset {
        id: "history",
        label: "History",
        tools: &["history_search", "history_read"],
        needs_folder: false,
        hirers_only: false,
    },
    Toolset {
        id: "files",
        label: "Files",
        tools: &["list_dir", "read_file", "search", "write_file", "edit_file"],
        needs_folder: true,
        hirers_only: false,
    },
    Toolset {
        id: "shell",
        label: "Shell",
        tools: &["shell"],
        needs_folder: true,
        hirers_only: false,
    },
    Toolset {
        id: "agents",
        label: "Agents",
        tools: &["delegate", "overview"],
        needs_folder: false,
        hirers_only: true,
    },
];

/// Names a model may still call a tool by, and the tool each is now: a chat under way keeps the
/// names its system entry froze until its next one, and stored calls keep theirs. Kept for good
/// (`plans/superagent.md`, Phase 2).
const RENAMED: [(&str, &str); 0] = [];

/// The tool `name` is now: itself, or the tool an old name became (`RENAMED`). Everything that
/// looks up a tool a model called goes through this.
pub fn canonical(name: &str) -> &str {
    RENAMED
        .iter()
        .find(|(old, _)| *old == name)
        .map_or(name, |(_, new)| new)
}

/// Each tool a machine runs, and the machine's own name for it (`director_machine::protocol`):
/// what `Op::Run` carries, so every `director-machine` already installed keeps working, and what
/// the sentinel is shown, since its prompt and its evaluation name these.
const MACHINE_TOOLS: [(&str, &str); 6] = [
    ("list_dir", "list_dir"),
    ("read_file", "read_file"),
    ("search", "search"),
    ("write_file", "write_file"),
    ("edit_file", "edit_file"),
    ("shell", "shell"),
];

/// The machine's own name for tool `tool` (`MACHINE_TOOLS`); `None` for a tool the daemon runs.
pub fn machine_name(tool: &str) -> Option<&'static str> {
    MACHINE_TOOLS
        .iter()
        .find(|(name, _)| *name == tool)
        .map(|(_, machine)| *machine)
}

/// Every tool's policy until a session sets another. `shell` is allowed too: the sentinel
/// reviews each of its calls first (`sentinel`), and leaves any it can't review to the user.
pub const DEFAULT_POLICY: Policy = Policy::Allow;

/// A session's tool settings as stored: toolsets hidden from the model, and the policy of each
/// tool that isn't `DEFAULT_POLICY`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolSettings {
    /// Known toolset ids, sorted, unique.
    pub hidden_toolsets: Vec<String>,
    /// Only tools whose policy isn't `DEFAULT_POLICY`; a tool that isn't here has that.
    pub tool_policies: BTreeMap<String, Policy>,
}

impl ToolSettings {
    pub fn is_hidden(&self, toolset: &str) -> bool {
        self.hidden_toolsets.iter().any(|id| id == toolset)
    }

    pub fn policy(&self, tool: &str) -> Policy {
        self.tool_policies
            .get(tool)
            .copied()
            .unwrap_or(DEFAULT_POLICY)
    }

    /// The policy of every known tool, unset ones as `DEFAULT_POLICY`.
    pub fn all_policies(&self) -> BTreeMap<String, Policy> {
        specs()
            .iter()
            .map(|spec| (spec.name.clone(), self.policy(&spec.name)))
            .collect()
    }
}

/// The tools the model is offered.
pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "get_budget".into(),
            description: "Read the OpenRouter credit balance and this key's spend and spending limits.".into(),
            parameters: json!({ "type": "object", "properties": {}, "additionalProperties": false }),
        },
        ToolSpec {
            name: "calculate".into(),
            description: "Evaluate an arithmetic expression in 64-bit floating point.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "expression": {
                        "type": "string",
                        "description": "Numbers, + - * / % ^, parentheses, sqrt(x), abs(x), pi and e. Example: (2 + 3) * sqrt(16) ^ 2"
                    }
                },
                "required": ["expression"],
                "additionalProperties": false,
            }),
        },
        ToolSpec {
            name: "history_search".into(),
            description: "Search what compaction took out of this conversation: the messages, replies, tool calls and results that the summary at its start replaced. Lists matching entries newest first, as `#id kind, time: …the matching line…`; read one in full with history_read. Before any compaction everything is still in your context, and it says so.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "pattern": {
                        "type": "string",
                        "description": "Rust regex syntax, matched against each entry's text. Case-sensitive; start with (?i) to ignore case."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_HISTORY_HITS,
                        "description": "Most entries to list, 1 to 50. Default 20."
                    }
                },
                "required": ["pattern"],
                "additionalProperties": false,
            }),
        },
        ToolSpec {
            name: "history_read".into(),
            description: "Read this conversation's own messages, replies, tool calls and results in full, oldest first, from an entry id that history_search gave. Each entry is cut at 20,000 characters, 40,000 in all, and the result says which id to read from next.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "from": {
                        "type": "integer",
                        "description": "The entry to start at, as history_search lists it: #1234 is 1234."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_HISTORY_READ,
                        "description": "Most entries to read, 1 to 100. Default 20."
                    }
                },
                "required": ["from"],
                "additionalProperties": false,
            }),
        },
        ToolSpec {
            name: "list_dir".into(),
            description: "List a directory in the chat's folders: one entry a line, sorted, as `d name/`, `f name size` (bytes) or `l name` (a link); at most 1,000.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Absolute, or relative to the chat's first folder. \".\" is that folder."
                    }
                },
                "required": ["path"],
                "additionalProperties": false,
            }),
        },
        ToolSpec {
            name: "read_file".into(),
            description: "Read a text file in the chat's folders as numbered lines. Long output stops early and says which offset to read from next.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Absolute, or relative to the chat's first folder."
                    },
                    "offset": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "The first line to show, from 1. Default 1."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": file_tools::MAX_LINES,
                        "description": "How many lines to show, at most 2,000. Default 2,000."
                    }
                },
                "required": ["path"],
                "additionalProperties": false,
            }),
        },
        ToolSpec {
            name: "search".into(),
            description: "Find the lines matching a regular expression in a file, or in every file under a directory, in the chat's folders. Shows each file's path, then its matching lines as `number: text`; at most 200 matches. Skips what .gitignore ignores, .git, binary files, files over 4 MB and names that usually hold secrets; links aren't followed.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "pattern": {
                        "type": "string",
                        "description": "Rust regex syntax, matched against each line. Case-sensitive; start with (?i) to ignore case."
                    },
                    "path": {
                        "type": "string",
                        "description": "A file or directory: absolute, or relative to the chat's first folder. Default: that folder."
                    },
                    "glob": {
                        "type": "string",
                        "description": "Search only files matching this glob, e.g. *.rs or src/**/*.ts."
                    }
                },
                "required": ["pattern"],
                "additionalProperties": false,
            }),
        },
        ToolSpec {
            name: "write_file".into(),
            description: "Create a file in the chat's folders, or replace one whole, with the given text. Missing parent directories are created. To change part of a file, use edit_file.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Absolute, or relative to the chat's first folder."
                    },
                    "content": {
                        "type": "string",
                        "description": "The file's whole new content."
                    }
                },
                "required": ["path", "content"],
                "additionalProperties": false,
            }),
        },
        ToolSpec {
            name: "edit_file".into(),
            description: "Replace exact text in a text file in the chat's folders. old_text must match the file exactly, whitespace and indentation included, and only once unless replace_all is set: read the file first. Line endings follow the file's.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Absolute, or relative to the chat's first folder."
                    },
                    "old_text": {
                        "type": "string",
                        "description": "The text to replace, as it is in the file. Include enough around it to match once."
                    },
                    "new_text": {
                        "type": "string",
                        "description": "The text to put in its place."
                    },
                    "replace_all": {
                        "type": "boolean",
                        "description": "Replace every occurrence instead of exactly one. Default false."
                    }
                },
                "required": ["path", "old_text", "new_text"],
                "additionalProperties": false,
            }),
        },
        ToolSpec {
            name: "shell".into(),
            description: "Run a command in a shell in one of the chat's folders: PowerShell on Windows machines, /bin/sh on Linux and macOS (the result names which). Returns its exit code and output, the start and end of each stream when long. It gets a minimal environment, no input, and is killed with everything it started when it ends, times out or the user stops it, so nothing keeps running in the background. Prefer the file tools for reading and editing files.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "The command line, in that shell's syntax."
                    },
                    "cwd": {
                        "type": "string",
                        "description": "Where it runs: a directory in the chat's folders, absolute or relative to the first. Default: the first folder."
                    },
                    "timeout_seconds": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": shell::MAX_TIMEOUT_SECS,
                        "description": "Kill it after this many seconds, 1 to 600. Default 120."
                    }
                },
                "required": ["command"],
                "additionalProperties": false,
            }),
        },
        ToolSpec {
            name: "delegate".into(),
            description: "Hire an agent to work on its own, or give one you hired more work. It returns at once, and the agent's report comes back to you as a message when its turn ends. The agent sees nothing of this chat: put everything it needs in the brief.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "brief": {
                        "type": "string",
                        "description": "Everything the agent needs: the job, where, how to check it, and what to report. 1 to 20,000 characters."
                    },
                    "agent": {
                        "type": "integer",
                        "description": "One of your agents, from overview, to brief instead of hiring a new one. Then give only brief and budget_usd."
                    },
                    "role": {
                        "type": "string",
                        "enum": ["worker", "manager"],
                        "description": "A worker does one job. A manager owns its folders across briefs and may hire workers. Default worker."
                    },
                    "title": {
                        "type": "string",
                        "description": "A few words for your list of agents. Default: the brief's first line."
                    },
                    "machine": {
                        "type": "string",
                        "description": "A machine's name, from overview. Default: yours."
                    },
                    "folders": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Folders on that machine for it to work in. Default: yours, when it is on your machine."
                    },
                    "model": {
                        "type": "object",
                        "properties": {
                            "provider": { "type": "string" },
                            "model": { "type": "string" },
                            "on": { "type": ["string", "null"] }
                        },
                        "required": ["provider", "model"],
                        "additionalProperties": false,
                        "description": "A model from overview, copied as it lists it. Default: yours."
                    },
                    "budget_usd": {
                        "type": "number",
                        "exclusiveMinimum": 0,
                        "description": "What it and the agents it hires may spend, in dollars, at most your own budget. Needed to hire; with agent, its new budget."
                    }
                },
                "required": ["brief"],
                "additionalProperties": false,
            }),
        },
        ToolSpec {
            name: "overview".into(),
            description: "See what you can hire with and whom you've hired: the user's machines and those their team shares for models only, the models you may use with their prices and windows, your budget, and your agents with what each is doing.".into(),
            parameters: json!({ "type": "object", "properties": {}, "additionalProperties": false }),
        },
    ]
}

/// The tools that change state when they run. Every other tool only reads.
const WRITING_TOOLS: [&str; 4] = ["write_file", "edit_file", "shell", "delegate"];

/// The few words a client shows for each tool. The model reads the tool's `description`
/// instead, which also carries the rules for calling it.
const SUMMARIES: [(&str, &str); 12] = [
    ("get_budget", "Check credit balance and spend"),
    ("calculate", "Do arithmetic"),
    ("history_search", "Search what was compacted"),
    ("history_read", "Read earlier messages"),
    ("list_dir", "List folder contents"),
    ("read_file", "Read a file"),
    ("search", "Find text matching a pattern"),
    ("write_file", "Create or overwrite a file"),
    ("edit_file", "Replace text in a file"),
    ("shell", "Run a command"),
    ("delegate", "Hire or brief an agent"),
    ("overview", "See machines, models and agents"),
];

/// What a client shows about a tool, in the order the model is offered them.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct ToolInfo {
    pub name: String,
    /// What it does, in a few words.
    pub summary: String,
    /// Changes state when it runs.
    pub writes: bool,
}

pub fn infos() -> Vec<ToolInfo> {
    specs()
        .into_iter()
        .map(|spec| ToolInfo {
            summary: SUMMARIES
                .iter()
                .find(|(name, _)| *name == spec.name)
                .map(|(_, summary)| (*summary).to_owned())
                .expect("every tool has a summary"),
            writes: WRITING_TOOLS.contains(&spec.name.as_str()),
            name: spec.name,
        })
        .collect()
}

/// A toolset and its tools, for a client.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct ToolsetInfo {
    pub id: String,
    pub label: String,
    pub tools: Vec<ToolInfo>,
    /// Offered only while the session holds a folder.
    pub needs_folder: bool,
    /// Offered only to a foreman or a manager, the agents that hire.
    pub hirers_only: bool,
}

/// Every toolset with its tools, in offer order.
pub fn toolsets() -> Vec<ToolsetInfo> {
    TOOLSETS
        .iter()
        .map(|set| ToolsetInfo {
            id: set.id.to_owned(),
            label: set.label.to_owned(),
            needs_folder: set.needs_folder,
            hirers_only: set.hirers_only,
            tools: infos()
                .into_iter()
                .filter(|info| set.tools.contains(&info.name.as_str()))
                .collect(),
        })
        .collect()
}

/// The id of the toolset `tool` is in, or `None` if there is no such tool.
pub fn toolset_of(tool: &str) -> Option<&'static str> {
    TOOLSETS
        .iter()
        .find(|set| set.tools.contains(&tool))
        .map(|set| set.id)
}

/// Whether toolset `id` needs the session to hold a folder.
pub fn needs_folder(id: &str) -> bool {
    TOOLSETS.iter().any(|set| set.id == id && set.needs_folder)
}

/// Whether toolset `id` is offered only to an agent that hires.
pub fn hirers_only(id: &str) -> bool {
    TOOLSETS.iter().any(|set| set.id == id && set.hirers_only)
}

/// The tools offered to a session that has hidden the toolsets `hidden`, does or doesn't hold a
/// folder (`has_folders`), and is or isn't an agent that hires (`hires`).
pub fn offered_specs(hidden: &[String], has_folders: bool, hires: bool) -> Vec<ToolSpec> {
    specs()
        .into_iter()
        .filter(|spec| {
            toolset_of(&spec.name).is_some_and(|id| {
                !hidden.iter().any(|hidden| hidden == id)
                    && (has_folders || !needs_folder(id))
                    && (hires || !hirers_only(id))
            })
        })
        .collect()
}

/// A name from the client, cut short for a message.
fn shown(name: &str) -> String {
    name.chars().take(MAX_ECHOED_NAME_CHARS).collect()
}

/// The message for a name that isn't a tool.
pub fn unknown_tool(name: &str) -> String {
    let known: Vec<String> = specs().into_iter().map(|spec| spec.name).collect();
    format!(
        "unknown tool {:?}; the tools are {}",
        shown(name),
        known.join(", ")
    )
}

/// A session's hidden toolsets as stored: every id must be a known toolset; the result is sorted
/// and has no duplicates. The error is a message for the client.
pub fn parse_hidden(ids: &[String]) -> Result<Vec<String>, String> {
    for id in ids {
        if !TOOLSETS.iter().any(|set| set.id == id) {
            let known: Vec<&str> = TOOLSETS.iter().map(|set| set.id).collect();
            return Err(format!(
                "unknown toolset {:?}; the toolsets are {}",
                shown(id),
                known.join(", ")
            ));
        }
    }
    let mut ids = ids.to_vec();
    ids.sort();
    ids.dedup();
    Ok(ids)
}

/// Checks that every name in `policies` is a known tool. The error is a message for the client.
pub fn check_policies(policies: &BTreeMap<String, Policy>) -> Result<(), String> {
    match policies.keys().find(|name| toolset_of(name).is_none()) {
        Some(name) => Err(unknown_tool(name)),
        None => Ok(()),
    }
}

impl Tool {
    /// Parses a call to tool `name`, as tools are named now (`canonical`), with the arguments as
    /// the model wrote them. The error is a message for the model. Blank `arguments` count as
    /// `{}`, since some endpoints send that for a tool with no arguments.
    pub fn parse(name: &str, arguments: &str) -> Result<Tool, String> {
        let arguments = if arguments.trim().is_empty() {
            "{}"
        } else {
            arguments
        };
        let invalid = |err: serde_json::Error| format!("invalid arguments for {name}: {err}");
        match name {
            "get_budget" => {
                serde_json::from_str::<NoArguments>(arguments).map_err(invalid)?;
                Ok(Tool::GetBudget)
            }
            "calculate" => {
                let args: CalculateArguments = serde_json::from_str(arguments).map_err(invalid)?;
                Ok(Tool::Calculate {
                    expression: args.expression,
                })
            }
            "delegate" => {
                let args: DelegateArguments = serde_json::from_str(arguments).map_err(invalid)?;
                Ok(Tool::Delegate(args.check()?))
            }
            "overview" => {
                serde_json::from_str::<NoArguments>(arguments).map_err(invalid)?;
                Ok(Tool::Overview)
            }
            "history_search" => {
                let args: HistorySearchArguments =
                    serde_json::from_str(arguments).map_err(invalid)?;
                Ok(Tool::HistorySearch {
                    pattern: Pattern::parse(&args.pattern)?,
                    limit: limit_of(args.limit, DEFAULT_HISTORY_HITS, MAX_HISTORY_HITS)?,
                })
            }
            "history_read" => {
                let args: HistoryReadArguments =
                    serde_json::from_str(arguments).map_err(invalid)?;
                Ok(Tool::HistoryRead {
                    from: args.from,
                    limit: limit_of(args.limit, DEFAULT_HISTORY_READ, MAX_HISTORY_READ)?,
                })
            }
            _ => {
                // A machine's tool, parsed by the name the machine knows it by.
                let Some(machine) = machine_name(name) else {
                    return Err(unknown_tool(name));
                };
                if let Some(file) = FileTool::parse(machine, arguments)? {
                    return Ok(Tool::File(file));
                }
                match ShellCall::parse(machine, arguments)? {
                    Some(shell) => Ok(Tool::Shell(shell)),
                    None => Err(unknown_tool(name)),
                }
            }
        }
    }
}

/// A call's `limit`: `default` when it gives none, else 1 to `max`.
fn limit_of(limit: Option<usize>, default: usize, max: usize) -> Result<usize, String> {
    match limit {
        None => Ok(default),
        Some(limit) if (1..=max).contains(&limit) => Ok(limit),
        Some(_) => Err(format!("limit must be 1 to {max}")),
    }
}

/// Bytes of what compaction took out that one `history_search` reads at most, about a second's
/// scan. Past it, it says where it stopped. If chats outgrow it, a full-text index over
/// `chat_entries` (SQLite's FTS5) is the next step (`plans/superagent.md`, Phase 1).
const MAX_SCAN_BYTES: usize = 64 << 20;
/// Characters of a hit's line `history_search` shows: up to `SNIPPET_BEFORE` before the match,
/// the rest from it on.
const SNIPPET_CHARS: usize = 240;
const SNIPPET_BEFORE: usize = 80;
/// Characters of one entry `history_read` shows, and of everything it returns.
const ENTRY_SHOWN_CHARS: usize = 20_000;
const READ_SHOWN_CHARS: usize = 40_000;

/// The `history_search` tool: the entries of session `session`'s branch before its newest
/// compaction's kept part (`chat_store::compacted_before`) that match `pattern`, newest first, at
/// most `limit`. It reads them a page at a time (`chat_store::entries_before`), so other queries
/// get the connection in between, and stops after `MAX_SCAN_BYTES`.
pub async fn history_search(
    db: &Db,
    session: i64,
    pattern: &Pattern,
    limit: usize,
) -> rusqlite::Result<Outcome> {
    let Some(mut before) = db
        .call(move |conn| chat_store::compacted_before(conn, session))
        .await?
    else {
        return Ok(Outcome::ok(
            "Nothing in this conversation has been compacted: all of it is still in your \
             context."
                .to_owned(),
        ));
    };
    let (mut hits, mut more, mut scanned) = (Vec::new(), 0, 0);
    let mut stopped_at = None;
    loop {
        let page = db
            .call(move |conn| chat_store::entries_before(conn, session, before))
            .await?;
        let Some(oldest) = page.last() else { break };
        before = oldest.id;
        for entry in &page {
            let text = searchable(entry);
            scanned += text.len();
            let Some(found) = pattern.regex().find(text.as_bytes()) else {
                continue;
            };
            if hits.len() < limit {
                hits.push(format!(
                    "#{} {}, {}: {}",
                    entry.id,
                    kind_of(entry),
                    minute(&entry.created_at),
                    snippet(&text, found.start())
                ));
            } else {
                more += 1;
            }
        }
        if scanned >= MAX_SCAN_BYTES {
            stopped_at = Some(before);
            break;
        }
    }
    let mut text = match hits.len() {
        0 => format!(
            "Nothing that was compacted matches {:?}.",
            pattern.regex().as_str()
        ),
        n => format!(
            "{n} {} of what was compacted, newest first:\n{}",
            if n == 1 { "entry" } else { "entries" },
            hits.join("\n")
        ),
    };
    if more > 0 {
        text.push_str(&format!(
            "\n(And {more} more: narrow the pattern to see them.)"
        ));
    }
    if let Some(id) = stopped_at {
        text.push_str(&format!(
            "\n(Searched back to #{id} only: a search reads at most {} MB.)",
            MAX_SCAN_BYTES >> 20
        ));
    }
    if !hits.is_empty() {
        text.push_str("\nhistory_read with from set to an id reads on from that entry.");
    }
    Ok(Outcome::ok(text))
}

/// The `history_read` tool: session `session`'s branch from entry `from` on, oldest first, at most
/// `limit` entries, each cut at `ENTRY_SHOWN_CHARS` and all at `READ_SHOWN_CHARS`, then the id to
/// read on from.
pub async fn history_read(
    db: &Db,
    session: i64,
    from: i64,
    limit: usize,
) -> rusqlite::Result<Outcome> {
    // One more than asked, to know whether there is a next one.
    let entries = db
        .call(move |conn| chat_store::entries_from(conn, session, from, limit + 1))
        .await?;
    let Some(entries) = entries else {
        return Ok(Outcome::error(format!(
            "there is no entry #{from} in this conversation; history_search lists the ids"
        )));
    };
    let mut shown = Vec::new();
    let mut chars = 0;
    let mut next = None;
    for (i, entry) in entries.iter().enumerate() {
        let text = format!(
            "#{} {}, {}\n{}",
            entry.id,
            kind_of(entry),
            minute(&entry.created_at),
            cut(&searchable(entry), ENTRY_SHOWN_CHARS)
        );
        let len = text.chars().count();
        if i == limit || (!shown.is_empty() && chars + len > READ_SHOWN_CHARS) {
            next = Some(entry.id);
            break;
        }
        chars += len;
        shown.push(text);
    }
    let mut text = shown.join("\n\n");
    match next {
        Some(id) => text.push_str(&format!("\n\n(Read on with from {id}.)")),
        None if shown.is_empty() => text.push_str("No messages from there on."),
        None => text.push_str("\n\n(That is the newest entry.)"),
    }
    Ok(Outcome::ok(text))
}

/// An entry's text as the history tools search and show it: a reply's calls after its text, each
/// as `[call] name arguments`.
fn searchable(entry: &chat_store::HistoryEntry) -> String {
    let mut text = entry.text.clone().unwrap_or_default();
    for call in &entry.calls {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&format!("[call] {} {}", call.name, call.arguments));
    }
    text
}

fn kind_of(entry: &chat_store::HistoryEntry) -> String {
    match (entry.kind.as_str(), &entry.tool) {
        ("assistant", _) => "reply".to_owned(),
        ("tool_result", Some(tool)) => format!("result of {tool}"),
        (kind, _) => kind.to_owned(),
    }
}

/// A stored time (`2026-11-16T10:02:03.123Z`) to the minute.
fn minute(created_at: &str) -> String {
    match created_at.get(..16) {
        Some(minute) => format!("{minute}Z"),
        None => created_at.to_owned(),
    }
}

/// The line of `text` holding byte `at`, cut to `SNIPPET_CHARS` around it.
fn snippet(text: &str, mut at: usize) -> String {
    // A bytes pattern can match inside a character.
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    let line_start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let line_end = text[at..].find('\n').map_or(text.len(), |i| at + i);
    let from = text[line_start..at]
        .char_indices()
        .rev()
        .nth(SNIPPET_BEFORE - 1)
        .map_or(line_start, |(i, _)| line_start + i);
    let to = text[at..line_end]
        .char_indices()
        .nth(SNIPPET_CHARS - SNIPPET_BEFORE)
        .map_or(line_end, |(i, _)| at + i);
    let before = if from > line_start { "…" } else { "" };
    let after = if to < line_end { "…" } else { "" };
    format!("{before}{}{after}", &text[from..to])
}

/// `text` cut at `max` characters, saying how many more there were.
fn cut(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!(
            "{}… [{} more characters]",
            &text[..end],
            text[end..].chars().count()
        ),
        None => text.to_owned(),
    }
}

/// The `get_budget` tool: reads the balance and the key's status from OpenRouter with `team`'s
/// keys (the chat's team), both at once. Each call has OpenRouter's own 20 s timeout.
pub async fn get_budget(openrouter: &OpenRouter, team: Team) -> Outcome {
    let (balance, key) = tokio::join!(openrouter.balance(team), openrouter.key_status(team));
    budget_report(balance, key)
}

/// One section per OpenRouter call, each with its figures or the reason it failed (for example
/// which key to set). An error only when both failed: half the picture is still an answer.
fn budget_report(
    balance: Result<Balance, OpenRouterError>,
    key: Result<KeyStatus, OpenRouterError>,
) -> Outcome {
    let both_failed = balance.is_err() && key.is_err();
    let credits = match balance {
        Ok(balance) => json!({
            "purchased": usd(balance.purchased),
            "used": usd(balance.used),
            "remaining": usd(balance.remaining),
        }),
        Err(err) => json!({ "error": err.to_string() }),
    };
    let this_key = match key {
        Ok(key) => json!({
            "spend_in_openrouter_credits": period(&key.spend),
            "spend_charged_to_own_provider_keys": period(&key.byok_spend),
            "limit": key.limit.map(|limit| json!({
                "limit": usd(limit.limit),
                "remaining": usd(limit.remaining),
                "resets": limit.reset,
                "includes_own_provider_keys": limit.includes_byok,
            })),
            "budget_that_blocks_first": key.effective_budget.as_ref().map(budget),
            "free_model_requests_today": {
                "used": key.free_model_requests_today.used,
                "limit": key.free_model_requests_today.limit,
            },
        }),
        Err(err) => json!({ "error": err.to_string() }),
    };
    let report = to_json(&json!({
        "amounts": "US dollars, exact",
        "openrouter_credits": credits,
        "this_key": this_key,
    }));
    if both_failed {
        Outcome::error(report)
    } else {
        Outcome::ok(report)
    }
}

fn usd(amount: UsdNanos) -> String {
    amount.to_string()
}

fn period(spend: &PeriodSpend) -> Value {
    json!({
        "today": usd(spend.today),
        "this_week": usd(spend.this_week),
        "this_month": usd(spend.this_month),
        "all_time": usd(spend.all_time),
    })
}

fn budget(budget: &Budget) -> Value {
    json!({
        "scope": budget.scope,
        "limit": usd(budget.limit),
        "spent": usd(budget.spent),
        "remaining": usd(budget.remaining),
        "resets": budget.reset,
        "next_reset": budget.resets_at,
        "includes_own_provider_keys": budget.includes_byok,
    })
}

/// Longest expression `calculate` takes, in characters.
const MAX_EXPRESSION_CHARS: usize = 1_000;
/// Deepest nesting of parentheses, signs and powers `calculate` takes: each level is a stack
/// frame, and nothing a person writes comes close.
const MAX_EXPRESSION_DEPTH: usize = 100;

/// The `calculate` tool: the expression's value, or an error saying what's wrong with it and
/// where. A recursive-descent parser: `^` binds tightest and to the right (2^3^2 is 2^9), then
/// signs (-2^2 is -4), then `* / %`, then `+ -`.
pub fn calculate(expression: &str) -> Outcome {
    match evaluate(expression) {
        Ok(value) => Outcome::ok(format_number(value)),
        Err(why) => Outcome::error(why),
    }
}

fn evaluate(expression: &str) -> Result<f64, String> {
    let chars: Vec<char> = expression.chars().collect();
    if chars.len() > MAX_EXPRESSION_CHARS {
        return Err(format!(
            "the expression is longer than {MAX_EXPRESSION_CHARS} characters"
        ));
    }
    let mut calc = Calc {
        chars,
        at: 0,
        depth: 0,
    };
    let value = calc.sum()?;
    calc.skip_space();
    if calc.peek().is_some() {
        return Err(calc.expected("an operator"));
    }
    if !value.is_finite() {
        return Err("the result is not a finite number".into());
    }
    Ok(value)
}

/// Plain digits for everyday magnitudes, scientific notation beyond them (Rust's plain form of
/// 1e300 is 301 digits).
fn format_number(value: f64) -> String {
    if value == 0.0 {
        // Also -0.
        return "0".into();
    }
    if (1e-6..1e15).contains(&value.abs()) {
        format!("{value}")
    } else {
        format!("{value:e}")
    }
}

struct Calc {
    chars: Vec<char>,
    at: usize,
    depth: usize,
}

impl Calc {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.at).copied()
    }

    fn skip_space(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.at += 1;
        }
    }

    /// Consumes `c` if it's next, after any space.
    fn eat(&mut self, c: char) -> bool {
        self.skip_space();
        let next = self.peek() == Some(c);
        if next {
            self.at += 1;
        }
        next
    }

    fn expected(&self, what: &str) -> String {
        match self.peek() {
            Some(found) => format!(
                "expected {what} at character {}, found {found:?}",
                self.at + 1
            ),
            None => format!("expected {what} at the end of the expression"),
        }
    }

    /// Every recursive path (parentheses, functions, signs, powers) passes through `signed`, which
    /// wraps itself in this, so the depth is bounded.
    fn nested(
        &mut self,
        parse: impl FnOnce(&mut Self) -> Result<f64, String>,
    ) -> Result<f64, String> {
        if self.depth == MAX_EXPRESSION_DEPTH {
            return Err(format!(
                "the expression nests deeper than {MAX_EXPRESSION_DEPTH} levels"
            ));
        }
        self.depth += 1;
        let value = parse(self);
        self.depth -= 1;
        value
    }

    fn sum(&mut self) -> Result<f64, String> {
        let mut value = self.product()?;
        loop {
            if self.eat('+') {
                value += self.product()?;
            } else if self.eat('-') {
                value -= self.product()?;
            } else {
                return Ok(value);
            }
        }
    }

    fn product(&mut self) -> Result<f64, String> {
        let mut value = self.signed()?;
        loop {
            if self.eat('*') {
                value *= self.signed()?;
            } else if self.eat('/') {
                value /= self.divisor()?;
            } else if self.eat('%') {
                value %= self.divisor()?;
            } else {
                return Ok(value);
            }
        }
    }

    fn divisor(&mut self) -> Result<f64, String> {
        let divisor = self.signed()?;
        if divisor == 0.0 {
            return Err("division by zero".into());
        }
        Ok(divisor)
    }

    fn signed(&mut self) -> Result<f64, String> {
        self.nested(|calc| {
            if calc.eat('-') {
                Ok(-calc.signed()?)
            } else if calc.eat('+') {
                calc.signed()
            } else {
                calc.power()
            }
        })
    }

    fn power(&mut self) -> Result<f64, String> {
        let base = self.atom()?;
        if self.eat('^') {
            Ok(base.powf(self.signed()?))
        } else {
            Ok(base)
        }
    }

    fn atom(&mut self) -> Result<f64, String> {
        self.skip_space();
        match self.peek() {
            Some('(') => {
                self.at += 1;
                self.parenthesized()
            }
            Some(c) if c.is_ascii_digit() || c == '.' => self.number(),
            Some(c) if c.is_ascii_alphabetic() => self.name(),
            _ => Err(self.expected("a number")),
        }
    }

    /// The rest of a parenthesized expression, after its `(`.
    fn parenthesized(&mut self) -> Result<f64, String> {
        let value = self.sum()?;
        if !self.eat(')') {
            return Err(self.expected("')'"));
        }
        Ok(value)
    }

    fn number(&mut self) -> Result<f64, String> {
        let start = self.at;
        while self.peek().is_some_and(|c| c.is_ascii_digit() || c == '.') {
            self.at += 1;
        }
        // An exponent only when digits follow, so `2e` stays a number then the name `e`.
        if matches!(self.peek(), Some('e' | 'E')) {
            let after_sign = match self.chars.get(self.at + 1) {
                Some('+' | '-') => self.at + 2,
                _ => self.at + 1,
            };
            if self.chars.get(after_sign).is_some_and(char::is_ascii_digit) {
                self.at = after_sign;
                while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    self.at += 1;
                }
            }
        }
        let text: String = self.chars[start..self.at].iter().collect();
        text.parse()
            .map_err(|_| format!("{text:?} at character {} isn't a number", start + 1))
    }

    fn name(&mut self) -> Result<f64, String> {
        let start = self.at;
        while self.peek().is_some_and(|c| c.is_ascii_alphanumeric()) {
            self.at += 1;
        }
        let name: String = self.chars[start..self.at].iter().collect();
        let function: fn(f64) -> f64 = match name.as_str() {
            "pi" => return Ok(std::f64::consts::PI),
            "e" => return Ok(std::f64::consts::E),
            "sqrt" => f64::sqrt,
            "abs" => f64::abs,
            _ => {
                return Err(format!(
                    "unknown name {:?} at character {}; the names are sqrt, abs, pi and e",
                    shown(&name),
                    start + 1
                ));
            }
        };
        if !self.eat('(') {
            return Err(self.expected(&format!("'(' after {name}")));
        }
        Ok(function(self.parenthesized()?))
    }
}

fn to_json(value: &impl serde::Serialize) -> String {
    serde_json::to_string(value).expect("tool results serialize to JSON")
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::openrouter::{FreeModelRequests, KeyLimit};

    #[test]
    fn parses_valid_calls() {
        let budget = Ok(Tool::GetBudget);
        assert_eq!(Tool::parse("get_budget", "{}"), budget);
        assert_eq!(Tool::parse("get_budget", ""), budget);
        assert_eq!(Tool::parse("get_budget", " \n"), budget);
        assert_eq!(
            Tool::parse("calculate", r#"{"expression": "1 + 1"}"#),
            Ok(Tool::Calculate {
                expression: "1 + 1".into()
            })
        );
    }

    fn dollars(usd: f64) -> UsdNanos {
        UsdNanos::from_usd(usd).unwrap()
    }

    fn spend(today: f64) -> PeriodSpend {
        PeriodSpend {
            today: dollars(today),
            this_week: dollars(today * 2.0),
            this_month: dollars(today * 3.0),
            all_time: dollars(today * 4.0),
        }
    }

    fn key_status() -> KeyStatus {
        let weekly = Budget {
            scope: "key".into(),
            limit: dollars(10.0),
            spent: dollars(2.5),
            remaining: dollars(7.5),
            reset: Some("weekly".into()),
            resets_at: Some("2026-11-16T00:00:00Z".into()),
            includes_byok: false,
        };
        KeyStatus {
            label: "sk-or-v1-abc...xyz".into(),
            is_free_tier: false,
            spend: spend(0.000_042),
            byok_spend: spend(1.25),
            limit: Some(KeyLimit {
                limit: dollars(10.0),
                remaining: dollars(7.5),
                reset: Some("weekly".into()),
                includes_byok: false,
            }),
            budgets: vec![],
            effective_budget: Some(weekly),
            free_model_requests_today: FreeModelRequests {
                used: 3,
                limit: 1000,
            },
        }
    }

    #[test]
    fn the_budget_report_shows_exact_dollars_for_both_sections() {
        let balance = Balance {
            purchased: dollars(20.0),
            used: dollars(12.345),
            remaining: dollars(7.655),
        };
        let outcome = budget_report(Ok(balance), Ok(key_status()));
        assert!(!outcome.is_error);
        let report: Value = serde_json::from_str(&outcome.output).unwrap();
        assert_eq!(
            report["openrouter_credits"],
            json!({ "purchased": "20.00", "used": "12.345", "remaining": "7.655" })
        );
        let key = &report["this_key"];
        assert_eq!(
            key["spend_in_openrouter_credits"],
            json!({ "today": "0.000042", "this_week": "0.000084", "this_month": "0.000126", "all_time": "0.000168" })
        );
        assert_eq!(key["spend_charged_to_own_provider_keys"]["today"], "1.25");
        assert_eq!(key["limit"]["remaining"], "7.50");
        assert_eq!(key["budget_that_blocks_first"]["spent"], "2.50");
        assert_eq!(key["budget_that_blocks_first"]["resets"], "weekly");
        assert_eq!(
            key["free_model_requests_today"],
            json!({ "used": 3, "limit": 1000 })
        );
        // The masked key label stays out: the model has no use for it.
        assert!(!outcome.output.contains("sk-or-v1"));
    }

    #[test]
    fn a_failed_section_says_why_and_only_two_failures_make_an_error() {
        let unset = || OpenRouterError::NotConfigured {
            env_var: "OPENROUTER_MANAGEMENT_KEY",
        };
        let half = budget_report(Err(unset()), Ok(key_status()));
        assert!(!half.is_error);
        let report: Value = serde_json::from_str(&half.output).unwrap();
        let why = report["openrouter_credits"]["error"].as_str().unwrap();
        assert!(why.contains("OPENROUTER_MANAGEMENT_KEY"), "{why}");
        assert_eq!(report["this_key"]["limit"]["limit"], "10.00");

        let none = budget_report(Err(unset()), Err(OpenRouterError::Timeout));
        assert!(none.is_error);
        let report: Value = serde_json::from_str(&none.output).unwrap();
        assert!(report["this_key"]["error"].is_string());
    }

    #[test]
    fn bad_calls_become_messages_for_the_model() {
        let cases = [
            ("calculate", "{", "invalid arguments for calculate"),
            ("calculate", "{}", "missing field"),
            ("calculate", r#"{"expression":1}"#, "invalid type"),
            (
                "calculate",
                r#"{"expression":"1","extra":1}"#,
                "unknown field",
            ),
            ("delete_everything", "{}", "unknown tool"),
            // The Projects toolset is gone (migration 28).
            ("list_projects", "{}", "unknown tool"),
        ];
        for (name, arguments, expected) in cases {
            let err = Tool::parse(name, arguments).unwrap_err();
            assert!(err.contains(expected), "{name} {arguments}: {err}");
        }
        let err = Tool::parse("delete_everything", "{}").unwrap_err();
        assert!(
            err.contains("get_budget, calculate, history_search, history_read, list_dir"),
            "{err}"
        );
        let err = Tool::parse("get_budget", r#"{"x":1}"#).unwrap_err();
        assert!(err.contains("unknown field"), "{err}");
    }

    #[test]
    fn a_huge_unknown_tool_name_is_not_echoed_whole() {
        let err = Tool::parse(&"n".repeat(10_000), "{}").unwrap_err();
        assert!(err.len() < 300, "{}", err.len());
    }

    #[test]
    fn infos_follow_the_specs_and_say_which_tools_write() {
        let infos = infos();
        let names: Vec<&str> = infos.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "get_budget",
                "calculate",
                "history_search",
                "history_read",
                "list_dir",
                "read_file",
                "search",
                "write_file",
                "edit_file",
                "shell",
                "delegate",
                "overview"
            ]
        );
        let writes: Vec<bool> = infos.iter().map(|i| i.writes).collect();
        assert_eq!(
            writes,
            [
                false, false, false, false, false, false, false, true, true, true, true, false
            ]
        );
        assert!(specs().iter().all(|s| !s.description.is_empty()));
        // The model sees the output's shape; descriptions don't spend tokens restating the format.
        assert!(specs().iter().all(|s| !s.description.contains("JSON")));
        // A summary is a few words, one short line in the sidebar; the description holds the rest.
        for info in &infos {
            let length = info.summary.chars().count();
            assert!((1..=40).contains(&length), "{}: {length}", info.name);
        }
        // Neither list can name a tool that doesn't exist.
        for name in WRITING_TOOLS
            .into_iter()
            .chain(SUMMARIES.map(|(name, _)| name))
        {
            assert!(names.contains(&name), "{name}");
        }
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn hidden_toolsets_are_left_out_of_the_offer() {
        let offered = |hidden: &[&str]| -> Vec<String> {
            offered_specs(&names(hidden), false, false)
                .into_iter()
                .map(|s| s.name)
                .collect()
        };
        let history = ["history_search", "history_read"];
        assert_eq!(
            offered(&[]),
            [&["get_budget", "calculate"][..], &history].concat()
        );
        assert_eq!(offered(&["usage"]), [&["calculate"][..], &history].concat());
        assert_eq!(
            offered(&["calculator"]),
            [&["get_budget"][..], &history].concat()
        );
        assert_eq!(offered(&["history"]), ["get_budget", "calculate"]);
        assert!(offered(&["usage", "calculator", "history"]).is_empty());
    }

    #[test]
    fn the_agents_tools_are_offered_only_to_an_agent_that_hires() {
        let offered = |hidden: &[&str], hires: bool| -> Vec<String> {
            offered_specs(&names(hidden), false, hires)
                .into_iter()
                .map(|s| s.name)
                .collect()
        };
        // The tools every chat has, which these tests leave out to show the agents' alone.
        let others = ["usage", "calculator", "history"];
        assert_eq!(offered(&others, true), ["delegate", "overview"]);
        assert!(offered(&others, false).is_empty());
        assert!(offered(&[&others[..], &["agents"]].concat(), true).is_empty());
        assert!(hirers_only("agents") && !hirers_only("files"));
    }

    #[test]
    fn a_delegate_call_hires_with_defaults_or_briefs_an_agent_and_bad_ones_say_why() {
        assert_eq!(
            Tool::parse("delegate", r#"{"brief":"Fix it.","budget_usd":0.5}"#),
            Ok(Tool::Delegate(Delegation {
                brief: "Fix it.".into(),
                to: Hire::New(NewAgent {
                    role: Role::Worker,
                    title: None,
                    machine: None,
                    folders: None,
                    model: None,
                    budget: UsdNanos::from_usd(0.5).unwrap(),
                }),
            }))
        );
        let manager = r#"{"brief":"Own it.","role":"manager","title":"Docs","machine":"TOWER",
                         "folders":["C:\\w"],"budget_usd":2,
                         "model":{"provider":"machine","model":"qwen","on":"TOWER"}}"#;
        assert_eq!(
            Tool::parse("delegate", manager),
            Ok(Tool::Delegate(Delegation {
                brief: "Own it.".into(),
                to: Hire::New(NewAgent {
                    role: Role::Manager,
                    title: Some("Docs".into()),
                    machine: Some("TOWER".into()),
                    folders: Some(vec!["C:\\w".into()]),
                    model: Some(ModelChoice {
                        provider: "machine".into(),
                        model: "qwen".into(),
                        on: Some("TOWER".into()),
                    }),
                    budget: UsdNanos::from_usd(2.0).unwrap(),
                }),
            }))
        );
        assert_eq!(
            Tool::parse("delegate", r#"{"brief":"More.","agent":7}"#),
            Ok(Tool::Delegate(Delegation {
                brief: "More.".into(),
                to: Hire::Agent {
                    id: 7,
                    budget: None
                },
            }))
        );
        let long = json!({ "brief": "x".repeat(MAX_BRIEF_CHARS + 1), "budget_usd": 1 }).to_string();
        for (arguments, expected) in [
            (
                r#"{"brief":"  ","budget_usd":1}"#,
                "brief must not be blank",
            ),
            (long.as_str(), "brief must be at most 20000 characters"),
            (
                r#"{"brief":"x","budget_usd":0}"#,
                "budget_usd must be more than 0",
            ),
            (
                r#"{"brief":"x","budget_usd":-1}"#,
                "budget_usd must be more than 0",
            ),
            (r#"{"brief":"x"}"#, "budget_usd is needed to hire an agent"),
            (
                r#"{"brief":"x","role":"foreman","budget_usd":1}"#,
                "role must be worker or manager",
            ),
            (
                r#"{"brief":"x","agent":7,"role":"worker"}"#,
                "with agent, give only brief and budget_usd",
            ),
            (
                r#"{"brief":"x","budget_usd":1,"boss":true}"#,
                "unknown field",
            ),
        ] {
            let err = Tool::parse("delegate", arguments).unwrap_err();
            assert!(err.contains(expected), "{arguments}: {err}");
        }
        assert_eq!(Tool::parse("overview", ""), Ok(Tool::Overview));
    }

    #[test]
    fn the_file_tools_are_offered_only_with_a_folder() {
        let offered = |hidden: &[&str], has_folders: bool| -> Vec<String> {
            offered_specs(&names(hidden), has_folders, false)
                .into_iter()
                .map(|s| s.name)
                .collect()
        };
        let all = ["usage", "calculator", "history"];
        assert!(offered(&all, false).is_empty());
        assert_eq!(
            offered(&all, true),
            [
                "list_dir",
                "read_file",
                "search",
                "write_file",
                "edit_file",
                "shell"
            ]
        );
        assert_eq!(
            offered(&["usage", "calculator", "history", "files"], true),
            ["shell"]
        );
        assert!(offered(&["usage", "calculator", "history", "files", "shell"], true).is_empty());
        assert!(needs_folder("files") && !needs_folder("usage"));
    }

    #[test]
    fn every_tool_is_in_exactly_one_toolset_in_offer_order() {
        for spec in specs() {
            let owners = TOOLSETS
                .iter()
                .filter(|set| set.tools.contains(&spec.name.as_str()))
                .count();
            assert_eq!(owners, 1, "{}", spec.name);
        }
        for set in TOOLSETS {
            for tool in set.tools {
                assert!(specs().iter().any(|spec| spec.name == *tool), "{tool}");
            }
        }
        let listed: Vec<String> = toolsets()
            .into_iter()
            .flat_map(|set| set.tools.into_iter().map(|tool| tool.name))
            .collect();
        let offered: Vec<String> = specs().into_iter().map(|spec| spec.name).collect();
        assert_eq!(listed, offered);
        assert_eq!(toolset_of("get_budget"), Some("usage"));
        assert_eq!(toolset_of("frobnicate"), None);
    }

    #[test]
    fn hidden_toolsets_are_validated_deduplicated_and_sorted() {
        assert_eq!(
            parse_hidden(&names(&["usage", "calculator", "usage"])).unwrap(),
            names(&["calculator", "usage"])
        );
        assert_eq!(parse_hidden(&[]).unwrap(), Vec::<String>::new());
        let err = parse_hidden(&names(&["calculator", "frobnicate"])).unwrap_err();
        assert!(err.contains("frobnicate") && err.contains("usage"), "{err}");
        // A tool's name is not a toolset's.
        assert!(parse_hidden(&names(&["get_budget"])).is_err());
        assert!(parse_hidden(&["n".repeat(10_000)]).unwrap_err().len() < 300);
    }

    #[test]
    fn policy_names_are_checked_and_unset_tools_are_allowed() {
        let ask = BTreeMap::from([("write_file".to_owned(), Policy::Ask)]);
        assert_eq!(check_policies(&ask), Ok(()));
        let bad = BTreeMap::from([("frobnicate".to_owned(), Policy::Deny)]);
        let err = check_policies(&bad).unwrap_err();
        assert!(
            err.contains("frobnicate") && err.contains("get_budget"),
            "{err}"
        );

        let settings = ToolSettings {
            hidden_toolsets: vec![],
            tool_policies: BTreeMap::from([("get_budget".to_owned(), Policy::Deny)]),
        };
        assert_eq!(settings.policy("get_budget"), Policy::Deny);
        assert_eq!(settings.policy("calculate"), Policy::Allow);
        // The shell is allowed like every other tool: the sentinel reviews its calls.
        assert_eq!(settings.policy("shell"), Policy::Allow);
        assert_eq!(
            settings.all_policies(),
            BTreeMap::from([
                ("get_budget".to_owned(), Policy::Deny),
                ("calculate".to_owned(), Policy::Allow),
                ("history_search".to_owned(), Policy::Allow),
                ("history_read".to_owned(), Policy::Allow),
                ("list_dir".to_owned(), Policy::Allow),
                ("read_file".to_owned(), Policy::Allow),
                ("search".to_owned(), Policy::Allow),
                ("write_file".to_owned(), Policy::Allow),
                ("edit_file".to_owned(), Policy::Allow),
                ("shell".to_owned(), Policy::Allow),
                ("delegate".to_owned(), Policy::Allow),
                ("overview".to_owned(), Policy::Allow),
            ])
        );
    }

    #[test]
    fn a_history_call_is_checked_when_parsed() {
        let Ok(Tool::HistorySearch { pattern, limit }) =
            Tool::parse("history_search", r#"{"pattern":"(?i)plum"}"#)
        else {
            panic!("a history_search")
        };
        assert_eq!((pattern.regex().as_str(), limit), ("(?i)plum", 20));
        assert_eq!(
            Tool::parse("history_read", r#"{"from":12,"limit":100}"#),
            Ok(Tool::HistoryRead {
                from: 12,
                limit: 100
            })
        );
        // Big enough to pass the length check, too big to compile within the size limit.
        let huge = json!({ "pattern": "(?:a{999}){999}" }).to_string();
        for (name, arguments, expected) in [
            (
                "history_search",
                r#"{"pattern":""}"#,
                "the pattern is empty",
            ),
            ("history_search", r#"{"pattern":"("}"#, "invalid pattern"),
            ("history_search", &huge, "invalid pattern"),
            ("history_search", r#"{"pattern":"x","limit":51}"#, "1 to 50"),
            ("history_search", r#"{"pattern":"x","limit":0}"#, "1 to 50"),
            ("history_read", r#"{"from":1,"limit":101}"#, "1 to 100"),
            ("history_read", "{}", "missing field `from`"),
        ] {
            let err = Tool::parse(name, arguments).unwrap_err();
            assert!(err.contains(expected), "{arguments}: {err}");
        }
    }

    #[test]
    fn a_snippet_is_the_matching_line_cut_around_the_match() {
        let long = format!("{}PLUM{}", "a".repeat(200), "b".repeat(300));
        let text = format!("first line\n{long}\nlast line");
        let at = text.find("PLUM").unwrap();
        let shown = snippet(&text, at);
        assert_eq!(
            shown,
            format!("…{}PLUM{}…", "a".repeat(80), "b".repeat(156))
        );
        assert_eq!(snippet("short PLUM line", 6), "short PLUM line");
        // A match inside a character starts at the character.
        let text = "é PLUM";
        assert_eq!(snippet(text, 1), "é PLUM");
        assert_eq!(cut("abcdef", 4), "abcd… [2 more characters]");
        assert_eq!(cut("abc", 4), "abc");
    }

    #[test]
    fn every_spec_is_parseable_by_name() {
        // The model is told these names; `parse` must know each of them.
        for spec in specs() {
            let args = match spec.name.as_str() {
                "calculate" => r#"{"expression":"1"}"#,
                "list_dir" | "read_file" => r#"{"path":"."}"#,
                "search" | "history_search" => r#"{"pattern":"x"}"#,
                "history_read" => r#"{"from":1}"#,
                "write_file" => r#"{"path":"a","content":""}"#,
                "edit_file" => r#"{"path":"a","old_text":"x","new_text":"y"}"#,
                "shell" => r#"{"command":"git status"}"#,
                "delegate" => r#"{"brief":"x","budget_usd":1}"#,
                _ => "{}",
            };
            assert!(Tool::parse(&spec.name, args).is_ok(), "{}", spec.name);
        }
    }

    fn calc(expression: &str) -> Result<String, String> {
        let outcome = calculate(expression);
        if outcome.is_error {
            Err(outcome.output)
        } else {
            Ok(outcome.output)
        }
    }

    #[test]
    fn the_calculator_follows_the_usual_precedence() {
        let cases = [
            ("2 + 3 * 4", "14"),
            ("(2 + 3) * 4", "20"),
            ("10 - 4 - 3", "3"),
            ("2 * 3 / 4", "1.5"),
            ("17 % 5", "2"),
            ("-7 % 3", "-1"),
            ("2 ^ 3 ^ 2", "512"),
            ("-2 ^ 2", "-4"),
            ("(-2) ^ 2", "4"),
            ("2 ^ -1", "0.5"),
            ("2 * -3", "-6"),
            ("--3", "3"),
            ("+4", "4"),
            ("sqrt(16) ^ 2", "16"),
            ("abs(3 - 10)", "7"),
            ("0.1 + 0.2", "0.30000000000000004"),
            (".5 + 1.", "1.5"),
            ("1.5e3 + 2E-1", "1500.2"),
            ("2 * e", "5.43656365691809"),
            ("pi", "3.141592653589793"),
            ("1e300 * 10", "1e301"),
            ("1 / 3e7", "3.3333333333333334e-8"),
            ("-0 * 5", "0"),
            ("  ( 1 )  ", "1"),
        ];
        for (expression, expected) in cases {
            assert_eq!(calc(expression).as_deref(), Ok(expected), "{expression}");
        }
        assert_eq!(
            Tool::parse("calculate", r#"{"expression":"1+1"}"#),
            Ok(Tool::Calculate {
                expression: "1+1".into()
            })
        );
    }

    #[test]
    fn a_bad_expression_says_what_and_where() {
        let cases = [
            ("", "expected a number at the end of the expression"),
            ("1 +", "expected a number at the end of the expression"),
            ("2 3", "expected an operator at character 3, found '3'"),
            ("(1 + 2", "expected ')' at the end of the expression"),
            ("1 + 2)", "expected an operator at character 6, found ')'"),
            ("1.2.3", "\"1.2.3\" at character 1 isn't a number"),
            ("2e", "expected an operator at character 2, found 'e'"),
            ("log(2)", "unknown name \"log\" at character 1"),
            (
                "sqrt 4",
                "expected '(' after sqrt at character 6, found '4'",
            ),
            ("1 / 0", "division by zero"),
            ("5 % (2 - 2)", "division by zero"),
            ("sqrt(-1)", "the result is not a finite number"),
            ("1e308 * 10", "the result is not a finite number"),
            ("1 # 2", "expected an operator at character 3, found '#'"),
        ];
        for (expression, expected) in cases {
            let err = calc(expression).unwrap_err();
            assert!(err.contains(expected), "{expression}: {err}");
        }
        assert!(
            Tool::parse("calculate", "{}")
                .unwrap_err()
                .contains("missing field")
        );
        assert!(
            Tool::parse("calculate", r#"{"expression":"1","x":1}"#)
                .unwrap_err()
                .contains("unknown field")
        );
    }

    #[test]
    fn the_calculator_refuses_huge_or_deeply_nested_input_without_overflowing() {
        let long = format!("1{}", "+1".repeat(MAX_EXPRESSION_CHARS / 2));
        assert!(calc(&long).unwrap_err().contains("longer than 1000"));
        let fits = format!("{}1{}", "(".repeat(99), ")".repeat(99));
        assert_eq!(calc(&fits).as_deref(), Ok("1"));
        for deep in [
            format!("{}1{}", "(".repeat(400), ")".repeat(400)),
            format!("{}1", "-".repeat(999)),
            format!("2{}", "^2".repeat(499)),
        ] {
            assert!(
                calc(&deep).unwrap_err().contains("deeper than 100"),
                "{deep}"
            );
        }
    }
}
