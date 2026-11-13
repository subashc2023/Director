//! The Director's tools: what the model may ask the daemon to do. The model's output is
//! untrusted, so a call is parsed into a typed `Tool` once (`Tool::parse`); a bad call becomes
//! an error result the model can read and correct, never a failed turn.
//!
//! To add a tool: a `Tool` variant, an entry in `specs`, an arm in `parse` and one in `run`.

use rusqlite::Connection;
use serde::Deserialize;
use serde_json::json;

use crate::chat_completions::ToolSpec;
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

/// A validated tool call.
#[derive(Debug, PartialEq)]
pub enum Tool {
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
    ]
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
                Ok(Tool::ListProjects)
            }
            "create_project" => {
                let args: CreateProjectArguments =
                    serde_json::from_str(arguments).map_err(invalid)?;
                let name = projects::parse_name(&args.name)?;
                Ok(Tool::CreateProject { name })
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

    /// Runs the tool. Call it inside the transaction that stores the call's result, so a call
    /// either has both its effect and its result or neither.
    pub fn run(&self, tx: &Connection) -> rusqlite::Result<Outcome> {
        match self {
            Tool::ListProjects => {
                let projects = projects::all(tx)?;
                Ok(Outcome::ok(to_json(&projects)))
            }
            Tool::CreateProject { name } => {
                let project = projects::insert(tx, name)?;
                tracing::info!(project_id = project.id, "project created by the Director");
                Ok(Outcome::ok(to_json(&project)))
            }
        }
    }
}

fn to_json(value: &impl serde::Serialize) -> String {
    serde_json::to_string(value).expect("projects serialize to JSON")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_calls() {
        assert_eq!(Tool::parse("list_projects", "{}"), Ok(Tool::ListProjects));
        assert_eq!(Tool::parse("list_projects", ""), Ok(Tool::ListProjects));
        assert_eq!(Tool::parse("list_projects", " \n"), Ok(Tool::ListProjects));
        assert_eq!(
            Tool::parse("create_project", r#"{"name": "  Acme "}"#),
            Ok(Tool::CreateProject {
                name: "Acme".into()
            })
        );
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
        assert!(err.contains("list_projects, create_project"), "{err}");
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
