//! What a Director server asks of a machine (`Op`), what the machine answers (`Answer`), and
//! `serve`, which answers one on the disk of the machine it runs on. The server calls `serve` in
//! process for its own disk; the `director-machine` program will call it for a server elsewhere.

use std::path::Path;

use crate::file_tools::FileTool;
use crate::folders::{self, FolderListing};
use crate::{Outcome, fs_scope};

#[derive(Debug)]
pub enum Op {
    /// The folder menu: a folder's subfolders; without `path`, the home folder's.
    ListFolder { path: Option<String> },
    /// Before a chat's folders are stored: each as the OS resolves it, or why they can't be.
    CheckFolders { folders: Vec<String> },
    /// A file tool call as the model wrote it, in the chat's `folders` (stored resolved). It
    /// answers `NeedsApproval` instead of running unless the user `approved` it, when `ask` (the
    /// tool's policy on the server is ask) or when its path is protected (a name that usually
    /// holds secrets, or inside `.git`). The path is checked first, so a call that can't run is
    /// refused without asking anyone.
    Run {
        folders: Vec<String>,
        tool: String,
        arguments: String,
        ask: bool,
        approved: bool,
    },
}

#[derive(Debug)]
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
}

/// Answers `op`. `data_dir` is the serving program's own directory, resolved: no folder may hold
/// it or be inside it, and no tool reaches it. Blocks: call it on a blocking thread.
pub fn serve(op: Op, data_dir: &Path) -> Answer {
    match op {
        Op::ListFolder { path } => Answer::Folders(folders::list_folder(path.as_deref())),
        Op::CheckFolders { folders } => Answer::Checked(folders::check(&folders, data_dir)),
        Op::Run {
            folders,
            tool,
            arguments,
            ask,
            approved,
        } => {
            let file = match FileTool::parse(&tool, &arguments) {
                Ok(Some(file)) => file,
                Ok(None) => {
                    return Answer::Refused(
                        "this machine doesn't have that tool; update director-machine".to_owned(),
                    );
                }
                Err(why) => return Answer::Refused(why),
            };
            let resolved = if file.writes() {
                fs_scope::resolve_for_writing(&folders, data_dir, file.path())
            } else {
                fs_scope::resolve(&folders, data_dir, file.path())
            };
            let scoped = match resolved {
                Ok(scoped) => scoped,
                Err(why) => return Answer::Refused(why),
            };
            if (ask || scoped.is_protected()) && !approved {
                return Answer::NeedsApproval;
            }
            Answer::Ran(file.run(&scoped, data_dir))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;

    /// A chat folder `ws` and the serving program's `data` directory beside it, both resolved.
    fn tree() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("ws")).unwrap();
        fs::create_dir_all(root.path().join("data")).unwrap();
        let ws = dunce::canonicalize(root.path().join("ws")).unwrap();
        let data = dunce::canonicalize(root.path().join("data")).unwrap();
        (root, ws, data)
    }

    fn write(ws: &Path, path: &str, ask: bool, approved: bool) -> Op {
        Op::Run {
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
                folders: vec![ws_str, data.to_str().unwrap().to_owned()],
            },
            &data,
        ) else {
            panic!("a check answers Checked");
        };
        assert!(checked.unwrap_err().contains("data directory"));
    }
}
