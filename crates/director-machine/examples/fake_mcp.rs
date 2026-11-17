//! A fake MCP server for director-machine's tests: modern (2026-07-28) only, over stdio, and
//! refusing a request without the version in its `_meta`. Its tools:
//! - `echo` says `text`; `env` says the environment variable `name`, or "(unset)";
//! - `pid` says its process id; `dotted.name` says "dotted";
//! - `slow` answers "done" after `seconds`, unless cancelled first; `crash` exits mid-call.
//!
//! `FAKE_MCP_EXIT_FILE` names a file it writes once its input closes, just before it exits.

use std::collections::HashSet;
use std::io::{BufRead, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

type Out = Arc<Mutex<std::io::Stdout>>;

fn send(out: &Out, message: Value) {
    let mut out = out.lock().unwrap();
    writeln!(out, "{message}").unwrap();
    out.flush().unwrap();
}

fn answer(out: &Out, id: &Value, result: Value) {
    send(out, json!({ "jsonrpc": "2.0", "id": id, "result": result }));
}

fn refuse(out: &Out, id: &Value, code: i64, message: &str) {
    send(
        out,
        json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }),
    );
}

fn text(content: &str) -> Value {
    json!({ "resultType": "complete", "content": [{ "type": "text", "text": content }] })
}

fn tool(name: &str, properties: Value) -> Value {
    json!({ "name": name, "description": format!("The fake's {name}."),
            "inputSchema": { "type": "object", "properties": properties } })
}

fn main() {
    let out: Out = Arc::new(Mutex::new(std::io::stdout()));
    let cancelled: Arc<Mutex<HashSet<String>>> = Arc::default();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let (id, params) = (&message["id"], &message["params"]);
        let method = message["method"].as_str().unwrap_or_default();
        if method == "notifications/cancelled" {
            cancelled
                .lock()
                .unwrap()
                .insert(params["requestId"].to_string());
            continue;
        }
        if id.is_null() {
            continue;
        }
        if params["_meta"]["io.modelcontextprotocol/protocolVersion"] != "2026-07-28" {
            refuse(
                &out,
                id,
                -32602,
                "the request's _meta has no protocol version",
            );
            continue;
        }
        let arguments = &params["arguments"];
        let argument = |name: &str| arguments[name].as_str().unwrap_or_default().to_owned();
        match method {
            "server/discover" => answer(
                &out,
                id,
                json!({
                    "resultType": "complete", "supportedVersions": ["2026-07-28"],
                    "capabilities": { "tools": {} },
                }),
            ),
            "tools/list" => answer(
                &out,
                id,
                json!({ "resultType": "complete", "tools": [
                tool("echo", json!({ "text": { "type": "string" } })),
                tool("env", json!({ "name": { "type": "string" } })),
                tool("pid", json!({})),
                tool("slow", json!({ "seconds": { "type": "integer" } })),
                tool("crash", json!({})),
                tool("dotted.name", json!({})),
            ] }),
            ),
            "tools/call" => match params["name"].as_str().unwrap_or_default() {
                "echo" => answer(&out, id, text(&argument("text"))),
                "env" => {
                    let value = std::env::var(argument("name"));
                    answer(
                        &out,
                        id,
                        text(&value.unwrap_or_else(|_| "(unset)".to_owned())),
                    );
                }
                "pid" => answer(&out, id, text(&std::process::id().to_string())),
                "dotted.name" => answer(&out, id, text("dotted")),
                "crash" => std::process::exit(3),
                "slow" => {
                    let (out, cancelled, id) =
                        (Arc::clone(&out), Arc::clone(&cancelled), id.clone());
                    let seconds = arguments["seconds"].as_u64().unwrap_or(1);
                    std::thread::spawn(move || {
                        let until = Instant::now() + Duration::from_secs(seconds);
                        while Instant::now() < until {
                            if cancelled.lock().unwrap().contains(&id.to_string()) {
                                return;
                            }
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        answer(&out, &id, text("done"));
                    });
                }
                other => refuse(&out, id, -32602, &format!("no tool {other}")),
            },
            other => refuse(&out, id, -32601, &format!("no method {other}")),
        }
    }
    if let Ok(path) = std::env::var("FAKE_MCP_EXIT_FILE") {
        std::fs::write(path, "exited").unwrap();
    }
}
