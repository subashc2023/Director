//! Codex's `app-server` protocol as the harness driver speaks it: JSON-RPC lines both ways
//! (plans/subscription-workers.md). Pure: `read` takes one line from the CLI and returns what it
//! means for the turn, with the lines to answer it with; the driver stores and decides.
//!
//! A turn opens with `initialize`, `initialized`, `thread/start` (or `thread/resume` with the
//! chat's thread), then `turn/start`. Codex asks before every command and file change
//! (`approvalPolicy: "untrusted"`), as a request the driver answers (`answer`).

use std::collections::HashMap;

use serde_json::{Value, json};

use super::{Ask, Asked, Cli, Decision, Event, Opening, Usage, cut};
use crate::chat_completions::ToolCall;

pub struct Codex {
    opening: Opening,
    next_id: u64,
    /// What each request sent is, by id, until it's answered.
    requests: HashMap<u64, Request>,
    thread: Option<String>,
    turn: Option<String>,
    /// File changes started and not completed, by item id: their paths, for an approval.
    changes: HashMap<String, Vec<String>>,
    /// Text and reasoning since the last stored reply: they go with the next call, or alone at
    /// the turn's end.
    text: String,
    thinking: String,
    /// The process's token counts so far, and what was reported of them already: `total` counts
    /// from the process's start, and a process may run more than one turn.
    total: Usage,
    reported: Usage,
}

enum Request {
    Initialize,
    /// `thread/start`, or `thread/resume` when resuming.
    Thread {
        resuming: bool,
    },
    Turn,
    Interrupt,
}

impl Codex {
    pub fn new(opening: Opening) -> Self {
        Self {
            opening,
            next_id: 0,
            requests: HashMap::new(),
            thread: None,
            turn: None,
            changes: HashMap::new(),
            text: String::new(),
            thinking: String::new(),
            total: Usage::default(),
            reported: Usage::default(),
        }
    }

    fn request(&mut self, method: &str, params: Value, what: Request) -> String {
        self.next_id += 1;
        self.requests.insert(self.next_id, what);
        json!({ "id": self.next_id, "method": method, "params": params }).to_string()
    }

    fn thread_params(&self) -> Value {
        json!({
            "cwd": self.opening.folders.first(),
            "sandbox": "workspace-write",
            "approvalPolicy": "untrusted",
            "approvalsReviewer": "user",
            "model": self.opening.model,
            "developerInstructions": self.opening.instructions,
        })
    }

    fn start_thread(&mut self) -> String {
        let params = self.thread_params();
        self.request("thread/start", params, Request::Thread { resuming: false })
    }

    fn start_turn(&mut self, text: &str) -> String {
        let params = json!({
            "threadId": self.thread,
            "input": [{ "type": "text", "text": text }],
            "effort": self.opening.effort,
            "sandboxPolicy": {
                "type": "workspaceWrite",
                "writableRoots": self.opening.folders,
                "networkAccess": false,
            },
        });
        self.request("turn/start", params, Request::Turn)
    }

    /// The text and reasoning gathered so far, as a reply carrying `calls`; `None` when there
    /// is nothing to store.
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

    /// What an answer to one of the driver's requests means.
    fn answered(&mut self, id: u64, message: &Value) -> Result<Vec<Event>, String> {
        let Some(what) = self.requests.remove(&id) else {
            return Ok(Vec::new());
        };
        let error = message.get("error").map(|error| {
            error["message"]
                .as_str()
                .map_or_else(|| error.to_string(), str::to_owned)
        });
        let result = &message["result"];
        Ok(match (what, error) {
            (Request::Initialize, None) => {
                let mut events = vec![Event::Write(json!({ "method": "initialized" }).to_string())];
                let thread = match self.opening.session.clone() {
                    Some(thread) => {
                        let mut params = self.thread_params();
                        params["threadId"] = json!(thread);
                        self.request("thread/resume", params, Request::Thread { resuming: true })
                    }
                    None => self.start_thread(),
                };
                events.push(Event::Write(thread));
                events
            }
            (Request::Thread { .. }, None) => {
                let thread = result["thread"]["id"]
                    .as_str()
                    .ok_or("its thread has no id")?
                    .to_owned();
                self.thread = Some(thread.clone());
                let input = std::mem::take(&mut self.opening.input);
                vec![
                    Event::Session(thread),
                    Event::Write(self.start_turn(&input)),
                ]
            }
            // The chat's thread is gone from the machine (its history was cleared): a new one.
            (Request::Thread { resuming: true }, Some(why)) => vec![
                Event::Notice(format!(
                    "Codex couldn't resume this chat's conversation ({why}), so it starts a new \
                     one: it doesn't remember what came before."
                )),
                Event::Write(self.start_thread()),
            ],
            (Request::Turn, None) => {
                self.turn = result["turn"]["id"].as_str().map(str::to_owned);
                Vec::new()
            }
            (Request::Interrupt, _) => Vec::new(),
            (_, Some(why)) => vec![Event::TurnEnded {
                error: Some(format!("Codex refused: {why}")),
            }],
        })
    }

    /// What a request from Codex means: an approval to decide, or one Director doesn't answer.
    fn asked(&mut self, id: &Value, method: &str, params: &Value) -> Result<Vec<Event>, String> {
        let call_id = params["itemId"].as_str().unwrap_or_default().to_owned();
        let asked = match method {
            "item/commandExecution/requestApproval" => Asked::Command {
                command: inner_command(
                    params["command"]
                        .as_str()
                        .ok_or("a command approval has no command")?,
                ),
                cwd: params["cwd"].as_str().unwrap_or_default().to_owned(),
            },
            "item/fileChange/requestApproval" => Asked::Files {
                paths: self.changes.get(&call_id).cloned().unwrap_or_default(),
            },
            // Questions Director has no answer for (permissions, MCP elicitations, input): an
            // error, which Codex takes as a no.
            _ => {
                let refused = json!({
                    "id": id,
                    "error": { "code": -32601, "message": "Director doesn't answer this request" },
                });
                return Ok(vec![
                    Event::Notice(format!(
                        "Codex asked something Director can't answer ({method}): refused."
                    )),
                    Event::Write(refused.to_string()),
                ]);
            }
        };
        Ok(vec![Event::Ask(Ask {
            answer_to: id.clone(),
            call_id,
            asked,
        })])
    }

    /// What a notification from Codex means.
    fn notified(&mut self, method: &str, params: &Value) -> Result<Vec<Event>, String> {
        let item = &params["item"];
        let mut events = Vec::new();
        match method {
            "item/agentMessage/delta" => events.push(Event::Delta {
                text: params["delta"].as_str().unwrap_or_default().to_owned(),
                thinking: String::new(),
            }),
            "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
                events.push(Event::Delta {
                    text: String::new(),
                    thinking: params["delta"].as_str().unwrap_or_default().to_owned(),
                });
            }
            "item/started" => {
                let id = item["id"].as_str().ok_or("an item has no id")?.to_owned();
                let call = match item["type"].as_str() {
                    Some("commandExecution") => Some(ToolCall {
                        id,
                        name: "shell".to_owned(),
                        arguments: json!({ "command": item["command"], "cwd": item["cwd"] })
                            .to_string(),
                    }),
                    Some("fileChange") => {
                        let changes = item["changes"]
                            .as_array()
                            .ok_or("a file change has no changes")?;
                        let paths = changes
                            .iter()
                            .filter_map(|change| Some(change["path"].as_str()?.to_owned()))
                            .collect();
                        self.changes.insert(id.clone(), paths);
                        let changes: Vec<Value> = changes
                            .iter()
                            .map(|change| json!({ "path": change["path"], "kind": change["kind"]["type"] }))
                            .collect();
                        Some(ToolCall {
                            id,
                            name: "apply_patch".to_owned(),
                            arguments: json!({ "changes": changes }).to_string(),
                        })
                    }
                    Some("mcpToolCall") => Some(ToolCall {
                        id,
                        name: format!(
                            "mcp__{}__{}",
                            item["server"].as_str().unwrap_or("server"),
                            item["tool"].as_str().unwrap_or("tool")
                        ),
                        arguments: item["arguments"].to_string(),
                    }),
                    _ => None,
                };
                if let Some(call) = call {
                    events.extend(self.reply(vec![call]));
                }
            }
            "item/completed" => {
                let id = item["id"].as_str().ok_or("an item has no id")?.to_owned();
                let status = item["status"].as_str().unwrap_or_default();
                match item["type"].as_str() {
                    Some("agentMessage") => {
                        if !self.text.is_empty() {
                            self.text.push_str("\n\n");
                        }
                        self.text
                            .push_str(item["text"].as_str().ok_or("a message has no text")?);
                    }
                    Some("reasoning") => {
                        for part in item["summary"].as_array().into_iter().flatten() {
                            if let Some(part) = part.as_str() {
                                self.thinking.push_str(part);
                            }
                        }
                    }
                    Some("commandExecution") => {
                        let output = item["aggregatedOutput"].as_str().unwrap_or_default();
                        // Never "not run…": the driver takes that for Director's own results,
                        // which the CLI hasn't seen (`chat::harness_turn::unseen`).
                        let (output, is_error) = match (status, item["exitCode"].as_i64()) {
                            ("completed", Some(0)) => (output.to_owned(), false),
                            ("declined", _) => ("declined".to_owned(), true),
                            (_, Some(code)) => (format!("exited with code {code}\n{output}"), true),
                            (status, None) => (format!("{status}\n{output}"), true),
                        };
                        events.push(Event::Result {
                            call_id: id,
                            output: cut(&output),
                            is_error,
                        });
                    }
                    Some("fileChange") => {
                        self.changes.remove(&id);
                        let is_error = status != "completed";
                        let output = match status {
                            "completed" => "applied".to_owned(),
                            "declined" => "declined".to_owned(),
                            other => format!("not applied: {other}"),
                        };
                        events.push(Event::Result {
                            call_id: id,
                            output,
                            is_error,
                        });
                    }
                    Some("mcpToolCall") => {
                        let (output, is_error) = match item.get("error").filter(|e| !e.is_null()) {
                            Some(error) => (error.to_string(), true),
                            None => (item["result"].to_string(), status != "completed"),
                        };
                        events.push(Event::Result {
                            call_id: id,
                            output: cut(&output),
                            is_error,
                        });
                    }
                    Some("contextCompaction") => {
                        events.push(Event::Notice("Codex compacted its context.".to_owned()));
                    }
                    _ => {}
                }
            }
            "thread/tokenUsage/updated" => {
                let total = &params["tokenUsage"]["total"];
                let count = |name: &str| {
                    total[name]
                        .as_u64()
                        .map(|n| u32::try_from(n).unwrap_or(u32::MAX))
                        .ok_or_else(|| format!("its token usage has no {name}"))
                };
                self.total = Usage {
                    prompt: count("inputTokens")?,
                    completion: count("outputTokens")?,
                    cached: count("cachedInputTokens")?,
                };
            }
            "account/rateLimits/updated" => {
                let limits = &params["rateLimits"];
                if limits["rateLimitReachedType"].is_string() {
                    let resets = limits["primary"]["resetsAt"].as_i64();
                    events.push(Event::Notice(match resets {
                        Some(at) => format!(
                            "Codex's usage limit is reached; it resets at {}.",
                            unix_time(at)
                        ),
                        None => "Codex's usage limit is reached.".to_owned(),
                    }));
                }
            }
            "turn/completed" => {
                let turn = &params["turn"];
                events.extend(self.reply(Vec::new()));
                let usage = self.total.since(&self.reported);
                self.reported = self.total;
                if usage != Usage::default() {
                    events.push(Event::Usage(usage));
                }
                let error = match turn["status"].as_str() {
                    Some("completed" | "interrupted") => None,
                    _ => Some(
                        turn["error"]["message"]
                            .as_str()
                            .unwrap_or("Codex's turn failed")
                            .to_owned(),
                    ),
                };
                self.turn = None;
                events.push(Event::TurnEnded { error });
            }
            _ => {}
        }
        Ok(events)
    }
}

/// The command Codex asks to run, without the shell it wraps every command in: on Windows
/// `"…\pwsh.exe" -NoProfile -Command '<command>'` (or "…"), elsewhere `bash -lc '<command>'`. A
/// wrapper inside a wrapper is taken off too: told to make a command again, Codex wraps what it
/// was told anew. Director decides by this (the sentinel, the one-time allowance of a call the
/// user allowed), so the same command reads the same however it was wrapped; the stored call
/// keeps what Codex sent.
pub fn inner_command(command: &str) -> String {
    let mut command = command.trim().to_owned();
    // A few layers at most; one that isn't a wrapper ends it.
    for _ in 0..4 {
        let Some((rest, powershell)) = strip_shell(&command) else {
            break;
        };
        let rest = rest.trim();
        let quoted =
            |quote: char| rest.len() >= 2 && rest.starts_with(quote) && rest.ends_with(quote);
        command = if quoted('\'') {
            let inside = &rest[1..rest.len() - 1];
            match powershell {
                true => inside.replace("''", "'"),
                false => inside.replace("'\\''", "'"),
            }
        } else if quoted('"') {
            rest[1..rest.len() - 1].replace("\\\"", "\"")
        } else {
            rest.to_owned()
        };
    }
    command
}

/// What follows the shell Codex wraps commands in and its flags, when `command` starts with one,
/// and whether that shell is PowerShell.
fn strip_shell(command: &str) -> Option<(&str, bool)> {
    let (program, rest) = match command.strip_prefix('"') {
        Some(quoted) => quoted.split_once('"')?,
        None => command.split_once(char::is_whitespace)?,
    };
    let name = program.rsplit(['\\', '/']).next()?.to_ascii_lowercase();
    let (flags, powershell): (&[&str], bool) = match name.as_str() {
        "pwsh.exe" | "pwsh" | "powershell.exe" | "powershell" => {
            (&["-NoProfile", "-Command"], true)
        }
        "bash" | "sh" | "zsh" => (&["-lc"], false),
        _ => return None,
    };
    let mut rest = rest.trim_start();
    for flag in flags {
        rest = rest.strip_prefix(flag)?.trim_start();
    }
    Some((rest, powershell))
}

/// A Unix time in seconds as UTC, to the minute ("2026-12-17 21:21 UTC"): Howard Hinnant's
/// days-to-civil-date algorithm.
fn unix_time(seconds: i64) -> String {
    let (days, of_day) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        of_day / 3600,
        of_day % 3600 / 60
    )
}

impl Cli for Codex {
    fn open(&mut self) -> Vec<String> {
        let params =
            json!({ "clientInfo": { "name": "director", "version": env!("CARGO_PKG_VERSION") } });
        vec![self.request("initialize", params, Request::Initialize)]
    }

    fn read(&mut self, line: &[u8]) -> Result<Vec<Event>, String> {
        let Ok(message) = serde_json::from_slice::<Value>(line) else {
            // Not JSON-RPC: a log line Codex wrote to its output. Nothing to act on.
            return Ok(Vec::new());
        };
        match (message.get("id"), message["method"].as_str()) {
            (Some(id), Some(method)) => self.asked(id, method, &message["params"]),
            (Some(id), None) => match id.as_u64() {
                Some(id) => self.answered(id, &message),
                None => Ok(Vec::new()),
            },
            (None, Some(method)) => self.notified(method, &message["params"]),
            (None, None) => Ok(Vec::new()),
        }
    }

    fn answer(&mut self, ask: &Ask, decision: &Decision) -> Vec<String> {
        let decision = match decision {
            Decision::Allow => "accept",
            Decision::Deny {
                interrupt: false, ..
            } => "decline",
            Decision::Deny {
                interrupt: true, ..
            } => "cancel",
        };
        vec![json!({ "id": ask.answer_to, "result": { "decision": decision } }).to_string()]
    }

    fn next_input(&mut self, text: &str) -> Vec<String> {
        vec![self.start_turn(text)]
    }

    fn interrupt(&mut self) -> Vec<String> {
        match (self.thread.clone(), self.turn.clone()) {
            (Some(thread), Some(turn)) => vec![self.request(
                "turn/interrupt",
                json!({ "threadId": thread, "turnId": turn }),
                Request::Interrupt,
            )],
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opening(session: Option<&str>) -> Opening {
        Opening {
            folders: vec![r"C:\work".to_owned()],
            model: "gpt-5.6-luna".to_owned(),
            effort: Some("low".to_owned()),
            instructions: "You are a worker the Director hired.".to_owned(),
            session: session.map(str::to_owned),
            input: "Do exactly these steps.".to_owned(),
        }
    }

    /// Everything a recorded Codex run's lines mean, in order.
    fn replay(codex: &mut Codex, fixture: &str) -> Vec<Event> {
        let mut events = Vec::new();
        for line in fixture.lines() {
            events.extend(codex.read(line.as_bytes()).unwrap());
        }
        events
    }

    fn writes(events: &[Event]) -> Vec<Value> {
        events
            .iter()
            .filter_map(|event| match event {
                Event::Write(line) => Some(serde_json::from_str(line).unwrap()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_turn_opens_with_the_handshake_then_starts_its_thread_and_turn() {
        let mut codex = Codex::new(opening(None));
        let opened: Value = serde_json::from_str(&codex.open()[0]).unwrap();
        assert_eq!(opened["method"], "initialize");
        assert_eq!(opened["id"], 1);
        let events = codex
            .read(br#"{"id":1,"result":{"userAgent":"director/0.153.4"}}"#)
            .unwrap();
        let sent = writes(&events);
        assert_eq!(sent[0], json!({ "method": "initialized" }));
        assert_eq!(sent[1]["method"], "thread/start");
        assert_eq!(sent[1]["params"]["approvalPolicy"], "untrusted");
        assert_eq!(sent[1]["params"]["sandbox"], "workspace-write");
        assert_eq!(sent[1]["params"]["cwd"], r"C:\work");
        let events = codex
            .read(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#)
            .unwrap();
        assert!(matches!(&events[0], Event::Session(thread) if thread == "thread-1"));
        let turn = &writes(&events)[0];
        assert_eq!(turn["method"], "turn/start");
        assert_eq!(turn["params"]["threadId"], "thread-1");
        assert_eq!(
            turn["params"]["input"][0]["text"],
            "Do exactly these steps."
        );
        assert_eq!(turn["params"]["effort"], "low");
        assert_eq!(
            turn["params"]["sandboxPolicy"]["writableRoots"],
            json!([r"C:\work"])
        );
        assert_eq!(turn["params"]["sandboxPolicy"]["networkAccess"], false);
    }

    #[test]
    fn resuming_a_thread_that_is_gone_starts_a_new_one_and_says_so() {
        let mut codex = Codex::new(opening(Some("thread-1")));
        codex.open();
        let events = codex.read(br#"{"id":1,"result":{}}"#).unwrap();
        let resume = &writes(&events)[1];
        assert_eq!(resume["method"], "thread/resume");
        assert_eq!(resume["params"]["threadId"], "thread-1");
        let events = codex
            .read(br#"{"id":2,"error":{"code":-32600,"message":"no rollout found"}}"#)
            .unwrap();
        assert!(matches!(&events[0], Event::Notice(notice) if notice.contains("no rollout found")));
        assert_eq!(writes(&events)[0]["method"], "thread/start");
    }

    /// The recorded run that asked: its file change, then its command, which was cancelled.
    #[test]
    fn a_recorded_turn_becomes_replies_results_and_asks() {
        let mut codex = Codex::new(opening(None));
        codex.open();
        let events = replay(&mut codex, include_str!("fixtures/codex-asks.jsonl"));
        let summary: Vec<String> = events
            .iter()
            .filter_map(|event| match event {
                Event::Reply { text, calls, .. } => Some(format!(
                    "reply {text:?} {:?}",
                    calls
                        .iter()
                        .map(|call| call.name.as_str())
                        .collect::<Vec<_>>()
                )),
                Event::Result {
                    output, is_error, ..
                } => Some(format!("result {output:?} {is_error}")),
                Event::Ask(ask) => Some(format!("ask {:?}", ask.asked)),
                Event::Usage(usage) => Some(format!("usage {usage:?}")),
                Event::TurnEnded { error } => Some(format!("end {error:?}")),
                _ => None,
            })
            .collect();
        assert_eq!(
            summary,
            [
                r#"reply "I’ll create `hello.txt`, then run the two requested commands exactly." ["apply_patch"]"#,
                r#"ask Files { paths: ["C:\\work\\hello.txt"] }"#,
                r#"result "applied" false"#,
                r#"reply "" ["shell"]"#,
                // Without Codex's shell wrapper: what Director decides by.
                r#"ask Command { command: "Get-Content hello.txt", cwd: "C:\\work" }"#,
                r#"result "declined" true"#,
                "usage Usage { prompt: 13432, completion: 328, cached: 0 }",
                "end None",
            ]
        );
        // The ask names the call it's about, which the reply before it carried.
        let calls: Vec<&ToolCall> = events
            .iter()
            .filter_map(|event| match event {
                Event::Reply { calls, .. } => calls.first(),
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
        assert_eq!(asked, [calls[0].id.as_str(), calls[1].id.as_str()]);
        let shell: Value = serde_json::from_str(&calls[1].arguments).unwrap();
        assert_eq!(shell["cwd"], r"C:\work");
    }

    /// The recorded run that was allowed: the command ran, and the final message came last.
    #[test]
    fn a_recorded_turn_that_ran_ends_with_its_answer_and_its_usage() {
        let mut codex = Codex::new(opening(Some("thread-1")));
        codex.open();
        let events = replay(&mut codex, include_str!("fixtures/codex-allowed.jsonl"));
        let results: Vec<(&str, bool)> = events
            .iter()
            .filter_map(|event| match event {
                Event::Result {
                    output, is_error, ..
                } => Some((output.as_str(), *is_error)),
                _ => None,
            })
            .collect();
        assert_eq!(
            results,
            [("hello from the harness\r\n", false), ("23\n", false)]
        );
        let last_reply = events
            .iter()
            .rev()
            .find_map(|event| match event {
                Event::Reply { text, calls, .. } => Some((text.as_str(), calls.len())),
                _ => None,
            })
            .unwrap();
        assert_eq!(
            last_reply,
            (
                "`Get-Content` output: `hello from the harness`; file size output: `23`.",
                0
            )
        );
        // The process's total, the turn's usage: one process ran one turn.
        assert!(events.iter().any(|event| matches!(
            event,
            Event::Usage(Usage {
                prompt: 28022,
                completion: 308,
                cached: 27008
            })
        )));
        assert!(matches!(
            events.last(),
            Some(Event::TurnEnded { error: None })
        ));
    }

    /// Codex's shell wrapper comes off, however deep: what step 11's run asked, the second time
    /// wrapped inside the first.
    #[test]
    fn a_command_reads_the_same_however_codex_wrapped_it() {
        let pwsh = r#""C:\\Program Files\\PowerShell\\7\\pwsh.exe" -NoProfile -Command"#;
        assert_eq!(
            inner_command(&format!("{pwsh} 'Get-Content hello.txt'")),
            "Get-Content hello.txt"
        );
        let once = format!(r#"{pwsh} "Get-Content -Raw -LiteralPath .\hello.txt""#);
        let twice = format!(
            r#"{pwsh} "\"C:\Program Files\PowerShell\7\pwsh.exe\" -NoProfile -Command \"Get-Content -Raw -LiteralPath .\hello.txt\"""#
        );
        assert_eq!(
            inner_command(&once),
            r"Get-Content -Raw -LiteralPath .\hello.txt"
        );
        assert_eq!(inner_command(&twice), inner_command(&once));
        assert_eq!(inner_command(&format!("{pwsh} 'echo ''hi'''")), "echo 'hi'");
        assert_eq!(
            inner_command(r"/bin/bash -lc 'echo '\''hi'\'''"),
            "echo 'hi'"
        );
        // Not a wrapper: as it was.
        assert_eq!(inner_command("npm test"), "npm test");
        assert_eq!(inner_command("node -e 'x'"), "node -e 'x'");
        assert_eq!(
            inner_command(r#""C:\tools\pwsh.exe" -File x.ps1"#),
            r#""C:\tools\pwsh.exe" -File x.ps1"#
        );
    }

    #[test]
    fn a_usage_limit_says_when_it_resets() {
        assert_eq!(unix_time(0), "1970-01-01 00:00 UTC");
        // The reset time Codex reported on 2026-11-17, and a leap day.
        assert_eq!(unix_time(1_797_542_473), "2026-12-17 21:21 UTC");
        assert_eq!(unix_time(951_782_400), "2000-02-29 00:00 UTC");
        let mut codex = Codex::new(opening(None));
        let limited = br#"{"method":"account/rateLimits/updated","params":{"rateLimits":{
            "rateLimitReachedType":"primary","primary":{"resetsAt":1797542473}}}}"#;
        let events = codex
            .read(
                &limited
                    .iter()
                    .copied()
                    .filter(|b| *b != b'\n')
                    .collect::<Vec<u8>>(),
            )
            .unwrap();
        assert!(
            matches!(&events[0], Event::Notice(notice) if notice.ends_with("resets at 2026-12-17 21:21 UTC.")),
            "{events:?}"
        );
    }

    #[test]
    fn decisions_and_interrupts_answer_in_codexs_terms() {
        let mut codex = Codex::new(opening(None));
        let ask = Ask {
            answer_to: json!(4),
            call_id: "exec-1".to_owned(),
            asked: Asked::Files { paths: Vec::new() },
        };
        let decision = |codex: &mut Codex, decision| -> Value {
            serde_json::from_str(&codex.answer(&ask, &decision)[0]).unwrap()
        };
        assert_eq!(
            decision(&mut codex, Decision::Allow),
            json!({"id": 4, "result": {"decision": "accept"}})
        );
        let deny = Decision::Deny {
            why: "no".to_owned(),
            interrupt: false,
        };
        assert_eq!(decision(&mut codex, deny)["result"]["decision"], "decline");
        let ask_user = Decision::Deny {
            why: "asks you".to_owned(),
            interrupt: true,
        };
        assert_eq!(
            decision(&mut codex, ask_user)["result"]["decision"],
            "cancel"
        );
        // No turn yet: nothing to interrupt.
        assert!(codex.interrupt().is_empty());
        codex.thread = Some("thread-1".to_owned());
        codex.turn = Some("turn-1".to_owned());
        let interrupt: Value = serde_json::from_str(&codex.interrupt()[0]).unwrap();
        assert_eq!(interrupt["method"], "turn/interrupt");
        assert_eq!(
            interrupt["params"],
            json!({"threadId": "thread-1", "turnId": "turn-1"})
        );
        // A request Director has no answer for is refused, and said.
        let events = codex
            .read(
                br#"{"id":9,"method":"item/permissions/requestApproval","params":{"itemId":"x"}}"#,
            )
            .unwrap();
        assert!(matches!(&events[0], Event::Notice(_)));
        assert_eq!(writes(&events)[0]["error"]["code"], -32601);
        // A known kind in a shape it doesn't know ends what reads it, loudly.
        let err = codex
            .read(br#"{"method":"item/started","params":{"item":{"type":"commandExecution"}}}"#)
            .unwrap_err();
        assert!(err.contains("no id"), "{err}");
    }
}
