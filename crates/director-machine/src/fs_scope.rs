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

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

use crate::folders::is_local;

/// A path inside one of the chat's folders: an existing one (`resolve`), or one a tool may
/// create or replace (`resolve_for_writing`).
#[derive(Debug, PartialEq, Eq)]
pub struct ScopedPath {
    path: PathBuf,
    protected: bool,
}

impl ScopedPath {
    /// Resolved: absolute, links and `..` followed; for writing, the parts that don't exist yet
    /// are as given.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether the tool asks the user even where its policy allows it: the path names a file
    /// that usually holds secrets (`PROTECTED_NAMES`, `PROTECTED_DIRS`, `PROTECTED_PATHS`), or,
    /// for writing, is inside a `.git` directory, whose hooks and config run code.
    pub fn is_protected(&self) -> bool {
        self.protected
    }
}

/// Files that usually hold secrets, by lowercased name. A name may end in `*`, matching any
/// rest: `.env*` covers `.env.local`; `*` may also start it, as in `*.pem`.
pub(crate) const PROTECTED_NAMES: &[&str] = &[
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
pub(crate) const PROTECTED_DIRS: &[&str] = &[".ssh", ".aws", ".gnupg", ".kube", ".azure"];
/// Files, and directories whose every file is, protected by the names leading to them, where the
/// folder name alone would take too much: agents read and write `.claude/agents` and
/// `.claude/skills`. Lowercased; the last name may end in `*`, as in `PROTECTED_NAMES`.
pub(crate) const PROTECTED_PATHS: &[&str] = &[
    ".config/gh",
    ".config/gcloud",
    ".docker/config.json",
    ".codex/auth.json",
    ".claude/.credentials.json",
    ".cargo/credentials*",
];

/// Where `requested` (absolute, or relative to the first folder) leads, if it exists and is
/// inside one of the chat's `folders` (as stored, resolved); otherwise why not, as a message for
/// the model. `data_dir`, as the OS resolves it, is refused whatever the folders say, as is
/// anything holding it. Reads the filesystem.
pub fn resolve(folders: &[String], data_dir: &Path, requested: &str) -> Result<ScopedPath, String> {
    let joined = joined(folders, requested)?;
    let path = resolve_existing(&joined).map_err(|why| format!("{requested} {why}"))?;
    inside_folders(folders, data_dir, requested, &path)?;
    let protected = is_protected(&path);
    Ok(ScopedPath { path, protected })
}

/// Like `resolve`, for a tool that creates or replaces a file: the path, and any of its parent
/// directories, may not exist yet. The deepest part that exists is resolved; the parts after it
/// must be plain names (no `..`), which the tool creates. Anything inside a `.git` directory is
/// protected as well.
pub fn resolve_for_writing(
    folders: &[String],
    data_dir: &Path,
    requested: &str,
) -> Result<ScopedPath, String> {
    let joined = joined(folders, requested)?;
    let path = resolve_writable(&joined).map_err(|why| format!("{requested} {why}"))?;
    let inside = inside_folders(folders, data_dir, requested, &path)?;
    if own_files().contains(&path) {
        return Err(format!(
            "{requested} is this program's own file, or the one that starts it at login, which no \
             tool may write"
        ));
    }
    let in_git = inside
        .components()
        .any(|part| part.as_os_str().eq_ignore_ascii_case(".git"));
    let protected = in_git || is_protected(&path);
    Ok(ScopedPath { path, protected })
}

/// The files that decide what runs as this program, resolved as `resolve_writable` resolves a
/// path: its own executable, and the systemd units (Linux) or launch agent (macOS) that `install`
/// writes, whether or not it has. On Windows the task's script is beside the config, in
/// the data folder, refused already.
fn own_files() -> &'static [PathBuf] {
    static FILES: std::sync::LazyLock<Vec<PathBuf>> = std::sync::LazyLock::new(|| {
        std::env::current_exe()
            .into_iter()
            .chain(crate::service_files::files())
            .filter_map(|file| resolve_writable(&file).ok())
            .collect()
    });
    &FILES
}

/// `requested` as an absolute path, relative ones joined to the first folder; refused if the
/// chat has no folders, or it is empty, a share or a device path.
fn joined(folders: &[String], requested: &str) -> Result<PathBuf, String> {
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
    Ok(if given.is_absolute() {
        given.to_path_buf()
    } else {
        Path::new(first).join(given)
    })
}

/// Whether `path` is at or under `/proc`, `/sys` or `/dev`, by path components (`/process` is
/// not). Refused on Linux, where a share of `/` would otherwise reach `/proc/<pid>/environ` of
/// this program, past the environment allowlist.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn is_kernel_path(path: &Path) -> bool {
    ["/proc", "/sys", "/dev"]
        .iter()
        .any(|root| path.starts_with(root))
}

/// `path` (resolved) relative to the folder it is in. Refused if it leads to a share or device,
/// is or holds `data_dir`, or is in none of `folders`.
fn inside_folders(
    folders: &[String],
    data_dir: &Path,
    requested: &str,
    path: &Path,
) -> Result<PathBuf, String> {
    if !is_local(path) {
        return Err(format!(
            "{requested} leads to a network share or device path"
        ));
    }
    #[cfg(target_os = "linux")]
    if is_kernel_path(path) {
        return Err(format!(
            "{requested} is in /proc, /sys or /dev, which no tool may touch"
        ));
    }
    if path.starts_with(data_dir) || data_dir.starts_with(path) {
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
    Ok(path
        .strip_prefix(root)
        .expect("starts_with checked it")
        .to_path_buf())
}

/// `path` (absolute) as the OS resolves it; it must exist. The error completes a sentence that
/// starts with the path.
fn resolve_existing(path: &Path) -> Result<PathBuf, String> {
    // Without following links: a link that leads nowhere exists itself.
    if path.symlink_metadata().is_err() {
        return Err("does not exist".to_owned());
    }
    dunce::canonicalize(path).map_err(|err| match err.kind() {
        std::io::ErrorKind::NotFound => "goes through a link that leads nowhere".to_owned(),
        _ => format!("can't be resolved: {err}"),
    })
}

/// `path` (absolute) with its deepest existing part resolved and the plain names after it
/// appended as given. The error completes a sentence that starts with the path.
fn resolve_writable(path: &Path) -> Result<PathBuf, String> {
    let mut existing = path;
    let mut missing: Vec<&OsStr> = Vec::new();
    // Without following links, as in `resolve_existing`: a link that leads nowhere must not be
    // written through, since its target could be anywhere.
    while existing.symlink_metadata().is_err() {
        match existing.components().next_back() {
            Some(Component::Normal(name)) if is_creatable(name) => missing.push(name),
            Some(Component::Normal(name)) => {
                return Err(format!(
                    "has a part, {}, that isn't a name the OS can create as given",
                    name.to_string_lossy()
                ));
            }
            _ => return Err("goes up (..) from a directory that doesn't exist".to_owned()),
        }
        existing = existing
            .parent()
            .ok_or_else(|| "does not exist".to_owned())?;
    }
    let mut full = resolve_existing(existing)?;
    full.extend(missing.iter().rev());
    Ok(full)
}

/// Whether the OS creates a file or directory named `name` under that name. Windows would drop
/// a trailing dot or space (so `.env.` becomes `.env`, slipping past the protected names), takes
/// `CON`, `NUL`, `COM1` and the like, with any extension, as devices, and reads `name:stream` as
/// a hidden stream of the file `name`.
pub(crate) fn is_creatable(name: &OsStr) -> bool {
    if !cfg!(windows) {
        return true;
    }
    let name = name.to_string_lossy();
    let stem = name.split('.').next().unwrap_or_default().trim_end();
    let device = ["CON", "PRN", "AUX", "NUL"]
        .iter()
        .any(|device| stem.eq_ignore_ascii_case(device))
        || ["COM", "LPT"].iter().any(|port| {
            stem.len() > port.len()
                && stem.is_char_boundary(port.len())
                && stem[..port.len()].eq_ignore_ascii_case(port)
                && matches!(
                    &stem[port.len()..],
                    "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
        });
    !(device || name.ends_with('.') || name.ends_with(' ') || name.contains(':'))
}

/// Whether `path` names a protected file or anything under a protected directory, or
/// `.git/config`. It is judged whole, whatever folder was shared: `credentials` in a shared
/// `.aws` is still `.aws/credentials`. Case-insensitive: a false match only asks the user.
pub fn is_protected(path: &Path) -> bool {
    let names = lowercase_names(path);
    holds_secrets(path)
        || names
            .windows(2)
            .any(|pair| pair[0] == ".git" && pair[1] == "config")
}

/// `path`'s names, lowercased.
fn lowercase_names(path: &Path) -> Vec<String> {
    path.components()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name.to_string_lossy().to_lowercase()),
            _ => None,
        })
        .collect()
}

/// Whether `path` names a file that usually holds secrets, or is inside a directory of them
/// (`PROTECTED_NAMES`, `PROTECTED_DIRS`, `PROTECTED_PATHS`): `is_protected` without `.git/config`,
/// which holds no secret but runs code. What `install --own-user` never grants its user.
pub fn holds_secrets(path: &Path) -> bool {
    let names = lowercase_names(path);
    let Some(last) = names.last() else {
        return false;
    };
    names
        .iter()
        .any(|name| PROTECTED_DIRS.contains(&name.as_str()))
        || PROTECTED_NAMES.iter().any(|pattern| matches(pattern, last))
        || PROTECTED_PATHS.iter().any(|protected| {
            let parts: Vec<&str> = protected.split('/').collect();
            names.windows(parts.len()).any(|window| {
                let (last, leading) = parts.split_last().expect("no protected path is empty");
                window[..leading.len()]
                    .iter()
                    .zip(leading)
                    .all(|(name, part)| name == part)
                    && matches(last, &window[leading.len()])
            })
        })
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
    fn kernel_paths_are_found_by_components() {
        for refused in ["/proc", "/proc/1/environ", "/sys/x", "/dev/null", "/dev"] {
            assert!(is_kernel_path(Path::new(refused)), "{refused}");
        }
        for allowed in ["/", "/home/x", "/process", "/devices", "/system/proc"] {
            assert!(!is_kernel_path(Path::new(allowed)), "{allowed}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_root_share_still_refuses_proc_sys_and_dev() {
        let folders = vec!["/".to_owned()];
        let data = Path::new("/nonexistent-data-dir");
        for requested in ["/proc/self/environ", "/sys", "/dev/null"] {
            let err = resolve(&folders, data, requested).unwrap_err();
            assert!(err.contains("/proc, /sys or /dev"), "{requested}: {err}");
        }
        assert!(resolve(&folders, data, "/etc/hostname").is_ok());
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
            ".config/gh/hosts.yml",
            ".config/gcloud/application_default_credentials.json",
            ".kube/config",
            ".azure/msal_token_cache.json",
            ".docker/config.json",
            ".codex/auth.json",
            ".claude/.credentials.json",
            ".cargo/credentials.toml",
            ".cargo/credentials",
        ] {
            make(name);
            let scoped = tree.resolve(name).unwrap();
            assert!(scoped.is_protected(), "{name}");
        }
        // Whatever folder was shared: the path is judged whole, not from the folder down.
        let shared = |folder: &str, name: &str| {
            let root = dunce::canonicalize(tree.root.path().join("one").join(folder)).unwrap();
            resolve(&[root.to_str().unwrap().to_owned()], &tree.data, name).unwrap()
        };
        assert!(shared(".config", "gh/hosts.yml").is_protected());
        assert!(shared("home/.aws", "credentials").is_protected());
        assert!(shared(".claude", ".credentials.json").is_protected());
        for name in [
            "src/main.rs",
            "environment.md",
            "keys.rs",
            "pem/readme",
            ".git/HEAD",
            "config/app.toml",
            ".claude/agents/reviewer.md",
            ".claude/skills/deploy/SKILL.md",
            ".claude/settings.json",
            ".codex/config.toml",
            ".docker/daemon.json",
            ".config/ghostty/config",
            ".cargo/config.toml",
        ] {
            make(name);
            let scoped = tree.resolve(name).unwrap();
            assert!(!scoped.is_protected(), "{name}");
        }
    }

    #[test]
    fn a_path_for_writing_may_be_new_along_with_its_parents() {
        let tree = Tree::new();
        let write = |requested: &str| resolve_for_writing(&tree.folders, &tree.data, requested);
        let one = tree.resolved("one");
        assert_eq!(
            write("src/new.rs").unwrap().path(),
            one.join("src").join("new.rs")
        );
        assert_eq!(
            write("docs/api/index.md").unwrap().path(),
            one.join("docs").join("api").join("index.md")
        );
        assert_eq!(
            write("src/main.rs").unwrap().path(),
            tree.resolved("one/src/main.rs"),
            "an existing file"
        );
        assert_eq!(
            write(&tree.given("two/new.md")).unwrap().path(),
            tree.resolved("two").join("new.md")
        );
        for requested in ["../out/new.txt", "../new.txt", &tree.given("out/new/x")] {
            let why = write(requested).unwrap_err();
            assert!(
                why.contains("outside the chat's folders"),
                "{requested}: {why}"
            );
        }
        // A `..` after a missing part can't climb back out. (Windows resolves `..` before it
        // looks at the disk, so there the path is simply outside.)
        let why = write("src/new/../../../out/x").unwrap_err();
        assert!(
            why.contains("goes up (..)") || why.contains("outside the chat's folders"),
            "{why}"
        );
        // A link that leads nowhere isn't written through.
        tree.link_dir("one/nowhere", &tree.root.path().join("gone"));
        let why = write("nowhere/x.txt").unwrap_err();
        assert!(why.contains("link that leads nowhere"), "{why}");
        // Nor is the data directory written into, nor are files in no folder.
        let why =
            resolve_for_writing(&tree.folders, &tree.resolved("one/src"), "src/x").unwrap_err();
        assert!(why.contains("data directory"), "{why}");
        assert!(
            resolve_for_writing(&[], &tree.data, "x")
                .unwrap_err()
                .contains("no folders")
        );
    }

    /// The program's own file is refused for writing, as the data folder is: a chat that
    /// replaced it would run as this program at its next start.
    #[test]
    fn this_programs_own_file_is_never_written() {
        let tree = Tree::new();
        let exe = dunce::canonicalize(std::env::current_exe().unwrap()).unwrap();
        let folders = [exe.parent().unwrap().to_str().unwrap().to_owned()];
        let name = exe.file_name().unwrap().to_str().unwrap();
        let why = resolve_for_writing(&folders, &tree.data, name).unwrap_err();
        assert!(why.contains("this program's own"), "{why}");
        // Reading it is another matter, and so is a file beside it.
        assert!(resolve(&folders, &tree.data, name).is_ok());
        assert!(resolve_for_writing(&folders, &tree.data, "beside-it.txt").is_ok());
    }

    #[test]
    fn writing_protects_secret_names_and_anything_in_git() {
        let tree = Tree::new();
        let write =
            |requested: &str| resolve_for_writing(&tree.folders, &tree.data, requested).unwrap();
        for name in [
            ".env",
            "config/.env.local",
            "id_rsa",
            ".ssh/authorized_keys",
            ".git/hooks/pre-commit",
            ".git/config",
            ".GIT/HEAD",
            "sub/.git/info/attributes",
            ".git",
        ] {
            assert!(write(name).is_protected(), "{name}");
        }
        for name in [
            "src/new.rs",
            ".github/workflows/ci.yml",
            ".gitignore",
            "git/notes.md",
        ] {
            assert!(!write(name).is_protected(), "{name}");
        }
        // Reading inside .git asks only for its config.
        fs::create_dir_all(tree.root.path().join("one/.git")).unwrap();
        fs::write(tree.root.path().join("one/.git/HEAD"), "ref").unwrap();
        assert!(!tree.resolve(".git/HEAD").unwrap().is_protected());
    }

    #[cfg(windows)]
    #[test]
    fn writing_refuses_names_windows_would_change_or_take_as_devices() {
        let tree = Tree::new();
        for name in [
            ".env.",
            "notes.md ",
            "con",
            "NUL.txt",
            "src/com1",
            "Lpt9.log",
            "aux.tar.gz",
            "COM\u{b9}",
            "notes.md:hidden",
            "src/new.rs::$DATA",
        ] {
            let why = resolve_for_writing(&tree.folders, &tree.data, name).unwrap_err();
            assert!(
                why.contains("isn't a name the OS can create"),
                "{name}: {why}"
            );
        }
        for name in [
            "console.log",
            "com10",
            "nul_file",
            "auxiliary.rs",
            "lpt",
            ".env.local",
        ] {
            assert!(
                resolve_for_writing(&tree.folders, &tree.data, name).is_ok(),
                "{name}"
            );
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
