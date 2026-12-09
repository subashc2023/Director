//! Agent types: what kind of agent a hire is (`plans/superagent.md`, Phase 3). A type is a
//! markdown file with frontmatter, a superset of Claude Code's `.claude/agents/*.md` so files
//! people already have work: `name`, `description`, `role` (worker, the default, or manager),
//! `model` (a tier, `provider/model`, or `inherit`, the default; Claude Code's haiku, sonnet and
//! opus read as the tiers) and `tools` (Director's names, older ones, or Claude Code's). Its body
//! is what the agent is told of its job, in place of the generic role text; Director's own lines,
//! its job and the report, follow whatever it says (`context::system_parts`). The built-in
//! types are files in the binary, read by the same rules.

use director_machine::context::{LoadedFile, MAX_DESCRIPTION_CHARS, frontmatter};
use director_machine::protocol::McpServer;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::providers::{self, Base};
use crate::sessions::Role;
use crate::tiers::{ModelTiers, Tier};
use crate::tools::{self, ModelChoice, Policy, ToolSettings};

/// A built-in type's source.
pub const BUILT_IN: &str = "built in";
/// Longest type name, in characters.
pub const MAX_NAME_CHARS: usize = 64;
/// Longest body, in characters, as long as an instruction file.
pub const MAX_PROMPT_CHARS: usize = 32_000;

/// Only the plain roles: fixed steps (a reviewer, a committer) are types in the manual to install
/// (`docs/manual/agent-types.md`), since a strong model does them in its own context.
const BUILT_INS: [&str; 2] = [
    include_str!("agent_types/worker.md"),
    include_str!("agent_types/manager.md"),
];

/// Claude Code's tools that Director has, and its names for them.
const CLAUDE_TOOLS: [(&str, &str); 8] = [
    ("Read", "files_read"),
    ("Write", "files_write"),
    ("Edit", "files_edit"),
    ("MultiEdit", "files_edit"),
    ("Grep", "files_search"),
    ("Glob", "files_list"),
    ("LS", "files_list"),
    ("Bash", "shell_run"),
];

/// The model a type asks for.
#[derive(Clone, Debug, PartialEq)]
pub enum TypeModel {
    /// The hirer's own.
    Inherit,
    Tier(Tier),
    /// A provider's model; a machine's isn't named here (it needs its machine): a tier can be one.
    Named(ModelChoice),
}

#[derive(Clone, Debug, PartialEq)]
pub struct AgentType {
    /// Lowercase letters, digits and `-`, at most 64.
    pub name: String,
    pub description: String,
    pub role: Role,
    pub model: TypeModel,
    /// The tools it may use, by the names they have now; `None`: whatever the hirer may.
    pub tools: Option<Vec<String>>,
    /// The body: what the agent is told of its job.
    pub prompt: String,
    /// The file it was read from, or `BUILT_IN`.
    pub source: String,
}

/// A hired agent's type as it was at the hire, stored with the agent (`chat_sessions.agent_type`)
/// and in its context: `prompt` is its prompt's role text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct HiredAs {
    pub name: String,
    pub source: String,
    pub prompt: String,
}

/// A type as a hirer's prompt lists it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct TypeRef {
    pub name: String,
    pub description: String,
    pub role: Role,
    pub source: String,
}

impl TypeRef {
    /// Read from a file in the chat's folders (`available`'s `files`), not the team's wiki or
    /// built in: the prompt lists it in the project's part.
    pub fn in_folders(&self) -> bool {
        self.source != BUILT_IN && !self.source.starts_with("wiki:")
    }
}

impl AgentType {
    pub fn listed(&self) -> TypeRef {
        TypeRef {
            name: self.name.clone(),
            description: self.description.clone(),
            role: self.role,
            source: self.source.clone(),
        }
    }

    pub fn hired_as(&self) -> HiredAs {
        HiredAs {
            name: self.name.clone(),
            source: self.source.clone(),
            prompt: self.prompt.clone(),
        }
    }
}

/// The type in `text`, read from `source`, and what of it was left out and why (a tool Director
/// doesn't have); or why it can't be one. The errors and notes are for the user.
pub fn parse(text: &str, source: &str) -> Result<(AgentType, Vec<String>), String> {
    let front = frontmatter(text)?;
    let name = front.get("name").unwrap_or_default();
    if name.is_empty() {
        return Err("the frontmatter has no name".to_owned());
    }
    let valid = name.chars().count() <= MAX_NAME_CHARS
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !valid {
        return Err(format!(
            "the name {name:?} isn't lowercase letters, digits and -, at most {MAX_NAME_CHARS}"
        ));
    }
    let description = front.get("description").unwrap_or_default();
    if description.is_empty() {
        return Err("the frontmatter has no description".to_owned());
    }
    let description = match description.char_indices().nth(MAX_DESCRIPTION_CHARS) {
        Some((end, _)) => description[..end].trim_end(),
        None => description,
    };
    let role = match front.get("role").unwrap_or("worker") {
        "worker" => Role::Worker,
        "manager" => Role::Manager,
        other => return Err(format!("role must be worker or manager, not {other:?}")),
    };
    let model = model_of(front.get("model").unwrap_or("inherit"))?;
    let mut notes = Vec::new();
    let tools = front.get("tools").map(|listed| {
        let mut names: Vec<String> = Vec::new();
        for given in listed
            .split(|c: char| c == ',' || c.is_whitespace())
            .map(|word| word.trim_matches(|c| matches!(c, '[' | ']' | '-' | '"' | '\'')))
            .filter(|word| !word.is_empty())
        {
            match tool_name(given) {
                Some(name) if !names.contains(&name) => names.push(name),
                Some(_) => {}
                None => notes.push(format!("{source}: {given} isn't a Director tool; left out")),
            }
        }
        names
    });
    let prompt = front.body.trim();
    if prompt.is_empty() {
        return Err("nothing follows the frontmatter: the body is what the agent is told".into());
    }
    if prompt.chars().count() > MAX_PROMPT_CHARS {
        return Err(format!(
            "the body is longer than {MAX_PROMPT_CHARS} characters"
        ));
    }
    let parsed = AgentType {
        name: name.to_owned(),
        description: description.to_owned(),
        role,
        model,
        tools,
        prompt: prompt.to_owned(),
        source: source.to_owned(),
    };
    Ok((parsed, notes))
}

/// A `model` value: `inherit`, a tier, Claude Code's haiku, sonnet or opus (the tiers), or
/// `provider/model`, split at the first `/` (OpenRouter's ids keep theirs).
fn model_of(value: &str) -> Result<TypeModel, String> {
    let tier = match value {
        "inherit" => return Ok(TypeModel::Inherit),
        "fast" | "haiku" => Tier::Fast,
        "standard" | "sonnet" => Tier::Standard,
        "strong" | "opus" => Tier::Strong,
        _ => {
            let wrong = || {
                format!(
                    "model must be inherit, fast, standard, strong (or Claude Code's haiku, \
                     sonnet, opus), or provider/model; not {value:?}"
                )
            };
            let (provider, model) = value.split_once('/').ok_or_else(wrong)?;
            let provider = providers::find(provider).ok_or_else(wrong)?;
            if matches!(provider.base, Base::Machine) {
                return Err("a machine's model needs its machine: make it a tier instead".into());
            }
            providers::check_model(provider, model)?;
            return Ok(TypeModel::Named(ModelChoice {
                provider: provider.id.to_owned(),
                model: model.to_owned(),
                on: None,
            }));
        }
    };
    Ok(TypeModel::Tier(tier))
}

/// A tool's name now, for a name a type gives it: Director's, an older one, or Claude Code's.
fn tool_name(given: &str) -> Option<String> {
    if let Some((_, ours)) = CLAUDE_TOOLS.iter().find(|(theirs, _)| *theirs == given) {
        return Some((*ours).to_owned());
    }
    let now = tools::canonical(given);
    tools::toolset_of(now).map(|_| now.to_owned())
}

/// The types a chat can hire: its folders' (`files`, as `Op::LoadContext` sends them), then its
/// team wiki's (`pages` under `wiki::TYPES`, each path and text; their source is `wiki:<path>`),
/// then the built-in ones, the first of a name winning; and what of the files and pages couldn't
/// be used, each "<source>: <why>", for the user.
pub fn available(
    files: &[LoadedFile],
    pages: &[(String, String)],
) -> (Vec<AgentType>, Vec<String>) {
    let mut kinds: Vec<AgentType> = Vec::new();
    let mut problems = Vec::new();
    let sources = files
        .iter()
        .map(|file| (file.path.clone(), file.text.as_str()))
        .chain(
            pages
                .iter()
                .map(|(path, text)| (format!("wiki:{path}"), text.as_str())),
        );
    for (source, text) in sources {
        match parse(text, &source) {
            Ok((kind, notes)) => {
                problems.extend(notes);
                if kinds.iter().any(|listed| listed.name == kind.name) {
                    problems.push(format!(
                        "{source}: a type named {} is already listed",
                        kind.name
                    ));
                } else {
                    kinds.push(kind);
                }
            }
            Err(why) => problems.push(format!("{source}: {why}")),
        }
    }
    for kind in built_ins() {
        if !kinds.iter().any(|listed| listed.name == kind.name) {
            kinds.push(kind);
        }
    }
    (kinds, problems)
}

/// The built-in types.
pub fn built_ins() -> Vec<AgentType> {
    BUILT_INS
        .iter()
        .map(|text| parse(text, BUILT_IN).expect("a built-in type parses").0)
        .collect()
}

/// The built-in type `name`'s file, frontmatter included: what a team page that overrides it starts
/// from (the Prompt tab's Customize), so its tools and model carry over.
pub fn built_in_file(name: &str) -> Option<&'static str> {
    BUILT_INS
        .into_iter()
        .find(|text| parse(text, BUILT_IN).is_ok_and(|(kind, _)| kind.name == name))
}

/// Type `name`'s file as the manual gives it to install (`docs/manual/agent-types.md`, Types to
/// install): what a team that installed it holds as the page agents/<name>.
#[cfg(test)]
pub fn manual_file(name: &str) -> &'static str {
    include_str!("../../../docs/manual/agent-types.md")
        .split("```agent-type\n")
        .skip(1)
        .filter_map(|block| block.split("\n```").next())
        .find(|text| text.contains(&format!("\nname: {name}\n")))
        .unwrap_or_else(|| panic!("the manual has no type named {name}"))
}

/// Type `name` from the manual, as a team that installed it has it (`manual_file`).
#[cfg(test)]
pub fn from_manual(name: &str) -> AgentType {
    let source = format!("wiki:agents/{name}");
    parse(manual_file(name), &source)
        .expect("the manual's types parse")
        .0
}

/// What an agent of `role` hired with no type is told of its job: the built-in type's body.
pub fn untyped_prompt(role: Role) -> String {
    let name = match role {
        Role::Manager => "manager",
        Role::Worker | Role::Foreman => "worker",
    };
    built_ins()
        .into_iter()
        .find(|kind| kind.name == name)
        .map(|kind| kind.prompt)
        .expect("worker and manager are built in")
}

/// The model a hire on a type asking for `model` gets, given the account's `tiers`; `None`: the
/// hirer's own (so is a tier the account hasn't set).
pub fn model_choice(model: &TypeModel, tiers: &ModelTiers) -> Option<ModelChoice> {
    match model {
        TypeModel::Inherit => None,
        TypeModel::Tier(tier) => tiers.get(*tier).cloned(),
        TypeModel::Named(choice) => Some(choice.clone()),
    }
}

/// The tool settings of an agent hired with `hirer`'s onto a type that allows `allowed`
/// (`None`: any), on a machine whose MCP servers are `mcp`: never wider than the hirer's. A
/// toolset with none of `allowed` is hidden, and a tool of a toolset left shown that isn't in
/// `allowed` is denied; an MCP server is a toolset. A server the machine runs only later isn't
/// narrowed: its tools keep the hirer's settings, which ask by default.
pub fn narrowed(
    hirer: &ToolSettings,
    allowed: Option<&[String]>,
    mcp: &[McpServer],
) -> ToolSettings {
    let mut settings = hirer.clone();
    let Some(allowed) = allowed else {
        return settings;
    };
    let built_in = tools::toolsets().into_iter().map(|set| {
        let names: Vec<String> = set.tools.into_iter().map(|tool| tool.name).collect();
        (set.id, names)
    });
    let servers = mcp.iter().map(|server| {
        let names: Vec<String> = server.tools.iter().map(|tool| tool.name.clone()).collect();
        (format!("{}{}", tools::MCP_PREFIX, server.name), names)
    });
    for (toolset, names) in built_in.chain(servers) {
        // Its question for its hirer is Director's own, as its report is: no type takes it.
        if tools::hired_only(&toolset) {
            continue;
        }
        let (kept, left): (Vec<String>, Vec<String>) =
            names.into_iter().partition(|name| allowed.contains(name));
        if kept.is_empty() {
            settings.hidden_toolsets.push(toolset);
        } else {
            for name in left {
                settings.tool_policies.insert(name, Policy::Deny);
            }
        }
    }
    settings.hidden_toolsets.sort();
    settings.hidden_toolsets.dedup();
    settings
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn the_built_in_types_parse_with_unique_names() {
        let kinds = built_ins();
        let names: Vec<&str> = kinds.iter().map(|kind| kind.name.as_str()).collect();
        assert_eq!(names, ["worker", "manager"]);
        assert!(kinds.iter().all(|kind| kind.source == BUILT_IN));
        assert_eq!(kinds[1].role, Role::Manager);
        assert!(untyped_prompt(Role::Worker).starts_with("You are a worker"));
        assert!(untyped_prompt(Role::Manager).starts_with("You are a manager"));
    }

    /// A built-in type goes into every hire's prompt as the binary holds it, so a checkout with
    /// CRLF line ends would put carriage returns there. `.gitattributes` checks the files out
    /// with LF; a checkout made before that keeps CRLF until they're checked out again.
    #[test]
    fn the_built_in_types_have_lf_line_ends() {
        for file in BUILT_INS {
            assert!(
                !file.contains('\r'),
                "a built-in type has CR in it: delete crates/directord/src/agent_types/*.md and \
                 check them out again (git checkout -- crates/directord/src/agent_types)"
            );
        }
    }

    /// The manual's types to install read as the files they were when built in.
    #[test]
    fn the_manuals_types_to_install_parse() {
        let committer = from_manual("committer");
        assert_eq!(committer.model, TypeModel::Tier(Tier::Fast));
        assert_eq!(
            committer.tools.as_deref(),
            Some(&["files_read", "files_search", "shell_run"].map(String::from)[..])
        );
        for name in ["reviewer", "pr-writer", "ci-fixer"] {
            assert_eq!(from_manual(name).name, name);
        }
    }

    #[test]
    fn a_claude_code_agent_file_reads_as_a_type() {
        let file = "---\nname: code-reviewer\ndescription: Reviews code.\n\
                    tools: Read, Grep, Glob, Bash, WebFetch\nmodel: sonnet\ncolor: blue\n---\n\
                    You are a senior reviewer.\n";
        let (kind, notes) = parse(file, "C:\\w\\.claude\\agents\\code-reviewer.md").unwrap();
        assert_eq!(
            (kind.name.as_str(), kind.role, &kind.model),
            (
                "code-reviewer",
                Role::Worker,
                &TypeModel::Tier(Tier::Standard)
            )
        );
        assert_eq!(
            kind.tools.unwrap(),
            ["files_read", "files_search", "files_list", "shell_run"]
        );
        assert_eq!(kind.prompt, "You are a senior reviewer.");
        assert_eq!(
            notes,
            ["C:\\w\\.claude\\agents\\code-reviewer.md: WebFetch isn't a Director tool; left out"]
        );
    }

    #[test]
    fn a_type_names_tools_and_models_in_every_way_it_may() {
        let file = |front: &str| format!("---\nname: t\ndescription: d\n{front}\n---\nDo it.\n");
        let parsed = |front: &str| parse(&file(front), "f").map(|(kind, _)| kind);
        // Director's names, older ones once, and a YAML list.
        assert_eq!(
            parsed("tools: [files_read, read_file, shell]")
                .unwrap()
                .tools
                .unwrap(),
            ["files_read", "shell_run"]
        );
        assert_eq!(
            parsed("tools:\n  - files_list\n  - agents_delegate")
                .unwrap()
                .tools
                .unwrap(),
            ["files_list", "agents_delegate"]
        );
        assert_eq!(parsed("role: manager").unwrap().role, Role::Manager);
        for (model, expected) in [
            ("inherit", TypeModel::Inherit),
            ("strong", TypeModel::Tier(Tier::Strong)),
            ("haiku", TypeModel::Tier(Tier::Fast)),
            ("opus", TypeModel::Tier(Tier::Strong)),
            (
                "anthropic/claude-opus-5-5",
                TypeModel::Named(ModelChoice {
                    provider: "anthropic".into(),
                    model: "claude-opus-5-5".into(),
                    on: None,
                }),
            ),
            (
                "openrouter/anthropic/claude-opus-5.5",
                TypeModel::Named(ModelChoice {
                    provider: "openrouter".into(),
                    model: "anthropic/claude-opus-5.5".into(),
                    on: None,
                }),
            ),
        ] {
            assert_eq!(parsed(&format!("model: {model}")).unwrap().model, expected);
        }
        assert_eq!(parsed("").unwrap().model, TypeModel::Inherit);
        assert_eq!(parsed("").unwrap().tools, None);
    }

    #[test]
    fn a_file_that_cant_be_a_type_says_why() {
        for (file, says) in [
            ("no frontmatter", "no frontmatter"),
            ("---\ndescription: d\n---\nx", "no name"),
            (
                "---\nname: Commit Bot\ndescription: d\n---\nx",
                "isn't lowercase",
            ),
            ("---\nname: t\n---\nx", "no description"),
            (
                "---\nname: t\ndescription: d\nrole: foreman\n---\nx",
                "role must be",
            ),
            (
                "---\nname: t\ndescription: d\nmodel: gpt\n---\nx",
                "model must be",
            ),
            (
                "---\nname: t\ndescription: d\nmodel: nope/x\n---\nx",
                "model must be",
            ),
            (
                "---\nname: t\ndescription: d\nmodel: machine/qwen\n---\nx",
                "make it a tier",
            ),
            ("---\nname: t\ndescription: d\n---\n  \n", "nothing follows"),
        ] {
            let err = parse(file, "f").unwrap_err();
            assert!(err.contains(says), "{file:?}: {err}");
        }
    }

    #[test]
    fn a_folders_type_beats_a_built_in_one_and_a_bad_file_says_why() {
        let file = |path: &str, text: &str| LoadedFile {
            path: path.to_owned(),
            text: text.to_owned(),
            cut: false,
        };
        let (kinds, problems) = available(
            &[
                file(
                    "/w/.agents/agents/c.md",
                    "---\nname: worker\ndescription: Ours.\n---\nMine.",
                ),
                file(
                    "/w/.claude/agents/c.md",
                    "---\nname: worker\ndescription: Again.\n---\nX.",
                ),
                file("/w/.claude/agents/bad.md", "---\nname: bad\n---\nX."),
            ],
            &[],
        );
        let listed: Vec<(&str, &str)> = kinds
            .iter()
            .map(|kind| (kind.name.as_str(), kind.source.as_str()))
            .collect();
        assert_eq!(
            listed,
            [("worker", "/w/.agents/agents/c.md"), ("manager", BUILT_IN)]
        );
        assert_eq!(kinds[0].prompt, "Mine.");
        assert_eq!(
            problems,
            [
                "/w/.claude/agents/c.md: a type named worker is already listed",
                "/w/.claude/agents/bad.md: the frontmatter has no description",
            ]
        );
    }

    #[test]
    fn the_team_wikis_types_come_after_the_folders_and_before_the_built_in_ones() {
        let folder = LoadedFile {
            path: "/w/.agents/agents/c.md".into(),
            text: "---\nname: committer\ndescription: Ours.\n---\nMine.".into(),
            cut: false,
        };
        let page = |name: &str, front: &str| {
            (
                format!("agents/{name}"),
                format!("---\nname: {name}\n{front}\n---\nThe team's {name}."),
            )
        };
        let (kinds, problems) = available(
            &[folder],
            &[
                page("committer", "description: The team's."),
                page("manager", "description: The team's.\nrole: manager"),
                page("tester", "description: Tests.\ntools: files_read, WebFetch"),
                page("bad", ""),
            ],
        );
        let listed: Vec<(&str, &str)> = kinds
            .iter()
            .map(|kind| (kind.name.as_str(), kind.source.as_str()))
            .collect();
        assert_eq!(
            listed,
            [
                ("committer", "/w/.agents/agents/c.md"),
                ("manager", "wiki:agents/manager"),
                ("tester", "wiki:agents/tester"),
                ("worker", BUILT_IN),
            ]
        );
        assert_eq!(kinds[1].prompt, "The team's manager.");
        assert_eq!(
            problems,
            [
                "wiki:agents/committer: a type named committer is already listed",
                "wiki:agents/tester: WebFetch isn't a Director tool; left out",
                "wiki:agents/bad: the frontmatter has no description",
            ]
        );
    }

    #[test]
    fn a_types_tools_never_widen_the_hirers() {
        let hirer = ToolSettings {
            hidden_toolsets: vec!["wake".into()],
            tool_policies: BTreeMap::from([("files_write".to_owned(), Policy::Ask)]),
        };
        let server = |name: &str, tools: &[&str]| McpServer {
            name: name.to_owned(),
            tools: tools
                .iter()
                .map(|tool| director_machine::protocol::McpTool {
                    name: format!("mcp__{name}__{tool}"),
                    description: String::new(),
                    input_schema: serde_json::json!({ "type": "object" }),
                })
                .collect(),
            problems: Vec::new(),
        };
        let mcp = [
            server("github", &["search", "push"]),
            server("slack", &["post"]),
        ];
        assert_eq!(narrowed(&hirer, None, &mcp), hirer);
        let allowed = [
            "files_read",
            "files_write",
            "wake_after",
            "mcp__github__search",
        ]
        .map(String::from);
        let child = narrowed(&hirer, Some(&allowed), &mcp);
        // Wake stays hidden though the type names its tool; the toolsets it names nothing of go,
        // an MCP server's among them.
        assert_eq!(
            child.hidden_toolsets,
            [
                "agents",
                "context",
                "history",
                "llm",
                "mcp__slack",
                "notes",
                "python",
                "rules",
                "shell",
                "tasks",
                "terminal",
                "tickets",
                "user",
                "wake",
                "web",
                "wiki"
            ]
        );
        assert_eq!(
            child.tool_policies,
            BTreeMap::from([
                ("files_edit".to_owned(), Policy::Deny),
                ("files_list".to_owned(), Policy::Deny),
                ("files_search".to_owned(), Policy::Deny),
                // The hirer's ask stays: a type only takes away.
                ("files_write".to_owned(), Policy::Ask),
                ("mcp__github__push".to_owned(), Policy::Deny),
            ])
        );
        // The tool it names keeps the hirer's setting: unset, an MCP tool asks.
        assert_eq!(child.policy("mcp__github__search"), Policy::Ask);
    }

    #[test]
    fn a_types_model_is_its_tiers_or_named_or_the_hirers() {
        let tiers = ModelTiers {
            fast: Some(ModelChoice {
                provider: "openai".into(),
                model: "gpt-6.1-mini".into(),
                on: None,
            }),
            ..ModelTiers::default()
        };
        assert_eq!(
            model_choice(&TypeModel::Tier(Tier::Fast), &tiers)
                .unwrap()
                .model,
            "gpt-6.1-mini"
        );
        assert_eq!(model_choice(&TypeModel::Tier(Tier::Strong), &tiers), None);
        assert_eq!(model_choice(&TypeModel::Inherit, &tiers), None);
    }
}
