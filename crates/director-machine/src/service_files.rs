//! Where `install` writes what starts the program. In the library, so the file tools can refuse to
//! write those files (`fs_scope`) as well as the program can write them.

use std::path::PathBuf;

/// The systemd user unit and the launchd agent `install` writes.
pub const UNIT_NAME: &str = "director-machine.service";
pub const AGENT_LABEL: &str = "com.director.machine";
/// The system unit `install --own-user` writes on Linux, which runs the program as its own user.
pub const SYSTEM_UNIT: &str = "/etc/systemd/system/director-machine.service";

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

/// The files `install` writes that start the program, on this system: the systemd units, its
/// user's and the system's, or the launch agent (none on Windows, whose task's script is beside
/// the config).
pub fn files() -> Vec<PathBuf> {
    match std::env::consts::OS {
        "linux" => systemd_dir()
            .ok()
            .map(|dir| dir.join(UNIT_NAME))
            .into_iter()
            .chain([PathBuf::from(SYSTEM_UNIT)])
            .collect(),
        "macos" => agent_path().ok().into_iter().collect(),
        _ => Vec::new(),
    }
}
