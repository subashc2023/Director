//! Folders: the directories on a machine a chat works in. A chat that holds one gets the file
//! tools, held to its folders (`fs_scope`). This module checks a chat's folders before they are
//! stored, and lists a folder's subfolders and makes new ones for the web UI's folder menu.

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf, Prefix};

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::fs_scope;

/// Most folders a chat holds. Each tool call checks its path against every one.
pub const MAX_FOLDERS: usize = 16;
/// How `make_folder`'s answer for a folder that's already there ends, so a server can tell it
/// from the other refusals.
pub const ALREADY_EXISTS: &str = "already exists";
/// Most subfolder names one listing returns.
const MAX_LISTED: usize = 1000;
/// Longest name a new folder takes, in bytes: within what ext4 (255 bytes) and NTFS (255 UTF-16
/// units) hold.
const MAX_NAME_BYTES: usize = 255;

#[derive(Debug, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct FolderListing {
    /// The folder as the OS resolves it: links and `..` followed, in the letter case on disk.
    pub path: String,
    /// The names of its subfolders and of its links to folders, sorted ignoring case; at most
    /// 1,000. A name that isn't valid Unicode is left out: a chat can't hold such a folder.
    pub folders: Vec<String>,
    /// Whether subfolders after the first 1,000 were left out.
    pub truncated: bool,
}

/// A folder a machine shares, as it tells its server (`Hello`, `Changed`), for the web to show.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct SharedFolder {
    /// As the OS resolved it when it was shared.
    pub path: String,
    /// It is a filesystem root: a whole drive, or `/`.
    pub whole_drive: bool,
}

impl SharedFolder {
    pub fn of(root: &Path) -> Self {
        Self {
            path: root.to_string_lossy().into_owned(),
            whole_drive: root.parent().is_none(),
        }
    }
}

/// Which folders a machine serves.
#[derive(Debug, Clone)]
pub enum Roots {
    /// Any local folder: the server's own disk.
    All,
    /// Only folders under these, which the machine's owner shared (`director-machine share`),
    /// each as the OS resolved it.
    Under(Vec<PathBuf>),
}

impl Roots {
    /// Whether `path`, resolved, is served. A refusal is `not_shared`.
    pub(crate) fn allows(&self, path: &Path) -> bool {
        match self {
            Roots::All => true,
            Roots::Under(roots) => roots.iter().any(|root| path.starts_with(root)),
        }
    }
}

/// Why `path` isn't served, for the client or the model.
pub(crate) fn not_shared(path: &str) -> String {
    format!(
        "{path} isn't shared on this machine; share it there with `director-machine share <folder>`"
    )
}

/// The folder's subfolders, to pick a chat's folders from; without `raw`, the home folder's (or
/// the first shared root's, when the home folder isn't shared). Refused, with a message for the
/// client: a relative path, a network share or device path, a missing folder or not a folder, a
/// folder `roots` doesn't serve, and a folder that can't be read. Reads the filesystem.
pub(crate) fn list_folder(raw: Option<&str>, roots: &Roots) -> Result<FolderListing, String> {
    let home;
    let raw = match raw {
        Some(raw) => raw,
        None => {
            let found = std::env::home_dir().ok_or("the daemon's user has no home folder")?;
            home = match roots {
                Roots::All => found,
                Roots::Under(shared) => {
                    let home_shared = path_str(&found)
                        .and_then(resolve_folder)
                        .is_ok_and(|home| roots.allows(&home));
                    if home_shared {
                        found
                    } else {
                        shared.first().cloned().ok_or(
                            "this machine shares no folders; share one there with \
                             `director-machine share <folder>`",
                        )?
                    }
                }
            };
            path_str(&home)?
        }
    };
    let path = resolve_shared(raw, roots)?;
    let cant_read = |err: std::io::Error| format!("{} can't be read: {err}", path.display());
    let mut folders = Vec::new();
    for entry in std::fs::read_dir(&path).map_err(cant_read)? {
        let entry = entry.map_err(cant_read)?;
        let kind = entry.file_type().map_err(cant_read)?;
        // A link is followed, as a file manager shows it; a chat that picks one stores where it
        // leads (`check`).
        if !(kind.is_dir() || (kind.is_symlink() && entry.path().is_dir())) {
            continue;
        }
        if let Ok(name) = entry.file_name().into_string() {
            folders.push(name);
        }
    }
    folders.sort_by_cached_key(|name| (name.to_lowercase(), name.clone()));
    let truncated = folders.len() > MAX_LISTED;
    folders.truncate(MAX_LISTED);
    Ok(FolderListing {
        path: unicode(path, raw)?,
        folders,
        truncated,
    })
}

/// The folders to store for a chat asked to hold `raw`, or why they can't be (a message for
/// the client): each as the OS resolves it, in the order given. Refused: more than 16, a
/// relative path, a network share or device path, a missing folder or not a folder, a folder
/// `roots` doesn't serve, a filesystem root, the same folder twice, one inside another, and the
/// daemon's `data_dir` (resolved), anything inside it or anything holding it. Reads the
/// filesystem.
pub(crate) fn check(raw: &[String], data_dir: &Path, roots: &Roots) -> Result<Vec<String>, String> {
    if raw.len() > MAX_FOLDERS {
        return Err(format!(
            "a chat holds at most {MAX_FOLDERS} folders, not {}",
            raw.len()
        ));
    }
    let mut resolved: Vec<PathBuf> = Vec::with_capacity(raw.len());
    for given in raw {
        let path = resolve_shared(given, roots)?;
        if path.parent().is_none() {
            return Err(format!("{given} is a filesystem root"));
        }
        if data_dir.starts_with(&path) || path.starts_with(data_dir) {
            return Err(format!(
                "{given} holds or is inside the daemon's data directory, where its keys and \
                 database live"
            ));
        }
        for earlier in &resolved {
            if path == *earlier {
                return Err(format!("{} is chosen twice", path.display()));
            }
            if path.starts_with(earlier) || earlier.starts_with(&path) {
                return Err(format!(
                    "{} and {} overlap: one is inside the other",
                    earlier.display(),
                    path.display()
                ));
            }
        }
        resolved.push(path);
    }
    resolved
        .into_iter()
        .zip(raw)
        .map(|(path, given)| unicode(path, given))
        .collect()
}

/// The folder menu's New folder: makes the folder `name` in `parent` and returns it as the OS
/// resolves it, or why it can't (a message for the client). `parent` is resolved as
/// `list_folder`'s path is, must be served, and must not be or be inside `data_dir` (a parent
/// holding it is fine: a new, empty folder can't hold it). `name` is one plain part
/// (`check_name`). One level only, and an existing folder is refused, so two requests can't both
/// make it. The made folder is resolved again and must still be served; if a link swapped into
/// `parent` since the check led elsewhere, the empty folder stays and the answer is that it isn't
/// shared (the same limit as `fs_scope`'s). Writes the filesystem.
pub(crate) fn make_folder(
    parent: &str,
    name: &str,
    data_dir: &Path,
    roots: &Roots,
) -> Result<String, String> {
    check_name(name)?;
    let parent_path = resolve_folder(parent)?;
    if !roots.allows(&parent_path) {
        return Err(not_shared(parent));
    }
    if parent_path.starts_with(data_dir) {
        return Err(format!(
            "{parent} is or is inside the daemon's data directory, where its keys and database live"
        ));
    }
    let path = parent_path.join(name);
    std::fs::create_dir(&path).map_err(|err| match err.kind() {
        std::io::ErrorKind::AlreadyExists => format!("{} {ALREADY_EXISTS}", path.display()),
        _ => format!("{} can't be made: {err}", path.display()),
    })?;
    let made = dunce::canonicalize(&path).map_err(|err| format!("{}: {err}", path.display()))?;
    if !is_local(&made) || !roots.allows(&made) || made.starts_with(data_dir) {
        return Err(not_shared(&made.display().to_string()));
    }
    unicode(made, name)
}

/// Why `name` can't be a new folder's name, if it can't: empty, `.` or `..`; a separator (`/`,
/// and `\` on Windows) or a control character; over 255 bytes; or a name the OS wouldn't create
/// as given (`fs_scope::is_creatable`: on Windows a device name, a trailing dot or space, `:`).
fn check_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("a new folder needs a name".to_owned());
    }
    if name == "." || name == ".." {
        return Err(format!("{name} isn't a folder's name"));
    }
    if name
        .chars()
        .any(|c| std::path::is_separator(c) || c.is_control())
    {
        return Err(format!(
            "{name:?} has a separator or a control character; a new folder's name is one plain part"
        ));
    }
    if name.len() > MAX_NAME_BYTES {
        return Err(format!(
            "a folder's name is at most {MAX_NAME_BYTES} bytes, not {}",
            name.len()
        ));
    }
    if !fs_scope::is_creatable(OsStr::new(name)) {
        return Err(format!("{name} isn't a name the OS can create as given"));
    }
    Ok(())
}

/// `path` as a `&str`, or why it can't be one.
fn path_str(path: &Path) -> Result<&str, String> {
    path.to_str()
        .ok_or_else(|| format!("{} isn't valid Unicode", path.display()))
}

/// `raw` as the OS resolves it, if it is an existing local folder; otherwise why not (a
/// message for the client). A `~` at its start, alone or before a separator, is the home folder
/// of the user this runs as (`~name` stays a relative path). `director-machine share` resolves a
/// root with it.
pub fn resolve_folder(raw: &str) -> Result<PathBuf, String> {
    let expanded = expand_home(raw)?;
    let given = expanded.as_path();
    if !given.is_absolute() {
        return Err(format!("{raw} is not an absolute path"));
    }
    // Before anything touches the disk: opening `\\host\share` makes Windows sign in to `host`.
    if !is_local(given) {
        return Err(format!("{raw} is a network share or device path"));
    }
    let path = dunce::canonicalize(given).map_err(|err| match err.kind() {
        std::io::ErrorKind::NotFound => format!("{raw} does not exist"),
        _ => format!("{raw}: {err}"),
    })?;
    // Checked again as resolved: a mapped drive or a link can lead to a share.
    if !is_local(&path) {
        return Err(format!("{raw} leads to a network share or device path"));
    }
    #[cfg(target_os = "linux")]
    if fs_scope::is_kernel_path(&path) {
        return Err(format!(
            "{raw} is in /proc, /sys or /dev, which no folder may hold"
        ));
    }
    if !path.is_dir() {
        return Err(format!("{raw} is not a folder"));
    }
    Ok(path)
}

/// `raw` with a leading `~` as the home folder.
fn expand_home(raw: &str) -> Result<PathBuf, String> {
    Ok(match raw.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(std::path::is_separator) => {
            let home = std::env::home_dir().ok_or("there is no home folder for ~ to stand for")?;
            // Joining a path that starts with a separator would replace the home folder.
            home.join(rest.trim_start_matches(std::path::is_separator))
        }
        _ => PathBuf::from(raw),
    })
}

/// `raw` as `resolve_folder` resolves it, if `roots` serves that; otherwise `not_shared`. A path
/// that can't be resolved gets the reason only when it is shared as written (no `..`): outside,
/// it is answered as not shared whatever the reason, so the answer says nothing of what is
/// there, whether a path exists or is a folder.
pub(crate) fn resolve_shared(raw: &str, roots: &Roots) -> Result<PathBuf, String> {
    match resolve_folder(raw) {
        Ok(path) if roots.allows(&path) => Ok(path),
        Ok(_) => Err(not_shared(raw)),
        Err(why) => {
            let inside = expand_home(raw).is_ok_and(|written| {
                !written
                    .components()
                    .any(|part| part == Component::ParentDir)
                    && roots.allows(&written)
            });
            Err(if inside { why } else { not_shared(raw) })
        }
    }
}

/// `path` as a string, for the API and the database.
fn unicode(path: PathBuf, given: &str) -> Result<String, String> {
    path.into_os_string()
        .into_string()
        .map_err(|_| format!("{given} resolves to a path that isn't valid Unicode"))
}

/// No prefix (Unix), or a drive letter (Windows); not a share (`\\server\share`) or a device.
pub(crate) fn is_local(path: &Path) -> bool {
    match path.components().next() {
        Some(Component::Prefix(prefix)) => {
            matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        }
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    /// A temporary tree: `root/data` stands in for the daemon's data directory, and `root/a`,
    /// `root/a/inner` and `root/b` are folders a chat may hold.
    struct Tree {
        root: tempfile::TempDir,
        data: PathBuf,
    }

    impl Tree {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            for dir in ["data/inside", "a/inner", "b"] {
                fs::create_dir_all(root.path().join(dir)).unwrap();
            }
            fs::write(root.path().join("a/file.txt"), "not a folder").unwrap();
            let data = dunce::canonicalize(root.path().join("data")).unwrap();
            Self { root, data }
        }

        /// `rel` under the tree, as given (not resolved).
        fn given(&self, rel: &str) -> String {
            self.root.path().join(rel).to_str().unwrap().to_owned()
        }

        /// `rel` under the tree, as a chat stores it.
        fn resolved(&self, rel: &str) -> String {
            dunce::canonicalize(self.root.path().join(rel))
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned()
        }

        fn check(&self, folders: &[String]) -> Result<Vec<String>, String> {
            check(folders, &self.data, &Roots::All)
        }
    }

    #[test]
    fn folders_are_stored_resolved_in_the_order_given() {
        let tree = Tree::new();
        let roundabout = format!("{}/../b", tree.given("a"));
        assert_eq!(
            tree.check(&[roundabout, tree.given("a")]),
            Ok(vec![tree.resolved("b"), tree.resolved("a")])
        );
        assert_eq!(tree.check(&[]), Ok(vec![]));
    }

    #[test]
    fn every_refused_folder_says_why() {
        let tree = Tree::new();
        let a = tree.given("a");
        let root = tree.root.path().ancestors().last().unwrap();
        let mut refused = vec![
            (
                "a relative path",
                vec!["a".to_owned()],
                "not an absolute path",
            ),
            (
                "a missing folder",
                vec![tree.given("nope")],
                "does not exist",
            ),
            ("a file", vec![tree.given("a/file.txt")], "not a folder"),
            (
                "a filesystem root",
                vec![root.to_str().unwrap().to_owned()],
                "filesystem root",
            ),
            (
                "the same folder twice",
                vec![a.clone(), format!("{a}/.")],
                "chosen twice",
            ),
            (
                "one inside another",
                vec![a.clone(), tree.given("a/inner")],
                "one is inside the other",
            ),
            (
                "one holding another",
                vec![tree.given("a/inner"), a.clone()],
                "one is inside the other",
            ),
            (
                "the data directory",
                vec![tree.given("data")],
                "data directory",
            ),
            (
                "one inside the data directory",
                vec![tree.given("data/inside")],
                "data directory",
            ),
            (
                "one holding the data directory",
                vec![tree.given("")],
                "data directory",
            ),
        ];
        if cfg!(windows) {
            refused.push((
                "a network share",
                vec![r"\\server\share\dir".to_owned()],
                "network share or device path",
            ));
            refused.push((
                "a device path",
                vec![r"\\.\PhysicalDrive0".to_owned()],
                "network share or device path",
            ));
        }
        for (why, folders, says) in refused {
            let err = tree.check(&folders).unwrap_err();
            assert!(err.contains(says), "{why}: {err}");
        }
    }

    #[test]
    fn a_chat_holds_at_most_16_folders() {
        let tree = Tree::new();
        let many: Vec<String> = (0..=MAX_FOLDERS)
            .map(|i| {
                let rel = format!("many/{i}");
                fs::create_dir_all(tree.root.path().join(&rel)).unwrap();
                tree.given(&rel)
            })
            .collect();
        assert_eq!(
            tree.check(&many[..MAX_FOLDERS]).map(|stored| stored.len()),
            Ok(MAX_FOLDERS)
        );
        let err = tree.check(&many).unwrap_err();
        assert!(err.contains("at most 16"), "{err}");
    }

    #[test]
    fn a_listing_has_the_subfolders_sorted_ignoring_case() {
        let tree = Tree::new();
        for dir in ["b/Zeta", "b/alpha", "b/Beta"] {
            fs::create_dir(tree.root.path().join(dir)).unwrap();
        }
        fs::write(tree.root.path().join("b/file.txt"), "not a folder").unwrap();
        let roundabout = format!("{}/../b", tree.given("a"));
        let listing = list_folder(Some(&roundabout), &Roots::All).unwrap();
        assert_eq!(listing.path, tree.resolved("b"));
        assert_eq!(listing.folders, ["alpha", "Beta", "Zeta"]);
        assert!(!listing.truncated);
        // A root can be listed, though a chat can't hold it.
        let root = tree.root.path().ancestors().last().unwrap();
        assert!(list_folder(Some(root.to_str().unwrap()), &Roots::All).is_ok());
    }

    #[test]
    fn a_listing_stops_at_1000_and_says_so() {
        let tree = Tree::new();
        for i in 0..=MAX_LISTED {
            fs::create_dir(tree.root.path().join(format!("b/{i:04}"))).unwrap();
        }
        let listing = list_folder(Some(&tree.given("b")), &Roots::All).unwrap();
        assert_eq!(listing.folders.len(), MAX_LISTED);
        assert_eq!(listing.folders.last().map(String::as_str), Some("0999"));
        assert!(listing.truncated);
    }

    #[test]
    fn without_a_path_the_home_folder_is_listed() {
        let home = dunce::canonicalize(std::env::home_dir().unwrap()).unwrap();
        assert_eq!(
            list_folder(None, &Roots::All).unwrap().path,
            home.to_str().unwrap().to_owned()
        );
    }

    #[test]
    fn a_tilde_at_the_start_is_the_home_folder() {
        let home = dunce::canonicalize(std::env::home_dir().unwrap()).unwrap();
        let mut typed = vec!["~", "~/", "~//"];
        if cfg!(windows) {
            typed.extend([r"~\", r"~\/"]);
        }
        for raw in typed {
            assert_eq!(resolve_folder(raw), Ok(home.clone()), "{raw}");
        }
        let listing = list_folder(Some("~/"), &Roots::All).unwrap();
        assert_eq!(listing.path, home.to_str().unwrap());
        if let Some(name) = listing.folders.first() {
            assert_eq!(
                resolve_folder(&format!("~/{name}")),
                Ok(dunce::canonicalize(home.join(name)).unwrap())
            );
        }
        // `~` before a name isn't the home folder: `~name` stays a relative path.
        let err = resolve_folder("~nope").unwrap_err();
        assert!(err.contains("not an absolute path"), "{err}");
    }

    #[test]
    fn a_machine_serves_only_the_folders_its_owner_shared() {
        let tree = Tree::new();
        let shared = Roots::Under(vec![
            dunce::canonicalize(tree.root.path().join("a")).unwrap(),
        ]);
        // Inside a shared root: listed and checked as usual.
        let inner = tree.given("a/inner");
        assert_eq!(
            list_folder(Some(&tree.given("a")), &shared)
                .unwrap()
                .folders,
            ["inner"]
        );
        assert_eq!(
            check(std::slice::from_ref(&inner), &tree.data, &shared),
            Ok(vec![tree.resolved("a/inner")])
        );
        // Outside, or reached from inside with `..`: refused, saying how to share it.
        let outside = [tree.given("b"), format!("{inner}/../../b")];
        for path in &outside {
            let err = list_folder(Some(path), &shared).unwrap_err();
            assert!(
                err.contains("isn't shared on this machine"),
                "{path}: {err}"
            );
            let err = check(std::slice::from_ref(path), &tree.data, &shared).unwrap_err();
            assert!(
                err.contains("isn't shared on this machine"),
                "{path}: {err}"
            );
        }
        // Outside, a folder that doesn't exist is answered as one that does: the answer says
        // nothing of what is outside.
        for path in [tree.given("missing"), format!("{inner}/../../missing")] {
            assert_eq!(
                list_folder(Some(&path), &shared).unwrap_err(),
                not_shared(&path),
                "{path}"
            );
            assert_eq!(
                check(std::slice::from_ref(&path), &tree.data, &shared).unwrap_err(),
                not_shared(&path),
                "{path}"
            );
        }
        // Inside, it still says what is wrong.
        let err =
            list_folder(Some(&format!("{}/missing", tree.resolved("a"))), &shared).unwrap_err();
        assert!(err.contains("does not exist"), "{err}");
        // With no path, the home folder isn't shared here, so the first root is listed; a
        // machine sharing nothing says so.
        assert_eq!(list_folder(None, &shared).unwrap().path, tree.resolved("a"));
        let err = list_folder(None, &Roots::Under(vec![])).unwrap_err();
        assert!(err.contains("shares no folders"), "{err}");
    }

    #[test]
    fn a_new_folder_is_made_one_level_inside_what_is_shared() {
        let tree = Tree::new();
        let shared = Roots::Under(vec![
            dunce::canonicalize(tree.root.path().join("a")).unwrap(),
        ]);
        // Made in its parent as resolved; a `..` that stays inside the share is fine.
        let roundabout = format!("{}/../inner", tree.given("a/inner"));
        assert_eq!(
            make_folder(&roundabout, "repo", &tree.data, &shared),
            Ok(tree.resolved("a/inner/repo"))
        );
        assert!(tree.root.path().join("a/inner/repo").is_dir());
        // Spaces, Unicode and dots inside a name are kept as given.
        assert_eq!(
            make_folder(&tree.given("a"), "my repo ü.v2", &tree.data, &shared),
            Ok(tree.resolved("a/my repo ü.v2"))
        );
        // An existing folder is refused, so a second click makes nothing.
        let err = make_folder(&tree.given("a/inner"), "repo", &tree.data, &shared).unwrap_err();
        assert!(err.contains("already exists"), "{err}");
        // A parent holding the data directory is fine, as the home folder holds the program's.
        assert_eq!(
            make_folder(&tree.given(""), "c", &tree.data, &Roots::All),
            Ok(tree.resolved("c"))
        );
        // The longest name. (Under `Roots::All`: in a temp folder on Windows, the whole path
        // passes 260 characters, which the OS then gives in its `\\?\` form.)
        let longest = "x".repeat(MAX_NAME_BYTES);
        assert_eq!(
            make_folder(&tree.given("b"), &longest, &tree.data, &Roots::All),
            Ok(tree.resolved(&format!("b/{longest}")))
        );
    }

    #[test]
    fn every_refused_new_folder_says_why_and_makes_nothing() {
        let tree = Tree::new();
        let shared = Roots::Under(vec![
            dunce::canonicalize(tree.root.path().join("a")).unwrap(),
        ]);
        let a = tree.given("a");
        let mut refused = vec![
            ("an empty name", a.clone(), String::new(), "needs a name"),
            (".", a.clone(), ".".to_owned(), "isn't a folder's name"),
            ("..", a.clone(), "..".to_owned(), "isn't a folder's name"),
            ("a separator", a.clone(), "x/y".to_owned(), "one plain part"),
            (
                "a control character",
                a.clone(),
                "x\ny".to_owned(),
                "one plain part",
            ),
            (
                "256 bytes",
                a.clone(),
                "x".repeat(MAX_NAME_BYTES + 1),
                "at most 255 bytes",
            ),
            (
                "a parent outside the share",
                tree.given("b"),
                "x".to_owned(),
                "isn't shared",
            ),
            (
                "a parent reached with ..",
                format!("{a}/../b"),
                "x".to_owned(),
                "isn't shared",
            ),
            (
                "a missing parent",
                tree.given("a/nope"),
                "x".to_owned(),
                "does not exist",
            ),
            (
                "a file as the parent",
                tree.given("a/file.txt"),
                "x".to_owned(),
                "not a folder",
            ),
            (
                "a relative parent",
                "a".to_owned(),
                "x".to_owned(),
                "not an absolute path",
            ),
        ];
        if cfg!(windows) {
            for (why, name) in [
                ("a backslash", r"x\y"),
                ("a device name", "NUL"),
                ("a device name with an extension", "com1.txt"),
                ("a trailing dot", "x."),
                ("a trailing space", "x "),
                ("a stream", "x:y"),
            ] {
                let says = if name.contains('\\') {
                    "one plain part"
                } else {
                    "can create as given"
                };
                refused.push((why, a.clone(), name.to_owned(), says));
            }
            refused.push((
                "a network share",
                r"\\server\share".to_owned(),
                "x".to_owned(),
                "network share",
            ));
        }
        for (why, parent, name, says) in refused {
            let err = make_folder(&parent, &name, &tree.data, &shared).unwrap_err();
            assert!(err.contains(says), "{why}: {err}");
        }
        // The data directory and what is inside it, even where every folder is served.
        for parent in ["data", "data/inside"] {
            let err = make_folder(&tree.given(parent), "x", &tree.data, &Roots::All).unwrap_err();
            assert!(err.contains("data directory"), "{parent}: {err}");
            assert!(
                !tree.root.path().join(parent).join("x").exists(),
                "{parent}"
            );
        }
        assert!(!tree.root.path().join("b/x").exists());
        let left: Vec<_> = fs::read_dir(tree.root.path().join("a"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left.len(), 2, "only inner and file.txt: {left:?}");
    }

    #[test]
    fn a_listing_refuses_what_isnt_a_local_folder() {
        let tree = Tree::new();
        let mut refused = vec![
            ("a".to_owned(), "not an absolute path"),
            (tree.given("nope"), "does not exist"),
            (tree.given("a/file.txt"), "not a folder"),
        ];
        if cfg!(windows) {
            refused.push((r"\\server\share".to_owned(), "network share"));
        }
        for (path, says) in refused {
            let err = list_folder(Some(&path), &Roots::All).unwrap_err();
            assert!(err.contains(says), "{path}: {err}");
        }
    }
}
