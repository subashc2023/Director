//! `llm_map` (`plans/robust-tools.md`, §4): one model call per item, all with the same prompt, so
//! a chat can run many small jobs on a cheap model, and with files in and out, without the items
//! or the results passing through its own context. This module holds the call's shape, its
//! limits and the formats of items and results; the turn runs the calls (`chat::fanout`).

use serde::Deserialize;
use serde_json::{Value, json};

use crate::tiers::Tier;
use crate::tools::ModelChoice;

/// Most items given inline.
pub const MAX_INLINE_ITEMS: usize = 100;
/// Most items in an input file.
pub const MAX_FILE_ITEMS: usize = 1_000;
/// Longest prompt, in characters.
pub const MAX_PROMPT_CHARS: usize = 20_000;
/// Each result's token limit, by default and at most.
pub const DEFAULT_OUTPUT_TOKENS: u32 = 1_000;
pub const MAX_OUTPUT_TOKENS: u32 = 8_000;
/// Most output tokens one map may ask for in all (items times the limit): about 8 MB of text,
/// which an output file carries to its machine with room to spare.
pub const MAX_TOTAL_OUTPUT_TOKENS: u64 = 2_000_000;
/// Calls in flight at once.
pub const IN_FLIGHT: usize = 8;
/// Most characters of results returned inline; `output` takes them all.
pub const INLINE_RESULT_CHARS: usize = 30_000;

/// An `llm_map` call, checked.
#[derive(Debug, PartialEq)]
pub struct MapCall {
    /// The system prompt of every call.
    pub prompt: String,
    pub items: Items,
    /// A JSON Lines file in the chat's folders to write the results to; `None`: inline.
    pub output: Option<String>,
    pub model: Pick,
    /// Each result must parse as JSON, and is kept as JSON.
    pub json: bool,
    pub max_output_tokens: u32,
}

/// Where a map's items come from.
#[derive(Debug, PartialEq)]
pub enum Items {
    Inline(Vec<String>),
    /// A JSON Lines file in the chat's folders (`parse_lines`), read whole on its machine.
    File(String),
}

/// The model a map's calls go to.
#[derive(Debug, PartialEq)]
pub enum Pick {
    /// The account's fast tier, or the chat's own model when that tier isn't set.
    Default,
    /// One of the account's tiers, or the chat's own model when it isn't set.
    Tier(Tier),
    Model(ModelChoice),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MapArguments {
    prompt: String,
    items: Option<Vec<String>>,
    input: Option<String>,
    output: Option<String>,
    tier: Option<Tier>,
    model: Option<ModelChoice>,
    json: Option<bool>,
    max_output_tokens: Option<u32>,
}

impl MapArguments {
    /// The call these make; the error is a message for the model.
    pub fn check(self) -> Result<MapCall, String> {
        if self.prompt.trim().is_empty() || self.prompt.chars().count() > MAX_PROMPT_CHARS {
            return Err(format!("prompt must be 1 to {MAX_PROMPT_CHARS} characters"));
        }
        let items = match (self.items, self.input) {
            (Some(items), None) => {
                if items.is_empty() || items.len() > MAX_INLINE_ITEMS {
                    return Err(format!(
                        "items must hold 1 to {MAX_INLINE_ITEMS}; for more, write them to a \
                         JSON Lines file and give it as input"
                    ));
                }
                Items::Inline(items)
            }
            (None, Some(input)) if !input.trim().is_empty() => Items::File(input),
            _ => return Err("give items or input, not both".into()),
        };
        let model = match (self.model, self.tier) {
            (Some(_), Some(_)) => return Err("give model or tier, not both".into()),
            (Some(model), None) => Pick::Model(model),
            (None, Some(tier)) => Pick::Tier(tier),
            (None, None) => Pick::Default,
        };
        let max_output_tokens = self.max_output_tokens.unwrap_or(DEFAULT_OUTPUT_TOKENS);
        if !(1..=MAX_OUTPUT_TOKENS).contains(&max_output_tokens) {
            return Err(format!(
                "max_output_tokens must be 1 to {MAX_OUTPUT_TOKENS}"
            ));
        }
        Ok(MapCall {
            prompt: self.prompt,
            items,
            output: self.output.filter(|output| !output.trim().is_empty()),
            model,
            json: self.json.unwrap_or(false),
            max_output_tokens,
        })
    }
}

/// The items in a JSON Lines file's `text`: a line holding a JSON string is that string, any
/// other JSON value is its compact text, and a blank line is skipped. `Err` names the first line
/// that isn't JSON, or says there are too many.
pub fn parse_lines(text: &str) -> Result<Vec<String>, String> {
    let mut items = Vec::new();
    for (number, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let value: Value = serde_json::from_str(line)
            .map_err(|err| format!("line {} isn't JSON: {err}", number + 1))?;
        items.push(match value {
            Value::String(text) => text,
            other => other.to_string(),
        });
        if items.len() > MAX_FILE_ITEMS {
            return Err(format!("the input has more than {MAX_FILE_ITEMS} items"));
        }
    }
    if items.is_empty() {
        return Err("the input has no items".into());
    }
    Ok(items)
}

/// What one item came to.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// The reply's text, or with `json`, its value.
    Done(Value),
    /// Why it has no result, for the model.
    Failed(String),
}

/// A reply's `text` as `json` asks: as written, or parsed as JSON, without a Markdown code fence
/// around it, which models often add.
pub fn outcome(text: Option<&str>, json: bool) -> Outcome {
    let Some(text) = text else {
        return Outcome::Failed("the model wrote nothing".into());
    };
    if !json {
        return Outcome::Done(Value::String(text.to_owned()));
    }
    let trimmed = text.trim();
    let unfenced = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .and_then(|rest| rest.strip_suffix("```"))
        .unwrap_or(trimmed);
    match serde_json::from_str(unfenced.trim()) {
        Ok(value) => Outcome::Done(value),
        Err(err) => Outcome::Failed(format!("not JSON ({err}): {}", cut(trimmed, 200))),
    }
}

/// Item `i`'s line in an output file: `{"i":0,"ok":true,"result":…}` or
/// `{"i":0,"ok":false,"error":"…"}`.
pub fn line(i: usize, outcome: &Outcome) -> String {
    match outcome {
        Outcome::Done(result) => json!({ "i": i, "ok": true, "result": result }),
        Outcome::Failed(error) => json!({ "i": i, "ok": false, "error": error }),
    }
    .to_string()
}

/// The results as `llm_map` returns them inline: a summary, then each item's line, cut at
/// `INLINE_RESULT_CHARS` with a note to use `output`.
pub fn inline_result(summary: &str, outcomes: &[Outcome]) -> String {
    let mut result = summary.to_owned();
    for (i, outcome) in outcomes.iter().enumerate() {
        let next = line(i, outcome);
        if result.chars().count() + next.chars().count() > INLINE_RESULT_CHARS {
            result.push_str(&format!(
                "\n[{} more results left out: give output to write them all to a file.]",
                outcomes.len() - i
            ));
            break;
        }
        result.push('\n');
        result.push_str(&next);
    }
    result
}

/// `text` cut at `max` characters, with an ellipsis when it was longer.
fn cut(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(arguments: Value) -> Result<MapCall, String> {
        serde_json::from_value::<MapArguments>(arguments)
            .map_err(|err| err.to_string())?
            .check()
    }

    #[test]
    fn a_map_takes_items_or_an_input_file_and_one_way_to_pick_its_model() {
        let call = check(json!({ "prompt": "Classify.", "items": ["a", "b"] })).unwrap();
        assert_eq!(call.items, Items::Inline(vec!["a".into(), "b".into()]));
        assert_eq!(
            (call.model, call.json, call.max_output_tokens, call.output),
            (Pick::Default, false, 1_000, None)
        );
        let call = check(
            json!({ "prompt": "p", "input": "in.jsonl", "output": "out.jsonl",
                                 "tier": "strong", "json": true, "max_output_tokens": 50 }),
        )
        .unwrap();
        assert_eq!(call.items, Items::File("in.jsonl".into()));
        assert_eq!(call.model, Pick::Tier(Tier::Strong));
        assert_eq!(call.output.as_deref(), Some("out.jsonl"));
        for (bad, said) in [
            (json!({ "prompt": "p" }), "give items or input"),
            (
                json!({ "prompt": "p", "items": ["a"], "input": "f" }),
                "give items or input",
            ),
            (json!({ "prompt": " ", "items": ["a"] }), "prompt must be"),
            (
                json!({ "prompt": "p", "items": [] }),
                "items must hold 1 to 100",
            ),
            (
                json!({ "prompt": "p", "items": ["a"], "max_output_tokens": 8_001 }),
                "max_output_tokens must be 1 to 8000",
            ),
            (
                json!({ "prompt": "p", "items": ["a"], "tier": "fast",
                        "model": { "provider": "openrouter", "model": "a/b" } }),
                "give model or tier",
            ),
        ] {
            let err = check(bad).unwrap_err();
            assert!(err.contains(said), "{err}");
        }
    }

    #[test]
    fn an_input_line_is_its_string_or_its_compact_json_and_a_bad_line_is_named() {
        assert_eq!(
            parse_lines("\"one\"\n\n{\"a\": 1}\n[1, 2]\n").unwrap(),
            ["one", "{\"a\":1}", "[1,2]"]
        );
        assert!(
            parse_lines("\"ok\"\nnot json\n")
                .unwrap_err()
                .starts_with("line 2 isn't JSON")
        );
        assert_eq!(parse_lines("\n \n").unwrap_err(), "the input has no items");
        let many = "\"x\"\n".repeat(MAX_FILE_ITEMS + 1);
        assert_eq!(
            parse_lines(&many).unwrap_err(),
            "the input has more than 1000 items"
        );
    }

    #[test]
    fn with_json_a_result_must_parse_a_fence_around_it_allowed() {
        assert_eq!(outcome(Some("plain"), false), Outcome::Done(json!("plain")));
        assert_eq!(
            outcome(Some("```json\n{\"k\": 1}\n```"), true),
            Outcome::Done(json!({ "k": 1 }))
        );
        assert_eq!(outcome(Some(" [1] "), true), Outcome::Done(json!([1])));
        assert!(
            matches!(outcome(Some("nope"), true), Outcome::Failed(why) if why.starts_with("not JSON"))
        );
        assert_eq!(
            outcome(None, false),
            Outcome::Failed("the model wrote nothing".into())
        );
        assert_eq!(
            line(3, &Outcome::Done(json!({ "k": 1 }))),
            r#"{"i":3,"ok":true,"result":{"k":1}}"#
        );
        assert_eq!(
            line(0, &Outcome::Failed("x".into())),
            r#"{"error":"x","i":0,"ok":false}"#
        );
    }

    #[test]
    fn inline_results_stop_at_30000_characters_and_say_how_to_get_the_rest() {
        let outcomes = vec![Outcome::Done(json!("y".repeat(20_000))); 3];
        let result = inline_result("3 done.", &outcomes);
        assert!(result.starts_with("3 done.\n{\"i\":0,"));
        assert!(
            result
                .ends_with("\n[2 more results left out: give output to write them all to a file.]")
        );
    }
}
