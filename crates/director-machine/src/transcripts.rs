//! Claude Code's and Codex's transcripts on this machine, for memory from past sessions
//! (`plans/memory-from-chats.md`, Phase 2). `Op::Transcripts` lists those of sessions that ran in
//! a folder the machine shares; `Op::ReadTranscript` reads one already cut down to what was said
//! (the user's words, the replies and a line a tool call), so a small part of it crosses the link.
//! Nothing here writes.

use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::UNIX_EPOCH;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::folders::{self, Roots};

/// Most text one `ReadTranscript` answer carries, in bytes; the rest comes with the next.
pub const MAX_PART_BYTES: usize = 1 << 20;
/// Most transcripts listed, the most recently changed first.
pub const MAX_LISTED: usize = 5_000;
/// Longest one message is kept, in characters; the server cuts further.
const MAX_SAID_CHARS: usize = 16_000;
/// Longest a tool call's argument is shown, in characters.
const MAX_ARGUMENT_CHARS: usize = 100;
/// Longest a listed transcript's title is, in characters.
const MAX_TITLE_CHARS: usize = 120;
/// How many lines of a transcript the list reads for its folder and first message.
const HEAD_LINES: usize = 200;
/// The arguments a tool call is shown by, the first it has.
const ARGUMENTS: [&str; 8] = [
    "file_path",
    "path",
    "command",
    "cmd",
    "query",
    "url",
    "pattern",
    "description",
];

/// Which program wrote a transcript.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    ClaudeCode,
    Codex,
}

/// A transcript, as `Op::Transcripts` lists it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptFile {
    pub kind: Kind,
    /// Where it is, which `Op::ReadTranscript` names.
    pub path: String,
    pub bytes: u64,
    /// When it last changed, in seconds since 1970.
    pub modified: u64,
    /// The folder the session ran in.
    pub folder: String,
    /// The first line of its first message, cut to `MAX_TITLE_CHARS`; empty without one.
    pub title: String,
}

/// One message of a transcript.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Said {
    /// When, as the transcript has it (RFC 3339), or empty.
    pub at: String,
    /// The user's words; else the agent's, a tool call a `[tool argument]` line.
    pub user: bool,
    pub text: String,
}

/// Part of a transcript, as `Op::ReadTranscript` reads it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptPart {
    pub said: Vec<Said>,
    /// The line to read from next.
    pub next: u64,
    /// Whether every whole line was read: a line still being written waits for the next read.
    pub done: bool,
}

/// The transcripts under `home` of sessions that ran in a folder `roots` serves, the most recently
/// changed first, at most `MAX_LISTED`.
pub fn list(home: &Path, roots: &Roots) -> Vec<TranscriptFile> {
    let mut found = Vec::new();
    let mut consider = |kind: Kind, path: &Path| {
        if let Some(file) = described(kind, path).filter(|file| shared(&file.folder, roots)) {
            found.push(file);
        }
    };
    // Claude Code: a folder a project, a file a session.
    if let Ok(projects) = fs::read_dir(home.join(".claude").join("projects")) {
        for project in projects.flatten() {
            if let Ok(files) = fs::read_dir(project.path()) {
                for file in files.flatten() {
                    consider(Kind::ClaudeCode, &file.path());
                }
            }
        }
    }
    // Codex: by year, month and day.
    walk(&home.join(".codex").join("sessions"), 3, &mut |path| {
        consider(Kind::Codex, path)
    });
    found.sort_by(|a, b| {
        b.modified
            .cmp(&a.modified)
            .then_with(|| a.path.cmp(&b.path))
    });
    found.truncate(MAX_LISTED);
    found
}

/// Transcript `path` from its line `from` (0 is the first), at most `MAX_PART_BYTES` of text.
/// Only one `list` lists: a Claude Code or Codex transcript under `home` of a session that ran in
/// a folder `roots` serves.
pub fn read(home: &Path, roots: &Roots, path: &str, from: u64) -> Result<TranscriptPart, String> {
    let not_one = || format!("{path} isn't a Claude Code or Codex transcript");
    let path = Path::new(path);
    let kind = kind_of(home, path).ok_or_else(not_one)?;
    let file = described(kind, path).ok_or_else(not_one)?;
    if !shared(&file.folder, roots) {
        return Err(folders::not_shared(&file.folder));
    }
    let mut reader =
        BufReader::new(File::open(path).map_err(|err| format!("can't read {path:?}: {err}"))?);
    let mut part = TranscriptPart {
        said: Vec::new(),
        next: 0,
        done: false,
    };
    let (mut bytes, mut line) = (0, Vec::new());
    loop {
        line.clear();
        let read = reader
            .read_until(b'\n', &mut line)
            .map_err(|err| format!("can't read {path:?}: {err}"))?;
        // The end, or a line still being written.
        if read == 0 || line.last() != Some(&b'\n') {
            part.done = true;
            return Ok(part);
        }
        if part.next >= from {
            let said = serde_json::from_slice::<Value>(&line)
                .ok()
                .and_then(|value| parse(kind, &value));
            if let Some(said) = said {
                if bytes + said.text.len() > MAX_PART_BYTES && !part.said.is_empty() {
                    return Ok(part);
                }
                bytes += said.text.len();
                part.said.push(said);
            }
        }
        part.next += 1;
    }
}

/// The files under `dir`, and `depth` levels of folders below it.
fn walk(dir: &Path, depth: usize, each: &mut dyn FnMut(&Path)) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        match entry.file_type() {
            Ok(kind) if kind.is_dir() && depth > 0 => walk(&entry.path(), depth - 1, each),
            Ok(kind) if kind.is_file() => each(&entry.path()),
            _ => {}
        }
    }
}

/// Which program's transcript `path` is by where it is under `home`, if it's one.
fn kind_of(home: &Path, path: &Path) -> Option<Kind> {
    if !path.is_absolute() || path.extension().is_none_or(|ext| ext != "jsonl") {
        return None;
    }
    let path = dunce::canonicalize(path).ok()?;
    let under = |parts: &[&str]| {
        let dir = parts
            .iter()
            .fold(home.to_path_buf(), |dir, part| dir.join(part));
        dunce::canonicalize(dir).ok()
    };
    if let Some(projects) = under(&[".claude", "projects"])
        && path.parent()?.parent()? == projects
    {
        return Some(Kind::ClaudeCode);
    }
    let sessions = under(&[".codex", "sessions"])?;
    path.starts_with(&sessions).then_some(Kind::Codex)
}

/// `path` as a transcript of `kind`: its size, when it changed, and from its first lines the
/// folder its session ran in and its title. `None` when it isn't a plain `.jsonl` file or names
/// no folder.
fn described(kind: Kind, path: &Path) -> Option<TranscriptFile> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || path.extension().is_none_or(|ext| ext != "jsonl") {
        return None;
    }
    let modified = meta
        .modified()
        .ok()
        .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_secs());
    let (mut folder, mut title) = (None, None);
    let reader = BufReader::new(File::open(path).ok()?);
    for line in reader.split(b'\n').take(HEAD_LINES) {
        let Ok(line) = line else {
            break;
        };
        let Ok(value) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        if folder.is_none() {
            folder = folder_of(kind, &value);
        }
        if title.is_none() {
            title = parse(kind, &value)
                .filter(|said| said.user)
                .and_then(|said| {
                    said.text
                        .lines()
                        .find(|l| !l.trim().is_empty())
                        .map(str::to_owned)
                })
                .map(|first| cut(first.trim(), MAX_TITLE_CHARS));
        }
        if folder.is_some() && title.is_some() {
            break;
        }
    }
    Some(TranscriptFile {
        kind,
        path: path.to_str()?.to_owned(),
        bytes: meta.len(),
        modified,
        folder: folder?,
        title: title.unwrap_or_default(),
    })
}

/// Whether `folder`, a session's, is one `roots` serves.
fn shared(folder: &str, roots: &Roots) -> bool {
    let path = PathBuf::from(folder);
    path.is_absolute() && roots.allows(&dunce::canonicalize(&path).unwrap_or(path))
}

/// The folder a line says its session ran in.
fn folder_of(kind: Kind, line: &Value) -> Option<String> {
    let folder = match kind {
        Kind::ClaudeCode => line["cwd"].as_str().map(str::to_owned),
        Kind::Codex => match line["type"].as_str() {
            Some("session_meta" | "turn_context") => {
                line["payload"]["cwd"].as_str().map(str::to_owned)
            }
            // Older transcripts say it only in the environment's message.
            _ => codex_item(line)
                .filter(|item| item["type"] == "message" && item["role"] == "user")
                .and_then(|item| {
                    let text = blocks(&item["content"], "input_text");
                    let start = text.find("<cwd>")? + "<cwd>".len();
                    let end = start + text[start..].find("</cwd>")?;
                    Some(text[start..end].trim().to_owned())
                }),
        },
    };
    folder.filter(|folder| !folder.is_empty())
}

/// What line `line` of a transcript of `kind` says, if anything worth keeping: not tool results,
/// thinking, a side task's lines or what the program added to the user's message.
fn parse(kind: Kind, line: &Value) -> Option<Said> {
    let at = line["timestamp"].as_str().unwrap_or_default().to_owned();
    let (user, text) = match kind {
        Kind::ClaudeCode => claude_code(line)?,
        Kind::Codex => codex(codex_item(line)?)?,
    };
    let text = cut(text.trim(), MAX_SAID_CHARS);
    (!text.is_empty()).then_some(Said { at, user, text })
}

/// Who said what in a Claude Code line.
fn claude_code(line: &Value) -> Option<(bool, String)> {
    let skipped = ["isSidechain", "isMeta", "isCompactSummary"]
        .iter()
        .any(|flag| line[flag] == true);
    if skipped {
        return None;
    }
    let content = &line["message"]["content"];
    match line["type"].as_str()? {
        "user" => {
            let text = match content {
                Value::String(text) => text.clone(),
                // Tool results are the user's lines too, with no text of the user's.
                _ => blocks(content, "text"),
            };
            let text = CLAUDE_CODE_ADDED.replace_all(&text, "");
            (!text.trim_start().starts_with("[Request interrupted"))
                .then(|| (true, text.into_owned()))
        }
        "assistant" => {
            let lines: Vec<String> = content
                .as_array()?
                .iter()
                .filter_map(|block| match block["type"].as_str()? {
                    "text" => block["text"].as_str().map(str::to_owned),
                    "tool_use" => Some(tool_line(block["name"].as_str()?, &block["input"])),
                    _ => None,
                })
                .collect();
            Some((false, lines.join("\n")))
        }
        _ => None,
    }
}

/// The item a Codex line holds: a `response_item`'s, or a line of an older transcript, which is
/// the item itself.
fn codex_item(line: &Value) -> Option<&Value> {
    match line["type"].as_str()? {
        "response_item" => Some(&line["payload"]),
        "message" | "function_call" | "custom_tool_call" | "local_shell_call" => Some(line),
        _ => None,
    }
}

/// Who said what in a Codex item.
fn codex(item: &Value) -> Option<(bool, String)> {
    match item["type"].as_str()? {
        "message" => match item["role"].as_str()? {
            "user" => {
                let text = blocks(&item["content"], "input_text");
                // AGENTS.md, as Codex sends it.
                if text.trim_start().starts_with("# AGENTS.md instructions") {
                    return None;
                }
                Some((true, CODEX_ADDED.replace_all(&text, "").into_owned()))
            }
            "assistant" => Some((false, blocks(&item["content"], "output_text"))),
            _ => None,
        },
        "function_call" => {
            let arguments = item["arguments"]
                .as_str()
                .and_then(|text| serde_json::from_str(text).ok())
                .unwrap_or(Value::Null);
            Some((false, tool_line(item["name"].as_str()?, &arguments)))
        }
        "custom_tool_call" => {
            let input = item["input"].as_str().unwrap_or_default();
            let first = input
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or_default();
            Some((
                false,
                tool_line(item["name"].as_str()?, &Value::from(first)),
            ))
        }
        "local_shell_call" => Some((false, tool_line("shell", &item["action"]))),
        _ => None,
    }
}

/// The text of `content`'s blocks of type `kind`, a line apart.
fn blocks(content: &Value, kind: &str) -> String {
    let Some(blocks) = content.as_array() else {
        return String::new();
    };
    let texts: Vec<&str> = blocks
        .iter()
        .filter(|block| block["type"] == kind)
        .filter_map(|block| block["text"].as_str())
        .collect();
    texts.join("\n")
}

/// A tool call as one line: `[tool argument]`, by the first of `ARGUMENTS` it has, else a plain
/// string input.
fn tool_line(tool: &str, input: &Value) -> String {
    let value = ARGUMENTS
        .iter()
        .map(|name| &input[name])
        .find(|value| !value.is_null())
        .unwrap_or(input);
    let argument = match value {
        Value::String(text) => text.clone(),
        Value::Array(parts) => {
            let parts: Vec<&str> = parts.iter().filter_map(Value::as_str).collect();
            parts.join(" ")
        }
        _ => String::new(),
    };
    let argument: String = argument.split_whitespace().collect::<Vec<_>>().join(" ");
    match argument.is_empty() {
        true => format!("[{tool}]"),
        false => format!("[{tool} {}]", cut(&argument, MAX_ARGUMENT_CHARS)),
    }
}

/// `text` cut to `max` characters, with "…" where it was.
fn cut(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// What Claude Code adds to the user's messages: reminders, and slash commands with their output.
static CLAUDE_CODE_ADDED: LazyLock<Regex> = LazyLock::new(|| {
    let tags = [
        "system-reminder",
        "command-name",
        "command-message",
        "command-args",
        "local-command-stdout",
        "local-command-stderr",
        "local-command-caveat",
        "bash-input",
        "bash-stdout",
        "bash-stderr",
        "task-notification",
        "user-prompt-submit-hook",
    ];
    added(&tags)
});

/// What Codex adds to the user's messages: the environment and the instructions.
static CODEX_ADDED: LazyLock<Regex> =
    LazyLock::new(|| added(&["environment_context", "user_instructions", "INSTRUCTIONS"]));

fn added(tags: &[&str]) -> Regex {
    let blocks: Vec<String> = tags
        .iter()
        .map(|tag| format!("<{tag}>.*?</{tag}>"))
        .collect();
    Regex::new(&format!("(?s){}", blocks.join("|"))).expect("the pattern is valid")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn said(user: bool, text: &str) -> Option<Said> {
        Some(Said {
            at: "2026-11-20T10:00:00.000Z".to_owned(),
            user,
            text: text.to_owned(),
        })
    }

    fn at(mut line: Value) -> Value {
        line["timestamp"] = json!("2026-11-20T10:00:00.000Z");
        line
    }

    /// Claude Code: the user's words without what the program added, the replies with a line a
    /// tool call; never tool results, thinking, side tasks or the program's own messages.
    #[test]
    fn a_claude_code_line_is_what_was_said() {
        let parse = |line: Value| parse(Kind::ClaudeCode, &at(line));
        let user = |content: Value| json!({ "type": "user", "cwd": "/w", "message": { "role": "user", "content": content } });
        assert_eq!(
            parse(user(json!(
                "Ship it on Thursday.\n<system-reminder>\nTasks: none.\n</system-reminder>"
            ))),
            said(true, "Ship it on Thursday.")
        );
        assert_eq!(
            parse(user(json!([{ "type": "text", "text": "And the docs." }]))),
            said(true, "And the docs.")
        );
        assert_eq!(
            parse(user(
                json!([{ "type": "tool_result", "tool_use_id": "t", "content": "ok" }])
            )),
            None
        );
        assert_eq!(
            parse(user(json!(
                "<command-name>/compact</command-name>\n<command-message>compact</command-message>"
            ))),
            None
        );
        assert_eq!(parse(user(json!("[Request interrupted by user]"))), None);
        let mut meta = user(json!("Caveat: run locally."));
        meta["isMeta"] = json!(true);
        assert_eq!(parse(meta), None);
        let mut side = user(json!("A side task."));
        side["isSidechain"] = json!(true);
        assert_eq!(parse(side), None);
        let reply = json!({ "type": "assistant", "message": { "role": "assistant", "content": [
            { "type": "thinking", "thinking": "Hmm." },
            { "type": "text", "text": "Running the tests." },
            { "type": "tool_use", "id": "t", "name": "Bash", "input": { "command": "cargo   test\n-p a", "description": "Run" } },
            { "type": "tool_use", "id": "u", "name": "TodoWrite", "input": { "todos": [] } }
        ] } });
        assert_eq!(
            parse(reply),
            said(
                false,
                "Running the tests.\n[Bash cargo test -p a]\n[TodoWrite]"
            )
        );
        assert_eq!(parse(json!({ "type": "attachment", "cwd": "/w" })), None);
        assert_eq!(
            folder_of(Kind::ClaudeCode, &user(json!("x"))).as_deref(),
            Some("/w")
        );
    }

    /// Codex: the same from its rollouts, wrapped or, in older ones, bare; the folder from the
    /// session's meta, or the environment's message.
    #[test]
    fn a_codex_line_is_what_was_said() {
        let parse = |line: Value| parse(Kind::Codex, &at(line));
        let item = |payload: Value| json!({ "type": "response_item", "payload": payload });
        let user = |text: &str| {
            item(
                json!({ "type": "message", "role": "user", "content": [{ "type": "input_text", "text": text }] }),
            )
        };
        assert_eq!(
            parse(user("Fix the flaky test.")),
            said(true, "Fix the flaky test.")
        );
        let environment = "<environment_context>\n  <cwd>/home/a/w</cwd>\n</environment_context>";
        assert_eq!(parse(user(environment)), None);
        assert_eq!(
            parse(user("# AGENTS.md instructions for /w\n\nUse tabs.")),
            None
        );
        assert_eq!(
            parse(item(
                json!({ "type": "message", "role": "assistant", "content": [{ "type": "output_text", "text": "Done." }] })
            )),
            said(false, "Done.")
        );
        assert_eq!(
            parse(item(
                json!({ "type": "function_call", "name": "shell", "arguments": "{\"command\":[\"bash\",\"-lc\",\"cargo test\"]}", "call_id": "c" })
            )),
            said(false, "[shell bash -lc cargo test]")
        );
        assert_eq!(
            parse(item(
                json!({ "type": "custom_tool_call", "name": "apply_patch", "input": "*** Begin Patch\n*** Update File: a.rs" })
            )),
            said(false, "[apply_patch *** Begin Patch]")
        );
        assert_eq!(
            parse(item(
                json!({ "type": "function_call_output", "call_id": "c", "output": "ok" })
            )),
            None
        );
        assert_eq!(
            parse(item(json!({ "type": "reasoning", "summary": [] }))),
            None
        );
        assert_eq!(
            parse(item(
                json!({ "type": "message", "role": "developer", "content": [] })
            )),
            None
        );
        assert_eq!(
            parse(
                json!({ "type": "event_msg", "payload": { "type": "user_message", "message": "Twice." } })
            ),
            None
        );
        // Older transcripts: the items are the lines.
        assert_eq!(
            parse(
                json!({ "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "Old." }] })
            ),
            said(true, "Old.")
        );
        let meta = json!({ "type": "session_meta", "payload": { "id": "s", "cwd": "/home/a/w" } });
        assert_eq!(folder_of(Kind::Codex, &meta).as_deref(), Some("/home/a/w"));
        assert_eq!(
            folder_of(Kind::Codex, &user(environment)).as_deref(),
            Some("/home/a/w")
        );
    }

    /// A home with a shared folder `w` and one that isn't, `secret`; a Claude Code transcript
    /// and a Codex one in `w`, and a Claude Code one in `secret`.
    fn home() -> (tempfile::TempDir, PathBuf, Roots) {
        let home = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(home.path()).unwrap();
        let w = root.join("w");
        fs::create_dir_all(&w).unwrap();
        fs::create_dir_all(root.join("secret")).unwrap();
        let line = |value: Value| format!("{value}\n");
        let claude = |folder: &Path, said: &str| {
            [
                line(json!({ "type": "custom-title", "customTitle": "t" })),
                line(json!({ "type": "user", "cwd": folder, "timestamp": "2026-11-20T10:00:00.000Z", "message": { "role": "user", "content": said } })),
                line(json!({ "type": "assistant", "cwd": folder, "message": { "role": "assistant", "content": [{ "type": "text", "text": "Noted." }] } })),
            ]
            .concat()
        };
        let projects = root.join(".claude/projects");
        fs::create_dir_all(projects.join("-w")).unwrap();
        fs::create_dir_all(projects.join("-secret/sub")).unwrap();
        fs::write(
            projects.join("-w/a.jsonl"),
            claude(&w, "Ships on Fridays.\nSecond line."),
        )
        .unwrap();
        fs::write(
            projects.join("-secret/b.jsonl"),
            claude(&root.join("secret"), "A secret."),
        )
        .unwrap();
        fs::write(
            projects.join("-secret/sub/c.jsonl"),
            claude(&w, "Too deep."),
        )
        .unwrap();
        let day = root.join(".codex/sessions/2026/11/20");
        fs::create_dir_all(&day).unwrap();
        let codex = [
            line(json!({ "type": "session_meta", "payload": { "cwd": w } })),
            line(json!({ "type": "response_item", "payload": { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "Fix the build." }] } })),
        ]
        .concat();
        fs::write(day.join("rollout-1.jsonl"), codex).unwrap();
        (home, root, Roots::Under(vec![w]))
    }

    /// Only the transcripts of sessions in a shared folder are listed and read; a path that isn't
    /// a transcript's is refused.
    #[test]
    fn only_sessions_in_a_shared_folder_are_listed_and_read() {
        let (_dir, root, roots) = home();
        let listed = list(&root, &roots);
        let mut seen: Vec<(Kind, String)> = listed
            .iter()
            .map(|file| (file.kind, file.title.clone()))
            .collect();
        seen.sort_by_key(|(_, title)| title.clone());
        assert_eq!(
            seen,
            [
                (Kind::Codex, "Fix the build.".to_owned()),
                (Kind::ClaudeCode, "Ships on Fridays.".to_owned())
            ]
        );
        assert!(
            listed
                .iter()
                .all(|file| file.folder == root.join("w").to_str().unwrap())
        );
        assert_eq!(
            list(&root, &Roots::All).len(),
            3,
            "a server's own disk: every one"
        );

        let a = root.join(".claude/projects/-w/a.jsonl");
        let part = read(&root, &roots, a.to_str().unwrap(), 0).unwrap();
        assert_eq!(
            part.said
                .iter()
                .map(|said| (said.user, said.text.as_str()))
                .collect::<Vec<_>>(),
            [(true, "Ships on Fridays.\nSecond line."), (false, "Noted.")]
        );
        assert_eq!((part.next, part.done), (3, true));
        let later = read(&root, &roots, a.to_str().unwrap(), 2).unwrap();
        assert_eq!(later.said.len(), 1, "from line 2 on");

        let secret = root.join(".claude/projects/-secret/b.jsonl");
        let refused = read(&root, &roots, secret.to_str().unwrap(), 0).unwrap_err();
        assert!(refused.contains("isn't shared"), "{refused}");
        for path in [
            root.join(".claude/projects/-secret/sub/c.jsonl"),
            root.join("w/a.jsonl"),
            PathBuf::from("a.jsonl"),
        ] {
            let path = path.to_str().unwrap().to_owned();
            assert_eq!(
                read(&root, &roots, &path, 0),
                Err(format!("{path} isn't a Claude Code or Codex transcript"))
            );
        }
    }

    /// A long transcript comes in parts of at most `MAX_PART_BYTES`; a line still being written
    /// waits.
    #[test]
    fn a_long_transcript_comes_in_parts_and_a_line_being_written_waits() {
        let (_dir, root, roots) = home();
        let a = root.join(".claude/projects/-w/a.jsonl");
        let words = "w".repeat(MAX_SAID_CHARS);
        let mut text = fs::read_to_string(&a).unwrap();
        for _ in 0..100 {
            let line = json!({ "type": "user", "cwd": root.join("w"), "message": { "role": "user", "content": words } });
            text.push_str(&format!("{line}\n"));
        }
        text.push_str("{\"type\":\"user\",\"cwd\":");
        fs::write(&a, text).unwrap();
        let path = a.to_str().unwrap();
        let first = read(&root, &roots, path, 0).unwrap();
        assert!(!first.done);
        let bytes: usize = first.said.iter().map(|said| said.text.len()).sum();
        assert!(
            bytes <= MAX_PART_BYTES && bytes + MAX_SAID_CHARS > MAX_PART_BYTES,
            "{bytes}"
        );
        let second = read(&root, &roots, path, first.next).unwrap();
        assert!(second.done);
        assert_eq!(first.said.len() + second.said.len(), 102);
        assert_eq!(second.next, 103, "the line being written is read next time");
    }
}
