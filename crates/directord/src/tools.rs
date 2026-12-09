//! The Director's tools: what the model may ask the daemon to do. The model's output is
//! untrusted, so a call is parsed into a typed `Tool` once (`Tool::parse`); a bad call becomes
//! an error result the model can read and correct, never a failed turn.
//!
//! To add a tool:
//! - a row in `TOOLS`, in its toolset's place. A new toolset also takes an entry in `TOOLSETS`,
//!   its `*_specs` in `specs`, and an icon in the web app's `TOOLSET_ICONS` (icons.ts);
//! - its spec in its toolset's `*_specs`, in the rows' order;
//! - an arm in `Tool::parse`, and a valid call in the tests' `valid_arguments`;
//! - a `Tool` variant if none fits, with its arm in `daemon_tool` (chat/calls/tool_calls.rs). A
//!   machine's tool goes in `Tool::writes`, `run_tool` and `gate` instead, and in
//!   `director-machine`;
//! - its line in docs/manual/tools.md, and its name in the tests' list of every tool.
//!
//! If the tools' definitions then outgrow `MOST_DIRECTOR_TOOL_CHARS` (chat/engine/prompt.rs),
//! raise it in the same change, with the reason.

use std::collections::BTreeMap;

use director_machine::Outcome;
use director_machine::file_tools::{self, FileTool, Pattern};
use director_machine::jobs::{self, StartCall};
use director_machine::kernels;
use director_machine::mcp_servers;
use director_machine::protocol::McpServer;
use director_machine::shell::{self, ShellCall};
use director_machine::terminal;
use serde::{Deserialize, Deserializer, Serialize, de};
use serde_json::{Value, json};
use ts_rs::TS;

use crate::agents;
use crate::chat_completions::ToolSpec;
use crate::chat_store;
use crate::compaction;
use crate::db::Db;
use crate::fanout;
use crate::machines::NewFolder;
use crate::notes::{self, NotesCall};
use crate::sessions::{self, Role};
use crate::tasks::{self, Task};
use crate::tiers::Tier;
use crate::timers;
use crate::web;
use crate::wiki::{self, WikiCall};

/// Longest unknown tool name echoed back to the model, in characters.
const MAX_ECHOED_NAME_CHARS: usize = 64;

/// A validated tool call, grouped by how it runs.
#[derive(Debug, PartialEq)]
pub enum Tool {
    /// Works on a file or directory in the session's folders, on the machine that holds them
    /// (`director_machine::protocol::serve`).
    File(FileTool),
    /// Runs a command in one of the session's folders, on the machine that holds them. Stop
    /// stops it (`Op::Cancel`).
    Shell(ShellCall),
    /// Starts a command in the background there (`jobs`): it answers at once, and the command's
    /// end comes as a message that wakes the chat.
    Start(StartCall),
    /// Stops a background command the chat started (`Op::Cancel`).
    StopJob { job: i64 },
    /// Hires an agent, or briefs one the caller hired (`chat::Chat::delegate`). Its arguments are
    /// checked here; what they name, there.
    Delegate(Delegation),
    /// Shows the caller's machines, models, spend and agents (`chat::Chat::overview`).
    Overview,
    /// Answers the ask of an agent below that the caller holds (`chat::Chat::decide_for`).
    Decide(AskDecision),
    /// Searches what compaction took out of the chat's own conversation, or the whole
    /// conversation of `agent`, one below it (`history_search`). Reads only.
    HistorySearch {
        pattern: Pattern,
        limit: usize,
        agent: Option<i64>,
    },
    /// Reads the chat's own conversation, or `agent`'s, from an entry on (`history_read`). Reads
    /// only.
    HistoryRead {
        from: i64,
        limit: usize,
        agent: Option<i64>,
    },
    /// Reads or changes the chat's team's wiki (`wiki`). A change is one transaction with its
    /// result.
    Wiki(WikiCall),
    /// Reads or changes one of the Director's notes (`notes`), as `Wiki` does.
    Notes(NotesCall),
    /// Calls a tool of an MCP server on the chat's machine (`Op::McpCall`), which is told the
    /// name it is offered under. `arguments` are a JSON object, which nothing here checks further:
    /// the server does. It may do anything, so it counts as writing, and Stop cuts it.
    Mcp { arguments: String },
    /// Sets the chat's timer (`timers`): `minutes` from now, the chat is woken with `note`, a
    /// message from itself; `minutes` 0 cancels it, and `note` is then empty. A change and its
    /// result land together, as for `Wiki`.
    /// `page`: a page of the chat's team's wiki whose write wakes it sooner
    /// (`timers::page_written`).
    Wake {
        minutes: u32,
        note: String,
        page: Option<String>,
    },
    /// Asks for the chat's conversation to be compacted once the step's tool results are in
    /// (`chat::drive_turn`), keeping `focus` (at most `compaction::MAX_FOCUS_CHARS`). Its result
    /// answers at once; the turn finds the request in the transcript
    /// (`chat_store::compaction_asked`).
    Compact { focus: Option<String> },
    /// Reads a web page on the server (`web`), once its URL passes the rule that it must already
    /// be in the conversation (`chat_store::url_seen`), or the user allows it.
    WebFetch(Fetch),
    /// Searches the web with Tavily, with the team's key, once its price fits the team's pool.
    WebSearch(web::Query),
    /// One model call per item (`fanout`, run by `chat::fanout`).
    LlmMap(fanout::MapCall),
    /// A cell in the chat's Python kernel on its machine (`Op::Python`), reviewed first as a
    /// shell command is. Stop interrupts it (`Op::Cancel`).
    Python(PythonCall),
    /// Keys typed into the chat's terminal on its machine (`Op::Terminal`), reviewed first when
    /// they run a line. Stop ends the wait (`Op::Cancel`); the terminal keeps running.
    Terminal(TerminalCall),
    /// Replaces the chat's task list (`tasks`), checked: sizes and statuses here, the agents it
    /// names where it is stored. Only Director's own database, so it is never reviewed or asked
    /// about.
    Tasks(Vec<Task>),
    /// Sets the user's rules and decisions for every agent in the chat's tree (`sessions::set_rules`), word for
    /// word, at most `sessions::MAX_RULES_CHARS`; `None` clears them. Only Director's own
    /// database, as `Tasks` is.
    Rules(Option<String>),
    /// A message to the user now, while agents still work (`plans/shared-pages.md`, 1): shown
    /// in the chat as the Director's, and pushed to their devices while they're away, as
    /// finished work is. At most `MAX_TELL_CHARS`. Only Director's own database, as `Tasks` is.
    UserTell(String),
    /// A hire's question for the agent that hired it (`plans/reports-together.md`, 2): kept on
    /// the hire (`sessions::ask_hirer`) until its next report, which begins with it and wakes
    /// the hirer at once. At most `MAX_TELL_CHARS`. Only Director's own database, as `Tasks` is.
    HirerAsk(String),
    /// A ticket for later (`plans/work-queue.md`, 2): it waits until the machine it names is
    /// free, then runs as a new chat with the Director (`tickets`).
    TicketsAdd(TicketArgs),
}

/// What `tickets_add` takes, checked but for the machine's name, which the call resolves.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TicketArgs {
    pub title: String,
    pub brief: String,
    #[serde(default)]
    pub priority: crate::tickets::Priority,
    #[serde(default)]
    pub machine: Option<String>,
    #[serde(default)]
    pub folders: Vec<String>,
    #[serde(default)]
    pub gpu_gb: Option<u32>,
    /// The model its chat runs on, as `agents_overview` lists models; with `tier`, the user's
    /// model for that tier. Neither: the Director's model.
    #[serde(default)]
    pub model: Option<ModelChoice>,
    #[serde(default)]
    pub tier: Option<Tier>,
}

/// Longest a message to the user (`user_tell`) can be, in characters.
pub const MAX_TELL_CHARS: usize = 4_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RulesArguments {
    rules: String,
}

impl RulesArguments {
    /// The rules as the user wrote them, less the blank lines and spaces around them.
    fn check(self) -> Result<Tool, String> {
        let rules = self.rules.trim();
        if rules.chars().count() > sessions::MAX_RULES_CHARS {
            return Err(format!(
                "rules must be at most {} characters",
                sessions::MAX_RULES_CHARS
            ));
        }
        Ok(Tool::Rules((!rules.is_empty()).then(|| rules.to_owned())))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AskArguments {
    question: String,
}

impl AskArguments {
    fn check(self) -> Result<Tool, String> {
        let question = self.question.trim();
        if question.is_empty() {
            return Err("question is empty: say what you need answered".to_owned());
        }
        if question.chars().count() > MAX_TELL_CHARS {
            return Err(format!(
                "question must be at most {MAX_TELL_CHARS} characters"
            ));
        }
        Ok(Tool::HirerAsk(question.to_owned()))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TellArguments {
    text: String,
}

impl TellArguments {
    /// The message, less the blank lines and spaces around it.
    fn check(self) -> Result<Tool, String> {
        let text = self.text.trim();
        if text.is_empty() {
            return Err("text is empty: say what the user should know".to_owned());
        }
        if text.chars().count() > MAX_TELL_CHARS {
            return Err(format!("text must be at most {MAX_TELL_CHARS} characters"));
        }
        Ok(Tool::UserTell(text.to_owned()))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TasksArguments {
    tasks: Vec<Task>,
}

/// A `terminal_send` call, checked.
#[derive(Clone, Debug, PartialEq)]
pub struct TerminalCall {
    pub keys: Vec<String>,
    pub wait: std::time::Duration,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TerminalArguments {
    keys: Vec<String>,
    wait_seconds: Option<u64>,
}

impl TerminalArguments {
    fn check(self) -> Result<Tool, String> {
        terminal::check_keys(&self.keys)?;
        let wait_ms = match self.wait_seconds {
            None => terminal::DEFAULT_WAIT_MS,
            Some(seconds) => seconds.saturating_mul(1_000),
        };
        if wait_ms > terminal::MAX_WAIT_MS {
            return Err(format!(
                "wait_seconds must be 0 to {}",
                terminal::MAX_WAIT_MS / 1_000
            ));
        }
        Ok(Tool::Terminal(TerminalCall {
            keys: self.keys,
            wait: std::time::Duration::from_millis(wait_ms),
        }))
    }
}

/// A `python_run` call, checked.
#[derive(Clone, Debug, PartialEq)]
pub struct PythonCall {
    pub code: String,
    pub timeout: std::time::Duration,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PythonArguments {
    code: String,
    timeout_seconds: Option<u64>,
}

impl PythonArguments {
    fn check(self) -> Result<Tool, String> {
        if self.code.trim().is_empty() || self.code.chars().count() > kernels::MAX_CODE_CHARS {
            return Err(format!(
                "code must be 1 to {} characters",
                kernels::MAX_CODE_CHARS
            ));
        }
        let seconds = self
            .timeout_seconds
            .unwrap_or(kernels::DEFAULT_TIMEOUT_SECS);
        if !(1..=kernels::MAX_TIMEOUT_SECS).contains(&seconds) {
            return Err(format!(
                "timeout_seconds must be 1 to {}",
                kernels::MAX_TIMEOUT_SECS
            ));
        }
        Ok(Tool::Python(PythonCall {
            code: self.code,
            timeout: std::time::Duration::from_secs(seconds),
        }))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchArguments {
    query: String,
    max_results: Option<u32>,
    recent: Option<String>,
    domains: Option<Vec<String>>,
}

/// Longest search query, in characters; Tavily's own limit is about this.
const MAX_QUERY_CHARS: usize = 400;
/// Most domains a search may be limited to.
const MAX_DOMAINS: usize = 20;

impl SearchArguments {
    fn check(self) -> Result<Tool, String> {
        let query = self.query.trim().to_owned();
        if query.is_empty() || query.chars().count() > MAX_QUERY_CHARS {
            return Err(format!("query must be 1 to {MAX_QUERY_CHARS} characters"));
        }
        let max_results = match self.max_results {
            None => web::DEFAULT_RESULTS,
            Some(n) if (1..=web::MAX_RESULTS).contains(&n) => n,
            Some(_) => return Err(format!("max_results must be 1 to {}", web::MAX_RESULTS)),
        };
        if let Some(recent) = &self.recent
            && !["day", "week", "month", "year"].contains(&recent.as_str())
        {
            return Err("recent must be day, week, month or year".into());
        }
        let domains = self.domains.unwrap_or_default();
        let plain = |domain: &String| {
            !domain.is_empty()
                && domain.len() <= 253
                && domain
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        };
        if domains.len() > MAX_DOMAINS || !domains.iter().all(plain) {
            return Err(format!(
                "domains must be at most {MAX_DOMAINS} names like example.com"
            ));
        }
        Ok(Tool::WebSearch(web::Query {
            query,
            max_results,
            recent: self.recent,
            domains,
        }))
    }
}

/// A `web_fetch` call.
#[derive(Debug, PartialEq)]
pub struct Fetch {
    /// Parsed, without its fragment: what is fetched.
    pub url: reqwest::Url,
    /// As the model wrote it, for the URL rule (`web::url_forms`).
    pub written: String,
    /// The first character of the page to show.
    pub offset: usize,
    /// Most characters to show, 1 to `web::MAX_FETCH_CHARS`.
    pub max_chars: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FetchArguments {
    url: String,
    offset: Option<usize>,
    max_chars: Option<usize>,
}

impl FetchArguments {
    fn check(self) -> Result<Tool, String> {
        let written = self.url.trim().to_owned();
        let mut url = reqwest::Url::parse(&written)
            .map_err(|err| format!("url must be an absolute http or https URL: {err}"))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(format!("url must be http or https, not {}", url.scheme()));
        }
        url.set_fragment(None);
        Ok(Tool::WebFetch(Fetch {
            url,
            written,
            offset: self.offset.unwrap_or(0),
            max_chars: limit_of(self.max_chars, web::MAX_FETCH_CHARS, web::MAX_FETCH_CHARS)
                .map_err(|_| format!("max_chars must be 1 to {}", web::MAX_FETCH_CHARS))?,
        }))
    }
}

/// Most entries `history_search` lists, and its default.
const MAX_HISTORY_HITS: usize = 50;
const DEFAULT_HISTORY_HITS: usize = 20;
/// Most entries `history_read` returns, and its default.
const MAX_HISTORY_READ: usize = 100;
const DEFAULT_HISTORY_READ: usize = 20;

/// Longest brief, in characters, as long as a user's message.
const MAX_BRIEF_CHARS: usize = 20_000;

/// An `agents_decide` call: the answer to agent `agent`'s ask on its call `call_id`.
#[derive(Debug, PartialEq)]
pub struct AskDecision {
    pub agent: i64,
    pub call_id: String,
    pub ruling: Ruling,
    /// Why, for the agent and the user: at most 2,000 characters; `None` when blank.
    pub note: Option<String>,
}

/// What `agents_decide` does with an ask.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ruling {
    /// The call runs, and the agent's turn goes on.
    Allow,
    /// The call gets an error result naming the decider, and the agent's turn goes on from it,
    /// unless the agent is paused or its tree has run its turns without the user.
    Deny,
    /// The ask goes to the decider's own hirer, or to the user above a chat with the Director.
    Pass,
}

/// Longest `agents_decide` note, in characters.
const MAX_DECIDE_NOTE_CHARS: usize = 2_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DecideArguments {
    agent: i64,
    call: String,
    decision: Ruling,
    note: Option<String>,
}

impl DecideArguments {
    fn check(self) -> Result<AskDecision, String> {
        if self.call.is_empty() || self.call.chars().count() > 200 {
            return Err("call must be 1 to 200 characters: the id the ask gives".into());
        }
        let note = self.note.filter(|note| !note.trim().is_empty());
        if note
            .as_ref()
            .is_some_and(|note| note.chars().count() > MAX_DECIDE_NOTE_CHARS)
        {
            return Err(format!(
                "note must be at most {MAX_DECIDE_NOTE_CHARS} characters"
            ));
        }
        Ok(AskDecision {
            agent: self.agent,
            call_id: self.call,
            ruling: self.decision,
            note,
        })
    }
}

/// An `agents_delegate` call.
#[derive(Debug, PartialEq)]
pub struct Delegation {
    /// What the agent is told: not blank, at most 20,000 characters, as written.
    pub brief: String,
    pub to: Hire,
}

/// Whom an `agents_delegate` call briefs.
#[derive(Debug, PartialEq)]
pub enum Hire {
    New(Box<NewAgent>),
    /// One of the caller's agents, with other folders on its machine when `folders` is (never
    /// none), and another model when `model` or `tier` is (never both): its next call is on it.
    Agent {
        id: i64,
        folders: Option<Vec<String>>,
        model: Option<ModelChoice>,
        tier: Option<Tier>,
    },
}

/// A new agent, each choice left out being the caller's own.
#[derive(Debug, PartialEq)]
pub struct NewAgent {
    /// `None`: its type's role, else a worker.
    pub role: Option<Role>,
    /// An agent type's name (`agent_types`); `None`: the plain role's.
    pub agent_type: Option<String>,
    /// At most `MAX_TITLE_CHARS`, not blank. `None` only hires from a chat whose frozen tools
    /// are older than the title being needed (`title_needed`).
    pub title: Option<String>,
    /// A machine's name, or `agents::THIS_COMPUTER`.
    pub machine: Option<String>,
    pub folders: Option<Vec<String>>,
    /// A folder to make for it on its machine (`Op::MakeFolder`), new and empty, which it works
    /// in along with `folders`; the caller's own folders aren't added. Made after every other
    /// check (`Chat::hire`).
    pub new_folder: Option<NewFolder>,
    pub model: Option<ModelChoice>,
    /// One of the account's tiers instead of `model` (`tiers`); never both.
    pub tier: Option<Tier>,
}

/// A model as `agents_overview` lists it: its provider, its id, and for a machine's model the
/// machine, by the name `agents_overview` gives it. Also what a model tier is (`tiers`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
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
    #[serde(rename = "type")]
    kind: Option<String>,
    title: Option<String>,
    machine: Option<String>,
    folders: Option<Vec<String>>,
    new_folder: Option<NewFolder>,
    model: Option<ModelChoice>,
    tier: Option<Tier>,
    /// Taken and ignored: a chat whose tools were frozen before the pool (`plans/work-queue.md`)
    /// still offers it, as needed to hire.
    #[serde(rename = "budget_usd")]
    _budget_usd: Option<serde_json::Value>,
}

/// Longest `agents_delegate` title, in characters.
pub const MAX_TITLE_CHARS: usize = 60;
/// Where a title made from a brief is cut (`fallback_title`), in characters.
const FALLBACK_TITLE_CHARS: usize = 48;
/// What `agents_delegate`'s spec says of its title: a frozen spec that says otherwise is older
/// than the title being needed (`title_needed`).
const TITLE_DESCRIPTION: &str = "Needed to hire: a few words that name the job, at most 60 \
                                 characters, for the user's board and your list of agents.";

/// Whether a hire from a chat whose frozen `agents_delegate` spec is `frozen` needs a title: yes
/// when it says so, and with none frozen, whose calls send the spec as it is now. A chat frozen
/// before titles were needed was told the brief's first line is the default (`fallback_title`).
pub fn title_needed(frozen: Option<&ToolSpec>) -> bool {
    frozen.is_none_or(|spec| {
        spec.parameters["properties"]["title"]["description"] == TITLE_DESCRIPTION
    })
}

/// A hire's title when its call gave none: its brief's first non-blank line, cut at the last word
/// boundary before `FALLBACK_TITLE_CHARS` characters, with "…" after the cut.
pub fn fallback_title(brief: &str) -> String {
    let line = brief
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let Some((end, _)) = line.char_indices().nth(FALLBACK_TITLE_CHARS) else {
        return line.to_owned();
    };
    let head = &line[..end];
    // A word that ends at the cut is whole.
    let words = match line[end..].starts_with(char::is_whitespace) {
        true => head,
        false => head
            .rfind(char::is_whitespace)
            .map_or(head, |space| &head[..space]),
    };
    format!("{}…", words.trim_end())
}

/// What `agents_delegate` with `agent` refuses past what a brief may give.
const BRIEF_ONLY: &str = "with agent, give only brief, folders and model or tier";

impl DelegateArguments {
    fn check(self) -> Result<Delegation, String> {
        if self.brief.trim().is_empty() {
            return Err("brief must not be blank".into());
        }
        if self
            .title
            .as_ref()
            .is_some_and(|title| title.trim().chars().count() > MAX_TITLE_CHARS)
        {
            return Err(format!(
                "title must be at most {MAX_TITLE_CHARS} characters"
            ));
        }
        if self.brief.chars().count() > MAX_BRIEF_CHARS {
            return Err(format!(
                "brief must be at most {MAX_BRIEF_CHARS} characters"
            ));
        }
        if self.model.is_some() && self.tier.is_some() {
            return Err("give model or tier, not both".into());
        }
        let to = match self.agent {
            Some(id) => {
                let new_only = [
                    self.role.is_some(),
                    self.kind.is_some(),
                    self.title.is_some(),
                    self.machine.is_some(),
                    self.new_folder.is_some(),
                ];
                if new_only.contains(&true) {
                    return Err(BRIEF_ONLY.into());
                }
                // An agent left with none would lose its file and shell tools mid-job.
                if self.folders.as_ref().is_some_and(Vec::is_empty) {
                    return Err("folders must name at least one".into());
                }
                Hire::Agent {
                    id,
                    folders: self.folders,
                    model: self.model,
                    tier: self.tier,
                }
            }
            None => Hire::New(Box::new(NewAgent {
                role: match self.role.as_deref() {
                    None => None,
                    Some("worker") => Some(Role::Worker),
                    Some("manager") => Some(Role::Manager),
                    Some(_) => return Err("role must be worker or manager".into()),
                },
                agent_type: self.kind,
                title: self
                    .title
                    .map(|title| title.trim().to_owned())
                    .filter(|title| !title.is_empty()),
                machine: self.machine,
                folders: self.folders,
                new_folder: self.new_folder,
                model: self.model,
                tier: self.tier,
            })),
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
struct StopArguments {
    job: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WakeArguments {
    minutes: u32,
    #[serde(default)]
    note: String,
    #[serde(default)]
    page: Option<String>,
}

impl WakeArguments {
    fn check(self) -> Result<Tool, String> {
        if self.minutes == 0 {
            return Ok(Tool::Wake {
                minutes: 0,
                note: String::new(),
                page: None,
            });
        }
        if !(timers::MIN_MINUTES..=timers::MAX_MINUTES).contains(&self.minutes) {
            return Err(format!(
                "minutes must be {} to {}",
                timers::MIN_MINUTES,
                timers::MAX_MINUTES
            ));
        }
        if self.note.trim().is_empty() {
            return Err("note must not be blank".into());
        }
        if self.note.chars().count() > timers::MAX_NOTE_CHARS {
            return Err(format!(
                "note must be at most {} characters",
                timers::MAX_NOTE_CHARS
            ));
        }
        let page = self.page.map(|page| page.trim().to_owned());
        if let Some(page) = &page {
            wiki::check_path(page).map_err(|why| format!("page: {why}"))?;
        }
        Ok(Tool::Wake {
            minutes: self.minutes,
            note: self.note,
            page,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompactArguments {
    focus: Option<String>,
}

impl CompactArguments {
    fn check(self) -> Result<Tool, String> {
        let focus = self.focus.filter(|focus| !focus.trim().is_empty());
        let chars = focus.as_ref().map_or(0, |focus| focus.chars().count());
        // Its length, so the next try fits: run 11's manager cut its focus three times by guess.
        if chars > compaction::MAX_FOCUS_CHARS {
            return Err(format!(
                "focus must be at most {} characters; this one is {chars}",
                compaction::MAX_FOCUS_CHARS
            ));
        }
        Ok(Tool::Compact { focus })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HistorySearchArguments {
    pattern: String,
    limit: Option<usize>,
    #[serde(default, deserialize_with = "some_id")]
    agent: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryReadArguments {
    #[serde(deserialize_with = "id")]
    from: i64,
    limit: Option<usize>,
    #[serde(default, deserialize_with = "some_id")]
    agent: Option<i64>,
}

/// An entry's or an agent's id, as a number or as the tools and summaries show it: `#1234`. A
/// summary's note names its range as "entries #8 to #328", and models pass `"#8"` on (the swarm
/// eval's run 10).
fn id<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Id {
        Number(i64),
        Text(String),
    }
    match Id::deserialize(deserializer)? {
        Id::Number(id) => Ok(id),
        Id::Text(text) => text
            .trim()
            .strip_prefix('#')
            .unwrap_or(text.trim())
            .parse()
            .map_err(|_| {
                de::Error::custom(format!("{text:?} is not an id, such as 1234 or \"#1234\""))
            }),
    }
}

/// `id`, for one that may be left out.
fn some_id<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<i64>, D::Error> {
    id(deserializer).map(Some)
}

/// The arguments of any wiki tool: each takes the ones its spec names (`WikiArguments::check`),
/// and refuses the others.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WikiArguments {
    path: Option<String>,
    prefix: Option<String>,
    offset: Option<usize>,
    limit: Option<usize>,
    pattern: Option<String>,
    query: Option<String>,
    content: Option<String>,
    old_text: Option<String>,
    new_text: Option<String>,
    replace_all: Option<bool>,
}

impl WikiArguments {
    /// The call to wiki tool `name` these make; the error is a message for the model.
    fn check(self, name: &str) -> Result<WikiCall, String> {
        let given = [
            ("path", self.path.is_some()),
            ("prefix", self.prefix.is_some()),
            ("offset", self.offset.is_some()),
            ("limit", self.limit.is_some()),
            ("pattern", self.pattern.is_some()),
            ("query", self.query.is_some()),
            ("content", self.content.is_some()),
            ("old_text", self.old_text.is_some()),
            ("new_text", self.new_text.is_some()),
            ("replace_all", self.replace_all.is_some()),
        ];
        let takes: &[&str] = match name {
            "wiki_list" => &["prefix"],
            "wiki_read" => &["path", "offset", "limit"],
            "wiki_search" => &["pattern", "prefix"],
            "wiki_find" => &["query", "prefix"],
            "wiki_write" => &["path", "content"],
            "wiki_delete" => &["path"],
            _ => &["path", "old_text", "new_text", "replace_all"],
        };
        if let Some((field, _)) = given
            .iter()
            .find(|(field, set)| *set && !takes.contains(field))
        {
            return Err(format!(
                "invalid arguments for {name}: unknown field `{field}`"
            ));
        }
        let needed = |value: Option<String>, field: &str| {
            value.ok_or_else(|| format!("invalid arguments for {name}: missing field `{field}`"))
        };
        let path = |value: Option<String>| {
            let path = needed(value, "path")?;
            wiki::check_path(&path)?;
            Ok::<_, String>(path)
        };
        Ok(match name {
            "wiki_list" => WikiCall::List {
                prefix: self.prefix.unwrap_or_default(),
            },
            "wiki_read" => {
                let offset = self.offset.unwrap_or(1);
                if offset == 0 {
                    return Err("offset counts from 1".to_owned());
                }
                WikiCall::Read {
                    path: path(self.path)?,
                    offset,
                    limit: limit_of(self.limit, file_tools::MAX_LINES, file_tools::MAX_LINES)?,
                }
            }
            "wiki_search" => WikiCall::Search {
                pattern: Pattern::parse(&needed(self.pattern, "pattern")?)?,
                prefix: self.prefix.unwrap_or_default(),
            },
            "wiki_find" => {
                let terms = wiki::find::terms(&needed(self.query, "query")?);
                if terms.is_empty() {
                    return Err("query has no words to find".to_owned());
                }
                WikiCall::Find {
                    terms,
                    prefix: self.prefix.unwrap_or_default(),
                }
            }
            "wiki_write" => WikiCall::Write {
                path: path(self.path)?,
                content: needed(self.content, "content")?,
            },
            "wiki_delete" => WikiCall::Delete {
                path: path(self.path)?,
            },
            _ => {
                let (old_text, new_text) = (
                    needed(self.old_text, "old_text")?,
                    needed(self.new_text, "new_text")?,
                );
                if old_text.is_empty() {
                    return Err("old_text is empty; to write a whole page, use wiki_write".into());
                }
                if old_text == new_text {
                    return Err("old_text and new_text are the same: nothing would change".into());
                }
                WikiCall::Edit {
                    path: path(self.path)?,
                    old_text,
                    new_text,
                    replace_all: self.replace_all.unwrap_or(false),
                }
            }
        })
    }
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

/// A group of tools a session shows to the model or hides as one. Every tool is in exactly one
/// (`ToolFacts::toolset`).
struct Toolset {
    id: &'static str,
    label: &'static str,
    /// Offered only while the session holds a folder.
    needs_folder: bool,
    /// Offered only to an agent that hires: the Director or a manager (`agents::hires`).
    hirers_only: bool,
    /// Offered only to a chat with the Director, not to its hires.
    directors_only: bool,
    /// Offered only to an agent another agent hired.
    hired_only: bool,
}

/// In offer order: `TOOLS` and `specs` list the tools in the same order.
const TOOLSETS: &[Toolset] = &[
    Toolset {
        id: "history",
        label: "History",
        needs_folder: false,
        hirers_only: false,
        directors_only: false,
        hired_only: false,
    },
    Toolset {
        id: "wiki",
        label: "Wiki",
        needs_folder: false,
        hirers_only: false,
        directors_only: false,
        hired_only: false,
    },
    Toolset {
        id: "notes",
        label: "Notes",
        needs_folder: false,
        hirers_only: false,
        directors_only: true,
        hired_only: false,
    },
    Toolset {
        id: "files",
        label: "Files",
        needs_folder: true,
        hirers_only: false,
        directors_only: false,
        hired_only: false,
    },
    Toolset {
        id: "shell",
        label: "Shell",
        needs_folder: true,
        hirers_only: false,
        directors_only: false,
        hired_only: false,
    },
    Toolset {
        id: "agents",
        label: "Agents",
        needs_folder: false,
        hirers_only: true,
        directors_only: false,
        hired_only: false,
    },
    Toolset {
        id: "wake",
        label: "Wake",
        needs_folder: false,
        hirers_only: false,
        directors_only: false,
        hired_only: false,
    },
    // Not in `MEMORY_TOOLSETS`: compacting the chat's own context reaches past nothing.
    Toolset {
        id: "context",
        label: "Context",
        needs_folder: false,
        hirers_only: false,
        directors_only: false,
        hired_only: false,
    },
    Toolset {
        id: "web",
        label: "Web",
        needs_folder: false,
        hirers_only: false,
        directors_only: false,
        hired_only: false,
    },
    Toolset {
        id: "llm",
        label: "LLM",
        needs_folder: false,
        hirers_only: false,
        directors_only: false,
        hired_only: false,
    },
    Toolset {
        id: "python",
        label: "Python",
        needs_folder: true,
        hirers_only: false,
        directors_only: false,
        hired_only: false,
    },
    Toolset {
        id: "terminal",
        label: "Terminal",
        needs_folder: true,
        hirers_only: false,
        directors_only: false,
        hired_only: false,
    },
    // Not in `MEMORY_TOOLSETS`: the list is the chat's own, which No memory leaves alone.
    Toolset {
        id: "tasks",
        label: "Tasks",
        needs_folder: false,
        hirers_only: false,
        directors_only: false,
        hired_only: false,
    },
    // The chat's own tree, as `tasks` is.
    Toolset {
        id: "rules",
        label: "Rules",
        needs_folder: false,
        hirers_only: false,
        directors_only: true,
        hired_only: false,
    },
    // The user, as `rules` is: an agent's messages are for the agent that hired it.
    Toolset {
        id: "user",
        label: "User",
        needs_folder: false,
        hirers_only: false,
        directors_only: true,
        hired_only: false,
    },
    // The agent that hired it, as `user` is the Director's: Director's own record.
    Toolset {
        id: "hirer",
        label: "Hirer",
        needs_folder: false,
        hirers_only: false,
        directors_only: false,
        hired_only: true,
    },
    // The account's queue of work for later (`tickets`), for the agents that hire.
    Toolset {
        id: "tickets",
        label: "Tickets",
        needs_folder: false,
        hirers_only: true,
        directors_only: false,
        hired_only: false,
    },
];

/// What a client and the daemon know of a built-in tool besides its spec: a row of `TOOLS`.
struct ToolFacts {
    name: &'static str,
    /// The id of its toolset, which its name starts with.
    toolset: &'static str,
    /// The few words a client shows for it. The model reads its spec's `description` instead,
    /// which also carries the rules for calling it.
    summary: &'static str,
    /// Changes state when it runs; else it only reads.
    writes: bool,
    /// For a tool a machine runs, the machine's own name for it (`director_machine::protocol`):
    /// what `Op::Run` carries, so every `director-machine` already installed keeps working, and
    /// what the sentinel is shown, since its prompt and its evaluation name these.
    machine: Option<&'static str>,
}

impl ToolFacts {
    fn info(&self) -> ToolInfo {
        ToolInfo {
            name: self.name.to_owned(),
            summary: self.summary.to_owned(),
            writes: self.writes,
        }
    }
}

const READS: bool = false;
const WRITES: bool = true;

/// A row of `TOOLS`.
const fn tool(
    name: &'static str,
    toolset: &'static str,
    summary: &'static str,
    writes: bool,
    machine: Option<&'static str>,
) -> ToolFacts {
    ToolFacts {
        name,
        toolset,
        summary,
        writes,
        machine,
    }
}

/// Every built-in tool, in offer order: by toolset in `TOOLSETS` order, as `specs` lists them.
/// One line each: name, toolset, summary, whether it writes, and its machine's name.
#[rustfmt::skip]
const TOOLS: &[ToolFacts] = &[
    tool("history_search", "history", "Search what was compacted", READS, None),
    tool("history_read", "history", "Read earlier messages", READS, None),
    tool("wiki_list", "wiki", "List the team's wiki pages", READS, None),
    tool("wiki_read", "wiki", "Read a wiki page", READS, None),
    tool("wiki_search", "wiki", "Search the team's wiki", READS, None),
    tool("wiki_find", "wiki", "Find wiki pages by words", READS, None),
    tool("wiki_write", "wiki", "Create or replace a wiki page", WRITES, None),
    tool("wiki_edit", "wiki", "Replace text in a wiki page", WRITES, None),
    tool("wiki_delete", "wiki", "Delete a wiki page", WRITES, None),
    tool("notes_read", "notes", "Read a note", READS, None),
    tool("notes_find", "notes", "Find notes by words", READS, None),
    tool("notes_write", "notes", "Replace a note", WRITES, None),
    tool("notes_edit", "notes", "Replace text in a note", WRITES, None),
    tool("files_list", "files", "List folder contents", READS, Some("list_dir")),
    tool("files_read", "files", "Read a file", READS, Some("read_file")),
    tool("files_search", "files", "Find text matching a pattern", READS, Some("search")),
    tool("files_write", "files", "Create or overwrite a file", WRITES, Some("write_file")),
    tool("files_edit", "files", "Replace text in a file", WRITES, Some("edit_file")),
    tool("shell_run", "shell", "Run a command", WRITES, Some("shell")),
    tool("shell_start", "shell", "Start a command in the background", WRITES, Some("shell_start")),
    tool("shell_stop", "shell", "Stop a background command", WRITES, None),
    tool("agents_delegate", "agents", "Hire or brief an agent", WRITES, None),
    tool("agents_overview", "agents", "See machines, models and agents", READS, None),
    tool("agents_decide", "agents", "Answer an agent's ask", WRITES, None),
    tool("wake_after", "wake", "Set a timer to be woken", WRITES, None),
    tool("context_compact", "context", "Compact the conversation", READS, None),
    tool("web_search", "web", "Search the web", READS, None),
    tool("web_fetch", "web", "Read a web page", READS, None),
    tool("llm_map", "llm", "Run a prompt on many items", WRITES, None),
    tool("python_run", "python", "Run Python, keeping variables", WRITES, None),
    tool("terminal_send", "terminal", "Type into a terminal", WRITES, None),
    tool("tasks_update", "tasks", "Update the task list", WRITES, None),
    tool("rules_set", "rules", "Set rules for every agent", WRITES, None),
    tool("user_tell", "user", "Tell the user now", WRITES, None),
    tool("hirer_ask", "hirer", "Ask your hirer", WRITES, None),
    tool("tickets_add", "tickets", "Add a ticket for later", WRITES, None),
];

/// Built-in tool `name`'s row, if there is such a tool.
fn facts(name: &str) -> Option<&'static ToolFacts> {
    TOOLS.iter().find(|facts| facts.name == name)
}

/// The toolsets that reach past a chat, which a No memory chat hides (`sessions::Session::memory`):
/// other chats, the team's wiki and the Director's notes. Sorted, as stored lists are.
pub const MEMORY_TOOLSETS: [&str; 3] = ["history", "notes", "wiki"];

/// Names a model may still call a tool by, and the tool each is now: a chat under way keeps the
/// names its system entry froze until its next one, stored calls keep theirs, and a machine's
/// messages name its own tools ("use write_file"). Kept for good (`plans/superagent.md`, Phase 2).
const RENAMED: [(&str, &str); 8] = [
    ("list_dir", "files_list"),
    ("read_file", "files_read"),
    ("search", "files_search"),
    ("write_file", "files_write"),
    ("edit_file", "files_edit"),
    ("shell", "shell_run"),
    ("delegate", "agents_delegate"),
    ("overview", "agents_overview"),
];

/// The tool `name` is now: itself, or the tool an old name became (`RENAMED`). Everything that
/// looks up a tool a model called goes through this.
pub fn canonical(name: &str) -> &str {
    RENAMED
        .iter()
        .find(|(old, _)| *old == name)
        .map_or(name, |(_, new)| new)
}

/// The machine's own name for tool `tool` (`ToolFacts::machine`); `None` for a tool the daemon
/// runs.
pub fn machine_name(tool: &str) -> Option<&'static str> {
    facts(tool).and_then(|facts| facts.machine)
}

/// Every built-in tool's policy until a session sets another. `shell_run` is allowed too: the
/// sentinel reviews each of its calls first (`sentinel`), and leaves any it can't review to the
/// user.
pub const DEFAULT_POLICY: Policy = Policy::Allow;

/// What every MCP tool's name, and its server's toolset id, starts with: the tool
/// `mcp__<server>__<tool>` is in the toolset `mcp__<server>` (`director_machine::mcp_servers`).
pub const MCP_PREFIX: &str = "mcp__";

/// The toolset of `name` if it is an MCP tool's name: `mcp__<server>` for `mcp__<server>__<tool>`
/// with a name a server can have, a tool's characters and at most 64 in all. The tool may not
/// exist, or no longer.
fn mcp_toolset(name: &str) -> Option<&str> {
    let (server, tool) = name.strip_prefix(MCP_PREFIX)?.split_once("__")?;
    let fits = name.len() <= 64
        && mcp_servers::check_name(server).is_ok()
        && !tool.is_empty()
        && tool
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-');
    fits.then(|| &name[..MCP_PREFIX.len() + server.len()])
}

/// Whether `id` is an MCP server's toolset: `mcp__<server>` with a name a server can have.
fn is_mcp_toolset(id: &str) -> bool {
    id.strip_prefix(MCP_PREFIX)
        .is_some_and(|server| mcp_servers::check_name(server).is_ok())
}

/// Tool `name`'s policy until a session sets another: an MCP tool asks, since it may do anything
/// its server can and the sentinel reviews it only under Autopilot (`sentinel::asked`); every
/// other tool has `DEFAULT_POLICY`.
pub fn default_policy(name: &str) -> Policy {
    if name.starts_with(MCP_PREFIX) {
        Policy::Ask
    } else {
        DEFAULT_POLICY
    }
}

/// A session's tool settings as stored: toolsets hidden from the model, and the policy of each
/// tool that isn't its default (`default_policy`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolSettings {
    /// Known toolset ids and MCP servers' (`mcp__<server>`), sorted, unique.
    pub hidden_toolsets: Vec<String>,
    /// Only tools whose policy isn't their default; a tool that isn't here has that.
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
            .unwrap_or_else(|| default_policy(tool))
    }

    /// These settings with `toolsets` hidden too: the Director's, in a chat that hides its own.
    pub fn hiding(mut self, toolsets: &[String]) -> Self {
        self.hidden_toolsets.extend_from_slice(toolsets);
        self.hidden_toolsets.sort();
        self.hidden_toolsets.dedup();
        self
    }

    /// The policy of every built-in tool, unset ones as `DEFAULT_POLICY`, and of each MCP tool
    /// given one; an MCP tool not listed asks.
    pub fn all_policies(&self) -> BTreeMap<String, Policy> {
        let mcp = self
            .tool_policies
            .iter()
            .filter(|(name, _)| name.starts_with(MCP_PREFIX))
            .map(|(name, policy)| (name.clone(), *policy));
        TOOLS
            .iter()
            .map(|facts| (facts.name.to_owned(), self.policy(facts.name)))
            .chain(mcp)
            .collect()
    }
}

/// The tools the model is offered: each toolset's, in `TOOLSETS` order.
pub fn specs() -> Vec<ToolSpec> {
    [
        history_specs,
        wiki_specs,
        notes_specs,
        files_specs,
        shell_specs,
        agents_specs,
        wake_specs,
        context_specs,
        web_specs,
        llm_specs,
        python_specs,
        terminal_specs,
        tasks_specs,
        rules_specs,
        user_specs,
        hirer_specs,
        tickets_specs,
    ]
    .into_iter()
    .flat_map(|toolset_specs| toolset_specs())
    .collect()
}

/// The `history` toolset's tools, in the order `TOOLSETS` lists them.
fn history_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "history_search".into(),
            description: "Search what compaction took out of this conversation: the messages, replies, tool calls and results that the summary at its start replaced. Or, with agent, the whole conversation of an agent below you (in a chat with the Director, any agent the user's chats hired), to check its work or find what it found. Lists matching entries newest first, as `#id kind, time: …the matching line…`; read one in full with history_read. Before any compaction everything is still in your context, and it says so.".into(),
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
                    },
                    "agent": {
                        "type": "integer",
                        "description": "An agent's id, from agents_overview, to search its whole conversation instead of what compaction took out of yours."
                    }
                },
                "required": ["pattern"],
                "additionalProperties": false,
            }),
        },
        ToolSpec {
            name: "history_read".into(),
            description: "Read this conversation's own messages, replies, tool calls and results in full, oldest first, from an entry id that history_search or a summary gave (or the first entry after it); or, with agent, that agent's. Each entry is cut at 20,000 characters, 40,000 in all, and the result says which id to read from next.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "from": {
                        "type": "integer",
                        "description": "The entry to start at, as history_search or a summary names it: #1234 is 1234."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_HISTORY_READ,
                        "description": "Most entries to read, 1 to 100. Default 20."
                    },
                    "agent": {
                        "type": "integer",
                        "description": "An agent below you, as for history_search, to read its conversation."
                    }
                },
                "required": ["from"],
                "additionalProperties": false,
            }),
        },
    ]
}

/// The `wiki` toolset's tools, in the order `TOOLSETS` lists them.
fn wiki_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "wiki_list".into(),
            description: "List the pages of the team's wiki, which its people and agents share: each page's path, length, revision and last change, by path. The pages under director/ are Director's own manual, read only: roles and hiring, agent types and skills and how to add them, the wiki, tools, limits, and compaction.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "prefix": {
                        "type": "string",
                        "description": "List only the pages whose path starts with this, e.g. how/. Default: all."
                    }
                },
                "additionalProperties": false,
            }),
        },
        ToolSpec {
            name: "wiki_read".into(),
            description: "Read a page of the team's wiki as numbered lines. A long page stops early and says which offset to read from next.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "The page's path, as wiki_list shows it." },
                    "offset": { "type": "integer", "minimum": 1, "description": "The first line to show, from 1. Default 1." },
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
            name: "wiki_search".into(),
            description: "Find the lines matching a regular expression in the team's wiki: each page's path, then its matching lines as `number: text`; at most 200 matches. For an exact string or a pattern; to find the pages about a topic, use wiki_find.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string", "description": "Rust regex syntax, matched against each line. Case-sensitive; start with (?i) to ignore case." },
                    "prefix": { "type": "string", "description": "Search only the pages whose path starts with this. Default: all." }
                },
                "required": ["pattern"],
                "additionalProperties": false,
            }),
        },
        ToolSpec {
            name: "wiki_find".into(),
            description: "Find the team's wiki pages about some words, best first: each page's path and revision, and a line around its best match. A page must hold every word. Word forms match (deploying finds deploy), the last word also matches as the start of a word, and a word no page has gives way to the closest one the wiki has. For an exact string or a pattern, use wiki_search.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "The words to look for, e.g. release rollback. Put a phrase in double quotes to match its words together, in order." },
                    "prefix": { "type": "string", "description": "Search only the pages whose path starts with this. Default: all." }
                },
                "required": ["query"],
                "additionalProperties": false,
            }),
        },
        ToolSpec {
            name: "wiki_write".into(),
            description: "Create a page of the team's wiki, or replace one whole, with the given text: knowledge the team will want again, such as decisions, how-tos and gotchas. The page index lists the others; keep it current. To change part of a page, use wiki_edit.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Lowercase letters, digits, . _ and -, in segments joined by /, e.g. how/release. At most 200 characters." },
                    "content": { "type": "string", "description": "The page's whole new text, at most 64,000 characters." }
                },
                "required": ["path", "content"],
                "additionalProperties": false,
            }),
        },
        ToolSpec {
            name: "wiki_edit".into(),
            description: "Replace exact text in a page of the team's wiki. old_text must match the page exactly, whitespace included, and only once unless replace_all is set: read the page first.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "The page's path." },
                    "old_text": { "type": "string", "description": "The text to replace, as it is in the page. Include enough around it to match once." },
                    "new_text": { "type": "string", "description": "The text to put in its place." },
                    "replace_all": { "type": "boolean", "description": "Replace every occurrence instead of exactly one. Default false." }
                },
                "required": ["path", "old_text", "new_text"],
                "additionalProperties": false,
            }),
        },
        ToolSpec {
            name: "wiki_delete".into(),
            description: "Delete a page of the team's wiki, such as a papercut that is fixed. Its history keeps every revision.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "The page's path." }
                },
                "required": ["path"],
                "additionalProperties": false,
            }),
        },
    ]
}

/// The `notes` toolset's tools, in the order `TOOLSETS` lists them.
fn notes_specs() -> Vec<ToolSpec> {
    let name = json!({ "type": "string", "description": "agents, soul, user, environment, memory, or memory/<topic>" });
    vec![
        ToolSpec {
            name: "notes_read".into(),
            description: "Read one of your notes, which every chat with you is told at its start: agents (the user's standing instructions), soul (who you are), user (what you know of the user), environment (their machines, folders, accounts and conventions) or memory (decisions and lessons worth keeping). Or a memory page, memory/<topic>: facts kept from past chats.".into(),
            parameters: json!({
                "type": "object",
                "properties": { "name": name },
                "required": ["name"],
                "additionalProperties": false,
            }),
        },
        ToolSpec {
            name: "notes_find".into(),
            description: "Find your notes and memory pages about some words, best first, as wiki_find finds wiki pages. Look here before asking the user what they may have told you before.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "The words to look for." }
                },
                "required": ["query"],
                "additionalProperties": false,
            }),
        },
        ToolSpec {
            name: "notes_write".into(),
            description: format!("Replace one of your notes or memory pages whole. A memory page is a line '# <Name>: <what it holds>', then one fact a bullet, each ending with its date. Each is at most {} characters: keep it short, merging and dropping older lines. A change to agents or soul, the user's own, waits for the user's OK. To change part of one, use notes_edit.", notes::MAX_NOTE_CHARS),
            parameters: json!({
                "type": "object",
                "properties": {
                    "name": name,
                    "text": { "type": "string", "description": "Its whole new text." }
                },
                "required": ["name", "text"],
                "additionalProperties": false,
            }),
        },
        ToolSpec {
            name: "notes_edit".into(),
            description: "Replace exact text in one of your notes or memory pages: old_text must match it exactly, whitespace included, once. A change to agents or soul waits for the user's OK.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "name": name,
                    "old_text": { "type": "string", "description": "The text to replace, as it is now." },
                    "new_text": { "type": "string", "description": "The text to put in its place." }
                },
                "required": ["name", "old_text", "new_text"],
                "additionalProperties": false,
            }),
        },
    ]
}

/// The `files` toolset's tools, in the order `TOOLSETS` lists them.
fn files_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "files_list".into(),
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
            name: "files_read".into(),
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
            name: "files_search".into(),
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
            name: "files_write".into(),
            description: "Create a file in the chat's folders, or replace one whole, with the given text. Missing parent directories are created. To change part of a file, use files_edit.".into(),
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
            name: "files_edit".into(),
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
    ]
}

/// The `shell` toolset's tools, in the order `TOOLSETS` lists them.
fn shell_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "shell_run".into(),
            description: "Run a command in a shell in one of the chat's folders: PowerShell on Windows machines, /bin/sh on Linux and macOS (the result names which). Returns its exit code and output. A long stream keeps its start and end, and names a file in the chat's scratch folder that holds all of it: search or read that file for what's in between, rather than cutting the output with head or tail. It gets a minimal environment, no input, and is killed with everything it started when it ends, times out or the user stops it, so nothing keeps running in the background: for that, use shell_start. Prefer the file tools for reading and editing files.".into(),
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
            name: "shell_start".into(),
            description: "Run a command in the background, for builds, test runs, servers, or anything longer than shell_run's 10 minutes. It returns at once with a job number. When the command exits, its status and output come to this chat as a message, and wake it. It runs as shell_run's commands do, in the same shells and folders, and is killed with everything it started when it ends, times out or is stopped. At most 4 run at once on a machine. A long stream keeps its start and end, and names a file in the chat's scratch folder that holds all of it.".into(),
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
                    "timeout_minutes": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": jobs::MAX_TIMEOUT_MINUTES,
                        "description": "Kill it after this many minutes, 1 to 1440. Default 60."
                    }
                },
                "required": ["command"],
                "additionalProperties": false,
            }),
        },
        ToolSpec {
            name: "shell_stop".into(),
            description: "Stop a background command this chat started with shell_start, with everything it started. An unknown job's answer lists the ones running.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "job": {
                        "type": "integer",
                        "description": "The job number shell_start gave."
                    }
                },
                "required": ["job"],
                "additionalProperties": false,
            }),
        },
    ]
}

/// The `agents` toolset's tools, in the order `TOOLSETS` lists them.
fn agents_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "agents_delegate".into(),
            description: "Hire an agent to work on its own, or give one you hired more work. It returns at once, and the agent's report comes back as a message, together with your other agents'. The agent sees nothing of this chat: put everything it needs in the brief.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "brief": {
                        "type": "string",
                        "description": "Everything the agent needs: the job, where, how to check it, and what to report. Pass on the user's rules for it in their own words, apart from yours. 1 to 20,000 characters."
                    },
                    "agent": {
                        "type": "integer",
                        "description": "An agent you hired yourself (agents_overview gives you as its hired_by), to brief instead of hiring a new one; for one further down, brief the agent you hired above it, to pass the work on. Then give only brief, folders to move it to others on its machine, and a model or tier to move it to another model (a harness worker stays on its harness): an agent is a role, its model is rented, so switch the model rather than hire another agent for the same job."
                    },
                    "type": {
                        "type": "string",
                        "description": "An agent type your system prompt lists: what the agent is told of its job, and maybe its tools and model. Default: a plain worker or manager."
                    },
                    "role": {
                        "type": "string",
                        "enum": ["worker", "manager"],
                        "description": "A worker does one job. A manager owns its folders across briefs and may hire workers. Default: the type's, else worker."
                    },
                    "title": {
                        "type": "string",
                        "description": TITLE_DESCRIPTION
                    },
                    "machine": {
                        "type": "string",
                        "description": "A machine's name, from agents_overview. Default: yours."
                    },
                    "folders": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Folders on that machine for it to work in. Each must exist, inside one the machine shares (agents_overview). Its file tools reach nothing outside them: give every folder its job needs, its tests' too. Default: yours, when it is on your machine and without new_folder. With agent: its folders from now on, on its machine, in place of the ones it has."
                    },
                    "new_folder": {
                        "type": "object",
                        "properties": {
                            "parent": { "type": "string", "description": "An existing folder inside one the machine shares (agents_overview)." },
                            "name": { "type": "string", "description": "The new folder's name: one part, no separators." }
                        },
                        "required": ["parent", "name"],
                        "additionalProperties": false,
                        "description": "A new, empty folder to make on that machine for it to work in, with any folders. Refused if it already exists. Without folders, it works in this one alone."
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
                        "description": "A model from agents_overview, copied as it lists it. Default: yours."
                    },
                    "tier": {
                        "type": "string",
                        "enum": ["fast", "standard", "strong"],
                        "description": "Instead of model: a caliber, one of the user's tiers as agents_overview lists them. A tier they haven't set is your model."
                    }
                },
                "required": ["brief"],
                "additionalProperties": false,
            }),
        },
        ToolSpec {
            name: "agents_overview".into(),
            description: "See what you can hire with and who works below you: the user's machines, each with the folders it shares while online, and those their team shares for models only, your model and the user's tiers and pinned models with their prices and windows, what you spent and what your team's pool has left, and every agent below you, each after the one that hired it, with what it is doing, what it spent (its hires' included, and its own calls apart when they differ), how far its task list is and the gist of its last report. In a chat with the Director, that is every agent of the user's, in all their chats.".into(),
            parameters: json!({ "type": "object", "properties": {}, "additionalProperties": false }),
        },
        ToolSpec {
            name: "agents_decide".into(),
            description: "Answer an ask: an agent below you waits for a decision on a tool call it may not run alone, and the ask came to you as a message naming the agent and the call. allow runs the call and tells the agent your note, and its turn goes on; deny gives the call an error result with your note, and its turn goes on from it; pass sends the ask up to the agent that hired you, or to the user if nobody did. Pass anything irreversible, outward-facing, spending money, touching secrets or outside the brief. The user may decide first: then this says so.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "agent": {
                        "type": "integer",
                        "description": "The agent that asks, as the ask names it."
                    },
                    "call": {
                        "type": "string",
                        "description": "The call's id, as the ask gives it."
                    },
                    "decision": {
                        "type": "string",
                        "enum": ["allow", "deny", "pass"]
                    },
                    "note": {
                        "type": "string",
                        "description": "Why, for the agent and the user: at most 2,000 characters."
                    }
                },
                "required": ["agent", "call", "decision"],
                "additionalProperties": false,
            }),
        },
    ]
}

/// The `wake` toolset's tools, in the order `TOOLSETS` lists them.
fn wake_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "wake_after".into(),
            description: "Be woken in this chat after `minutes`, with `note` as a message from yourself, or sooner when someone else writes `page` in the team's wiki. End your turn after setting it: you'll be woken even if nobody writes. One timer per chat: a new one replaces it. A report from an agent you hired wakes you by itself. While it is set you count as working: a hire's report waits for it, so cancel it when you finish first. A wake's calls draw on the team's pool like any other.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "minutes": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": timers::MAX_MINUTES,
                        "description": "How long to wait, 1 to 1440 (24 hours); 0 cancels the timer."
                    },
                    "note": {
                        "type": "string",
                        "description": "What you'll be told then: what to check or do. 1 to 2,000 characters; needed unless minutes is 0."
                    },
                    "page": {
                        "type": "string",
                        "description": "A wiki page to wait on, such as projects/<name>."
                    }
                },
                "required": ["minutes"],
                "additionalProperties": false,
            }),
        },
    ]
}

/// The `context` toolset's tools, in the order `TOOLSETS` lists them.
fn context_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "context_compact".into(),
            description: "Compact this conversation at a natural break, such as a piece of work just finished: once this step's tool results are in, everything but its newest 20,000 tokens is summarized, and you carry on from the summary at once, without waiting for the user. Use it when a context note says the conversation is filling up. Without it, compaction happens by itself when nothing more fits, wherever that falls.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "focus": {
                        "type": "string",
                        "description": "What the summary must keep besides the goal, progress and decisions: e.g. the open questions, or exact names you will need. At most 2,000 characters."
                    }
                },
                "additionalProperties": false,
            }),
        },
    ]
}

/// The `web` toolset's tools, in the order `TOOLSETS` lists them.
fn web_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "web_search".into(),
            description: "Search the web. Returns each result's title, URL, date when known, and a snippet; read one in full with web_fetch. Each search costs about a cent, from your team's pool.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "What to search for, as you'd type it into a search engine. 1 to 400 characters."
                    },
                    "max_results": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": web::MAX_RESULTS,
                        "description": "Most results, 1 to 10. Default 5."
                    },
                    "recent": {
                        "type": "string",
                        "enum": ["day", "week", "month", "year"],
                        "description": "Only results from the past day, week, month or year."
                    },
                    "domains": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Only results from these sites, e.g. [\"docs.rs\"]."
                    }
                },
                "required": ["query"],
                "additionalProperties": false,
            }),
        },
        ToolSpec {
            name: "web_fetch".into(),
            description: "Read a web page: HTML comes back as Markdown, and text, Markdown and data as they are, at most 20,000 characters a call; a longer page says which offset to read on from. Only http and https, and only public addresses. A URL from the user's messages, or from web_search and web_fetch results, runs at once; any other waits for the user to allow it, so don't build URLs of your own.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "url": {
                        "type": "string",
                        "description": "The page's absolute URL, as it appears in the conversation."
                    },
                    "offset": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "The first character to show, from 0. Default 0."
                    },
                    "max_chars": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": web::MAX_FETCH_CHARS,
                        "description": "Most characters to show, 1 to 20,000. Default 20,000."
                    }
                },
                "required": ["url"],
                "additionalProperties": false,
            }),
        },
    ]
}

/// The `llm` toolset's tools, in the order `TOOLSETS` lists them.
fn llm_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "llm_map".into(),
            description: "Run one prompt on many items: a model call per item, 8 at a time, to classify, extract, summarize or translate each. Items come inline, up to 100, or from a .jsonl file in the chat's folders, up to 1,000, one item a line (a quoted string is its text; anything else is passed as written). Results come back here, or with output, go to a .jsonl file, a line per item in order, with i, ok, and result or error; Python can then read them, so neither the items nor the results pass through your context. The default model is the user's fast tier. Its worst case is checked against your team's pool before any call.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "prompt": {
                        "type": "string",
                        "description": "What to do with each item: every call's system prompt. 1 to 20,000 characters."
                    },
                    "items": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "The items, 1 to 100. Give this or input."
                    },
                    "input": {
                        "type": "string",
                        "description": "A JSON Lines file of up to 1,000 items in the chat's folders, absolute or relative to the first."
                    },
                    "output": {
                        "type": "string",
                        "description": "A JSON Lines file to write the results to, in the chat's folders. Needs files_write allowed. Default: the results come back here, cut at 30,000 characters."
                    },
                    "tier": {
                        "type": "string",
                        "enum": ["fast", "standard", "strong"],
                        "description": "One of the user's tiers, as agents_overview lists them. Default: fast. A tier they haven't set is your model."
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
                        "description": "Instead of tier: a model from agents_overview, copied as it lists it."
                    },
                    "json": {
                        "type": "boolean",
                        "description": "Each result must be JSON, and is kept as JSON; one that isn't is an error. Default false."
                    },
                    "max_output_tokens": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": fanout::MAX_OUTPUT_TOKENS,
                        "description": "Each result's token limit, 1 to 8,000. Default 1,000."
                    }
                },
                "required": ["prompt"],
                "additionalProperties": false,
            }),
        },
    ]
}

/// The `python` toolset's tools, in the order `TOOLSETS` lists them.
fn python_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "python_run".into(),
            description: "Run Python in a session that keeps its variables between calls: imports, data and functions stay, so load data once and work on it across calls. Only what the code prints comes back, its start and end when long, then the value of its last expression, as a REPL shows it; the whole output of the last cell is in _output. It runs on the chat's machine with its Python 3, in the first folder, with a minimal environment and no input; exit() is ignored. Stop or the timeout interrupts it; a cell that doesn't stop is killed, and the variables are lost. With llm_map, write items to a .jsonl file here, map them, and read the results back.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "code": {
                        "type": "string",
                        "description": "The cell: Python statements, and an expression last to see its value."
                    },
                    "timeout_seconds": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": kernels::MAX_TIMEOUT_SECS,
                        "description": "Interrupt it after this many seconds, 1 to 600. Default 120."
                    }
                },
                "required": ["code"],
                "additionalProperties": false,
            }),
        },
    ]
}

/// The `terminal` toolset's tools, in the order `TOOLSETS` lists them.
fn terminal_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "terminal_send".into(),
            description: "Type keys into a terminal on the chat's machine and read its screen, to drive what shell_run can't: REPLs, prompts, ssh, debuggers, full-screen programs. An item of keys that is exactly a key name is that key: Enter, Tab, Escape, Backspace, Space, Up, Down, Left, Right, Home, End, PageUp, PageDown, Delete, C-a to C-z, F1 to F12. Anything else is typed as written, and a line break in it presses Enter. Type a whole line and its Enter in one call: an Enter for text typed in an earlier call is refused until the line is cleared, by C-u after plain text and by C-c after any other key. It returns once the screen has changed and stayed still for a second, or after wait_seconds, with the visible screen (40 rows by 160 columns) and the cursor. Output that scrolled off isn't shown: redirect long output to a file, or use shell_run. The terminal opens in the first folder on first use and keeps running between calls; Stop ends a wait, not the terminal. A call that runs a line (Enter, or a key that does the same, like C-o) is reviewed first, as a shell command is.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "keys": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "What to type, in order: key names and text. Empty, with a wait, to watch the screen."
                    },
                    "wait_seconds": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": terminal::MAX_WAIT_MS / 1_000,
                        "description": "Most seconds to wait for the screen to settle, 0 to 60. Default 2."
                    }
                },
                "required": ["keys"],
                "additionalProperties": false,
            }),
        },
    ]
}

/// The `rules` toolset's tools, in the order `TOOLSETS` lists them.
fn rules_specs() -> Vec<ToolSpec> {
    vec![ToolSpec {
        name: "rules_set".into(),
        description: "Set the user's rules and decisions for every agent in this chat, you included, at every level below you: each is told them word for word in its system prompt from its next message on. Use it when the user gives a rule for all the agents or decides something for the whole work, in their own words: change, shorten or add none, and leave out what is for one job alone, which goes in its brief. A later decision replaces the one it changes. Replaces what was set before, so give it all each time; an empty string clears it. At most 8,000 characters.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "rules": {
                    "type": "string",
                    "maxLength": sessions::MAX_RULES_CHARS,
                    "description": "As the user wrote them."
                }
            },
            "required": ["rules"],
            "additionalProperties": false,
        }),
    }]
}

/// The `tickets` toolset's tools, in the order `TOOLSETS` lists them.
fn tickets_specs() -> Vec<ToolSpec> {
    vec![ToolSpec {
        name: "tickets_add".into(),
        description: "Queue work for later: it waits until its machine is free, then runs as a new chat with the Director. For a follow-up that isn't this job, such as a flaky test you saw.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "title": {
                    "type": "string",
                    "maxLength": crate::tickets::MAX_TITLE_CHARS,
                    "description": "A few words naming it."
                },
                "brief": {
                    "type": "string",
                    "maxLength": crate::tickets::MAX_BRIEF_CHARS,
                    "description": "What to do, standing alone, as a brief."
                },
                "priority": {
                    "type": "string",
                    "enum": ["now", "soon", "whenever"],
                    "description": "Default: soon."
                },
                "machine": {
                    "type": "string",
                    "description": "The machine it needs, as agents_overview names it. Default: none."
                },
                "folders": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Its folders there."
                },
                "gpu_gb": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "GB of GPU it needs; without machine, any machine with that."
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
                    "description": "The model its chat runs on, from agents_overview, copied as it lists it. Default: the Director's."
                },
                "tier": {
                    "type": "string",
                    "enum": ["fast", "standard", "strong"],
                    "description": "Instead of model: one of the user's tiers, as agents_overview lists them."
                }
            },
            "required": ["title", "brief"],
            "additionalProperties": false,
        }),
    }]
}

/// The `hirer` toolset's tools, in the order `TOOLSETS` lists them.
fn hirer_specs() -> Vec<ToolSpec> {
    vec![ToolSpec {
        name: "hirer_ask".into(),
        description: "Ask the agent that hired you: a question only it can answer, or a decision you need before you can go on. Your report at the end of this turn then wakes it at once, and begins with the question.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "question": {
                    "type": "string",
                    "maxLength": MAX_TELL_CHARS,
                    "description": "The question, with what it needs to answer it."
                }
            },
            "required": ["question"],
            "additionalProperties": false,
        }),
    }]
}

/// The `user` toolset's tools, in the order `TOOLSETS` lists them.
fn user_specs() -> Vec<ToolSpec> {
    vec![ToolSpec {
        name: "user_tell".into(),
        description: "Tell the user something now, while agents still work: a question only they can answer, or news they must have at once, such as a failure or a cost past what they set. It shows in this chat as your message, and reaches their devices when they're away. Not for progress, which their board shows.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "text": {
                    "type": "string",
                    "maxLength": MAX_TELL_CHARS,
                    "description": "The message, as you'd write it to them."
                }
            },
            "required": ["text"],
            "additionalProperties": false,
        }),
    }]
}

/// The `tasks` toolset's tools, in the order `TOOLSETS` lists them.
fn tasks_specs() -> Vec<ToolSpec> {
    vec![ToolSpec {
        name: "tasks_update".into(),
        description: "Set your task list, which the user and the agent that hired you watch. Send the whole list each time: it replaces the last. For work of more than a few steps, list the steps before you start, mark each working as you begin it and done (or dropped, if it won't be done) as it ends, and name the agent on a step you hand out. At most 30 tasks. It changes nothing but the list.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "tasks": {
                    "type": "array",
                    "maxItems": tasks::MAX_TASKS,
                    "items": {
                        "type": "object",
                        "properties": {
                            "title": {
                                "type": "string",
                                "description": "The step, in a few words: at most 100 characters."
                            },
                            "status": {
                                "type": "string",
                                "enum": ["pending", "working", "done", "dropped"]
                            },
                            "agent": {
                                "type": "integer",
                                "description": "The agent doing it, from agents_overview: one below you."
                            },
                            "note": {
                                "type": "string",
                                "description": "A line of detail, such as what it waits on: at most 300 characters."
                            }
                        },
                        "required": ["title", "status"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["tasks"],
            "additionalProperties": false,
        }),
    }]
}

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

/// A toolset and its tools, for a client.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct ToolsetInfo {
    pub id: String,
    pub label: String,
    pub tools: Vec<ToolInfo>,
    /// Offered only while the session holds a folder.
    pub needs_folder: bool,
    /// Offered only to the Director or a manager, the agents that hire.
    pub hirers_only: bool,
    /// Offered only to a chat with the Director, not to its hires.
    pub directors_only: bool,
    /// Offered only to an agent another agent hired.
    pub hired_only: bool,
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
            directors_only: set.directors_only,
            hired_only: set.hired_only,
            tools: TOOLS
                .iter()
                .filter(|facts| facts.toolset == set.id)
                .map(ToolFacts::info)
                .collect(),
        })
        .collect()
}

/// The id of the toolset `tool` is in, or `None` if there is no such tool. An MCP tool's name is
/// taken as one by its syntax (`mcp_toolset`): what a machine offers changes, and a chat's
/// machine decides whether it is offered.
pub fn toolset_of(tool: &str) -> Option<&str> {
    let built_in: Option<&str> = facts(tool).map(|facts| facts.toolset);
    built_in.or_else(|| mcp_toolset(tool))
}

/// Whether toolset `id` needs the session to hold a folder.
pub fn needs_folder(id: &str) -> bool {
    TOOLSETS.iter().any(|set| set.id == id && set.needs_folder)
}

/// Whether toolset `id` is offered only to an agent that hires.
pub fn hirers_only(id: &str) -> bool {
    TOOLSETS.iter().any(|set| set.id == id && set.hirers_only)
}

/// Whether toolset `id` is offered only to a chat with the Director.
pub fn directors_only(id: &str) -> bool {
    TOOLSETS
        .iter()
        .any(|set| set.id == id && set.directors_only)
}

/// Whether toolset `id` is offered only to an agent another agent hired.
pub fn hired_only(id: &str) -> bool {
    TOOLSETS.iter().any(|set| set.id == id && set.hired_only)
}

/// The tools offered to a session that has hidden the toolsets `hidden`, does or doesn't hold a
/// folder (`has_folders`), is or isn't an agent that hires (`hires`), is or isn't a chat with
/// the Director (`directs`), was or wasn't hired by an agent (`hired`), and whose team does or
/// doesn't have a key to search with (`searches`: `web_search` needs one).
pub fn offered_specs(
    hidden: &[String],
    has_folders: bool,
    (hires, directs, hired): (bool, bool, bool),
    searches: bool,
) -> Vec<ToolSpec> {
    specs()
        .into_iter()
        .filter(|spec| {
            toolset_of(&spec.name).is_some_and(|id| {
                !hidden.iter().any(|hidden| hidden == id)
                    && (has_folders || !needs_folder(id))
                    && (hires || !hirers_only(id))
                    && (directs || !directors_only(id))
                    && (hired || !hired_only(id))
            }) && (searches || spec.name != "web_search")
        })
        .collect()
}

/// The MCP tools a chat on machine `machine` is offered: those of its servers (`servers`, as it
/// last reported them) whose toolsets aren't `hidden`, each description saying where the tool
/// comes from, for the model to weigh what it says.
pub fn mcp_specs(machine: &str, servers: &[McpServer], hidden: &[String]) -> Vec<ToolSpec> {
    servers
        .iter()
        .filter(|server| {
            let toolset = format!("{MCP_PREFIX}{}", server.name);
            !hidden.contains(&toolset)
        })
        .flat_map(|server| {
            server.tools.iter().map(move |tool| ToolSpec {
                name: tool.name.clone(),
                description: format!(
                    "From the MCP server {} on {machine}: {}",
                    server.name, tool.description
                ),
                parameters: tool.input_schema.clone(),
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
    let known: Vec<&str> = TOOLS.iter().map(|facts| facts.name).collect();
    format!(
        "unknown tool {:?}; the tools are {}",
        shown(name),
        known.join(", ")
    )
}

/// A session's hidden toolsets as stored: every id must be a known toolset or an MCP server's
/// (`mcp__<server>`, which may not exist yet, or no longer), and a retired one is dropped; the
/// result is sorted and has no duplicates. The error is a message for the client.
pub fn parse_hidden(ids: &[String]) -> Result<Vec<String>, String> {
    let mut ids: Vec<String> = ids
        .iter()
        .filter(|id| !RETIRED_TOOLSETS.contains(&id.as_str()))
        .cloned()
        .collect();
    for id in &ids {
        if !TOOLSETS.iter().any(|set| set.id == id) && !is_mcp_toolset(id) {
            let known: Vec<&str> = TOOLSETS.iter().map(|set| set.id).collect();
            return Err(format!(
                "unknown toolset {:?}; the toolsets are {}",
                shown(id),
                known.join(", ")
            ));
        }
    }
    ids.sort();
    ids.dedup();
    Ok(ids)
}

/// Toolsets that are gone, which a saved hidden list may still hold and the web app sends back
/// whole: `models`, whose `models_pick` went with `plans/simpler-harness.md`.
const RETIRED_TOOLSETS: [&str; 1] = ["models"];

/// Checks that every name in `policies` is a known tool or an MCP tool's (`toolset_of`). The
/// error is a message for the client.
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
            "agents_delegate" => {
                let args: DelegateArguments = serde_json::from_str(arguments).map_err(invalid)?;
                Ok(Tool::Delegate(args.check()?))
            }
            "agents_overview" => {
                serde_json::from_str::<NoArguments>(arguments).map_err(invalid)?;
                Ok(Tool::Overview)
            }
            "agents_decide" => {
                let args: DecideArguments = serde_json::from_str(arguments).map_err(invalid)?;
                Ok(Tool::Decide(args.check()?))
            }
            "history_search" => {
                let args: HistorySearchArguments =
                    serde_json::from_str(arguments).map_err(invalid)?;
                Ok(Tool::HistorySearch {
                    pattern: Pattern::parse(&args.pattern)?,
                    limit: limit_of(args.limit, DEFAULT_HISTORY_HITS, MAX_HISTORY_HITS)?,
                    agent: args.agent,
                })
            }
            "history_read" => {
                let args: HistoryReadArguments =
                    serde_json::from_str(arguments).map_err(invalid)?;
                Ok(Tool::HistoryRead {
                    from: args.from,
                    limit: limit_of(args.limit, DEFAULT_HISTORY_READ, MAX_HISTORY_READ)?,
                    agent: args.agent,
                })
            }
            "wiki_list" | "wiki_read" | "wiki_search" | "wiki_find" | "wiki_write"
            | "wiki_edit" | "wiki_delete" => {
                let args: WikiArguments = serde_json::from_str(arguments).map_err(invalid)?;
                Ok(Tool::Wiki(args.check(name)?))
            }
            "notes_read" | "notes_find" | "notes_write" | "notes_edit" => {
                Ok(Tool::Notes(NotesCall::parse(name, arguments)?))
            }
            "wake_after" => {
                let args: WakeArguments = serde_json::from_str(arguments).map_err(invalid)?;
                args.check()
            }
            "shell_stop" => {
                let args: StopArguments = serde_json::from_str(arguments).map_err(invalid)?;
                Ok(Tool::StopJob { job: args.job })
            }
            "context_compact" => {
                let args: CompactArguments = serde_json::from_str(arguments).map_err(invalid)?;
                args.check()
            }
            "web_fetch" => {
                let args: FetchArguments = serde_json::from_str(arguments).map_err(invalid)?;
                args.check()
            }
            "web_search" => {
                let args: SearchArguments = serde_json::from_str(arguments).map_err(invalid)?;
                args.check()
            }
            "llm_map" => {
                let args: fanout::MapArguments =
                    serde_json::from_str(arguments).map_err(invalid)?;
                Ok(Tool::LlmMap(args.check()?))
            }
            "python_run" => {
                let args: PythonArguments = serde_json::from_str(arguments).map_err(invalid)?;
                args.check()
            }
            "terminal_send" => {
                let args: TerminalArguments = serde_json::from_str(arguments).map_err(invalid)?;
                args.check()
            }
            "tasks_update" => {
                let args: TasksArguments = serde_json::from_str(arguments).map_err(invalid)?;
                Ok(Tool::Tasks(tasks::check(args.tasks)?))
            }
            "rules_set" => {
                let args: RulesArguments = serde_json::from_str(arguments).map_err(invalid)?;
                args.check()
            }
            "user_tell" => {
                let args: TellArguments = serde_json::from_str(arguments).map_err(invalid)?;
                args.check()
            }
            "hirer_ask" => {
                let args: AskArguments = serde_json::from_str(arguments).map_err(invalid)?;
                args.check()
            }
            "tickets_add" => {
                let args: TicketArgs = serde_json::from_str(arguments).map_err(invalid)?;
                if args.title.trim().is_empty() || args.brief.trim().is_empty() {
                    return Err("give a title and a brief".to_owned());
                }
                if args.folders.iter().any(|folder| folder.trim().is_empty()) {
                    return Err("a folder is blank".to_owned());
                }
                if !args.folders.is_empty() && args.machine.is_none() {
                    return Err("folders need the machine they're on".to_owned());
                }
                if args.model.is_some() && args.tier.is_some() {
                    return Err("give model or tier, not both".to_owned());
                }
                Ok(Tool::TicketsAdd(args))
            }
            _ if mcp_toolset(name).is_some() => {
                match serde_json::from_str::<Value>(arguments).map_err(invalid)? {
                    Value::Object(_) => Ok(Tool::Mcp {
                        arguments: arguments.to_owned(),
                    }),
                    _ => Err(format!("invalid arguments for {name}: not a JSON object")),
                }
            }
            _ => {
                // A machine's tool, parsed by the name the machine knows it by.
                let Some(machine) = machine_name(name) else {
                    return Err(unknown_tool(name));
                };
                if let Some(file) = FileTool::parse(machine, arguments)? {
                    return Ok(Tool::File(file));
                }
                if let Some(start) = StartCall::parse(machine, arguments)? {
                    return Ok(Tool::Start(start));
                }
                match ShellCall::parse(machine, arguments)? {
                    Some(shell) => Ok(Tool::Shell(shell)),
                    None => Err(unknown_tool(name)),
                }
            }
        }
    }

    /// Whether a machine's tool may change the disk: a file tool says, and a command, a cell,
    /// keys typed into a terminal or an MCP tool may change anything. `None` for a tool the
    /// daemon runs (`chat::daemon_tool`), which is what sends a call to the machine or not.
    pub fn writes(&self) -> Option<bool> {
        match self {
            Tool::File(file) => Some(file.writes()),
            Tool::Shell(_)
            | Tool::Start(_)
            | Tool::Mcp { .. }
            | Tool::Python(_)
            | Tool::Terminal(_) => Some(true),
            _ => None,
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
/// `chat_entries` (SQLite's FTS5) would be the next step.
const MAX_SCAN_BYTES: usize = 64 << 20;
/// Characters of a hit's line `history_search` shows: up to `SNIPPET_BEFORE` before the match,
/// the rest from it on.
const SNIPPET_CHARS: usize = 240;
const SNIPPET_BEFORE: usize = 80;
/// Characters of everything `history_read` returns: under the cut every tool's output gets, by
/// room for its last line, so a page ends at a whole entry and says where to read on.
const READ_SHOWN_CHARS: usize = director_machine::MAX_OUTPUT_CHARS - 100;
/// Characters of one entry `history_read` shows: under a page by room for its first line and
/// the note of what is cut.
const ENTRY_SHOWN_CHARS: usize = READ_SHOWN_CHARS - 200;

/// What `history_search` answers before the conversation's first compaction.
pub const NOTHING_COMPACTED: &str =
    "Nothing in this conversation has been compacted: all of it is still in your context.";

/// The `history_search` tool: the entries of session `session`'s branch before its newest
/// compaction's kept part (`chat_store::compacted_before`) that match `pattern`, newest first, at
/// most `limit`; or, for `agent` (one the caller may read: `agents::readable`), every entry of
/// that agent's branch. It reads them a page at a time (`chat_store::entries_before`) on a read
/// connection (`Db::read`), so it holds neither the writer nor much memory, and stops after
/// `MAX_SCAN_BYTES`.
pub async fn history_search(
    db: &Db,
    session: i64,
    pattern: &Pattern,
    limit: usize,
    agent: Option<agents::Readable>,
) -> rusqlite::Result<Outcome> {
    let (session, mut before, what) = match agent.map(agents::Readable::id) {
        Some(agent) => (agent, i64::MAX, format!("agent #{agent}'s conversation")),
        None => {
            let Some(before) = db
                .read(move |conn| chat_store::compacted_before(conn, session))
                .await?
            else {
                return Ok(Outcome::ok(NOTHING_COMPACTED.to_owned()));
            };
            (session, before, "what was compacted".to_owned())
        }
    };
    let (mut hits, mut more, mut scanned) = (Vec::new(), 0, 0);
    let mut stopped_at = None;
    loop {
        let page = db
            .read(move |conn| chat_store::entries_before(conn, session, before))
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
        0 => format!("Nothing in {what} matches {:?}.", pattern.regex().as_str()),
        n => format!(
            "{n} {} of {what}, newest first:\n{}",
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
        let and_agent = agent.map_or(String::new(), |agent| format!(" and agent {}", agent.id()));
        text.push_str(&format!(
            "\nhistory_read with from set to an id{and_agent} reads on from that entry."
        ));
    }
    Ok(Outcome::ok(text))
}

/// The `history_read` tool: session `session`'s branch from entry `from` on, or `agent`'s (one the
/// caller may read: `agents::readable`), oldest first, at most `limit` entries, each cut at
/// `ENTRY_SHOWN_CHARS` and all at `READ_SHOWN_CHARS`, then the id to read on from.
pub async fn history_read(
    db: &Db,
    session: i64,
    from: i64,
    limit: usize,
    agent: Option<agents::Readable>,
) -> rusqlite::Result<Outcome> {
    let agent = agent.map(agents::Readable::id);
    let read = agent.unwrap_or(session);
    // One more than asked, to know whether there is a next one.
    let entries = db
        .read(move |conn| chat_store::entries_from(conn, read, from, limit + 1))
        .await?;
    let Some(entries) = entries else {
        let whose = agent.map_or("this conversation".to_owned(), |agent| {
            format!("agent #{agent}'s conversation")
        });
        return Ok(Outcome::error(format!(
            "there is no entry #{from} or later in {whose}; history_search lists the ids"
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
        // With the blank line before it.
        let len = text.chars().count() + 2;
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Long entries fill a page only as far as the cut on every tool's output: the page ends at a
    /// whole entry and says where to read on, and an entry longer than a page is cut alone.
    #[tokio::test]
    async fn a_history_page_ends_at_a_whole_entry_under_the_output_cut() {
        let db = Db::open_in_memory().unwrap();
        db.call(|conn| {
            conn.execute(
                "INSERT INTO chat_sessions (id, title, model) VALUES (1, 'test', 'm')",
                [],
            )?;
            for text in ["a".repeat(8_000), "b".repeat(8_000), "c".repeat(8_000)] {
                chat_store::insert_user(conn, 1, &text, None)?;
            }
            chat_store::insert_user(conn, 1, &"d".repeat(30_000), None)
        })
        .await
        .unwrap();
        let read = |from| {
            let db = db.clone();
            async move { history_read(&db, 1, from, 10, None).await.unwrap().output }
        };
        let two = read(1).await;
        assert!(
            two.ends_with("bbbb\n\n(Read on with from 3.)"),
            "{}",
            &two[two.len() - 80..]
        );
        let one = read(4).await;
        assert!(
            one.chars().count() < director_machine::MAX_OUTPUT_CHARS,
            "{}",
            one.len()
        );
        assert!(
            one.ends_with(&format!(
                "dddd… [{} more characters]\n\n(That is the newest entry.)",
                30_000 - ENTRY_SHOWN_CHARS
            )),
            "{}",
            &one[one.len() - 80..]
        );
    }

    #[test]
    fn parses_valid_calls() {
        let overview = Ok(Tool::Overview);
        assert_eq!(Tool::parse("agents_overview", "{}"), overview);
        assert_eq!(Tool::parse("agents_overview", ""), overview);
        assert_eq!(Tool::parse("agents_overview", " \n"), overview);
        let wake = |minutes: u32, note: &str| {
            let arguments = json!({ "minutes": minutes, "note": note }).to_string();
            Tool::parse("wake_after", &arguments)
        };
        let longest = "n".repeat(timers::MAX_NOTE_CHARS);
        assert_eq!(
            wake(1440, &longest),
            Ok(Tool::Wake {
                minutes: 1440,
                note: longest.clone(),
                page: None,
            })
        );
        let err = wake(1, &format!("{longest}n")).unwrap_err();
        assert_eq!(err, "note must be at most 2000 characters");
        let cancel = Ok(Tool::Wake {
            minutes: 0,
            note: String::new(),
            page: None,
        });
        assert_eq!(Tool::parse("wake_after", r#"{"minutes":0}"#), cancel);
        assert_eq!(wake(0, "ignored"), cancel);
        let on_page = r#"{"minutes":30,"note":"Build.","page":" projects/api "}"#;
        assert_eq!(
            Tool::parse("wake_after", on_page),
            Ok(Tool::Wake {
                minutes: 30,
                note: "Build.".into(),
                page: Some("projects/api".into()),
            })
        );
    }

    #[test]
    fn bad_calls_become_messages_for_the_model() {
        let cases = [
            (
                "history_search",
                "{",
                "invalid arguments for history_search",
            ),
            ("history_search", "{}", "missing field"),
            ("history_search", r#"{"pattern":1}"#, "invalid type"),
            (
                "history_search",
                r#"{"pattern":"x","extra":1}"#,
                "unknown field",
            ),
            ("delete_everything", "{}", "unknown tool"),
            // The Projects toolset is gone (migration 28), and so are the Calculator (35) and
            // Usage (50), by its old name too.
            ("list_projects", "{}", "unknown tool"),
            ("calculate", r#"{"expression":"1"}"#, "unknown tool"),
            ("usage_openrouter_credits", "{}", "unknown tool"),
            ("get_budget", "{}", "unknown tool"),
            (
                "wake_after",
                r#"{"minutes":1441,"note":"x"}"#,
                "minutes must be 1 to 1440",
            ),
            (
                "wake_after",
                r#"{"minutes":1.5,"note":"x"}"#,
                "invalid type",
            ),
            (
                "wake_after",
                r#"{"minutes":5,"note":" \n"}"#,
                "note must not be blank",
            ),
            ("wake_after", r#"{"minutes":5}"#, "note must not be blank"),
            (
                "wake_after",
                r#"{"minutes":5,"note":"x","page":"Projects/API"}"#,
                "page: ",
            ),
        ];
        for (name, arguments, expected) in cases {
            let err = Tool::parse(name, arguments).unwrap_err();
            assert!(err.contains(expected), "{name} {arguments}: {err}");
        }
        let err = Tool::parse("delete_everything", "{}").unwrap_err();
        assert!(
            err.contains("the tools are history_search, history_read, wiki_list"),
            "{err}"
        );
        let err = Tool::parse("agents_overview", r#"{"x":1}"#).unwrap_err();
        assert!(err.contains("unknown field"), "{err}");
    }

    #[test]
    fn a_huge_unknown_tool_name_is_not_echoed_whole() {
        let err = Tool::parse(&"n".repeat(10_000), "{}").unwrap_err();
        let shown = "n".repeat(MAX_ECHOED_NAME_CHARS);
        assert!(
            err.starts_with(&format!("unknown tool \"{shown}\";")),
            "{err}"
        );
    }

    #[test]
    fn every_tool_keeps_its_name_and_has_a_short_summary() {
        let infos: Vec<ToolInfo> = TOOLS.iter().map(ToolFacts::info).collect();
        let names: Vec<&str> = infos.iter().map(|i| i.name.as_str()).collect();
        // Chats, stored calls and sessions' policies keep these names, so a tool is renamed only
        // on purpose, with its old name in `RENAMED`. The order is the order they're offered in.
        assert_eq!(
            names,
            [
                "history_search",
                "history_read",
                "wiki_list",
                "wiki_read",
                "wiki_search",
                "wiki_find",
                "wiki_write",
                "wiki_edit",
                "wiki_delete",
                "notes_read",
                "notes_find",
                "notes_write",
                "notes_edit",
                "files_list",
                "files_read",
                "files_search",
                "files_write",
                "files_edit",
                "shell_run",
                "shell_start",
                "shell_stop",
                "agents_delegate",
                "agents_overview",
                "agents_decide",
                "wake_after",
                "context_compact",
                "web_search",
                "web_fetch",
                "llm_map",
                "python_run",
                "terminal_send",
                "tasks_update",
                "rules_set",
                "user_tell",
                "hirer_ask",
                "tickets_add"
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
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn hidden_toolsets_are_left_out_of_the_offer() {
        let offered = |hidden: &[&str]| -> Vec<String> {
            offered_specs(&names(hidden), false, (false, false, false), false)
                .into_iter()
                .map(|s| s.name)
                .collect()
        };
        let wiki = [
            "wiki_list",
            "wiki_read",
            "wiki_search",
            "wiki_find",
            "wiki_write",
            "wiki_edit",
            "wiki_delete",
        ];
        let rest = [
            "wake_after",
            "context_compact",
            "web_fetch",
            "llm_map",
            "tasks_update",
        ];
        assert_eq!(
            offered(&[]),
            [&["history_search", "history_read"][..], &wiki, &rest].concat()
        );
        assert_eq!(
            offered(&["wake", "context", "web", "llm", "wiki", "tasks"]),
            ["history_search", "history_read"]
        );
        assert_eq!(
            offered(&["history", "wake", "context", "web", "llm", "tasks"]),
            wiki
        );
        assert_eq!(offered(&["history", "wiki"]), rest);
        let all = ["history", "wake", "context", "web", "llm", "wiki", "tasks"];
        assert!(offered(&all).is_empty());
    }

    #[test]
    fn the_agents_tools_are_offered_only_to_an_agent_that_hires() {
        let offered = |hidden: &[&str], hires: bool| -> Vec<String> {
            offered_specs(&names(hidden), false, (hires, false, false), false)
                .into_iter()
                .map(|s| s.name)
                .collect()
        };
        // The tools every chat has, which these tests leave out to show the agents' alone.
        let others = [
            "history", "wake", "context", "web", "llm", "wiki", "tasks", "tickets",
        ];
        assert_eq!(
            offered(&others, true),
            ["agents_delegate", "agents_overview", "agents_decide"]
        );
        assert!(offered(&others, false).is_empty());
        assert!(offered(&[&others[..], &["agents"]].concat(), true).is_empty());
        assert!(hirers_only("agents") && hirers_only("tickets") && !hirers_only("files"));
    }

    #[test]
    fn hirer_ask_is_for_hired_agents_and_needs_a_question() {
        let offers = |hired: bool| {
            offered_specs(&[], true, (true, false, hired), true)
                .iter()
                .any(|spec| spec.name == "hirer_ask")
        };
        assert!(offers(true) && !offers(false));
        assert!(hired_only("hirer") && !hired_only("user"));
        assert_eq!(
            Tool::parse("hirer_ask", r#"{"question":" Which branch?\n"}"#),
            Ok(Tool::HirerAsk("Which branch?".into()))
        );
        let long = json!({ "question": "x".repeat(MAX_TELL_CHARS + 1) }).to_string();
        for (arguments, expected) in [
            (r#"{"question":"  "}"#, "question is empty"),
            (long.as_str(), "question must be at most 4000 characters"),
            (r#"{"text":"x"}"#, "unknown field"),
        ] {
            let err = Tool::parse("hirer_ask", arguments).unwrap_err();
            assert!(err.contains(expected), "{arguments}: {err}");
        }
    }

    /// A hire needs no money of its own: a budget an older chat's frozen spec still asks for is
    /// taken and ignored (`plans/work-queue.md`).
    #[test]
    fn a_delegate_call_hires_with_defaults_or_briefs_an_agent_and_bad_ones_say_why() {
        assert_eq!(
            Tool::parse("agents_delegate", r#"{"brief":"Fix it."}"#),
            Tool::parse("agents_delegate", r#"{"brief":"Fix it.","budget_usd":0.5}"#),
        );
        assert_eq!(
            Tool::parse("agents_delegate", r#"{"brief":"Fix it."}"#),
            Ok(Tool::Delegate(Delegation {
                brief: "Fix it.".into(),
                to: Hire::New(Box::new(NewAgent {
                    role: None,
                    agent_type: None,
                    title: None,
                    machine: None,
                    folders: None,
                    new_folder: None,
                    model: None,
                    tier: None,
                })),
            }))
        );
        let Ok(Tool::Delegate(Delegation {
            to: Hire::New(fast),
            ..
        })) = Tool::parse(
            "agents_delegate",
            r#"{"brief":"Quick one.","tier":"fast","type":"committer","budget_usd":0.1}"#,
        )
        else {
            panic!("a hire on a tier")
        };
        assert_eq!((fast.tier, fast.model), (Some(Tier::Fast), None));
        assert_eq!(fast.agent_type.as_deref(), Some("committer"));
        let manager = r#"{"brief":"Own it.","role":"manager","title":"Docs","machine":"TOWER",
                         "folders":["C:\\w"],"budget_usd":2,
                         "new_folder":{"parent":"C:\\scratch","name":"docs"},
                         "model":{"provider":"machine","model":"qwen","on":"TOWER"}}"#;
        assert_eq!(
            Tool::parse("agents_delegate", manager),
            Ok(Tool::Delegate(Delegation {
                brief: "Own it.".into(),
                to: Hire::New(Box::new(NewAgent {
                    role: Some(Role::Manager),
                    agent_type: None,
                    title: Some("Docs".into()),
                    machine: Some("TOWER".into()),
                    folders: Some(vec!["C:\\w".into()]),
                    new_folder: Some(NewFolder {
                        parent: "C:\\scratch".into(),
                        name: "docs".into(),
                    }),
                    model: Some(ModelChoice {
                        provider: "machine".into(),
                        model: "qwen".into(),
                        on: Some("TOWER".into()),
                    }),
                    tier: None,
                })),
            }))
        );
        assert_eq!(
            Tool::parse("agents_delegate", r#"{"brief":"More.","agent":7}"#),
            Ok(Tool::Delegate(Delegation {
                brief: "More.".into(),
                to: Hire::Agent {
                    id: 7,
                    folders: None,
                    model: None,
                    tier: None,
                },
            }))
        );
        let Ok(Tool::Delegate(Delegation {
            to: Hire::Agent { folders, .. },
            ..
        })) = Tool::parse(
            "agents_delegate",
            r#"{"brief":"More.","agent":7,"folders":["/w/a","/w/tests"]}"#,
        )
        else {
            panic!("a brief with folders")
        };
        assert_eq!(folders, Some(vec!["/w/a".into(), "/w/tests".into()]));
        let Ok(Tool::Delegate(Delegation {
            to: Hire::Agent { tier, .. },
            ..
        })) = Tool::parse(
            "agents_delegate",
            r#"{"brief":"More.","agent":7,"tier":"strong"}"#,
        )
        else {
            panic!("a brief on a tier")
        };
        assert_eq!(tier, Some(Tier::Strong));
        let long = json!({ "brief": "x".repeat(MAX_BRIEF_CHARS + 1), "budget_usd": 1 }).to_string();
        let long_title = json!({ "brief": "x", "budget_usd": 1, "title": "t".repeat(61) });
        let long_title = long_title.to_string();
        for (arguments, expected) in [
            (
                r#"{"brief":"  ","budget_usd":1}"#,
                "brief must not be blank",
            ),
            (long.as_str(), "brief must be at most 20000 characters"),
            (
                r#"{"brief":"x","role":"foreman","budget_usd":1}"#,
                "role must be worker or manager",
            ),
            (r#"{"brief":"x","agent":7,"role":"worker"}"#, BRIEF_ONLY),
            (
                r#"{"brief":"x","agent":7,"tier":"fast","type":"reviewer"}"#,
                BRIEF_ONLY,
            ),
            (r#"{"brief":"x","agent":7,"type":"reviewer"}"#, BRIEF_ONLY),
            (
                r#"{"brief":"x","agent":7,"new_folder":{"parent":"/w","name":"a"}}"#,
                BRIEF_ONLY,
            ),
            (r#"{"brief":"x","agent":7,"machine":"TOWER"}"#, BRIEF_ONLY),
            (
                r#"{"brief":"x","agent":7,"folders":[]}"#,
                "folders must name at least one",
            ),
            (
                r#"{"brief":"x","agent":7,"tier":"fast","model":{"provider":"openai","model":"gpt-6.1"}}"#,
                "give model or tier, not both",
            ),
            (
                r#"{"brief":"x","budget_usd":1,"new_folder":{"parent":"/w","name":"a","deep":true}}"#,
                "unknown field `deep`",
            ),
            (
                r#"{"brief":"x","budget_usd":1,"tier":"strong","model":{"provider":"openai","model":"gpt-6.1"}}"#,
                "give model or tier, not both",
            ),
            (
                r#"{"brief":"x","budget_usd":1,"tier":"huge"}"#,
                "unknown variant `huge`",
            ),
            (
                r#"{"brief":"x","budget_usd":1,"boss":true}"#,
                "unknown field",
            ),
            (long_title.as_str(), "title must be at most 60 characters"),
        ] {
            let err = Tool::parse("agents_delegate", arguments).unwrap_err();
            assert!(err.contains(expected), "{arguments}: {err}");
        }
        assert_eq!(Tool::parse("agents_overview", ""), Ok(Tool::Overview));
    }

    /// A hire needs a title when the chat's frozen spec says so, or none is frozen; a spec frozen
    /// before then gets the brief's first line, cut at a word boundary before 48 characters.
    #[test]
    fn a_title_is_needed_unless_the_frozen_spec_is_older_and_then_it_comes_from_the_brief() {
        let now = agents_specs().swap_remove(0);
        assert_eq!(now.name, "agents_delegate");
        assert!(TITLE_DESCRIPTION.contains(&format!("at most {MAX_TITLE_CHARS} characters")));
        assert!(title_needed(None) && title_needed(Some(&now)));
        let mut older = now.clone();
        older.parameters["properties"]["title"]["description"] =
            json!("A few words for your list of agents. Default: the brief's first line.");
        assert!(!title_needed(Some(&older)));

        assert_eq!(
            fallback_title("\n  Fix the login bug.\nThen test."),
            "Fix the login bug."
        );
        let long = "Write the release notes for version 2.4 and post them in the channel.";
        // The 48th character ends "post", which stays whole.
        assert_eq!(
            fallback_title(long),
            "Write the release notes for version 2.4 and post…"
        );
        assert_eq!(
            fallback_title("Write the release notes for version 2.4 and posting them."),
            "Write the release notes for version 2.4 and…"
        );
        assert_eq!(
            fallback_title(&"a".repeat(60)),
            format!("{}…", "a".repeat(48))
        );
    }

    #[test]
    fn the_file_tools_are_offered_only_with_a_folder() {
        let offered = |hidden: &[&str], has_folders: bool| -> Vec<String> {
            offered_specs(&names(hidden), has_folders, (false, false, false), false)
                .into_iter()
                .map(|s| s.name)
                .collect()
        };
        let all = ["history", "wake", "context", "web", "llm", "wiki", "tasks"];
        assert!(offered(&all, false).is_empty());
        assert_eq!(
            offered(&all, true),
            [
                "files_list",
                "files_read",
                "files_search",
                "files_write",
                "files_edit",
                "shell_run",
                "shell_start",
                "shell_stop",
                "python_run",
                "terminal_send"
            ]
        );
        assert_eq!(
            offered(
                &[
                    "history", "wake", "context", "web", "llm", "wiki", "tasks", "files"
                ],
                true
            ),
            [
                "shell_run",
                "shell_start",
                "shell_stop",
                "python_run",
                "terminal_send"
            ]
        );
        let hidden = [
            "history", "wake", "context", "web", "llm", "wiki", "tasks", "files", "shell",
            "python", "terminal",
        ];
        assert!(offered(&hidden, true).is_empty());
        assert!(needs_folder("files") && !needs_folder("history"));
    }

    #[test]
    fn every_tool_is_in_exactly_one_toolset_in_offer_order() {
        // One row per spec, in the same order, and no name twice.
        let rows: Vec<&str> = TOOLS.iter().map(|facts| facts.name).collect();
        let spec_names: Vec<String> = specs().into_iter().map(|spec| spec.name).collect();
        assert_eq!(rows, spec_names);
        let mut unique = rows.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), rows.len());
        // The rows run toolset by toolset, in `TOOLSETS` order, and every toolset has a tool.
        let mut runs: Vec<&str> = TOOLS.iter().map(|facts| facts.toolset).collect();
        runs.dedup();
        let ids: Vec<&str> = TOOLSETS.iter().map(|set| set.id).collect();
        assert_eq!(runs, ids);
        let listed: Vec<String> = toolsets()
            .into_iter()
            .flat_map(|set| set.tools.into_iter().map(|tool| tool.name))
            .collect();
        let offered: Vec<String> = specs().into_iter().map(|spec| spec.name).collect();
        assert_eq!(listed, offered);
        assert_eq!(toolset_of("history_search"), Some("history"));
        assert_eq!(toolset_of("frobnicate"), None);
    }

    #[test]
    fn every_tool_is_named_for_its_toolset_and_an_old_name_is_the_tool_named_now() {
        // A toolset id is lowercase letters only, so a name's first `_` ends it; `mcp` is left
        // for tools from MCP servers, named `mcp__<server>__<tool>`.
        for set in TOOLSETS {
            assert!(set.id.chars().all(|c| c.is_ascii_lowercase()), "{}", set.id);
            assert_ne!(set.id, "mcp");
        }
        for facts in TOOLS {
            let verb = facts
                .name
                .strip_prefix(facts.toolset)
                .and_then(|rest| rest.strip_prefix('_'));
            assert!(
                verb.is_some_and(|verb| !verb.is_empty() && !verb.starts_with('_')),
                "{}",
                facts.name
            );
        }
        for (old, new) in RENAMED {
            assert_eq!(canonical(old), new);
            assert!(toolset_of(new).is_some(), "{new}");
            assert!(toolset_of(old).is_none(), "{old} names a tool now");
        }
        assert_eq!(canonical("files_read"), "files_read");
        assert_eq!(canonical("frobnicate"), "frobnicate");
        // `Op::Run` carries the machine's own name.
        assert_eq!(machine_name("files_read"), Some("read_file"));
        assert_eq!(machine_name("shell_run"), Some("shell"));
        assert_eq!(machine_name("history_read"), None);
    }

    #[test]
    fn hidden_toolsets_are_validated_deduplicated_and_sorted() {
        assert_eq!(
            parse_hidden(&names(&["wake", "history", "wake"])).unwrap(),
            names(&["history", "wake"])
        );
        assert_eq!(parse_hidden(&[]).unwrap(), Vec::<String>::new());
        let err = parse_hidden(&names(&["history", "frobnicate"])).unwrap_err();
        assert!(err.contains("frobnicate") && err.contains("wake"), "{err}");
        // A tool's name is not a toolset's, and Usage is gone (migration 50).
        assert!(parse_hidden(&names(&["history_search"])).is_err());
        assert!(parse_hidden(&names(&["usage"])).is_err());
        // A toolset that's gone, still in a saved list, is dropped rather than refused.
        assert_eq!(
            parse_hidden(&names(&["models", "wake"])).unwrap(),
            names(&["wake"])
        );
        assert!(parse_hidden(&["n".repeat(10_000)]).unwrap_err().len() < 300);
    }

    #[test]
    fn policy_names_are_checked_and_unset_tools_are_allowed() {
        let ask = BTreeMap::from([("files_write".to_owned(), Policy::Ask)]);
        assert_eq!(check_policies(&ask), Ok(()));
        let bad = BTreeMap::from([("frobnicate".to_owned(), Policy::Deny)]);
        let err = check_policies(&bad).unwrap_err();
        assert!(
            err.contains("frobnicate") && err.contains("history_search"),
            "{err}"
        );

        let settings = ToolSettings {
            hidden_toolsets: vec![],
            tool_policies: BTreeMap::from([("wiki_list".to_owned(), Policy::Deny)]),
        };
        assert_eq!(settings.policy("wiki_list"), Policy::Deny);
        assert_eq!(settings.policy("history_search"), Policy::Allow);
        // The shell is allowed like every other tool: the sentinel reviews its calls.
        assert_eq!(settings.policy("shell_run"), Policy::Allow);
        assert_eq!(
            settings.all_policies(),
            BTreeMap::from([
                ("history_search".to_owned(), Policy::Allow),
                ("history_read".to_owned(), Policy::Allow),
                ("wiki_list".to_owned(), Policy::Deny),
                ("wiki_read".to_owned(), Policy::Allow),
                ("wiki_search".to_owned(), Policy::Allow),
                ("wiki_find".to_owned(), Policy::Allow),
                ("wiki_write".to_owned(), Policy::Allow),
                ("wiki_edit".to_owned(), Policy::Allow),
                ("wiki_delete".to_owned(), Policy::Allow),
                ("notes_read".to_owned(), Policy::Allow),
                ("notes_find".to_owned(), Policy::Allow),
                ("notes_write".to_owned(), Policy::Allow),
                ("notes_edit".to_owned(), Policy::Allow),
                ("files_list".to_owned(), Policy::Allow),
                ("files_read".to_owned(), Policy::Allow),
                ("files_search".to_owned(), Policy::Allow),
                ("files_write".to_owned(), Policy::Allow),
                ("files_edit".to_owned(), Policy::Allow),
                ("shell_run".to_owned(), Policy::Allow),
                ("shell_start".to_owned(), Policy::Allow),
                ("shell_stop".to_owned(), Policy::Allow),
                ("agents_delegate".to_owned(), Policy::Allow),
                ("agents_overview".to_owned(), Policy::Allow),
                ("agents_decide".to_owned(), Policy::Allow),
                ("wake_after".to_owned(), Policy::Allow),
                ("context_compact".to_owned(), Policy::Allow),
                ("web_search".to_owned(), Policy::Allow),
                ("web_fetch".to_owned(), Policy::Allow),
                ("llm_map".to_owned(), Policy::Allow),
                ("python_run".to_owned(), Policy::Allow),
                ("terminal_send".to_owned(), Policy::Allow),
                ("tasks_update".to_owned(), Policy::Allow),
                ("rules_set".to_owned(), Policy::Allow),
                ("user_tell".to_owned(), Policy::Allow),
                ("hirer_ask".to_owned(), Policy::Allow),
                ("tickets_add".to_owned(), Policy::Allow),
            ])
        );
    }

    #[test]
    fn a_history_call_is_checked_when_parsed() {
        let Ok(Tool::HistorySearch {
            pattern,
            limit,
            agent,
        }) = Tool::parse("history_search", r#"{"pattern":"(?i)plum"}"#)
        else {
            panic!("a history_search")
        };
        assert_eq!(
            (pattern.regex().as_str(), limit, agent),
            ("(?i)plum", 20, None)
        );
        assert_eq!(
            Tool::parse("history_read", r#"{"from":12,"limit":100}"#),
            Ok(Tool::HistoryRead {
                from: 12,
                limit: 100,
                agent: None,
            })
        );
        assert_eq!(
            Tool::parse("history_read", r#"{"from":12,"agent":7}"#),
            Ok(Tool::HistoryRead {
                from: 12,
                limit: 20,
                agent: Some(7),
            })
        );
        // A focus too long says how long it is.
        let focus = json!({ "focus": "f".repeat(compaction::MAX_FOCUS_CHARS + 500) }).to_string();
        assert_eq!(
            Tool::parse("context_compact", &focus),
            Err(format!(
                "focus must be at most {} characters; this one is {}",
                compaction::MAX_FOCUS_CHARS,
                compaction::MAX_FOCUS_CHARS + 500
            ))
        );
        // Ids as the tools and summaries show them (run 10 passed "#8").
        assert_eq!(
            Tool::parse("history_read", r##"{"from":"#12","agent":"#7"}"##),
            Tool::parse("history_read", r#"{"from":12,"agent":7}"#)
        );
        assert_eq!(
            Tool::parse("history_read", r#"{"from":"12"}"#),
            Tool::parse("history_read", r#"{"from":12}"#)
        );
        let Ok(Tool::HistorySearch { agent, .. }) =
            Tool::parse("history_search", r##"{"pattern":"x","agent":"#7"}"##)
        else {
            panic!("a history_search")
        };
        assert_eq!(agent, Some(7));
        let refused = Tool::parse("history_read", r#"{"from":"eight"}"#).unwrap_err();
        assert!(refused.contains(r#""eight" is not an id"#), "{refused}");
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
    fn a_wiki_delete_names_one_page_by_a_valid_path() {
        assert_eq!(
            Tool::parse("wiki_delete", r#"{"path":"papercuts/x"}"#),
            Ok(Tool::Wiki(WikiCall::Delete {
                path: "papercuts/x".into()
            }))
        );
        for (arguments, expected) in [
            ("{}", "missing field `path`"),
            (r#"{"path":"a","old_text":"x"}"#, "unknown field `old_text`"),
            (r#"{"path":"../x"}"#, "isn't a page's path"),
        ] {
            let err = Tool::parse("wiki_delete", arguments).unwrap_err();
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

    /// Arguments that make a valid call of tool `name`.
    fn valid_arguments(name: &str) -> &'static str {
        match name {
            "files_list" | "files_read" => r#"{"path":"."}"#,
            "files_search" | "history_search" | "wiki_search" => r#"{"pattern":"x"}"#,
            "wiki_find" => r#"{"query":"x"}"#,
            "wiki_read" | "wiki_delete" => r#"{"path":"index"}"#,
            "wiki_write" => r#"{"path":"index","content":""}"#,
            "wiki_edit" => r#"{"path":"index","old_text":"x","new_text":"y"}"#,
            "notes_read" => r#"{"name":"memory"}"#,
            "notes_find" => r#"{"query":"x"}"#,
            "notes_write" => r#"{"name":"memory","text":""}"#,
            "notes_edit" => r#"{"name":"memory","old_text":"x","new_text":"y"}"#,
            "history_read" => r#"{"from":1}"#,
            "files_write" => r#"{"path":"a","content":""}"#,
            "files_edit" => r#"{"path":"a","old_text":"x","new_text":"y"}"#,
            "shell_run" => r#"{"command":"git status"}"#,
            "agents_delegate" => r#"{"brief":"x","budget_usd":1}"#,
            "agents_decide" => r#"{"agent":2,"call":"c","decision":"pass"}"#,
            "wake_after" => r#"{"minutes":5,"note":"x"}"#,
            "shell_start" => r#"{"command":"cargo build"}"#,
            "shell_stop" => r#"{"job":1}"#,
            "web_fetch" => r#"{"url":"https://example.com/"}"#,
            "web_search" => r#"{"query":"x"}"#,
            "llm_map" => r#"{"prompt":"p","items":["a"]}"#,
            "python_run" => r#"{"code":"1"}"#,
            "terminal_send" => r#"{"keys":["ls"]}"#,
            "tasks_update" => r#"{"tasks":[]}"#,
            "rules_set" => r#"{"rules":"x"}"#,
            "user_tell" => r#"{"text":"x"}"#,
            "hirer_ask" => r#"{"question":"x"}"#,
            "tickets_add" => r#"{"title":"x","brief":"y"}"#,
            _ => "{}",
        }
    }

    #[test]
    fn every_spec_is_parseable_by_name() {
        // The model is told these names; `parse` must know each of them.
        for spec in specs() {
            let args = valid_arguments(&spec.name);
            assert!(Tool::parse(&spec.name, args).is_ok(), "{}", spec.name);
        }
    }

    /// The Tools tab marks a tool that writes (`ToolFacts::writes`); a machine's tool must write
    /// as it says when it runs (`Tool::writes`).
    #[test]
    fn a_machine_tool_writes_as_its_info_says() {
        let mut machine_tools = 0;
        for spec in specs() {
            let tool = Tool::parse(&spec.name, valid_arguments(&spec.name)).unwrap();
            if let Some(writes) = tool.writes() {
                let listed = facts(&spec.name).unwrap().writes;
                assert_eq!(writes, listed, "{}", spec.name);
                machine_tools += 1;
            }
        }
        // The five file tools, the shell's run and start, Python and the terminal.
        assert_eq!(machine_tools, 9);
    }

    /// The web app gives each toolset an icon (`TOOLSET_ICONS` in apps/web/app/icons.ts); one it
    /// doesn't know gets the wrench, so a new toolset needs its line there.
    #[test]
    fn every_toolset_has_an_icon_in_the_web_app() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../apps/web/app/icons.ts");
        let icons = std::fs::read_to_string(path)
            .unwrap_or_else(|err| panic!("this test reads the web app's icons from {path}: {err}"));
        let table = icons
            .split_once("const TOOLSET_ICONS")
            .and_then(|(_, rest)| rest.split_once("\n};"))
            .map(|(table, _)| table)
            .expect("icons.ts has its TOOLSET_ICONS table");
        for set in TOOLSETS {
            let key = format!("\n  {}: ", set.id);
            assert!(
                table.contains(&key),
                "no icon for the {} toolset in {path}",
                set.id
            );
        }
    }

    /// A task list is checked when parsed: its statuses and fields, and its sizes.
    #[test]
    fn rules_are_kept_as_written_less_the_space_around_them_and_empty_clears_them() {
        let parse = |rules: &str| Tool::parse("rules_set", &json!({ "rules": rules }).to_string());
        assert_eq!(
            parse("\n  Never edit vendor/.\n\nAsk first.  \n"),
            Ok(Tool::Rules(Some(
                "Never edit vendor/.\n\nAsk first.".into()
            )))
        );
        assert_eq!(parse(" \n"), Ok(Tool::Rules(None)));
        assert_eq!(parse(&"é".repeat(8_000)).map(|_| ()), Ok(()));
        assert_eq!(
            parse(&"é".repeat(8_001)),
            Err("rules must be at most 8000 characters".into())
        );
    }

    #[test]
    fn a_tasks_update_checks_statuses_fields_and_sizes_and_keeps_the_list() {
        let list = r#"{"tasks":[
            {"title":" Add the route ","status":"working","agent":12,"note":"waiting"},
            {"title":"Ship","status":"pending"}]}"#;
        let Ok(Tool::Tasks(tasks)) = Tool::parse("tasks_update", list) else {
            panic!("a task list")
        };
        assert_eq!(
            tasks
                .iter()
                .map(|task| task.title.as_str())
                .collect::<Vec<_>>(),
            ["Add the route", "Ship"]
        );
        assert_eq!(tasks[0].agent, Some(12));
        let too_many = json!({ "tasks": vec![json!({ "title": "x", "status": "done" }); 31] });
        let long = json!({ "tasks": [{ "title": "t".repeat(101), "status": "done" }] });
        let (too_many, long) = (too_many.to_string(), long.to_string());
        for (arguments, expected) in [
            (
                r#"{"tasks":[{"title":"a","status":"started"}]}"#,
                "unknown variant `started`",
            ),
            (r#"{"tasks":[{"title":"a"}]}"#, "missing field `status`"),
            (
                r#"{"tasks":[{"title":"a","status":"done","owner":1}]}"#,
                "unknown field `owner`",
            ),
            (r#"{}"#, "missing field `tasks`"),
            (too_many.as_str(), "at most 30 tasks"),
            (long.as_str(), "title is at most 100"),
        ] {
            let err = Tool::parse("tasks_update", arguments).unwrap_err();
            assert!(err.contains(expected), "{arguments}: {err}");
        }
    }

    /// The chat waits for a send's own wait (plus a margin), so the wait is bounded here too.
    #[test]
    fn a_sends_wait_defaults_to_2_seconds_and_is_at_most_60() {
        let parsed = |args: &str| Tool::parse("terminal_send", args);
        let waits = |args: &str| match parsed(args) {
            Ok(Tool::Terminal(sent)) => sent.wait,
            other => panic!("{args}: {other:?}"),
        };
        let seconds = std::time::Duration::from_secs;
        assert_eq!(waits(r#"{"keys":[]}"#), seconds(2));
        assert_eq!(waits(r#"{"keys":[],"wait_seconds":60}"#), seconds(60));
        assert!(parsed(r#"{"keys":[],"wait_seconds":61}"#).is_err());
        assert!(parsed(r#"{"keys":["a"],"wait":5}"#).is_err());
        let too_many = json!({ "keys": vec!["a"; 101] }).to_string();
        assert!(parsed(&too_many).is_err());
    }
}
