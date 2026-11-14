//! The Director's tools: what the model may ask the daemon to do. The model's output is
//! untrusted, so a call is parsed into a typed `Tool` once (`Tool::parse`); a bad call becomes
//! an error result the model can read and correct, never a failed turn.
//!
//! To add a tool: a variant, an entry in `specs`, an arm in `Tool::parse`, and an arm in
//! `DbTool::run` (database tools) or a function the chat calls (tools that only read elsewhere).

use std::collections::BTreeMap;
use std::path::Path;

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ts_rs::TS;

use crate::chat_completions::ToolSpec;
use crate::file_tools;
use crate::fs_scope::ScopedPath;
use crate::money::UsdNanos;
use crate::openrouter::{Balance, Budget, KeyStatus, OpenRouter, OpenRouterError, PeriodSpend};
use crate::projects;

/// Longest tool output kept, in characters; the rest is cut with a note.
pub const MAX_OUTPUT_CHARS: usize = 20_000;
/// Longest unknown tool name echoed back to the model, in characters.
const MAX_ECHOED_NAME_CHARS: usize = 64;

/// What a tool call produced. `is_error` tells the model (and the UI) the call did not work.
#[derive(Debug, PartialEq)]
pub struct Outcome {
    pub output: String,
    pub is_error: bool,
}

impl Outcome {
    pub fn ok(output: String) -> Self {
        Self::new(output, false)
    }

    pub fn error(message: impl Into<String>) -> Self {
        Self::new(message.into(), true)
    }

    fn new(output: String, is_error: bool) -> Self {
        let output = match output.char_indices().nth(MAX_OUTPUT_CHARS) {
            Some((end, _)) => format!(
                "{}\n[output truncated at {MAX_OUTPUT_CHARS} characters]",
                &output[..end]
            ),
            None => output,
        };
        Self { output, is_error }
    }
}

/// A validated tool call, grouped by how it runs.
#[derive(Debug, PartialEq)]
pub enum Tool {
    /// Runs inside the transaction that stores its result (see `DbTool::run`).
    Db(DbTool),
    /// Reads the OpenRouter balance and this key's spend and limits (see `get_budget`). It only
    /// reads, so it runs outside any transaction: if the daemon dies before its result is stored,
    /// running it again is harmless.
    GetBudget,
    /// Evaluates arithmetic (see `calculate`). Reads and changes nothing.
    Calculate { expression: String },
    /// Works on a file or directory in the session's folders (`file_tools`), after `fs_scope`
    /// allows its path.
    File(FileTool),
}

#[derive(Debug, Clone, PartialEq)]
pub enum FileTool {
    ListDir {
        path: String,
    },
    /// `offset` is 1-based; both are checked by `Tool::parse`.
    ReadFile {
        path: String,
        offset: usize,
        limit: usize,
    },
    /// `path` is "." (the first folder) when the model gave none.
    Search {
        path: String,
        pattern: Pattern,
        glob: Option<String>,
    },
    WriteFile {
        path: String,
        content: String,
    },
    /// `old_text` is not empty and differs from `new_text` (`Tool::parse` checks).
    EditFile {
        path: String,
        old_text: String,
        new_text: String,
        replace_all: bool,
    },
}

/// A `search` pattern, compiled when the call is parsed. Two are equal when their source is.
#[derive(Debug, Clone)]
pub struct Pattern(regex::bytes::Regex);

impl PartialEq for Pattern {
    fn eq(&self, other: &Self) -> bool {
        self.0.as_str() == other.0.as_str()
    }
}

impl FileTool {
    /// The path as the model gave it.
    pub fn path(&self) -> &str {
        match self {
            FileTool::ListDir { path }
            | FileTool::ReadFile { path, .. }
            | FileTool::Search { path, .. }
            | FileTool::WriteFile { path, .. }
            | FileTool::EditFile { path, .. } => path,
        }
    }

    /// Whether it changes the disk: its path then goes through `fs_scope::resolve_for_writing`,
    /// and the turn marks it running (`sessions::set_running`), since after a crash it may or
    /// may not have run.
    pub fn writes(&self) -> bool {
        match self {
            FileTool::ListDir { .. } | FileTool::ReadFile { .. } | FileTool::Search { .. } => false,
            FileTool::WriteFile { .. } | FileTool::EditFile { .. } => true,
        }
    }

    /// Runs the tool on `path`, which `fs_scope` allowed; `data_dir` is the daemon's, resolved,
    /// which a tool that walks directories skips. Blocks.
    pub fn run(&self, path: &ScopedPath, data_dir: &Path) -> Outcome {
        match self {
            FileTool::ListDir { .. } => file_tools::list_dir(path.path()),
            FileTool::ReadFile { offset, limit, .. } => {
                file_tools::read_file(path.path(), *offset, *limit)
            }
            FileTool::Search { pattern, glob, .. } => {
                file_tools::search(path.path(), &pattern.0, glob.as_deref(), data_dir)
            }
            FileTool::WriteFile { content, .. } => file_tools::write_file(path.path(), content),
            FileTool::EditFile {
                old_text,
                new_text,
                replace_all,
                ..
            } => file_tools::edit_file(path.path(), old_text, new_text, *replace_all),
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum DbTool {
    ListProjects,
    CreateProject { name: String },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArguments {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateProjectArguments {
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CalculateArguments {
    expression: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PathArguments {
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadFileArguments {
    path: String,
    offset: Option<usize>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchArguments {
    pattern: String,
    path: Option<String>,
    glob: Option<String>,
}

/// Longest `search` pattern, in characters.
const MAX_PATTERN_CHARS: usize = 1_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteFileArguments {
    path: String,
    content: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditFileArguments {
    path: String,
    old_text: String,
    new_text: String,
    #[serde(default)]
    replace_all: bool,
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
}

/// In offer order: `specs` lists the tools in the same order.
const TOOLSETS: &[Toolset] = &[
    Toolset {
        id: "projects",
        label: "Projects",
        tools: &["list_projects", "create_project"],
        needs_folder: false,
    },
    Toolset {
        id: "usage",
        label: "Usage",
        tools: &["get_budget"],
        needs_folder: false,
    },
    Toolset {
        id: "calculator",
        label: "Calculator",
        tools: &["calculate"],
        needs_folder: false,
    },
    Toolset {
        id: "files",
        label: "Files",
        tools: &["list_dir", "read_file", "search", "write_file", "edit_file"],
        needs_folder: true,
    },
];

/// A session's tool settings as stored: toolsets hidden from the model, and the policy of each
/// tool that isn't allowed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolSettings {
    /// Known toolset ids, sorted, unique.
    pub hidden_toolsets: Vec<String>,
    /// Only tools whose policy isn't `Allow`; a tool that isn't here is allowed.
    pub tool_policies: BTreeMap<String, Policy>,
}

impl ToolSettings {
    pub fn is_hidden(&self, toolset: &str) -> bool {
        self.hidden_toolsets.iter().any(|id| id == toolset)
    }

    pub fn policy(&self, tool: &str) -> Policy {
        self.tool_policies.get(tool).copied().unwrap_or_default()
    }

    /// The policy of every known tool, unset ones as `Allow`.
    pub fn all_policies(&self) -> BTreeMap<String, Policy> {
        specs()
            .iter()
            .map(|spec| (spec.name.to_owned(), self.policy(spec.name)))
            .collect()
    }
}

/// The tools the model is offered.
pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "list_projects",
            description: "List every project, oldest first.",
            parameters: json!({ "type": "object", "properties": {}, "additionalProperties": false }),
        },
        ToolSpec {
            name: "create_project",
            description: "Create a project.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "name": {
                        "type": "string",
                        "description": "1 to 200 characters."
                    }
                },
                "required": ["name"],
                "additionalProperties": false,
            }),
        },
        ToolSpec {
            name: "get_budget",
            description: "Read the OpenRouter credit balance and this key's spend and spending limits.",
            parameters: json!({ "type": "object", "properties": {}, "additionalProperties": false }),
        },
        ToolSpec {
            name: "calculate",
            description: "Evaluate an arithmetic expression in 64-bit floating point.",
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
            name: "list_dir",
            description: "List a directory in the chat's folders: one entry a line, sorted, as `d name/`, `f name size` (bytes) or `l name` (a link); at most 1,000.",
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
            name: "read_file",
            description: "Read a text file in the chat's folders as numbered lines. Long output stops early and says which offset to read from next.",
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
            name: "search",
            description: "Find the lines matching a regular expression in a file, or in every file under a directory, in the chat's folders. Shows each file's path, then its matching lines as `number: text`; at most 200 matches. Skips what .gitignore ignores, .git, binary files, files over 4 MB and names that usually hold secrets; links aren't followed.",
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
            name: "write_file",
            description: "Create a file in the chat's folders, or replace one whole, with the given text. Missing parent directories are created. To change part of a file, use edit_file.",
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
            name: "edit_file",
            description: "Replace exact text in a text file in the chat's folders. old_text must match the file exactly, whitespace and indentation included, and only once unless replace_all is set: read the file first. Line endings follow the file's.",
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
    ]
}

/// The tools that change state when they run. Every other tool only reads.
const WRITING_TOOLS: [&str; 3] = ["create_project", "write_file", "edit_file"];

/// What a client shows about a tool, in the order the model is offered them.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct ToolInfo {
    pub name: String,
    pub description: String,
    /// Changes state when it runs.
    pub writes: bool,
}

pub fn infos() -> Vec<ToolInfo> {
    specs()
        .into_iter()
        .map(|spec| ToolInfo {
            name: spec.name.to_owned(),
            description: spec.description.to_owned(),
            writes: WRITING_TOOLS.contains(&spec.name),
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
}

/// Every toolset with its tools, in offer order.
pub fn toolsets() -> Vec<ToolsetInfo> {
    TOOLSETS
        .iter()
        .map(|set| ToolsetInfo {
            id: set.id.to_owned(),
            label: set.label.to_owned(),
            needs_folder: set.needs_folder,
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

/// The tools offered to a session that has hidden the toolsets `hidden`, and does or doesn't
/// hold a folder (`has_folders`).
pub fn offered_specs(hidden: &[String], has_folders: bool) -> Vec<ToolSpec> {
    specs()
        .into_iter()
        .filter(|spec| {
            toolset_of(spec.name).is_some_and(|id| {
                !hidden.iter().any(|hidden| hidden == id) && (has_folders || !needs_folder(id))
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
    let known: Vec<&str> = specs().iter().map(|spec| spec.name).collect();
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
    /// Parses a call as the model wrote it. The error is a message for the model. Blank
    /// `arguments` count as `{}`, since some endpoints send that for a tool with no arguments.
    pub fn parse(name: &str, arguments: &str) -> Result<Tool, String> {
        let arguments = if arguments.trim().is_empty() {
            "{}"
        } else {
            arguments
        };
        let invalid = |err: serde_json::Error| format!("invalid arguments for {name}: {err}");
        match name {
            "list_projects" => {
                serde_json::from_str::<NoArguments>(arguments).map_err(invalid)?;
                Ok(Tool::Db(DbTool::ListProjects))
            }
            "create_project" => {
                let args: CreateProjectArguments =
                    serde_json::from_str(arguments).map_err(invalid)?;
                let name = projects::parse_name(&args.name)?;
                Ok(Tool::Db(DbTool::CreateProject { name }))
            }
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
            "list_dir" => {
                let args: PathArguments = serde_json::from_str(arguments).map_err(invalid)?;
                Ok(Tool::File(FileTool::ListDir { path: args.path }))
            }
            "read_file" => {
                let args: ReadFileArguments = serde_json::from_str(arguments).map_err(invalid)?;
                let offset = args.offset.unwrap_or(1);
                let limit = args.limit.unwrap_or(file_tools::MAX_LINES);
                if offset == 0 {
                    return Err("offset counts from 1".to_owned());
                }
                if limit == 0 || limit > file_tools::MAX_LINES {
                    return Err(format!("limit must be 1 to {}", file_tools::MAX_LINES));
                }
                Ok(Tool::File(FileTool::ReadFile {
                    path: args.path,
                    offset,
                    limit,
                }))
            }
            "search" => {
                let args: SearchArguments = serde_json::from_str(arguments).map_err(invalid)?;
                if args.pattern.is_empty() {
                    return Err("the pattern is empty".to_owned());
                }
                if args.pattern.chars().count() > MAX_PATTERN_CHARS {
                    return Err(format!(
                        "the pattern is longer than {MAX_PATTERN_CHARS} characters"
                    ));
                }
                // The crate's default size limit bounds what compiling it can take.
                let pattern = regex::bytes::Regex::new(&args.pattern)
                    .map_err(|err| format!("invalid pattern: {err}"))?;
                Ok(Tool::File(FileTool::Search {
                    path: args.path.unwrap_or_else(|| ".".to_owned()),
                    pattern: Pattern(pattern),
                    glob: args.glob,
                }))
            }
            "write_file" => {
                let args: WriteFileArguments = serde_json::from_str(arguments).map_err(invalid)?;
                Ok(Tool::File(FileTool::WriteFile {
                    path: args.path,
                    content: args.content,
                }))
            }
            "edit_file" => {
                let args: EditFileArguments = serde_json::from_str(arguments).map_err(invalid)?;
                if args.old_text.is_empty() {
                    return Err(
                        "old_text is empty; to write a whole file, use write_file".to_owned()
                    );
                }
                if args.old_text == args.new_text {
                    return Err(
                        "old_text and new_text are the same: nothing would change".to_owned()
                    );
                }
                Ok(Tool::File(FileTool::EditFile {
                    path: args.path,
                    old_text: args.old_text,
                    new_text: args.new_text,
                    replace_all: args.replace_all,
                }))
            }
            _ => Err(unknown_tool(name)),
        }
    }
}

impl DbTool {
    /// Runs the tool. Call it inside the transaction that stores the call's result, so a call
    /// either has both its effect and its result or neither.
    pub fn run(&self, tx: &Connection) -> rusqlite::Result<Outcome> {
        match self {
            DbTool::ListProjects => {
                let projects = projects::all(tx)?;
                Ok(Outcome::ok(to_json(&projects)))
            }
            DbTool::CreateProject { name } => {
                let project = projects::insert(tx, name)?;
                tracing::info!(project_id = project.id, "project created by the Director");
                Ok(Outcome::ok(to_json(&project)))
            }
        }
    }
}

/// The `get_budget` tool: reads the balance and this key's status from OpenRouter, both at once.
/// Each call has OpenRouter's own 20 s timeout.
pub async fn get_budget(openrouter: &OpenRouter) -> Outcome {
    let (balance, key) = tokio::join!(openrouter.balance(), openrouter.key_status());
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
        let list = Ok(Tool::Db(DbTool::ListProjects));
        assert_eq!(Tool::parse("list_projects", "{}"), list);
        assert_eq!(Tool::parse("list_projects", ""), list);
        assert_eq!(Tool::parse("list_projects", " \n"), list);
        assert_eq!(
            Tool::parse("create_project", r#"{"name": "  Acme "}"#),
            Ok(Tool::Db(DbTool::CreateProject {
                name: "Acme".into()
            }))
        );
        assert_eq!(Tool::parse("get_budget", "{}"), Ok(Tool::GetBudget));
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
            (
                "create_project",
                "{",
                "invalid arguments for create_project",
            ),
            ("create_project", "{}", "missing field"),
            ("create_project", r#"{"name":1}"#, "invalid type"),
            (
                "create_project",
                r#"{"name":"a","extra":1}"#,
                "unknown field",
            ),
            ("create_project", r#"{"name":"  "}"#, "must not be empty"),
            ("list_projects", r#"{"x":1}"#, "unknown field"),
            ("delete_everything", "{}", "unknown tool"),
        ];
        for (name, arguments, expected) in cases {
            let err = Tool::parse(name, arguments).unwrap_err();
            assert!(err.contains(expected), "{name} {arguments}: {err}");
        }
        let err = Tool::parse("delete_everything", "{}").unwrap_err();
        assert!(
            err.contains("list_projects, create_project, get_budget"),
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
    fn long_output_is_cut_with_a_note_counting_characters() {
        let exact = "é".repeat(MAX_OUTPUT_CHARS);
        assert_eq!(Outcome::ok(exact.clone()).output, exact);
        let cut = Outcome::ok(format!("{exact}é")).output;
        assert!(cut.starts_with(&exact));
        assert!(cut.ends_with("[output truncated at 20000 characters]"));
        assert!(!cut.starts_with(&format!("{exact}é")));
    }

    #[test]
    fn infos_follow_the_specs_and_say_which_tools_write() {
        let infos = infos();
        let names: Vec<&str> = infos.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "list_projects",
                "create_project",
                "get_budget",
                "calculate",
                "list_dir",
                "read_file",
                "search",
                "write_file",
                "edit_file"
            ]
        );
        let writes: Vec<bool> = infos.iter().map(|i| i.writes).collect();
        assert_eq!(
            writes,
            [false, true, false, false, false, false, false, true, true]
        );
        assert!(infos.iter().all(|i| !i.description.is_empty()));
        // The model sees the output's shape; descriptions don't spend tokens restating the format.
        assert!(infos.iter().all(|i| !i.description.contains("JSON")));
        // The writing list can't name a tool that doesn't exist.
        for name in WRITING_TOOLS {
            assert!(names.contains(&name), "{name}");
        }
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn hidden_toolsets_are_left_out_of_the_offer() {
        let offered = |hidden: &[&str]| -> Vec<&'static str> {
            offered_specs(&names(hidden), false)
                .iter()
                .map(|s| s.name)
                .collect()
        };
        assert_eq!(
            offered(&[]),
            ["list_projects", "create_project", "get_budget", "calculate"]
        );
        assert_eq!(offered(&["projects"]), ["get_budget", "calculate"]);
        assert_eq!(
            offered(&["usage"]),
            ["list_projects", "create_project", "calculate"]
        );
        assert_eq!(offered(&["usage", "projects"]), ["calculate"]);
        assert!(offered(&["usage", "projects", "calculator"]).is_empty());
    }

    #[test]
    fn the_file_tools_are_offered_only_with_a_folder() {
        let offered = |hidden: &[&str], has_folders: bool| -> Vec<&'static str> {
            offered_specs(&names(hidden), has_folders)
                .iter()
                .map(|s| s.name)
                .collect()
        };
        let all = ["projects", "usage", "calculator"];
        assert!(offered(&all, false).is_empty());
        assert_eq!(
            offered(&all, true),
            ["list_dir", "read_file", "search", "write_file", "edit_file"]
        );
        assert!(offered(&["projects", "usage", "calculator", "files"], true).is_empty());
        assert!(needs_folder("files") && !needs_folder("projects"));
    }

    #[test]
    fn file_tool_arguments_are_checked_and_defaulted() {
        assert_eq!(
            Tool::parse("read_file", r#"{"path":"a.txt"}"#),
            Ok(Tool::File(FileTool::ReadFile {
                path: "a.txt".into(),
                offset: 1,
                limit: file_tools::MAX_LINES
            }))
        );
        assert_eq!(
            Tool::parse("list_dir", r#"{"path":"."}"#),
            Ok(Tool::File(FileTool::ListDir { path: ".".into() }))
        );
        for bad in [
            r#"{"path":"a","offset":0}"#,
            r#"{"path":"a","limit":0}"#,
            r#"{"path":"a","limit":2001}"#,
            r#"{"path":"a","offset":-1}"#,
            r#"{"offset":1}"#,
            r#"{"path":"a","extra":1}"#,
        ] {
            assert!(Tool::parse("read_file", bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn writing_tools_are_checked_when_parsed_and_say_they_write() {
        let write = Tool::parse("write_file", r#"{"path":"a.txt","content":"hi\n"}"#).unwrap();
        assert_eq!(
            write,
            Tool::File(FileTool::WriteFile {
                path: "a.txt".into(),
                content: "hi\n".into()
            })
        );
        let edit = Tool::parse(
            "edit_file",
            r#"{"path":"a.txt","old_text":"hi","new_text":"bye"}"#,
        )
        .unwrap();
        assert_eq!(
            edit,
            Tool::File(FileTool::EditFile {
                path: "a.txt".into(),
                old_text: "hi".into(),
                new_text: "bye".into(),
                replace_all: false
            })
        );
        for tool in [write, edit] {
            let Tool::File(file) = tool else { panic!() };
            assert!(file.writes());
        }
        let read = Tool::parse("read_file", r#"{"path":"a"}"#).unwrap();
        let Tool::File(read) = read else { panic!() };
        assert!(!read.writes());

        for (name, arguments, expected) in [
            ("write_file", r#"{"path":"a"}"#, "missing field"),
            (
                "edit_file",
                r#"{"path":"a","old_text":"","new_text":"x"}"#,
                "old_text is empty",
            ),
            (
                "edit_file",
                r#"{"path":"a","old_text":"x","new_text":"x"}"#,
                "the same",
            ),
            (
                "edit_file",
                r#"{"path":"a","old_text":"x","new_text":"y","all":true}"#,
                "unknown field",
            ),
        ] {
            let err = Tool::parse(name, arguments).unwrap_err();
            assert!(err.contains(expected), "{arguments}: {err}");
        }
    }

    #[test]
    fn a_search_pattern_is_compiled_when_parsed_and_the_path_defaults_to_the_first_folder() {
        let Ok(Tool::File(FileTool::Search {
            path,
            pattern,
            glob,
        })) = Tool::parse("search", r#"{"pattern":"fn \\w+"}"#)
        else {
            panic!("search parses");
        };
        assert_eq!((path.as_str(), glob), (".", None));
        assert!(pattern.0.is_match(b"pub fn run("));
        assert_eq!(
            Tool::parse("search", r#"{"pattern":"x","path":"src","glob":"*.rs"}"#).unwrap(),
            Tool::parse("search", r#"{"glob":"*.rs","path":"src","pattern":"x"}"#).unwrap()
        );
        let long = json!({ "pattern": "a".repeat(MAX_PATTERN_CHARS + 1) }).to_string();
        for (arguments, expected) in [
            (r#"{"pattern":"("}"#, "invalid pattern"),
            (r#"{"pattern":""}"#, "the pattern is empty"),
            (r#"{"path":"."}"#, "missing field"),
            (r#"{"pattern":"x","regex":true}"#, "unknown field"),
            (long.as_str(), "longer than 1000"),
        ] {
            let err = Tool::parse("search", arguments).unwrap_err();
            assert!(err.contains(expected), "{arguments}: {err}");
        }
    }

    #[test]
    fn every_tool_is_in_exactly_one_toolset_in_offer_order() {
        for spec in specs() {
            let owners = TOOLSETS
                .iter()
                .filter(|set| set.tools.contains(&spec.name))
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
        let offered: Vec<&str> = specs().iter().map(|spec| spec.name).collect();
        assert_eq!(listed, offered);
        assert_eq!(toolset_of("get_budget"), Some("usage"));
        assert_eq!(toolset_of("frobnicate"), None);
    }

    #[test]
    fn hidden_toolsets_are_validated_deduplicated_and_sorted() {
        assert_eq!(
            parse_hidden(&names(&["usage", "projects", "usage"])).unwrap(),
            names(&["projects", "usage"])
        );
        assert_eq!(parse_hidden(&[]).unwrap(), Vec::<String>::new());
        let err = parse_hidden(&names(&["projects", "frobnicate"])).unwrap_err();
        assert!(err.contains("frobnicate") && err.contains("usage"), "{err}");
        // A tool's name is not a toolset's.
        assert!(parse_hidden(&names(&["get_budget"])).is_err());
        assert!(parse_hidden(&["n".repeat(10_000)]).unwrap_err().len() < 300);
    }

    #[test]
    fn policy_names_are_checked_and_unset_tools_are_allowed() {
        let ask = BTreeMap::from([("create_project".to_owned(), Policy::Ask)]);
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
        assert_eq!(settings.policy("list_projects"), Policy::Allow);
        assert_eq!(
            settings.all_policies(),
            BTreeMap::from([
                ("list_projects".to_owned(), Policy::Allow),
                ("create_project".to_owned(), Policy::Allow),
                ("get_budget".to_owned(), Policy::Deny),
                ("calculate".to_owned(), Policy::Allow),
                ("list_dir".to_owned(), Policy::Allow),
                ("read_file".to_owned(), Policy::Allow),
                ("search".to_owned(), Policy::Allow),
                ("write_file".to_owned(), Policy::Allow),
                ("edit_file".to_owned(), Policy::Allow),
            ])
        );
    }

    #[test]
    fn every_spec_is_parseable_by_name() {
        // The model is told these names; `parse` must know each of them.
        for spec in specs() {
            let args = match spec.name {
                "create_project" => r#"{"name":"x"}"#,
                "calculate" => r#"{"expression":"1"}"#,
                "list_dir" | "read_file" => r#"{"path":"."}"#,
                "search" => r#"{"pattern":"x"}"#,
                "write_file" => r#"{"path":"a","content":""}"#,
                "edit_file" => r#"{"path":"a","old_text":"x","new_text":"y"}"#,
                _ => "{}",
            };
            assert!(Tool::parse(spec.name, args).is_ok(), "{}", spec.name);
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
