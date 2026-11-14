//! The one check between a path a model asks for and the filesystem: every file tool turns the
//! model's path into a `ScopedPath` here, or tells the model why it can't have it.
//!
//! A path is allowed when, as the OS resolves it (links and `..` followed), it lies inside one of
//! the workspace's directories, which are stored resolved the same way, so the two compare
//! component by component. The comparison is exact: on a case-insensitive disk the OS gives both
//! sides the case on disk, and on a case-sensitive one exactness is right. A root renamed since
//! it was saved therefore refuses everything until the workspace is saved again.
//!
//! Known limit: a link swapped in between this check and the tool's open could escape. Accepted
//! for a single-user machine; an OS sandbox is the real fix.

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

use crate::workspaces::{WorkspaceDir, is_local};

/// What the tool will do with the path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// It must exist.
    Read,
    /// It may not exist yet, nor may its parent directories, which the tool then creates. Needs
    /// a writable directory.
    Write,
}

/// A path inside one of the workspace's directories that allows the access asked for.
#[derive(Debug, PartialEq, Eq)]
pub struct ScopedPath {
    path: PathBuf,
    protected: bool,
}

impl ScopedPath {
    /// Resolved: absolute, links and `..` followed (a part that doesn't exist yet is as given).
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether it names a file that usually holds secrets (`PROTECTED_NAMES`, `PROTECTED_DIRS`):
    /// the tool then asks the user even where its policy allows it.
    pub fn is_protected(&self) -> bool {
        self.protected
    }
}

/// Files that usually hold secrets, by lowercased name. A name may end in `*`, matching any
/// rest: `.env*` covers `.env.local`; `*` may also start it, as in `*.pem`.
const PROTECTED_NAMES: &[&str] = &[
    ".env*",
    "*.pem",
    "*.key",
    "id_*",
    ".npmrc",
    ".netrc",
    ".pypirc",
    ".git-credentials",
];
/// Directories whose every file is protected, by lowercased name.
const PROTECTED_DIRS: &[&str] = &[".ssh", ".aws", ".gnupg"];

/// Where `requested` (absolute, or relative to the first directory) leads, if the workspace's
/// `dirs` allow `access` to it; otherwise why not, as a message for the model. `data_dir`, as
/// the OS resolves it, is refused whatever the workspace says, as is anything holding it. Reads
/// the filesystem.
pub fn resolve(
    dirs: &[WorkspaceDir],
    data_dir: &Path,
    requested: &str,
    access: Access,
) -> Result<ScopedPath, String> {
    let Some(first) = dirs.first() else {
        return Err("this chat is in no workspace, so it has no files".to_owned());
    };
    if requested.trim().is_empty() {
        return Err("the path is empty".to_owned());
    }
    let given = Path::new(requested);
    if !is_local(given) {
        return Err(format!("{requested} is a network share or device path"));
    }
    let joined = if given.is_absolute() {
        given.to_path_buf()
    } else {
        Path::new(&first.path).join(given)
    };
    let path = resolve_path(&joined, access).map_err(|why| format!("{requested} {why}"))?;
    if !is_local(&path) {
        return Err(format!(
            "{requested} leads to a network share or device path"
        ));
    }
    if path.starts_with(data_dir) || data_dir.starts_with(&path) {
        return Err(format!(
            "{requested} is or holds the daemon's data directory, which no tool may touch"
        ));
    }
    let Some((root, dir)) = dirs
        .iter()
        .map(|dir| (Path::new(&dir.path), dir))
        .find(|(root, _)| path.starts_with(root))
    else {
        let roots: Vec<&str> = dirs.iter().map(|dir| dir.path.as_str()).collect();
        return Err(format!(
            "{requested} is outside the workspace's directories ({})",
            roots.join(", ")
        ));
    };
    if access == Access::Write && !dir.writable {
        return Err(format!(
            "{requested} is in {}, which is read-only",
            dir.path
        ));
    }
    let inside = path.strip_prefix(root).expect("starts_with checked it");
    let protected = is_protected(inside);
    Ok(ScopedPath { path, protected })
}

/// `path` (absolute) as the OS resolves it. For `Access::Write`, the parts past the deepest one
/// that exists are appended as given, so they must be plain names. The error completes a
/// sentence that starts with the path.
fn resolve_path(path: &Path, access: Access) -> Result<PathBuf, String> {
    let mut existing = path;
    let mut missing: Vec<&OsStr> = Vec::new();
    loop {
        // Without following links: a link that leads nowhere exists, and must not be written
        // through (its target could be anywhere).
        if existing.symlink_metadata().is_ok() {
            let resolved = dunce::canonicalize(existing).map_err(|err| match err.kind() {
                std::io::ErrorKind::NotFound => "goes through a link that leads nowhere".to_owned(),
                _ => format!("can't be resolved: {err}"),
            })?;
            if !missing.is_empty() && access == Access::Read {
                return Err("does not exist".to_owned());
            }
            let mut full = resolved;
            for name in missing.iter().rev() {
                full.push(name);
            }
            return Ok(full);
        }
        match existing.components().next_back() {
            Some(Component::Normal(name)) => missing.push(name),
            _ => return Err("does not exist".to_owned()),
        }
        if access == Access::Read {
            return Err("does not exist".to_owned());
        }
        existing = match existing.parent() {
            Some(parent) => parent,
            None => return Err("does not exist".to_owned()),
        };
    }
}

/// Whether `inside` (relative to its root) names a protected file or anything under a
/// protected directory, or `.git/config`. Case-insensitive: a false match only asks the user.
fn is_protected(inside: &Path) -> bool {
    let names: Vec<String> = inside
        .components()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name.to_string_lossy().to_lowercase()),
            _ => None,
        })
        .collect();
    let Some(last) = names.last() else {
        return false;
    };
    names
        .iter()
        .any(|name| PROTECTED_DIRS.contains(&name.as_str()))
        || PROTECTED_NAMES.iter().any(|pattern| matches(pattern, last))
        || names
            .windows(2)
            .any(|pair| pair[0] == ".git" && pair[1] == "config")
}

/// `pattern` with at most one `*`, at its start or end.
fn matches(pattern: &str, name: &str) -> bool {
    match (pattern.strip_prefix('*'), pattern.strip_suffix('*')) {
        (Some(suffix), _) => name.ends_with(suffix),
        (_, Some(prefix)) => name.starts_with(prefix),
        _ => name == pattern,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    /// `root/rw` (writable) and `root/ro` (read-only) are the workspace, `root/out` is outside
    /// it, and `root/data` stands in for the daemon's data directory (also outside).
    struct Tree {
        root: tempfile::TempDir,
        dirs: Vec<WorkspaceDir>,
        data: PathBuf,
    }

    impl Tree {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            for dir in ["rw/src", "ro", "out", "data"] {
                fs::create_dir_all(root.path().join(dir)).unwrap();
            }
            for file in [
                "rw/src/main.rs",
                "ro/notes.md",
                "out/secret.txt",
                "data/secret.key",
            ] {
                fs::write(root.path().join(file), "x").unwrap();
            }
            let resolved = |rel: &str| dunce::canonicalize(root.path().join(rel)).unwrap();
            let dirs = vec![
                WorkspaceDir {
                    path: resolved("rw").to_str().unwrap().to_owned(),
                    writable: true,
                },
                WorkspaceDir {
                    path: resolved("ro").to_str().unwrap().to_owned(),
                    writable: false,
                },
            ];
            let data = resolved("data");
            Self { root, dirs, data }
        }

        fn resolve(&self, requested: &str, access: Access) -> Result<ScopedPath, String> {
            resolve(&self.dirs, &self.data, requested, access)
        }

        /// `rel` under the tree, as given.
        fn given(&self, rel: &str) -> String {
            self.root.path().join(rel).to_str().unwrap().to_owned()
        }

        /// `rel` under the tree, resolved (it must exist).
        fn resolved(&self, rel: &str) -> PathBuf {
            dunce::canonicalize(self.root.path().join(rel)).unwrap()
        }

        /// A link at `rel` to `target` (a directory, which needn't exist): a symlink on Unix, a
        /// junction on Windows, which needs no privilege.
        fn link_dir(&self, rel: &str, target: &Path) {
            // Joined part by part: `cmd` would read a `/` in the path as a switch.
            let link = rel
                .split('/')
                .fold(self.root.path().to_path_buf(), |path, part| path.join(part));
            #[cfg(unix)]
            std::os::unix::fs::symlink(target, &link).unwrap();
            #[cfg(windows)]
            {
                let status = std::process::Command::new("cmd")
                    .args(["/C", "mklink", "/J"])
                    .arg(&link)
                    .arg(target)
                    .stdout(std::process::Stdio::null())
                    .status()
                    .unwrap();
                assert!(status.success(), "mklink /J failed");
            }
        }
    }

    #[test]
    fn a_path_inside_a_directory_resolves_relative_to_the_first() {
        let tree = Tree::new();
        let main = tree.resolved("rw/src/main.rs");
        for requested in [
            "src/main.rs",
            "./src/../src/main.rs",
            &tree.given("rw/src/main.rs"),
        ] {
            let scoped = tree.resolve(requested, Access::Read).unwrap();
            assert_eq!(scoped.path(), main, "{requested}");
            assert!(!scoped.is_protected());
        }
        // The second directory, by absolute path; a directory itself is a path too.
        assert_eq!(
            tree.resolve(&tree.given("ro/notes.md"), Access::Read)
                .unwrap()
                .path(),
            tree.resolved("ro/notes.md")
        );
        assert_eq!(
            tree.resolve(".", Access::Read).unwrap().path(),
            tree.resolved("rw")
        );
    }

    #[test]
    fn a_path_outside_every_directory_is_refused() {
        let tree = Tree::new();
        for requested in [
            "../out/secret.txt".to_owned(),
            "src/../../out/secret.txt".to_owned(),
            tree.given("out/secret.txt"),
            tree.given("out"),
            "../out".to_owned(),
        ] {
            let why = tree.resolve(&requested, Access::Read).unwrap_err();
            assert!(why.contains("outside the workspace"), "{requested}: {why}");
        }
        assert!(
            tree.resolve("", Access::Read)
                .unwrap_err()
                .contains("empty")
        );
        assert!(
            resolve(&[], &tree.data, "x", Access::Read)
                .unwrap_err()
                .contains("no workspace")
        );
    }

    #[test]
    fn a_link_out_of_a_directory_is_followed_and_refused() {
        let tree = Tree::new();
        tree.link_dir("rw/escape", &tree.resolved("out"));
        for access in [Access::Read, Access::Write] {
            let why = tree.resolve("escape/secret.txt", access).unwrap_err();
            assert!(why.contains("outside the workspace"), "{why}");
        }
        let why = tree.resolve("escape/new.txt", Access::Write).unwrap_err();
        assert!(why.contains("outside the workspace"), "{why}");
        // A link to nowhere can't be written through, wherever it would lead.
        tree.link_dir("rw/nowhere", &tree.root.path().join("gone"));
        let why = tree.resolve("nowhere/new.txt", Access::Write).unwrap_err();
        assert!(why.contains("link that leads nowhere"), "{why}");
    }

    #[test]
    fn writing_needs_a_writable_directory_and_may_name_new_paths() {
        let tree = Tree::new();
        let new = tree
            .resolve("src/new/deeper/file.rs", Access::Write)
            .unwrap();
        assert_eq!(
            new.path(),
            tree.resolved("rw/src").join("new/deeper/file.rs")
        );
        assert!(
            tree.resolve("src/main.rs", Access::Write).is_ok(),
            "an existing file"
        );
        let why = tree
            .resolve(&tree.given("ro/notes.md"), Access::Write)
            .unwrap_err();
        assert!(why.contains("read-only"), "{why}");
        let why = tree
            .resolve(&tree.given("ro/new.md"), Access::Write)
            .unwrap_err();
        assert!(why.contains("read-only"), "{why}");
        // Reading needs it to exist, and a new part can't climb back out. (Windows resolves `..`
        // before it looks at the disk, so there the path is outside; elsewhere a `..` after a
        // missing part goes nowhere.)
        let why = tree.resolve("src/new.rs", Access::Read).unwrap_err();
        assert!(why.contains("does not exist"), "{why}");
        let why = tree
            .resolve("src/new/../../../out/x", Access::Write)
            .unwrap_err();
        assert!(
            why.contains("does not exist") || why.contains("outside the workspace"),
            "{why}"
        );
    }

    #[test]
    fn the_data_directory_is_refused_even_inside_a_workspace() {
        let tree = Tree::new();
        // As if the data directory had moved into the writable directory after it was saved.
        fs::create_dir(tree.root.path().join("rw/data")).unwrap();
        let data = tree.resolved("rw/data");
        for (requested, access) in [
            ("data", Access::Read),
            ("data/secret.key", Access::Write),
            (".", Access::Read),
        ] {
            let why = resolve(&tree.dirs, &data, requested, access).unwrap_err();
            assert!(why.contains("data directory"), "{requested}: {why}");
        }
        assert!(resolve(&tree.dirs, &data, "src/main.rs", Access::Read).is_ok());
    }

    #[test]
    fn names_that_usually_hold_secrets_are_protected() {
        let tree = Tree::new();
        for name in [
            ".env",
            "config/.env.local",
            ".ENV.production",
            "certs/server.pem",
            "deploy.KEY",
            "id_ed25519",
            ".ssh/known_hosts",
            "home/.aws/credentials",
            ".gnupg/pubring.kbx",
            ".git/config",
            ".npmrc",
            ".netrc",
            ".pypirc",
            ".git-credentials",
        ] {
            let scoped = tree.resolve(name, Access::Write).unwrap();
            assert!(scoped.is_protected(), "{name}");
        }
        for name in [
            "src/main.rs",
            "environment.md",
            "keys.rs",
            "pem/readme",
            ".git/HEAD",
            "config/app.toml",
        ] {
            let scoped = tree.resolve(name, Access::Write).unwrap();
            assert!(!scoped.is_protected(), "{name}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_shares_devices_and_prefixes() {
        let tree = Tree::new();
        for requested in [
            r"\\server\share\x",
            r"\\.\PhysicalDrive0",
            r"\\?\UNC\server\share\x",
            "NUL",
        ] {
            let why = tree.resolve(requested, Access::Read).unwrap_err();
            assert!(
                why.contains("network share or device path") || why.contains("does not exist"),
                "{requested}: {why}"
            );
        }
        // `\\?\` before a drive letter is the same path, and case follows the disk.
        let verbatim = format!(r"\\?\{}", tree.resolved("rw/src/main.rs").display());
        assert_eq!(
            tree.resolve(&verbatim, Access::Read).unwrap().path(),
            tree.resolved("rw/src/main.rs")
        );
        assert_eq!(
            tree.resolve(r"SRC\MAIN.RS", Access::Read).unwrap().path(),
            tree.resolved("rw/src/main.rs")
        );
    }
}
