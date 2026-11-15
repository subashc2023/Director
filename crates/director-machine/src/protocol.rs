//! What a Director server asks of a machine (`Op`), what the machine answers (`Answer`), and
//! `serve`, which answers one on the disk of the machine it runs on. The server calls `serve` in
//! process for its own disk; the `director-machine` program calls it for a server elsewhere, over
//! the link it keeps open to that server (a WebSocket, `GET /api/machine/link`), where the two
//! exchange `ToMachine` and `FromMachine`, one JSON text message each. Each side parses what the
//! other sends: neither trusts the other's checks.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::context::{self, LoadedContext};
#[cfg(test)]
use crate::context::{LoadedFile, SkillRef};
use crate::file_tools::FileTool;
use crate::folders::{self, FolderListing, Roots};
use crate::shell::{self, ShellCall, Shells};
use crate::{Outcome, fs_scope};

/// `POST /api/machines/join`: a machine joins its owner's account with a code from the web app's
/// Machines page. The code works once, for 10 minutes.
#[derive(Serialize, Deserialize)]
pub struct Join {
    pub code: String,
    /// What the owner will see it as: 1 to 100 characters, trimmed.
    pub name: String,
    /// The machine's OS (`std::env::consts::OS`), at most 32 characters.
    pub os: String,
}

/// The answer to `Join`: the machine's id, and the token it opens its link with, which is never
/// shown again (the server keeps only its SHA-256).
#[derive(Serialize, Deserialize)]
pub struct Joined {
    pub machine_id: i64,
    pub token: String,
}

/// What a server writes to a machine's link.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToMachine {
    Request(Request),
}

/// What a machine writes to its link.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromMachine {
    Reply(Reply),
}

/// An `Op` as a server sends it, with the id its `Reply` names.
#[derive(Debug, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    #[serde(flatten)]
    pub op: Op,
}

/// The answer to the `Request` with this `id`.
#[derive(Debug, Serialize, Deserialize)]
pub struct Reply {
    pub id: u64,
    #[serde(flatten)]
    pub answer: Answer,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    /// The folder menu: a folder's subfolders; without `path`, the home folder's. Here and in
    /// `CheckFolders`, a path may start with `~` for the home folder (`folders::resolve_folder`).
    ListFolder { path: Option<String> },
    /// Before a chat's folders are stored: each as the OS resolves it, or why they can't be.
    CheckFolders { folders: Vec<String> },
    /// A file tool or `shell` call as the model wrote it, in the chat's `folders` (stored
    /// resolved). It answers `NeedsApproval` instead of running unless the user `approved` it,
    /// when `ask` (the tool's policy on the server is ask) or when its path (a shell's `cwd`) is
    /// protected (a name that usually holds secrets, or inside `.git`). The path is checked
    /// first, so a call that can't run is refused without asking anyone. `call_id` is the tool
    /// call's, which `Cancel` names.
    Run {
        call_id: String,
        folders: Vec<String>,
        tool: String,
        arguments: String,
        ask: bool,
        approved: bool,
    },
    /// Stop: kills the shell running for this tool call, with everything it started. Its `Run`
    /// then answers that it was stopped.
    Cancel { call_id: String },
    /// A chat's project instructions and skills, for its system prompt: the `AGENTS.md` (else
    /// `CLAUDE.md`) in each of its `folders` (stored resolved) and their parents within what this
    /// machine shares, and the skills in the folders themselves (`context`).
    LoadContext { folders: Vec<String> },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "answer", content = "value", rename_all = "snake_case")]
pub enum Answer {
    /// To `ListFolder`: the listing, or why not (a message for the client).
    Folders(Result<FolderListing, String>),
    /// To `CheckFolders`: the folders to store, or why not (a message for the client).
    Checked(Result<Vec<String>, String>),
    /// To `Run`: what the tool produced.
    Ran(Outcome),
    /// To `Run`: nothing ran; the user must allow the call first.
    NeedsApproval,
    /// To `Run`: nothing ran, and why (a message for the model): the call isn't one this machine
    /// can parse, or its path isn't allowed.
    Refused(String),
    /// To `Cancel`: whether a shell was running for that call (it is stopping now).
    Cancelled(bool),
    /// To `LoadContext`: what was found, or why not (a message for the client: a folder that
    /// isn't shared here).
    Context(Result<LoadedContext, String>),
}

/// What a machine serves from.
#[derive(Debug)]
pub struct Shared {
    /// The serving program's own directory (the server's data directory, or the machine's
    /// config directory), resolved: no chat folder holds it or is inside it, and no tool
    /// reaches it.
    pub data_dir: PathBuf,
    /// The folders chats may choose and work in.
    pub roots: Roots,
    /// The shells running here, for `Cancel`.
    pub shells: Shells,
}

impl Shared {
    pub fn new(data_dir: PathBuf, roots: Roots) -> Self {
        Self {
            data_dir,
            roots,
            shells: Shells::default(),
        }
    }
}

/// A `Run`'s call, parsed.
enum Call {
    File(FileTool),
    Shell(ShellCall),
}

/// `tool` called with `arguments`, parsed by the same code the server parsed it with. The error
/// is a message for the model.
fn parse_call(tool: &str, arguments: &str) -> Result<Call, String> {
    if let Some(file) = FileTool::parse(tool, arguments)? {
        return Ok(Call::File(file));
    }
    match ShellCall::parse(tool, arguments)? {
        Some(shell) => Ok(Call::Shell(shell)),
        None => Err("this machine doesn't have that tool; update director-machine".to_owned()),
    }
}

/// Answers `op` from `shared`. A `Run`'s folders, which the server sends with every call, must
/// still be shared: a server can't widen what this machine serves. Blocks: call it on a
/// blocking thread.
pub fn serve(op: Op, shared: &Shared) -> Answer {
    let data_dir = shared.data_dir.as_path();
    match op {
        Op::ListFolder { path } => {
            Answer::Folders(folders::list_folder(path.as_deref(), &shared.roots))
        }
        Op::CheckFolders { folders } => {
            Answer::Checked(folders::check(&folders, data_dir, &shared.roots))
        }
        Op::Run {
            call_id,
            folders,
            tool,
            arguments,
            ask,
            approved,
        } => {
            let call = match parse_call(&tool, &arguments) {
                Ok(call) => call,
                Err(why) => return Answer::Refused(why),
            };
            if let Some(folder) = folders
                .iter()
                .find(|folder| !shared.roots.allows(Path::new(folder)))
            {
                return Answer::Refused(folders::not_shared(folder));
            }
            let resolved = match &call {
                Call::File(file) if file.writes() => {
                    fs_scope::resolve_for_writing(&folders, data_dir, file.path())
                }
                Call::File(file) => fs_scope::resolve(&folders, data_dir, file.path()),
                Call::Shell(shell) => fs_scope::resolve(&folders, data_dir, &shell.cwd),
            };
            let scoped = match resolved {
                Ok(scoped) => scoped,
                Err(why) => return Answer::Refused(why),
            };
            if matches!(call, Call::Shell(_)) && !scoped.path().is_dir() {
                return Answer::Refused(format!("{} is not a folder", scoped.path().display()));
            }
            if (ask || scoped.is_protected()) && !approved {
                return Answer::NeedsApproval;
            }
            Answer::Ran(match call {
                Call::File(file) => file.run(&scoped, data_dir),
                Call::Shell(shell) => shell::run(&shell, scoped.path(), &shared.shells, &call_id),
            })
        }
        Op::Cancel { call_id } => Answer::Cancelled(shared.shells.cancel(&call_id)),
        Op::LoadContext { folders } => {
            Answer::Context(context::load(&folders, data_dir, &shared.roots))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    /// A chat folder `ws`, resolved, and what serves it: any folder, keeping the serving
    /// program's `data` directory beside it out of reach.
    fn tree() -> (tempfile::TempDir, PathBuf, Shared) {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("ws")).unwrap();
        fs::create_dir_all(root.path().join("data")).unwrap();
        let ws = dunce::canonicalize(root.path().join("ws")).unwrap();
        let data = Shared::new(
            dunce::canonicalize(root.path().join("data")).unwrap(),
            Roots::All,
        );
        (root, ws, data)
    }

    fn write(ws: &Path, path: &str, ask: bool, approved: bool) -> Op {
        Op::Run {
            call_id: "c1".to_owned(),
            folders: vec![ws.to_str().unwrap().to_owned()],
            tool: "write_file".to_owned(),
            arguments: serde_json::json!({ "path": path, "content": "x" }).to_string(),
            ask,
            approved,
        }
    }

    #[test]
    fn a_call_runs_only_once_its_path_is_allowed_and_any_asking_is_done() {
        let (_root, ws, data) = tree();
        let refused = |answer| match answer {
            Answer::Refused(why) => why,
            other => panic!("{other:?}"),
        };

        // A path outside the folders is refused before anyone is asked.
        let why = refused(serve(write(&ws, "../out.txt", true, false), &data));
        assert!(why.contains("outside the chat's folders"), "{why}");

        // Asking, by the server's policy or for a protected name, runs nothing.
        for (path, ask) in [("a.txt", true), (".env", false), (".git/config", false)] {
            let answer = serve(write(&ws, path, ask, false), &data);
            assert!(
                matches!(answer, Answer::NeedsApproval),
                "{path}: {answer:?}"
            );
            assert!(!ws.join(path).exists(), "{path}");
        }

        // Approved, or allowed and not protected, it runs.
        for (path, ask, approved) in [("a.txt", true, true), (".env", false, true)] {
            let answer = serve(write(&ws, path, ask, approved), &data);
            assert!(
                matches!(
                    answer,
                    Answer::Ran(Outcome {
                        is_error: false,
                        ..
                    })
                ),
                "{path}"
            );
            assert_eq!(fs::read_to_string(ws.join(path)).unwrap(), "x");
        }
        let answer = serve(write(&ws, "b.txt", false, false), &data);
        assert!(matches!(
            answer,
            Answer::Ran(Outcome {
                is_error: false,
                ..
            })
        ));

        // A call this machine can't parse is refused, whoever approved it.
        let mut bad = write(&ws, "a.txt", false, true);
        if let Op::Run { arguments, .. } = &mut bad {
            *arguments = "{}".to_owned();
        }
        assert!(refused(serve(bad, &data)).contains("missing field"));
        let mut unknown = write(&ws, "a.txt", false, true);
        if let Op::Run { tool, .. } = &mut unknown {
            *tool = "format_disk".to_owned();
        }
        assert!(refused(serve(unknown, &data)).contains("update director-machine"));

        // A folder the machine doesn't share is refused, whatever the server sends with the call.
        let elsewhere = Shared {
            roots: Roots::Under(vec![data.data_dir.parent().unwrap().join("other")]),
            ..data
        };
        let why = refused(serve(write(&ws, "c.txt", false, true), &elsewhere));
        assert!(why.contains("isn't shared on this machine"), "{why}");
        assert!(!ws.join("c.txt").exists());
    }

    #[test]
    fn requests_and_replies_cross_as_json_and_an_unknown_op_is_refused_when_read() {
        let request = Request {
            id: 7,
            op: Op::Run {
                call_id: "c1".to_owned(),
                folders: vec!["/w".to_owned()],
                tool: "read_file".to_owned(),
                arguments: r#"{"path":"a"}"#.to_owned(),
                ask: false,
                approved: true,
            },
        };
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            serde_json::json!({ "id": 7, "op": "run", "call_id": "c1", "folders": ["/w"],
                                "tool": "read_file", "arguments": "{\"path\":\"a\"}",
                                "ask": false, "approved": true })
        );
        for op in [
            Op::ListFolder { path: None },
            Op::CheckFolders {
                folders: vec!["/w".to_owned()],
            },
            Op::Cancel {
                call_id: "c1".to_owned(),
            },
            Op::LoadContext {
                folders: vec!["/w".to_owned()],
            },
            request.op,
        ] {
            let json = serde_json::to_string(&Request { id: 1, op }).unwrap();
            let back: Request = serde_json::from_str(&json).unwrap();
            assert_eq!(serde_json::to_string(&back).unwrap(), json);
        }
        let unknown = serde_json::json!({ "id": 2, "op": "format_disk" });
        assert!(serde_json::from_value::<Request>(unknown).is_err());
        // On the link, each is one message, tagged with its type.
        let written = ToMachine::Request(Request {
            id: 3,
            op: Op::ListFolder { path: None },
        });
        let json = serde_json::to_value(&written).unwrap();
        assert_eq!(
            json,
            serde_json::json!({ "type": "request", "id": 3, "op": "list_folder", "path": null })
        );
        let ToMachine::Request(back) = serde_json::from_value(json).unwrap();
        assert!(back.id == 3 && matches!(back.op, Op::ListFolder { path: None }));
        let unknown = serde_json::json!({ "type": "format", "id": 2 });
        assert!(serde_json::from_value::<ToMachine>(unknown).is_err());

        let reply = Reply {
            id: 7,
            answer: Answer::Ran(Outcome::ok("hi".to_owned())),
        };
        assert_eq!(
            serde_json::to_value(&reply).unwrap(),
            serde_json::json!({ "id": 7, "answer": "ran",
                                "value": { "output": "hi", "is_error": false } })
        );
        let json = serde_json::to_string(&FromMachine::Reply(reply)).unwrap();
        let FromMachine::Reply(reply) = serde_json::from_str(&json).unwrap();
        assert_eq!(reply.id, 7);
        assert!(matches!(&reply.answer, Answer::Ran(outcome) if outcome.output == "hi"));
        let listing = FolderListing {
            path: "/w".to_owned(),
            folders: vec!["src".to_owned()],
            truncated: false,
        };
        for answer in [
            Answer::Folders(Ok(listing)),
            Answer::Folders(Err("no".to_owned())),
            Answer::Checked(Ok(vec!["/w".to_owned()])),
            Answer::Checked(Err("no".to_owned())),
            reply.answer,
            Answer::NeedsApproval,
            Answer::Refused("no".to_owned()),
            Answer::Cancelled(true),
            Answer::Context(Ok(LoadedContext {
                instructions: vec![LoadedFile {
                    path: "/w/AGENTS.md".to_owned(),
                    text: "hi".to_owned(),
                    cut: false,
                }],
                skills: vec![SkillRef {
                    name: "n".to_owned(),
                    description: "d".to_owned(),
                    path: "/w/.agents/skills/n/SKILL.md".to_owned(),
                }],
                skipped: vec!["/w/x: no".to_owned()],
            })),
            Answer::Context(Err("no".to_owned())),
        ] {
            let json = serde_json::to_string(&Reply { id: 1, answer }).unwrap();
            let back: Reply = serde_json::from_str(&json).unwrap();
            assert_eq!(serde_json::to_string(&back).unwrap(), json);
        }
    }

    #[test]
    fn folder_ops_list_and_check_on_this_disk() {
        let (_root, ws, data) = tree();
        fs::create_dir(ws.join("src")).unwrap();
        let ws_str = ws.to_str().unwrap().to_owned();
        let Answer::Folders(Ok(listing)) = serve(
            Op::ListFolder {
                path: Some(ws_str.clone()),
            },
            &data,
        ) else {
            panic!("ws lists");
        };
        assert_eq!(listing.folders, ["src"]);
        let Answer::Checked(checked) = serve(
            Op::CheckFolders {
                folders: vec![ws_str, data.data_dir.to_str().unwrap().to_owned()],
            },
            &data,
        ) else {
            panic!("a check answers Checked");
        };
        assert!(checked.unwrap_err().contains("data directory"));
    }
}
