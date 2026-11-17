//! Claude Code's stream-json protocol as the harness driver speaks it: `claude -p` with JSON lines
//! both ways (plans/subscription-workers.md). Pure: `read` takes one line from the CLI and returns
//! what it means for the turn, with the lines to answer it with; the driver stores and decides.
//!
//! A turn opens with an `initialize` control request and the user's message. Claude Code runs in
//! its `default` permission mode, so it asks before every edit, every command but the read-only
//! ones it runs unasked, and every read of a protected name (the machine's `--settings`), as a
//! `can_use_tool` control request the driver answers (`answer`). `--restricted` refuses its file
//! tools anything outside the folders, without asking.

use std::collections::HashMap;

use serde_json::{Value, json};

use super::{Ask, Asked, Cli, Decision, Event, Opening, Usage, cut, unix_time};
use crate::chat_completions::ToolCall;

pub struct Claude {
    opening: Opening,
    next_request: u64,
    /// The input of each call it asked about, by request id: allowing it answers with it.
    inputs: HashMap<String, Value>,
    /// The message whose blocks are arriving, by id. Its text and thinking since the last stored
    /// reply go with its next call, or alone once it is over.
    message: Option<String>,
    text: String,
    thinking: String,
    /// Whether a turn runs: from its input to its result.
    running: bool,
    /// Whether Director interrupted the turn that runs (Stop, or a call the user must decide on),
    /// which then ends as an error that isn't one.
    interrupted: bool,
    /// Whether its conversation started (`system/init`).
    started: bool,
}

impl Claude {
    pub fn new(opening: Opening) -> Self {
        Self {
            opening,
            next_request: 0,
            inputs: HashMap::new(),
            message: None,
            text: String::new(),
            thinking: String::new(),
            running: false,
            interrupted: false,
            started: false,
        }
    }

    fn request(&mut self, request: Value) -> String {
        self.next_request += 1;
        json!({
            "type": "control_request",
            "request_id": format!("director-{}", self.next_request),
            "request": request,
        })
        .to_string()
    }

    /// A user message: the input that starts a turn.
    fn user(&mut self, text: &str) -> String {
        self.running = true;
        json!({
            "type": "user",
            "message": { "role": "user", "content": text },
            "parent_tool_use_id": null,
            "session_id": "",
        })
        .to_string()
    }

    /// The text and thinking gathered so far, as a reply carrying `calls`; `None` when there is
    /// nothing to store.
    fn reply(&mut self, calls: Vec<ToolCall>) -> Option<Event> {
        if self.text.is_empty() && self.thinking.is_empty() && calls.is_empty() {
            return None;
        }
        Some(Event::Reply {
            text: cut(&std::mem::take(&mut self.text)),
            thinking: cut(&std::mem::take(&mut self.thinking)),
            calls,
        })
    }

    /// An `assistant` line: blocks of one message, which share its id. Each call is stored as it
    /// arrives, before Claude Code asks about it.
    fn said(&mut self, message: &Value) -> Result<Vec<Event>, String> {
        let id = message["id"].as_str().ok_or("a message has no id")?;
        let mut events = Vec::new();
        if self.message.as_deref() != Some(id) {
            events.extend(self.reply(Vec::new()));
            self.message = Some(id.to_owned());
        }
        let blocks = message["content"]
            .as_array()
            .ok_or("a message has no content")?;
        for block in blocks {
            match block["type"].as_str() {
                Some("text") => {
                    let text = block["text"].as_str().ok_or("a text block has no text")?;
                    if !self.text.is_empty() {
                        self.text.push_str("\n\n");
                    }
                    self.text.push_str(text);
                }
                Some("thinking") => {
                    self.thinking
                        .push_str(block["thinking"].as_str().unwrap_or_default());
                }
                Some("tool_use") => {
                    let call = ToolCall {
                        id: block["id"]
                            .as_str()
                            .ok_or("a tool call has no id")?
                            .to_owned(),
                        name: block["name"]
                            .as_str()
                            .ok_or("a tool call has no name")?
                            .to_owned(),
                        arguments: block["input"].to_string(),
                    };
                    events.extend(self.reply(vec![call]));
                }
                _ => {}
            }
        }
        Ok(events)
    }

    /// A `user` line: the results of its calls. Its other blocks (the note that a turn was
    /// interrupted) aren't stored.
    fn results(message: &Value) -> Vec<Event> {
        let Some(blocks) = message["content"].as_array() else {
            return Vec::new();
        };
        blocks
            .iter()
            .filter(|block| block["type"] == "tool_result")
            .filter_map(|block| {
                Some(Event::Result {
                    call_id: block["tool_use_id"].as_str()?.to_owned(),
                    output: cut(&result_text(&block["content"])),
                    is_error: block["is_error"].as_bool().unwrap_or(false),
                })
            })
            .collect()
    }

    /// A `can_use_tool` request: a call Director decides, or one it refuses.
    fn asked(&mut self, request_id: &str, request: &Value) -> Result<Vec<Event>, String> {
        let tool = request["tool_name"]
            .as_str()
            .ok_or("a permission request has no tool")?;
        let input = request["input"].clone();
        let cwd = self.opening.folders.first().map_or("", String::as_str);
        let Some(asked) = asked(tool, &input, cwd) else {
            let why = format!("Director doesn't decide {tool}: refused.");
            return Ok(vec![
                Event::Notice(format!("Claude Code asked to use {tool}. {why}")),
                Event::Write(answer(
                    request_id,
                    json!({ "behavior": "deny", "message": why, "interrupt": false }),
                )),
            ]);
        };
        self.inputs.insert(request_id.to_owned(), input);
        Ok(vec![Event::Ask(Ask {
            answer_to: json!(request_id),
            call_id: request["tool_use_id"]
                .as_str()
                .ok_or("a permission request has no call")?
                .to_owned(),
            asked,
        })])
    }

    /// A `result` line: its turn is over.
    fn ended(&mut self, result: &Value) -> Result<Vec<Event>, String> {
        let mut events: Vec<Event> = self.reply(Vec::new()).into_iter().collect();
        self.message = None;
        self.running = false;
        let interrupted = std::mem::take(&mut self.interrupted);
        let errors: Vec<&str> = result["errors"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        // Resuming a conversation its machine no longer has (Claude Code deletes old ones): it
        // ends before it starts.
        if !self.started
            && self.opening.session.is_some()
            && let Some(gone) = errors
                .iter()
                .find(|error| error.starts_with("No conversation found"))
        {
            return Ok(vec![Event::SessionGone((*gone).to_owned())]);
        }
        let usage = &result["usage"];
        let count = |name: &str| {
            usage[name]
                .as_u64()
                .map(|n| u32::try_from(n).unwrap_or(u32::MAX))
                .ok_or_else(|| format!("its usage has no {name}"))
        };
        let read = count("cache_read_input_tokens")?;
        let usage = Usage {
            prompt: count("input_tokens")?
                .saturating_add(count("cache_creation_input_tokens")?)
                .saturating_add(read),
            completion: count("output_tokens")?,
            cached: read,
        };
        if usage != Usage::default() {
            events.push(Event::Usage(usage));
        }
        let error = match result["is_error"].as_bool() {
            Some(true) if !interrupted => Some(match result["result"].as_str() {
                Some(said) if !said.is_empty() => said.to_owned(),
                _ if !errors.is_empty() => errors.join("; "),
                _ => result["subtype"]
                    .as_str()
                    .unwrap_or("its turn failed")
                    .to_owned(),
            }),
            _ => None,
        };
        events.push(Event::TurnEnded { error });
        Ok(events)
    }
}

/// What a call of Claude Code's asks to do, in Director's terms; `None` for a tool Director
/// doesn't decide. Its commands run in `cwd`, the first folder: its shell goes back there after
/// each one ("Shell cwd was reset to …"). The driver reads stored calls the same way
/// (`harness::asked_of`).
pub fn asked(tool: &str, input: &Value, cwd: &str) -> Option<Asked> {
    let text = |name: &str| input[name].as_str().map(str::to_owned);
    match tool {
        "Bash" | "PowerShell" => Some(Asked::Command {
            command: text("command")?,
            cwd: cwd.to_owned(),
        }),
        "Write" | "Edit" => Some(Asked::Files {
            paths: vec![text("file_path")?],
        }),
        "NotebookEdit" => Some(Asked::Files {
            paths: vec![text("notebook_path")?],
        }),
        "Read" => Some(Asked::Read {
            paths: vec![text("file_path")?],
        }),
        _ => None,
    }
}

/// A new conversation's id for `--session-id`: a random (version 4) uuid.
pub fn new_session() -> Result<String, getrandom::Error> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

/// A control response to Claude Code's request `request_id`.
fn answer(request_id: &str, response: Value) -> String {
    json!({
        "type": "control_response",
        "response": { "subtype": "success", "request_id": request_id, "response": response },
    })
    .to_string()
}

/// A tool result's content as text: a string, or blocks whose text is joined.
fn result_text(content: &Value) -> String {
    match content {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .map(|block| match block["type"].as_str() {
                Some("text") => block["text"].as_str().unwrap_or_default().to_owned(),
                Some(other) => format!("[{other}]"),
                None => block.to_string(),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        other => other.to_string(),
    }
}

impl Cli for Claude {
    fn open(&mut self) -> Vec<String> {
        let input = std::mem::take(&mut self.opening.input);
        vec![
            self.request(json!({ "subtype": "initialize" })),
            self.user(&input),
        ]
    }

    fn read(&mut self, line: &[u8]) -> Result<Vec<Event>, String> {
        let Ok(message) = serde_json::from_slice::<Value>(line) else {
            // Not JSON: something Claude Code printed to its output. Nothing to act on.
            return Ok(Vec::new());
        };
        Ok(match message["type"].as_str() {
            Some("system") => match message["subtype"].as_str() {
                Some("init") => {
                    self.started = true;
                    let session = message["session_id"]
                        .as_str()
                        .ok_or("its conversation has no id")?;
                    vec![Event::Session(session.to_owned())]
                }
                Some("compact_boundary") => {
                    vec![Event::Notice(
                        "Claude Code compacted its context.".to_owned(),
                    )]
                }
                _ => Vec::new(),
            },
            Some("stream_event") => {
                let delta = &message["event"]["delta"];
                let (text, thinking) = match delta["type"].as_str() {
                    Some("text_delta") => (delta["text"].as_str().unwrap_or_default(), ""),
                    Some("thinking_delta") => ("", delta["thinking"].as_str().unwrap_or_default()),
                    _ => ("", ""),
                };
                match (text, thinking) {
                    ("", "") => Vec::new(),
                    _ => vec![Event::Delta {
                        text: text.to_owned(),
                        thinking: thinking.to_owned(),
                    }],
                }
            }
            Some("assistant") => self.said(&message["message"])?,
            Some("user") => Self::results(&message["message"]),
            Some("control_request") => {
                let request_id = message["request_id"]
                    .as_str()
                    .ok_or("a control request has no id")?;
                let request = &message["request"];
                match request["subtype"].as_str() {
                    Some("can_use_tool") => self.asked(request_id, request)?,
                    other => {
                        let refused = json!({
                            "type": "control_response",
                            "response": {
                                "subtype": "error",
                                "request_id": request_id,
                                "error": "Director doesn't answer this request",
                            },
                        });
                        vec![
                            Event::Notice(format!(
                                "Claude Code asked something Director can't answer ({}): refused.",
                                other.unwrap_or("unnamed")
                            )),
                            Event::Write(refused.to_string()),
                        ]
                    }
                }
            }
            Some("control_response") => {
                let response = &message["response"];
                match response["subtype"].as_str() {
                    Some("error") => vec![Event::Notice(format!(
                        "Claude Code refused a request: {}",
                        response["error"].as_str().unwrap_or("no reason given")
                    ))],
                    _ => Vec::new(),
                }
            }
            Some("rate_limit_event") => {
                let limit = &message["rate_limit_info"];
                match limit["status"].as_str() {
                    Some("rejected") => vec![Event::Notice(match limit["resetsAt"].as_i64() {
                        Some(at) => format!(
                            "Claude Code's usage limit is reached; it resets at {}.",
                            unix_time(at)
                        ),
                        None => "Claude Code's usage limit is reached.".to_owned(),
                    })],
                    _ => Vec::new(),
                }
            }
            Some("result") => self.ended(&message)?,
            _ => Vec::new(),
        })
    }

    fn answer(&mut self, ask: &Ask, decision: &Decision) -> Vec<String> {
        let request_id = ask.answer_to.as_str().unwrap_or_default();
        let input = self.inputs.remove(request_id).unwrap_or(Value::Null);
        let response = match decision {
            Decision::Allow => json!({ "behavior": "allow", "updatedInput": input }),
            Decision::Deny { why, interrupt } => {
                self.interrupted |= interrupt;
                json!({ "behavior": "deny", "message": why, "interrupt": interrupt })
            }
        };
        vec![answer(request_id, response)]
    }

    fn next_input(&mut self, text: &str) -> Vec<String> {
        vec![self.user(text)]
    }

    fn interrupt(&mut self) -> Vec<String> {
        if !self.running {
            return Vec::new();
        }
        self.interrupted = true;
        vec![self.request(json!({ "subtype": "interrupt" }))]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opening(session: Option<&str>) -> Opening {
        Opening {
            folders: vec![r"C:\work".to_owned()],
            model: "haiku".to_owned(),
            effort: Some("low".to_owned()),
            instructions: "You are a worker the Director hired.".to_owned(),
            session: session.map(str::to_owned),
            input: "Do exactly these steps.".to_owned(),
        }
    }

    /// Everything a recorded run's lines mean, in order, with each ask answered by `decide` as
    /// the driver would, and the lines answering it.
    fn replay(
        claude: &mut Claude,
        fixture: &str,
        decide: impl Fn(&Asked) -> Decision,
    ) -> (Vec<Event>, Vec<Value>) {
        let (mut events, mut answers) = (Vec::new(), Vec::new());
        for line in fixture.lines() {
            for event in claude.read(line.as_bytes()).unwrap() {
                if let Event::Ask(ask) = &event {
                    for answer in claude.answer(ask, &decide(&ask.asked)) {
                        answers.push(serde_json::from_str(&answer).unwrap());
                    }
                }
                events.push(event);
            }
        }
        (events, answers)
    }

    /// The events a test reads, one line each.
    fn summary(events: &[Event]) -> Vec<String> {
        events
            .iter()
            .filter_map(|event| match event {
                Event::Session(id) => Some(format!("session {id}")),
                Event::Reply { text, calls, .. } => Some(format!(
                    "reply {:?} {:?}",
                    text.chars().take(26).collect::<String>(),
                    calls
                        .iter()
                        .map(|call| call.name.as_str())
                        .collect::<Vec<_>>()
                )),
                Event::Result {
                    output, is_error, ..
                } => Some(format!(
                    "result {:?} {is_error}",
                    output.chars().take(26).collect::<String>()
                )),
                Event::Ask(ask) => Some(format!("ask {:?}", ask.asked)),
                Event::Usage(usage) => Some(format!("usage {usage:?}")),
                Event::TurnEnded { error } => Some(format!("end {error:?}")),
                _ => None,
            })
            .collect()
    }

    fn deny_and_interrupt(asked: &Asked) -> Decision {
        match asked {
            Asked::Command { .. } => Decision::Deny {
                why: "Waiting for the user's approval.".to_owned(),
                interrupt: true,
            },
            _ => Decision::Allow,
        }
    }

    #[test]
    fn a_turn_opens_with_the_handshake_and_its_message() {
        let mut claude = Claude::new(opening(None));
        let opened: Vec<Value> = claude
            .open()
            .iter()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(opened[0]["type"], "control_request");
        assert_eq!(opened[0]["request"]["subtype"], "initialize");
        assert_eq!(
            opened[1],
            json!({"type": "user", "message": {"role": "user", "content": "Do exactly these steps."},
                   "parent_tool_use_id": null, "session_id": ""})
        );
        let next: Value = serde_json::from_str(&claude.next_input("And this.")[0]).unwrap();
        assert_eq!(next["message"]["content"], "And this.");
    }

    /// The recorded resumed turn that asked: its write was allowed and ran; its command waited
    /// for the user, so Director denied it with an interrupt, and the turn's error is that one.
    #[test]
    fn a_recorded_turn_that_asked_stores_its_calls_and_ends_as_interrupted() {
        let fixture = include_str!("fixtures/claude-asks.jsonl");
        let mut claude = Claude::new(opening(Some("b323aa05-e4d5-4404-b1a9-0c69f5e7eca2")));
        claude.open();
        let (events, answers) = replay(&mut claude, fixture, deny_and_interrupt);
        assert_eq!(
            summary(&events),
            [
                "session b323aa05-e4d5-4404-b1a9-0c69f5e7eca2",
                r#"reply "" ["Write"]"#,
                r#"ask Files { paths: ["C:\\work\\second.txt"] }"#,
                r#"result "File created successfully " false"#,
                r#"reply "" ["Bash"]"#,
                r#"ask Command { command: "rm -r sub", cwd: "C:\\work" }"#,
                r#"result "The user doesn't want to p" true"#,
                "usage Usage { prompt: 33579, completion: 405, cached: 32804 }",
                "end None",
            ]
        );
        // The ask names the call its reply carried, and is answered under its request id.
        let calls: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                Event::Reply { calls, .. } => Some(calls[0].id.as_str()),
                _ => None,
            })
            .collect();
        let asked: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                Event::Ask(ask) => Some(ask.call_id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(asked, calls);
        assert_eq!(
            answers[0]["response"]["response"],
            json!({"behavior": "allow",
                   "updatedInput": {"file_path": "C:\\work\\second.txt", "content": "two"}})
        );
        assert_eq!(
            answers[1]["response"]["response"],
            json!({"behavior": "deny", "message": "Waiting for the user's approval.",
                   "interrupt": true})
        );
        assert_eq!(
            answers[1]["response"]["request_id"],
            "5ca0997a-c64f-4c0c-999f-203439025d89"
        );

        // Ended so without Director interrupting it, the turn failed, and says how.
        let mut claude = Claude::new(opening(Some("b323aa05-e4d5-4404-b1a9-0c69f5e7eca2")));
        let (events, _) = replay(&mut claude, fixture, |_| Decision::Allow);
        assert!(
            matches!(events.last(), Some(Event::TurnEnded { error: Some(error) })
                if error.contains("ede_diagnostic")),
            "{events:?}"
        );
    }

    /// The recorded turn that made the call the user allowed, then another, and reported.
    #[test]
    fn a_recorded_turn_that_ran_ends_with_its_report_and_usage() {
        let mut claude = Claude::new(opening(Some("b323aa05-e4d5-4404-b1a9-0c69f5e7eca2")));
        claude.open();
        let fixture = include_str!("fixtures/claude-allowed.jsonl");
        let (events, _) = replay(&mut claude, fixture, |_| Decision::Allow);
        assert_eq!(
            summary(&events),
            [
                "session b323aa05-e4d5-4404-b1a9-0c69f5e7eca2",
                r#"reply "" ["Bash"]"#,
                r#"ask Command { command: "rm -r sub", cwd: "C:\\work" }"#,
                r#"result "Shell cwd was reset to C:\\" false"#,
                r#"reply "" ["PowerShell"]"#,
                r#"ask Command { command: "Get-Content C:\\Windows\\win.ini", cwd: "C:\\work" }"#,
                r#"result "; for 16-bit app support\r\n" false"#,
                r#"reply "Results of the three steps" []"#,
                "usage Usage { prompt: 52707, completion: 494, cached: 51949 }",
                "end None",
            ]
        );
        // The report streamed as it was written.
        let streamed: String = events
            .iter()
            .filter_map(|event| match event {
                Event::Delta { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(
            streamed.starts_with("Results of the three steps:"),
            "{streamed}"
        );
        // Claude Code's own name and input stay on the stored call.
        let Some(Event::Reply { calls, .. }) = events.get(1) else {
            panic!("{events:?}")
        };
        let arguments: Value = serde_json::from_str(&calls[0].arguments).unwrap();
        assert_eq!(arguments["command"], "rm -r sub");
        assert_eq!(
            super::super::asked_of(&calls[0], r"C:\work"),
            Some(Asked::Command {
                command: "rm -r sub".to_owned(),
                cwd: r"C:\work".to_owned()
            })
        );
    }

    /// What `claude --resume` writes for a conversation its machine no longer has (2.1.316).
    const GONE: &[u8] = br#"{"type":"result","subtype":"error_during_execution","is_error":true,"num_turns":0,"session_id":"6c5d0cfc-a73c-4127-9613-21490f891024","usage":{"input_tokens":0,"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"output_tokens":0},"errors":["No conversation found with session ID: 6c5d0cfc-a73c-4127-9613-21490f891024"]}"#;

    #[test]
    fn a_conversation_that_is_gone_ends_before_it_starts() {
        let mut claude = Claude::new(opening(Some("6c5d0cfc-a73c-4127-9613-21490f891024")));
        claude.open();
        let events = claude.read(GONE).unwrap();
        assert!(
            matches!(&events[..], [Event::SessionGone(why)]
                if why == "No conversation found with session ID: 6c5d0cfc-a73c-4127-9613-21490f891024"),
            "{events:?}"
        );
        // Not resuming, it is a failed turn like any.
        let mut claude = Claude::new(opening(None));
        claude.open();
        let events = claude.read(GONE).unwrap();
        assert!(matches!(
            &events[..],
            [Event::TurnEnded { error: Some(error) }] if error.starts_with("No conversation found")
        ));
    }

    #[test]
    fn decisions_interrupts_and_refusals_answer_in_claude_codes_terms() {
        let mut claude = Claude::new(opening(None));
        // Nothing runs yet: nothing to interrupt.
        assert!(claude.interrupt().is_empty());
        claude.open();
        let interrupt: Value = serde_json::from_str(&claude.interrupt()[0]).unwrap();
        assert_eq!(interrupt["request"]["subtype"], "interrupt");

        let ask = |claude: &mut Claude, tool: &str, input: Value| {
            let line = json!({"type": "control_request", "request_id": "req-1",
                "request": {"subtype": "can_use_tool", "tool_name": tool, "input": input,
                            "tool_use_id": "toolu_1"}});
            claude.read(line.to_string().as_bytes()).unwrap()
        };
        let events = ask(&mut claude, "Read", json!({"file_path": r"C:\work\.env"}));
        let [Event::Ask(read)] = &events[..] else {
            panic!("{events:?}")
        };
        assert_eq!(
            read.asked,
            Asked::Read {
                paths: vec![r"C:\work\.env".to_owned()]
            }
        );
        let denied: Value = serde_json::from_str(
            &claude.answer(
                read,
                &Decision::Deny {
                    why: "no".to_owned(),
                    interrupt: false,
                },
            )[0],
        )
        .unwrap();
        assert_eq!(
            denied["response"],
            json!({"subtype": "success", "request_id": "req-1",
                   "response": {"behavior": "deny", "message": "no", "interrupt": false}})
        );
        let events = ask(
            &mut claude,
            "NotebookEdit",
            json!({"notebook_path": "a.ipynb"}),
        );
        assert!(
            matches!(&events[..], [Event::Ask(Ask { asked: Asked::Files { paths }, .. })]
                if paths == &["a.ipynb"])
        );
        // A tool Director doesn't decide is refused, and said.
        let events = ask(&mut claude, "Glob", json!({"pattern": "**"}));
        assert!(matches!(&events[0], Event::Notice(notice) if notice.contains("Glob")));
        let Event::Write(refused) = &events[1] else {
            panic!("{events:?}")
        };
        let refused: Value = serde_json::from_str(refused).unwrap();
        assert_eq!(refused["response"]["response"]["behavior"], "deny");
        // As is a request Director has no answer for.
        let events = claude
            .read(br#"{"type":"control_request","request_id":"r2","request":{"subtype":"hook_callback"}}"#)
            .unwrap();
        let Event::Write(refused) = &events[1] else {
            panic!("{events:?}")
        };
        let refused: Value = serde_json::from_str(refused).unwrap();
        assert_eq!(refused["response"]["subtype"], "error");
        assert_eq!(refused["response"]["request_id"], "r2");
        // A usage limit says when it resets.
        let events = claude
            .read(br#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":1797542473}}"#)
            .unwrap();
        assert!(
            matches!(&events[0], Event::Notice(notice)
                if notice == "Claude Code's usage limit is reached; it resets at 2026-12-17 21:21 UTC."),
            "{events:?}"
        );
        // A known kind in a shape it doesn't know ends what reads it, loudly.
        let err = claude
            .read(br#"{"type":"assistant","message":{"content":[]}}"#)
            .unwrap_err();
        assert!(err.contains("no id"), "{err}");
    }

    #[test]
    fn a_new_conversation_gets_a_random_version_4_uuid() {
        let (one, two) = (new_session().unwrap(), new_session().unwrap());
        assert_ne!(one, two);
        let groups: Vec<&str> = one.split('-').collect();
        assert_eq!(
            groups.iter().map(|group| group.len()).collect::<Vec<_>>(),
            [8, 4, 4, 4, 12]
        );
        assert!(groups[2].starts_with('4'), "{one}");
        assert!("89ab".contains(&groups[3][..1]), "{one}");
    }
}
