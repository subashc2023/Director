//! `machine.json`: what this program is set up with, and reading and writing it.

use crate::free::FreeRules;
use director_machine::harness::{HarnessConfig, HarnessKind};
use director_machine::lock::{AccountPasskey, Lock};
use director_machine::mcp_servers::McpConfig;
use director_machine::protocol::Limits;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// `machine.json`. The token is a secret: it is never printed.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Config {
    /// The server's origin, as checked by `server_origin`.
    pub(crate) server: String,
    pub(crate) machine_id: i64,
    pub(crate) token: String,
    /// Shared folders, each as the OS resolved it when it was shared.
    pub(crate) roots: Vec<PathBuf>,
    /// The model server offered to the owner's chats; absent from a config written before there
    /// was one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) models: Option<ModelsConfig>,
    /// `director-machine shell on|off`. Written only when off.
    #[serde(default = "shell_on", skip_serializing_if = "is_on")]
    pub(crate) shell: bool,
    /// `director-machine lock on`: the passkeys pinned at the computer, and how long an unlock
    /// lasts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) lock: Option<LockConfig>,
    /// `director-machine mcp add`, by name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) mcp: BTreeMap<String, McpConfig>,
    /// `director-machine harness add`, by kind.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) harnesses: BTreeMap<HarnessKind, HarnessConfig>,
    /// `director-machine free`: when this machine is free to take queued work. Written only
    /// when there are rules.
    #[serde(default, skip_serializing_if = "FreeRules::is_always")]
    pub(crate) free: FreeRules,
}

/// `director-machine lock on`.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct LockConfig {
    /// How long an unlock lasts: 1 to 72.
    pub(crate) hours: u32,
    /// The account's passkeys as the server listed them when the lock was turned on.
    pub(crate) passkeys: Vec<AccountPasskey>,
    /// When `lock on` pinned them, in Unix milliseconds: pinning again locks a running machine,
    /// even with the same passkeys and hours (`Lock::is_same`).
    pub(crate) pinned_at: u64,
}

fn shell_on() -> bool {
    true
}

fn is_on(shell: &bool) -> bool {
    *shell
}

impl Config {
    /// What the owner set on this machine, for `Shared`; why not, when its lock can't be made.
    pub(crate) fn limits(&self) -> Result<Limits, String> {
        let lock = match &self.lock {
            Some(lock) => Some(Arc::new(
                Lock::new(
                    &self.server,
                    pinned(&lock.passkeys),
                    lock.hours,
                    lock.pinned_at,
                )
                .map_err(|why| format!("the lock in the config can't be used: {why}"))?,
            )),
            None => None,
        };
        Ok(Limits {
            shell: self.shell,
            lock,
        })
    }
}

/// The public keys of `passkeys`, for `Lock::new`.
pub(crate) fn pinned(passkeys: &[AccountPasskey]) -> Vec<webauthn_rs::prelude::Passkey> {
    passkeys
        .iter()
        .map(|pinned| pinned.passkey.clone())
        .collect()
}

/// `director-machine models`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct ModelsConfig {
    /// Its API root, as `models::check_root` stored it.
    pub(crate) url: String,
    /// Its context window in tokens, when the owner said (`--window`).
    pub(crate) window: Option<u32>,
}

/// `machine.json`'s path: the file `DIRECTOR_MACHINE_CONFIG` names; else this user's own, if it
/// exists or there is no system config; else the system config, which `install --own-user` made
/// (`own_user::CONFIG`), so `sudo director-machine share` reaches the program that runs as its own
/// user.
pub(crate) fn config_path() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("DIRECTOR_MACHINE_CONFIG") {
        return Ok(PathBuf::from(path));
    }
    let own = user_config_path()?;
    let system = Path::new(crate::own_user::CONFIG);
    // The folder, which anyone may see: the file is root's and its user's alone.
    let installed = cfg!(target_os = "linux") && system.parent().is_some_and(Path::is_dir);
    Ok(if !installed || own.exists() {
        own
    } else {
        system.to_path_buf()
    })
}

/// This user's own `machine.json`, whether or not it exists.
pub(crate) fn user_config_path() -> Result<PathBuf, String> {
    let dir = if cfg!(windows) {
        std::env::var_os("APPDATA")
            .map(|dir| PathBuf::from(dir).join("Director"))
            .ok_or("APPDATA isn't set")?
    } else {
        match std::env::var_os("XDG_CONFIG_HOME") {
            Some(dir) => PathBuf::from(dir).join("director"),
            None => std::env::home_dir()
                .ok_or("there is no home folder")?
                .join(".config")
                .join("director"),
        }
    };
    Ok(dir.join("machine.json"))
}

pub(crate) fn load(path: &Path) -> Result<Config, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!(
                "this computer hasn't joined a server ({} doesn't exist); run \
                 `director-machine join <server> <code>` with a code from the Machines page",
                path.display()
            ));
        }
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
            return Err(format!(
                "reading {}: {err}; if this machine runs as its own user, run this with sudo",
                path.display()
            ));
        }
        Err(err) => return Err(format!("reading {}: {err}", path.display())),
    };
    // serde's message names the line and column, never the value.
    serde_json::from_str(&text).map_err(|err| format!("{} is malformed: {err}", path.display()))
}

/// Writes `config` to `path` whole or not at all: a temp file beside it, then a rename. On Unix
/// only its owner can read it; on Windows the folder's permissions apply (`%APPDATA%` is the
/// user's own).
pub(crate) fn save(path: &Path, config: &Config) -> Result<(), String> {
    let dir = path
        .parent()
        .ok_or_else(|| format!("{} has no folder", path.display()))?;
    std::fs::create_dir_all(dir).map_err(|err| format!("creating {}: {err}", dir.display()))?;
    let json = serde_json::to_string_pretty(config).expect("a config always serializes");
    let temp = path.with_extension("json.tmp");
    // On Unix the file that is replaced keeps its owner and mode: an isolated machine's config
    // is root's, readable by the program's own user (docs/machine-isolation.md), and a command
    // run as root mustn't take that away. A new file is its owner's alone.
    #[cfg(unix)]
    let kept = std::fs::metadata(path).ok().map(|meta| {
        use std::os::unix::fs::MetadataExt;
        (meta.uid(), meta.gid(), meta.mode() & 0o777)
    });
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let written = options.open(&temp).and_then(|mut file| {
        use std::io::Write;
        #[cfg(unix)]
        if let Some((uid, gid, mode)) = kept {
            use std::os::unix::fs::PermissionsExt;
            std::os::unix::fs::fchown(&file, Some(uid), Some(gid))?;
            file.set_permissions(std::fs::Permissions::from_mode(mode))?;
        }
        file.write_all(json.as_bytes())?;
        file.sync_all()
    });
    written
        .and_then(|()| std::fs::rename(&temp, path))
        .map_err(|err| format!("writing {}: {err}", path.display()))
}

/// The server's origin from what the user typed: http(s) only, and plain http only to this
/// computer, so the machine's token never crosses a network unencrypted.
pub(crate) fn server_origin(raw: &str) -> Result<String, String> {
    let url = reqwest::Url::parse(raw).map_err(|err| format!("{raw} isn't a URL: {err}"))?;
    let host = url.host_str().ok_or_else(|| format!("{raw} has no host"))?;
    let loopback = host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "[::1]";
    match url.scheme() {
        "https" => {}
        "http" if loopback => {}
        "http" => {
            return Err(format!(
                "{raw} is plain http to another computer, which would send this machine's token \
                 unencrypted; use the server's https address"
            ));
        }
        _ => return Err(format!("{raw} isn't an http(s) URL")),
    }
    Ok(url.origin().ascii_serialization())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::link_url;

    #[test]
    fn the_server_is_https_or_plain_http_to_this_computer_only() {
        for (raw, origin) in [
            (
                "https://director.example.com/",
                "https://director.example.com",
            ),
            (
                "https://director.example.com:8443/app",
                "https://director.example.com:8443",
            ),
            ("http://127.0.0.1:7777", "http://127.0.0.1:7777"),
            ("http://localhost:7787/", "http://localhost:7787"),
            ("http://[::1]:7777", "http://[::1]:7777"),
        ] {
            assert_eq!(server_origin(raw).as_deref(), Ok(origin), "{raw}");
        }
        for (raw, says) in [
            ("http://director.example.com", "unencrypted"),
            ("http://192.168.1.5:7777", "unencrypted"),
            ("ftp://director.example.com", "isn't an http(s) URL"),
            ("director.example.com", "isn't a URL"),
        ] {
            let err = server_origin(raw).unwrap_err();
            assert!(err.contains(says), "{raw}: {err}");
        }
        // The link is encrypted where the server is.
        assert_eq!(
            link_url("https://director.example.com:8443"),
            "wss://director.example.com:8443/api/machine/link"
        );
        assert_eq!(
            link_url("http://127.0.0.1:7777"),
            "ws://127.0.0.1:7777/api/machine/link"
        );
    }

    #[test]
    fn the_config_round_trips_and_is_replaced_whole() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("machine.json");
        let config = Config {
            server: "http://127.0.0.1:7777".to_owned(),
            machine_id: 3,
            token: "ab".repeat(32),
            roots: vec![dir.path().to_path_buf()],
            models: Some(ModelsConfig {
                url: "http://127.0.0.1:11434/v1".to_owned(),
                window: Some(32_768),
            }),
            shell: false,
            lock: None,
            mcp: BTreeMap::from([(
                "github".to_owned(),
                McpConfig {
                    command: PathBuf::from("/usr/bin/npx"),
                    args: vec!["-y".to_owned(), "github-mcp".to_owned()],
                    env: BTreeMap::from([("GITHUB_TOKEN".to_owned(), "t".to_owned())]),
                    cwd: None,
                },
            )]),
            harnesses: BTreeMap::new(),
            free: FreeRules::default(),
        };
        save(&path, &config).unwrap();
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("\"shell\": false")
        );
        let back = load(&path).unwrap();
        assert!(back.mcp == config.mcp);
        let models = back.models.unwrap();
        assert!(!back.shell);
        assert_eq!(
            (back.server, back.machine_id, back.token, back.roots),
            (config.server, 3, config.token, config.roots)
        );
        assert_eq!(
            (models.url.as_str(), models.window),
            ("http://127.0.0.1:11434/v1", Some(32_768))
        );
        assert!(!path.with_extension("json.tmp").exists());
        // A config written before there were model servers reads as offering none.
        std::fs::write(
            &path,
            r#"{"server":"http://127.0.0.1:7777","machine_id":3,"token":"t","roots":[]}"#,
        )
        .unwrap();
        // ... and before there was a shell switch, as the shell on; before MCP and harnesses, as
        // running and offering none; before `free`, as always free.
        let old = load(&path).unwrap();
        assert!(old.models.is_none() && old.shell && old.mcp.is_empty());
        assert!(old.harnesses.is_empty() && old.free.is_always());
        // On, the switch isn't written, nor are no MCP servers, harnesses or rules.
        save(&path, &old).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(
            !saved.contains("shell")
                && !saved.contains("mcp")
                && !saved.contains("harnesses")
                && !saved.contains("free"),
            "{saved}"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::write(&path, "{").unwrap();
        let err = load(&path).err().unwrap();
        assert!(err.contains("is malformed"), "{err}");
        let err = load(&dir.path().join("none.json")).err().unwrap();
        assert!(err.contains("hasn't joined a server"), "{err}");
    }

    /// An isolated machine's config is root's and the program's user may only read it; a
    /// command run as root replaces it keeping that (its owner too, which needs root to test:
    /// the walkthrough's container run checks it).
    #[cfg(unix)]
    #[test]
    fn a_config_that_is_replaced_keeps_its_mode() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("machine.json");
        let mut config = Config {
            server: "http://127.0.0.1:7777".to_owned(),
            machine_id: 3,
            token: "ab".repeat(32),
            roots: vec![],
            models: None,
            shell: true,
            lock: None,
            mcp: BTreeMap::new(),
            harnesses: BTreeMap::new(),
            free: FreeRules::default(),
        };
        save(&path, &config).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        config.shell = false;
        save(&path, &config).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o640);
        assert!(!load(&path).unwrap().shell);
    }
}
