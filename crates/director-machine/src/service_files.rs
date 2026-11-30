//! Where `service install` writes what starts the program at login. In the library, so the file
//! tools can refuse to write those files (`fs_scope`) as well as the program can write them.

use std::path::PathBuf;

/// The systemd user unit and the launchd agent `install` writes.
pub const UNIT_NAME: &str = "director-machine.service";
pub const AGENT_LABEL: &str = "com.director.machine";

pub fn home() -> Result<PathBuf, String> {
    std::env::home_dir().ok_or_else(|| "there is no home folder".to_owned())
}

/// Where systemd looks for a user's own units.
pub fn systemd_dir() -> Result<PathBuf, String> {
    Ok(match std::env::var_os("XDG_CONFIG_HOME") {
        Some(dir) => PathBuf::from(dir),
        None => home()?.join(".config"),
    }
    .join("systemd")
    .join("user"))
}

pub fn agent_path() -> Result<PathBuf, String> {
    Ok(home()?
        .join("Library/LaunchAgents")
        .join(format!("{AGENT_LABEL}.plist")))
}

/// The file `install` writes that starts the program at login, on this system: the systemd unit
/// or the launch agent (none on Windows, whose task's script is beside the config).
pub fn files() -> Vec<PathBuf> {
    match std::env::consts::OS {
        "linux" => systemd_dir().ok().map(|dir| dir.join(UNIT_NAME)),
        "macos" => agent_path().ok(),
        _ => None,
    }
    .into_iter()
    .collect()
}
