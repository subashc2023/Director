//! The one check between a path a model asks for and the filesystem: every file tool turns the
//! model's path into a `ScopedPath` here, or tells the model why it can't have it.
//!
//! A path is allowed when, as the OS resolves it (links and `..` followed), it lies inside one of
//! the chat's folders, which are stored resolved the same way (`folders::check`), so the two
//! compare component by component. The comparison is exact: on a case-insensitive disk the OS
//! gives both sides the case on disk, and on a case-sensitive one exactness is right. A folder
//! renamed since it was chosen therefore refuses everything until it is chosen again.
//!
//! Known limit: a link swapped in between this check and the tool's open could escape. Accepted
//! for a single-user machine; an OS sandbox is the real fix.

use std::path::{Component, Path, PathBuf};

use crate::folders::is_local;

/// An existing path inside one of the chat's folders. (Only reading tools exist yet; a path for
/// writing, which may not exist, comes with them: see plans/workspaces-and-tools.md, step 5.)
#[derive(Debug, PartialEq, Eq)]
pub struct ScopedPath {
    path: PathBuf,
    protected: bool,
}

impl ScopedPath {
    /// Resolved: absolute, links and `..` followed.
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

/// Where `requested` (absolute, or relative to the first folder) leads, if it exists and is
/// inside one of the chat's `folders` (as stored, resolved); otherwise why not, as a message for
/// the model. `data_dir`, as the OS resolves it, is refused whatever the folders say, as is
/// anything holding it. Reads the filesystem.
pub fn resolve(folders: &[String], data_dir: &Path, requested: &str) -> Result<ScopedPath, String> {
    let Some(first) = folders.first() else {
        return Err("this chat has no folders, so it has no files".to_owned());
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
        Path::new(first).join(given)
    };
    let path = resolve_path(&joined).map_err(|why| format!("{requested} {why}"))?;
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
    let Some(root) = folders
        .iter()
        .map(Path::new)
        .find(|root| path.starts_with(root))
    else {
        return Err(format!(
            "{requested} is outside the chat's folders ({})",
            folders.join(", ")
        ));
    };
    let inside = path.strip_prefix(root).expect("starts_with checked it");
    let protected = is_protected(inside);
    Ok(ScopedPath { path, protected })
}

/// `path` (absolute) as the OS resolves it; it must exist. The error completes a sentence that
/// starts with the path.
fn resolve_path(path: &Path) -> Result<PathBuf, String> {
    // Without following links: a link that leads nowhere exists itself.
    if path.symlink_metadata().is_err() {
        return Err("does not exist".to_owned());
    }
    dunce::canonicalize(path).map_err(|err| match err.kind() {
        std::io::ErrorKind::NotFound => "goes through a link that leads nowhere".to_owned(),
        _ => format!("can't be resolved: {err}"),
    })
}

/// Whether `inside` (relative to its root) names a protected file or anything under a
/// protected directory, or `.git/config`. Case-insensitive: a false match only asks the user.
pub fn is_protected(inside: &Path) -> bool {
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

    /// `root/one` and `root/two` are the chat's folders, `root/out` is outside them, and
    /// `root/data` stands in for the daemon's data directory (also outside).
    struct Tree {
        root: tempfile::TempDir,
        folders: Vec<String>,
        data: PathBuf,
    }

    impl Tree {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            for dir in ["one/src", "two", "out", "data"] {
                fs::create_dir_all(root.path().join(dir)).unwrap();
            }
            for file in [
                "one/src/main.rs",
                "two/notes.md",
                "out/secret.txt",
                "data/secret.key",
            ] {
                fs::write(root.path().join(file), "x").unwrap();
            }
            let resolved = |rel: &str| dunce::canonicalize(root.path().join(rel)).unwrap();
            let folders = ["one", "two"]
                .map(|rel| resolved(rel).to_str().unwrap().to_owned())
                .to_vec();
            let data = resolved("data");
            Self {
                root,
                folders,
                data,
            }
        }

        fn resolve(&self, requested: &str) -> Result<ScopedPath, String> {
            resolve(&self.folders, &self.data, requested)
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
    fn a_path_inside_a_folder_resolves_relative_to_the_first() {
        let tree = Tree::new();
        let main = tree.resolved("one/src/main.rs");
        for requested in [
            "src/main.rs",
            "./src/../src/main.rs",
            &tree.given("one/src/main.rs"),
        ] {
            let scoped = tree.resolve(requested).unwrap();
            assert_eq!(scoped.path(), main, "{requested}");
            assert!(!scoped.is_protected());
        }
        // The second folder, by absolute path; a folder itself is a path too.
        assert_eq!(
            tree.resolve(&tree.given("two/notes.md")).unwrap().path(),
            tree.resolved("two/notes.md")
        );
        assert_eq!(tree.resolve(".").unwrap().path(), tree.resolved("one"));
    }

    #[test]
    fn a_path_outside_every_folder_is_refused() {
        let tree = Tree::new();
        for requested in [
            "../out/secret.txt".to_owned(),
            "src/../../out/secret.txt".to_owned(),
            tree.given("out/secret.txt"),
            tree.given("out"),
            "../out".to_owned(),
        ] {
            let why = tree.resolve(&requested).unwrap_err();
            assert!(
                why.contains("outside the chat's folders"),
                "{requested}: {why}"
            );
        }
        assert!(tree.resolve("").unwrap_err().contains("empty"));
        assert!(
            resolve(&[], &tree.data, "x")
                .unwrap_err()
                .contains("no folders")
        );
    }

    #[test]
    fn a_link_out_of_a_folder_is_followed_and_refused() {
        let tree = Tree::new();
        tree.link_dir("one/escape", &tree.resolved("out"));
        for requested in ["escape/secret.txt", "escape"] {
            let why = tree.resolve(requested).unwrap_err();
            assert!(
                why.contains("outside the chat's folders"),
                "{requested}: {why}"
            );
        }
        tree.link_dir("one/nowhere", &tree.root.path().join("gone"));
        let why = tree.resolve("nowhere").unwrap_err();
        assert!(why.contains("link that leads nowhere"), "{why}");
    }

    #[test]
    fn a_path_must_exist() {
        let tree = Tree::new();
        let why = tree.resolve("src/new.rs").unwrap_err();
        assert!(why.contains("does not exist"), "{why}");
        // A missing part can't climb back out. (Windows resolves `..` before it looks at the
        // disk, so there the path is outside; elsewhere a `..` after a missing part goes nowhere.)
        let why = tree.resolve("src/new/../../../out/secret.txt").unwrap_err();
        assert!(
            why.contains("does not exist") || why.contains("outside the chat's folders"),
            "{why}"
        );
    }

    #[test]
    fn the_data_directory_is_refused_even_inside_a_folder() {
        let tree = Tree::new();
        // As if the data directory had moved into the first folder after it was chosen.
        fs::create_dir(tree.root.path().join("one/data")).unwrap();
        fs::write(tree.root.path().join("one/data/secret.key"), "k").unwrap();
        let data = tree.resolved("one/data");
        for requested in ["data", "data/secret.key", "."] {
            let why = resolve(&tree.folders, &data, requested).unwrap_err();
            assert!(why.contains("data directory"), "{requested}: {why}");
        }
        assert!(resolve(&tree.folders, &data, "src/main.rs").is_ok());
    }

    #[test]
    fn names_that_usually_hold_secrets_are_protected() {
        let tree = Tree::new();
        let make = |name: &str| {
            let file = tree.root.path().join("one").join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "x").unwrap();
        };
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
            make(name);
            let scoped = tree.resolve(name).unwrap();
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
            make(name);
            let scoped = tree.resolve(name).unwrap();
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
            let why = tree.resolve(requested).unwrap_err();
            assert!(
                why.contains("network share or device path") || why.contains("does not exist"),
                "{requested}: {why}"
            );
        }
        // `\\?\` before a drive letter is the same path, and case follows the disk.
        let verbatim = format!(r"\\?\{}", tree.resolved("one/src/main.rs").display());
        assert_eq!(
            tree.resolve(&verbatim).unwrap().path(),
            tree.resolved("one/src/main.rs")
        );
        assert_eq!(
            tree.resolve(r"SRC\MAIN.RS").unwrap().path(),
            tree.resolved("one/src/main.rs")
        );
    }
}
