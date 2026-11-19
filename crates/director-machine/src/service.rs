//! `install` and `uninstall`: running `run` at login through the OS's service manager.

use crate::config::{config_path, load};
use std::path::{Path, PathBuf};

/// The systemd user unit and the launchd agent `install` writes.
const UNIT_NAME: &str = "director-machine.service";
const AGENT_LABEL: &str = "com.director.machine";
const NOT_HERE: &str = "install is for Linux and macOS; on Windows, put a shortcut to \
                        `director-machine.exe run` in the Startup folder (shell:startup)";

/// `install`: starts `run` at login with the config in use now, through the OS's own service
/// manager: a systemd user unit on Linux, a launchd agent on macOS. Either restarts it after a
/// failure, and not after a removed machine's exit (0).
pub(crate) fn install() -> Result<(), String> {
    let config = config_path()?;
    // Something to run: a machine that has joined.
    load(&config)?;
    let config = dunce::canonicalize(&config)
        .map_err(|err| format!("resolving {}: {err}", config.display()))?;
    let exe = std::env::current_exe()
        .and_then(dunce::canonicalize)
        .map_err(|err| format!("finding this program's own path: {err}"))?;
    let (exe, config) = (plain_path(&exe)?, plain_path(&config)?);
    match std::env::consts::OS {
        "linux" => {
            let unit = systemd_dir()?.join(UNIT_NAME);
            write_file(&unit, &systemd_unit(exe, config))?;
            command("systemctl", &["--user", "daemon-reload"])?;
            command("systemctl", &["--user", "enable", "--now", UNIT_NAME])?;
            println!(
                "Installed {}: director-machine runs now and at each login, and restarts after a \
                 failure.\nIts log: journalctl --user -u director-machine\nOn a computer nobody \
                 signs in to, also run once: loginctl enable-linger $USER",
                unit.display()
            );
            Ok(())
        }
        "macos" => {
            let plist = agent_path()?;
            let log = home()?.join("Library/Logs/director-machine.log");
            write_file(&plist, &launchd_plist(exe, config, plain_path(&log)?))?;
            let domain = format!("gui/{}", user_id()?);
            // Loaded already, from an earlier install: it is replaced.
            let _ = command(
                "launchctl",
                &["bootout", &format!("{domain}/{AGENT_LABEL}")],
            );
            command("launchctl", &["bootstrap", &domain, plain_path(&plist)?])?;
            println!(
                "Installed {}: director-machine runs now and at each login, and restarts after a \
                 failure.\nIts log: {}",
                plist.display(),
                log.display()
            );
            Ok(())
        }
        _ => Err(NOT_HERE.to_owned()),
    }
}

/// `uninstall`: stops it and undoes `install`.
pub(crate) fn uninstall() -> Result<(), String> {
    match std::env::consts::OS {
        "linux" => {
            let unit = systemd_dir()?.join(UNIT_NAME);
            if !unit.exists() {
                return Err(format!(
                    "it isn't installed: {} doesn't exist",
                    unit.display()
                ));
            }
            command("systemctl", &["--user", "disable", "--now", UNIT_NAME])?;
            remove_file(&unit)?;
            command("systemctl", &["--user", "daemon-reload"])?;
            println!("Uninstalled {}.", unit.display());
            Ok(())
        }
        "macos" => {
            let plist = agent_path()?;
            if !plist.exists() {
                return Err(format!(
                    "it isn't installed: {} doesn't exist",
                    plist.display()
                ));
            }
            let domain = format!("gui/{}", user_id()?);
            // Not loaded (stopped by hand already): nothing to stop.
            let _ = command(
                "launchctl",
                &["bootout", &format!("{domain}/{AGENT_LABEL}")],
            );
            remove_file(&plist)?;
            println!("Uninstalled {}.", plist.display());
            Ok(())
        }
        _ => Err(NOT_HERE.to_owned()),
    }
}

/// The unit `install` writes on Linux: `run` with the config at `config`, restarted 10 s after a
/// failure.
fn systemd_unit(exe: &str, config: &str) -> String {
    // `$` starts a variable in a command line only.
    let exe = systemd_quote(&exe.replace('$', "$$"));
    let config = systemd_quote(&format!("DIRECTOR_MACHINE_CONFIG={config}"));
    format!(
        "[Unit]\n\
         Description=Director machine: serves this computer to a Director server\n\
         \n\
         [Service]\n\
         ExecStart={exe} run\n\
         Environment={config}\n\
         Restart=on-failure\n\
         RestartSec=10\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n"
    )
}

/// `value` as one quoted word in a unit file: `\` and `"` escaped, `%` (a specifier) doubled.
fn systemd_quote(value: &str) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    format!("\"{escaped}\"")
}

/// The agent `install` writes on macOS: `run` with the config at `config`, its output in `log`,
/// started again only after an exit that isn't 0.
fn launchd_plist(exe: &str, config: &str, log: &str) -> String {
    let [exe, config, log] = [exe, config, log].map(xml_escape);
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{AGENT_LABEL}</string>
	<key>ProgramArguments</key>
	<array>
		<string>{exe}</string>
		<string>run</string>
	</array>
	<key>EnvironmentVariables</key>
	<dict>
		<key>DIRECTOR_MACHINE_CONFIG</key>
		<string>{config}</string>
	</dict>
	<key>RunAtLoad</key>
	<true/>
	<key>KeepAlive</key>
	<dict>
		<key>SuccessfulExit</key>
		<false/>
	</dict>
	<key>StandardOutPath</key>
	<string>{log}</string>
	<key>StandardErrorPath</key>
	<string>{log}</string>
</dict>
</plist>
"#
    )
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// `path` as text a unit file or a plist can hold: Unicode, with no control characters (a line
/// break would end a unit file's line).
fn plain_path(path: &Path) -> Result<&str, String> {
    path.to_str()
        .filter(|text| !text.chars().any(char::is_control))
        .ok_or_else(|| {
            format!(
                "{} isn't plain Unicode text, which the service's file must hold",
                path.display()
            )
        })
}

fn home() -> Result<PathBuf, String> {
    std::env::home_dir().ok_or_else(|| "there is no home folder".to_owned())
}

/// Where systemd looks for a user's own units.
fn systemd_dir() -> Result<PathBuf, String> {
    Ok(match std::env::var_os("XDG_CONFIG_HOME") {
        Some(dir) => PathBuf::from(dir),
        None => home()?.join(".config"),
    }
    .join("systemd")
    .join("user"))
}

fn agent_path() -> Result<PathBuf, String> {
    Ok(home()?
        .join("Library/LaunchAgents")
        .join(format!("{AGENT_LABEL}.plist")))
}

/// This user's id, as launchd names their session's domain.
fn user_id() -> Result<String, String> {
    let output = std::process::Command::new("id")
        .arg("-u")
        .output()
        .map_err(|err| format!("running id: {err}"))?;
    let id = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if output.status.success() && !id.is_empty() {
        Ok(id)
    } else {
        Err("`id -u` gave no user id".to_owned())
    }
}

/// Runs `program` with `args`; its error output says why it failed.
fn command(program: &str, args: &[&str]) -> Result<(), String> {
    let output = std::process::Command::new(program)
        .args(args)
        .output()
        .map_err(|err| format!("running {program}: {err}"))?;
    if output.status.success() {
        return Ok(());
    }
    Err(format!(
        "`{program} {}` failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr).trim()
    ))
}

fn write_file(path: &Path, text: &str) -> Result<(), String> {
    let dir = path
        .parent()
        .ok_or_else(|| format!("{} has no folder", path.display()))?;
    std::fs::create_dir_all(dir).map_err(|err| format!("creating {}: {err}", dir.display()))?;
    std::fs::write(path, text).map_err(|err| format!("writing {}: {err}", path.display()))
}

fn remove_file(path: &Path) -> Result<(), String> {
    std::fs::remove_file(path).map_err(|err| format!("removing {}: {err}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unit_runs_this_program_with_its_config_and_restarts_it_after_a_failure() {
        let unit = systemd_unit(
            "/home/ann/bin/director-machine",
            "/home/ann/.config/director/machine.json",
        );
        assert!(
            unit.contains("\nExecStart=\"/home/ann/bin/director-machine\" run\n"),
            "{unit}"
        );
        assert!(
            unit.contains(
                "\nEnvironment=\"DIRECTOR_MACHINE_CONFIG=/home/ann/.config/director/machine.json\"\n"
            ),
            "{unit}"
        );
        assert!(
            unit.contains("\nRestart=on-failure\nRestartSec=10\n"),
            "{unit}"
        );
        assert!(unit.contains("\nWantedBy=default.target\n"), "{unit}");
        // A path's quotes, backslashes, specifiers and (in the command) variables stay literal.
        let odd = systemd_unit(r#"/opt/my "odd" \dir/100%/$HOME/dm"#, "/c/50%/$x.json");
        assert!(
            odd.contains(r#"ExecStart="/opt/my \"odd\" \\dir/100%%/$$HOME/dm" run"#),
            "{odd}"
        );
        assert!(
            odd.contains(r#"Environment="DIRECTOR_MACHINE_CONFIG=/c/50%%/$x.json""#),
            "{odd}"
        );
    }

    #[test]
    fn the_agent_runs_this_program_with_its_config_and_restarts_it_only_after_a_failure() {
        let plist = launchd_plist(
            "/Users/ann/bin/director-machine",
            "/Users/ann/.config/director/machine.json",
            "/Users/ann/Library/Logs/director-machine.log",
        );
        for part in [
            "<key>Label</key>\n\t<string>com.director.machine</string>",
            "<string>/Users/ann/bin/director-machine</string>\n\t\t<string>run</string>",
            "<key>DIRECTOR_MACHINE_CONFIG</key>\n\t\t<string>/Users/ann/.config/director/machine.json</string>",
            "<key>RunAtLoad</key>\n\t<true/>",
            "<key>SuccessfulExit</key>\n\t\t<false/>",
            "<key>StandardErrorPath</key>\n\t<string>/Users/ann/Library/Logs/director-machine.log</string>",
        ] {
            assert!(plist.contains(part), "{part}\n{plist}");
        }
        let odd = launchd_plist("/Apps/R&D <x>/dm", "/c/'q'.json", "/l");
        assert!(
            odd.contains("<string>/Apps/R&amp;D &lt;x&gt;/dm</string>"),
            "{odd}"
        );
        assert!(
            odd.contains("<string>/c/&apos;q&apos;.json</string>"),
            "{odd}"
        );
        // A path a unit file or a plist can't hold is refused.
        assert!(plain_path(Path::new("/a/line\nbreak")).is_err());
        assert_eq!(plain_path(Path::new("/plain/path")), Ok("/plain/path"));
    }
}
