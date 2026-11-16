//! What a Director server asks of a machine (`Op`), what the machine answers (`Answer`), and
//! `serve`, which answers one on the disk of the machine it runs on. The server calls `serve` in
//! process for its own disk; the `director-machine` program calls it for a server elsewhere, over
//! the link it keeps open to that server (a WebSocket, `GET /api/machine/link`), where the two
//! exchange `ToMachine` and `FromMachine`, one JSON text message each. Each side parses what the
//! other sends: neither trusts the other's checks.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};

use crate::context::{self, LoadedContext};
#[cfg(test)]
use crate::context::{LoadedFile, SkillRef};
use crate::file_tools::FileTool;
use crate::folders::{self, FolderListing, Roots, SharedFolder};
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
    /// Drop model call `id` (`Op::Model`): closing its connection is the model server's cue to
    /// stop generating. Nothing answers it.
    Abort {
        id: u64,
    },
}

/// What a machine writes to its link as text. A model call's body goes in binary messages
/// instead (`body_frame`).
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromMachine {
    /// The first message on each link: what the machine shares and offers. `shares` is empty
    /// from a program too old to report them; it is for display only, since the machine checks
    /// every path itself.
    Hello {
        models: Option<Offered>,
        #[serde(default)]
        shares: Vec<SharedFolder>,
    },
    /// What the machine shares now, after its config changed under it (`director-machine
    /// share`, `unshare`, or an edit); none while the config doesn't parse. An older server
    /// skips it, as it skips any message it can't read.
    Changed {
        shares: Vec<SharedFolder>,
    },
    Reply(Reply),
    /// Model call `id`'s response began: its HTTP status, whether it is an event stream, and its
    /// `Retry-After` in seconds.
    Head {
        id: u64,
        status: u16,
        event_stream: bool,
        retry_after_secs: Option<u64>,
    },
    /// Model call `id` is over. `error`: it failed first, because the model server couldn't be
    /// reached (no `Head` came) or its reply broke off.
    End {
        id: u64,
        error: Option<String>,
    },
}

/// A model server a machine offers (`director-machine models`). Its address stays on the machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offered {
    /// Its context window in tokens, as `models --window` stated it; `None`: not stated.
    pub window: Option<u32>,
}

/// One of the two calls a server makes through a machine's model server (`models`).
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelCall {
    /// `GET {root}/models`.
    List,
    /// `POST {root}/chat/completions` with this JSON body, as the server built it. The machine
    /// checks that it is a JSON object and nothing more.
    Complete { body: String },
}

/// What a machine sends over its link, before it becomes a message: a `FromMachine` as text, or
/// part of a model call's body as a binary message (`body_frame`).
#[derive(Debug)]
pub enum Sent {
    Message(FromMachine),
    Body { id: u64, bytes: Vec<u8> },
}

/// A binary message carrying part of model call `id`'s body: the id (8 bytes, big-endian), then
/// the bytes.
pub fn body_frame(id: u64, bytes: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(8 + bytes.len());
    frame.extend_from_slice(&id.to_be_bytes());
    frame.extend_from_slice(bytes);
    frame
}

/// The id and bytes in a `body_frame`; `None` for one shorter than its id.
pub fn read_body_frame(frame: &[u8]) -> Option<(u64, &[u8])> {
    let (id, bytes) = frame.split_first_chunk::<8>()?;
    Some((u64::from_be_bytes(*id), bytes))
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
    /// A call to the model server the machine offers (`models`), answered with `Head`, body
    /// frames and `End`, or with `Refused` when it offers none (`serve`'s answer).
    Model { call: ModelCall },
    /// The folder menu's New folder: makes the folder `name` (one plain part) in `parent`, which
    /// must be served and is resolved as `ListFolder`'s path is. One level only; an existing
    /// folder is refused (`folders::make_folder`). Answered `Made`.
    MakeFolder { parent: String, name: String },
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
    /// To `MakeFolder`: the new folder as the OS resolves it, or why not (a message for the
    /// client).
    Made(Result<String, String>),
}

/// What a machine's owner set on it, which no server can change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limits {
    /// `director-machine shell off` makes this false: every shell call is refused.
    pub shell: bool,
}

impl Default for Limits {
    /// The shell on: what a machine did before there were limits, and what the server's own
    /// disk always does.
    fn default() -> Self {
        Self { shell: true }
    }
}

/// What a machine serves, and under what limits: one set, replaced whole.
#[derive(Debug)]
pub struct Serving {
    /// The folders chats may choose and work in.
    pub roots: Roots,
    pub limits: Limits,
}

/// What a machine serves from.
#[derive(Debug)]
pub struct Shared {
    /// The serving program's own directory (the server's data directory, or the machine's
    /// config directory), resolved: no chat folder holds it or is inside it, and no tool
    /// reaches it.
    pub data_dir: PathBuf,
    /// What it serves now, or why it serves nothing (`refuse_all`). Replaced whole (`reload`);
    /// each request takes it once, when it starts, and keeps that set.
    serving: RwLock<Result<Arc<Serving>, String>>,
    /// The shells running here, for `Cancel`.
    pub shells: Shells,
}

impl Shared {
    /// Serving `roots` with the shell on: the server's own disk, and tests.
    pub fn new(data_dir: PathBuf, roots: Roots) -> Self {
        Self::with_limits(data_dir, roots, Limits::default())
    }

    /// Serving `roots` under its owner's `limits`: the `director-machine` program.
    pub fn with_limits(data_dir: PathBuf, roots: Roots, limits: Limits) -> Self {
        Self {
            data_dir,
            serving: RwLock::new(Ok(Arc::new(Serving { roots, limits }))),
            shells: Shells::default(),
        }
    }

    /// What is served now, or why nothing is.
    pub fn serving(&self) -> Result<Arc<Serving>, String> {
        self.serving
            .read()
            .expect("the serving lock is never poisoned")
            .clone()
    }

    /// Serves `roots` under `limits` from now on. Requests already running keep the set they
    /// started with.
    pub fn reload(&self, roots: Roots, limits: Limits) {
        *self
            .serving
            .write()
            .expect("the serving lock is never poisoned") = Ok(Arc::new(Serving { roots, limits }));
    }

    /// Refuses everything but stopping a shell, saying `why` (a config that doesn't parse),
    /// until the next `reload`.
    pub fn refuse_all(&self, why: String) {
        *self
            .serving
            .write()
            .expect("the serving lock is never poisoned") = Err(why);
    }
}

/// Why a shell call is refused on a machine whose owner turned the shell off: for the model.
pub const SHELL_OFF: &str = "the shell is off on this machine: its owner turned it off there, \
                             and can turn it on with `director-machine shell on`; the file tools \
                             still work";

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
    // Stopping a shell is always allowed.
    if let Op::Cancel { call_id } = &op {
        return Answer::Cancelled(shared.shells.cancel(call_id));
    }
    // One set for the whole request, whatever a reload does meanwhile.
    let serving = match shared.serving() {
        Ok(serving) => serving,
        Err(why) => return refusal(op, why),
    };
    let roots = &serving.roots;
    let data_dir = shared.data_dir.as_path();
    match op {
        Op::ListFolder { path } => Answer::Folders(folders::list_folder(path.as_deref(), roots)),
        Op::CheckFolders { folders } => Answer::Checked(folders::check(&folders, data_dir, roots)),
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
            if matches!(call, Call::Shell(_)) && !serving.limits.shell {
                return Answer::Refused(SHELL_OFF.to_owned());
            }
            if let Some(folder) = folders
                .iter()
                .find(|folder| !roots.allows(Path::new(folder)))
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
        Op::LoadContext { folders } => Answer::Context(context::load(&folders, data_dir, roots)),
        // A machine that offers a model server answers these before they get here.
        Op::Model { .. } => Answer::Refused(
            "this machine offers no models; run `director-machine models <url>` there".to_owned(),
        ),
        Op::MakeFolder { parent, name } => {
            Answer::Made(folders::make_folder(&parent, &name, data_dir, roots))
        }
    }
}

/// The answer to `op` from a machine that serves nothing now (`Shared::refuse_all`), saying
/// `why`.
fn refusal(op: Op, why: String) -> Answer {
    match op {
        Op::ListFolder { .. } => Answer::Folders(Err(why)),
        Op::CheckFolders { .. } => Answer::Checked(Err(why)),
        Op::LoadContext { .. } => Answer::Context(Err(why)),
        Op::MakeFolder { .. } => Answer::Made(Err(why)),
        Op::Run { .. } | Op::Cancel { .. } | Op::Model { .. } => Answer::Refused(why),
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
        data.reload(
            Roots::Under(vec![data.data_dir.parent().unwrap().join("other")]),
            Limits::default(),
        );
        let why = refused(serve(write(&ws, "c.txt", false, true), &data));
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
            Op::MakeFolder {
                parent: "/w".to_owned(),
                name: "repo".to_owned(),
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
        let Ok(ToMachine::Request(back)) = serde_json::from_value(json) else {
            panic!("a request");
        };
        assert!(back.id == 3 && matches!(back.op, Op::ListFolder { path: None }));
        let unknown = serde_json::json!({ "type": "format", "id": 2 });
        assert!(serde_json::from_value::<ToMachine>(unknown).is_err());
        let complete = ToMachine::Request(Request {
            id: 4,
            op: Op::Model {
                call: ModelCall::Complete {
                    body: r#"{"model":"m"}"#.to_owned(),
                },
            },
        });
        for written in [
            complete,
            ToMachine::Request(Request {
                id: 5,
                op: Op::Model {
                    call: ModelCall::List,
                },
            }),
            ToMachine::Abort { id: 4 },
        ] {
            let json = serde_json::to_string(&written).unwrap();
            let back: ToMachine = serde_json::from_str(&json).unwrap();
            assert_eq!(serde_json::to_string(&back).unwrap(), json);
        }
        let shares = vec![
            SharedFolder {
                path: "/home/ann".to_owned(),
                whole_drive: false,
            },
            SharedFolder {
                path: "/".to_owned(),
                whole_drive: true,
            },
        ];
        for sent in [
            FromMachine::Hello {
                models: Some(Offered {
                    window: Some(32_768),
                }),
                shares: shares.clone(),
            },
            FromMachine::Hello {
                models: None,
                shares: vec![],
            },
            FromMachine::Changed { shares },
            FromMachine::Changed { shares: vec![] },
            FromMachine::Head {
                id: 4,
                status: 429,
                event_stream: false,
                retry_after_secs: Some(7),
            },
            FromMachine::End {
                id: 4,
                error: Some("reset".to_owned()),
            },
        ] {
            let json = serde_json::to_string(&sent).unwrap();
            let back: FromMachine = serde_json::from_str(&json).unwrap();
            assert_eq!(serde_json::to_string(&back).unwrap(), json);
        }
        // An older program's hello reports no shares.
        let old = serde_json::json!({ "type": "hello", "models": null });
        assert!(matches!(
            serde_json::from_value(old).unwrap(),
            FromMachine::Hello { models: None, shares } if shares.is_empty()
        ));
        // A model call's body: its id, then its bytes; too short to hold an id, it is refused.
        let frame = body_frame(0x0102_0304_0506_0708, b"data: {}\n\n");
        assert_eq!(&frame[..8], &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(
            read_body_frame(&frame),
            Some((0x0102_0304_0506_0708, &b"data: {}\n\n"[..]))
        );
        assert_eq!(read_body_frame(&body_frame(9, b"")), Some((9, &b""[..])));
        assert_eq!(read_body_frame(&[0; 7]), None);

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
        let Ok(FromMachine::Reply(reply)) = serde_json::from_str(&json) else {
            panic!("a reply");
        };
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
            Answer::Made(Ok("/w/repo".to_owned())),
            Answer::Made(Err("no".to_owned())),
        ] {
            let json = serde_json::to_string(&Reply { id: 1, answer }).unwrap();
            let back: Reply = serde_json::from_str(&json).unwrap();
            assert_eq!(serde_json::to_string(&back).unwrap(), json);
        }
    }

    #[test]
    fn with_the_shell_off_a_shell_call_is_refused_and_the_file_tools_still_run() {
        let (_root, ws, data) = tree();
        fs::write(ws.join("a.txt"), "hi").unwrap();
        let run = |tool: &str, arguments: serde_json::Value| Op::Run {
            call_id: "c1".to_owned(),
            folders: vec![ws.to_str().unwrap().to_owned()],
            tool: tool.to_owned(),
            arguments: arguments.to_string(),
            ask: false,
            approved: true,
        };
        let shell = || run("shell", serde_json::json!({ "command": "echo ran" }));
        let read = || run("read_file", serde_json::json!({ "path": "a.txt" }));
        assert!(matches!(
            serve(shell(), &data),
            Answer::Ran(Outcome {
                is_error: false,
                ..
            })
        ));
        // Off, even approved: refused, saying how to turn it back on; nothing runs.
        data.reload(Roots::All, Limits { shell: false });
        match serve(shell(), &data) {
            Answer::Refused(why) => assert!(why.contains("director-machine shell on"), "{why}"),
            other => panic!("{other:?}"),
        }
        match serve(read(), &data) {
            Answer::Ran(outcome) => assert!(outcome.output.contains("hi"), "{outcome:?}"),
            other => panic!("{other:?}"),
        }
        // On again, with no restart.
        data.reload(Roots::All, Limits::default());
        assert!(matches!(serve(shell(), &data), Answer::Ran(_)));
    }

    #[test]
    fn a_reload_applies_to_the_next_request_and_a_refusal_to_all_but_stopping() {
        let (_root, ws, data) = tree();
        let ws_str = ws.to_str().unwrap().to_owned();
        let list = |data: &Shared| {
            let op = Op::ListFolder {
                path: Some(ws_str.clone()),
            };
            match serve(op, data) {
                Answer::Folders(listed) => listed.map(|listing| listing.path),
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(list(&data), Ok(ws_str.clone()));
        // A request takes the set it starts with: one taken before the reload keeps serving ws.
        let before = data.serving().unwrap();
        data.reload(Roots::Under(vec![]), Limits::default());
        assert!(before.roots.allows(&ws));
        assert!(list(&data).unwrap_err().contains("isn't shared"));
        data.reload(Roots::Under(vec![ws.clone()]), Limits::default());
        assert_eq!(list(&data), Ok(ws_str.clone()));

        // A config that doesn't parse: everything that touches the disk says why, until a reload.
        let why = "machine.json is malformed".to_owned();
        data.refuse_all(why.clone());
        let ops = || {
            vec![
                Op::ListFolder { path: None },
                Op::CheckFolders {
                    folders: vec![ws_str.clone()],
                },
                write(&ws, "a.txt", false, true),
                Op::LoadContext {
                    folders: vec![ws_str.clone()],
                },
                Op::MakeFolder {
                    parent: ws_str.clone(),
                    name: "repo".to_owned(),
                },
            ]
        };
        for op in ops() {
            let answer = serve(op, &data);
            let said = match &answer {
                Answer::Folders(Err(said))
                | Answer::Checked(Err(said))
                | Answer::Refused(said)
                | Answer::Context(Err(said))
                | Answer::Made(Err(said)) => said,
                other => panic!("{other:?}"),
            };
            assert_eq!(said, &why);
        }
        assert!(!ws.join("a.txt").exists() && !ws.join("repo").exists());
        // Stopping a shell still answers.
        let cancel = Op::Cancel {
            call_id: "c1".to_owned(),
        };
        assert!(matches!(serve(cancel, &data), Answer::Cancelled(false)));
        data.reload(Roots::Under(vec![ws.clone()]), Limits::default());
        assert_eq!(list(&data), Ok(ws_str));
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
        // New folder: made in a served folder, refused in the data directory.
        let made = |parent: &Path| {
            let op = Op::MakeFolder {
                parent: parent.to_str().unwrap().to_owned(),
                name: "repo".to_owned(),
            };
            match serve(op, &data) {
                Answer::Made(made) => made,
                other => panic!("{other:?}"),
            }
        };
        let repo = ws.join("repo");
        assert_eq!(made(&ws), Ok(repo.to_str().unwrap().to_owned()));
        assert!(repo.is_dir());
        assert!(made(&data.data_dir).unwrap_err().contains("data directory"));
        assert!(!data.data_dir.join("repo").exists());
    }
}
