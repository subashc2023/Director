//! The Director's tools: what the model may ask the daemon to do. The model's output is
//! untrusted, so a call is parsed into a typed `Tool` once (`Tool::parse`); a bad call becomes
//! an error result the model can read and correct, never a failed turn.
//!
//! To add a tool: a variant, an entry in `specs`, an arm in `Tool::parse`, and an arm in
//! `DbTool::run` (database tools) or a function the chat calls (tools that only read elsewhere).

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ts_rs::TS;

use crate::chat_completions::ToolSpec;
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

/// The tools the model is offered.
pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "list_projects",
            description: "List all projects, oldest first, as a JSON array of {id, name, created_at}.",
            parameters: json!({ "type": "object", "properties": {}, "additionalProperties": false }),
        },
        ToolSpec {
            name: "create_project",
            description: "Create a project. Returns the new project as JSON.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "name": {
                        "type": "string",
                        "description": "The project's name: 1 to 200 characters."
                    }
                },
                "required": ["name"],
                "additionalProperties": false,
            }),
        },
        ToolSpec {
            name: "get_budget",
            description: "Read OpenRouter spending: the account's credit balance; this API key's \
                spend today, this week, this month and all time, in OpenRouter credits and, \
                separately, what providers charged the business's own keys (BYOK); the key's \
                limit; and the budget that blocks requests first. Amounts are exact US dollars.",
            parameters: json!({ "type": "object", "properties": {}, "additionalProperties": false }),
        },
    ]
}

/// The tools that change state when they run. Every other tool only reads.
const WRITING_TOOLS: [&str; 1] = ["create_project"];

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

/// The tools offered to a session that has turned off `disabled`.
pub fn enabled_specs(disabled: &[String]) -> Vec<ToolSpec> {
    specs()
        .into_iter()
        .filter(|spec| !disabled.iter().any(|name| name == spec.name))
        .collect()
}

/// A session's switch list as stored: every name must be a known tool; the result is sorted and
/// has no duplicates. The error is a message for the client.
pub fn parse_disabled(names: &[String]) -> Result<Vec<String>, String> {
    let known: Vec<&str> = specs().iter().map(|spec| spec.name).collect();
    for name in names {
        if !known.contains(&name.as_str()) {
            let shown: String = name.chars().take(MAX_ECHOED_NAME_CHARS).collect();
            return Err(format!(
                "unknown tool {shown:?}; the tools are {}",
                known.join(", ")
            ));
        }
    }
    let mut names = names.to_vec();
    names.sort();
    names.dedup();
    Ok(names)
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
            _ => {
                let shown: String = name.chars().take(MAX_ECHOED_NAME_CHARS).collect();
                let available: Vec<_> = specs().iter().map(|spec| spec.name).collect();
                Err(format!(
                    "unknown tool {shown:?}; the tools are {}",
                    available.join(", ")
                ))
            }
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
    fn infos_follow_the_specs_and_only_create_project_writes() {
        let infos = infos();
        let names: Vec<&str> = infos.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["list_projects", "create_project", "get_budget"]);
        let writes: Vec<bool> = infos.iter().map(|i| i.writes).collect();
        assert_eq!(writes, [false, true, false]);
        assert!(infos.iter().all(|i| !i.description.is_empty()));
        // The writing list can't name a tool that doesn't exist.
        for name in WRITING_TOOLS {
            assert!(names.contains(&name), "{name}");
        }
    }

    #[test]
    fn disabled_tools_are_left_out_of_the_offer() {
        let offered = |disabled: &[&str]| -> Vec<&'static str> {
            let disabled: Vec<String> = disabled.iter().map(|s| (*s).to_owned()).collect();
            enabled_specs(&disabled).iter().map(|s| s.name).collect()
        };
        assert_eq!(
            offered(&[]),
            ["list_projects", "create_project", "get_budget"]
        );
        assert_eq!(
            offered(&["create_project"]),
            ["list_projects", "get_budget"]
        );
        assert!(offered(&["get_budget", "list_projects", "create_project"]).is_empty());
    }

    #[test]
    fn a_switch_list_is_validated_deduplicated_and_sorted() {
        let names =
            |list: &[&str]| -> Vec<String> { list.iter().map(|s| (*s).to_owned()).collect() };
        assert_eq!(
            parse_disabled(&names(&["get_budget", "create_project", "get_budget"])).unwrap(),
            names(&["create_project", "get_budget"])
        );
        assert_eq!(parse_disabled(&[]).unwrap(), Vec::<String>::new());
        let err = parse_disabled(&names(&["create_project", "frobnicate"])).unwrap_err();
        assert!(
            err.contains("frobnicate") && err.contains("get_budget"),
            "{err}"
        );
        let huge = parse_disabled(&["n".repeat(10_000)]).unwrap_err();
        assert!(huge.len() < 300);
    }

    #[test]
    fn every_spec_is_parseable_by_name() {
        // The model is told these names; `parse` must know each of them.
        for spec in specs() {
            let args = if spec.name == "create_project" {
                r#"{"name":"x"}"#
            } else {
                "{}"
            };
            assert!(Tool::parse(spec.name, args).is_ok(), "{}", spec.name);
        }
    }
}
