//! `install --own-user`: runs the program as a user of its own, so the OS keeps a chat's shell to
//! what was shared, not everything its owner can read (`plans/install-own-user.md`). Linux only so
//! far; docs/machine-isolation.md does the same by hand on Windows.
//!
//! It makes the user, puts the program where only root writes and the config where root writes
//! and the user only reads, grants the user each share but the secrets in it (`grant`), and runs
//! the program as it through a system unit, which hides the homes but for the shares in them
//! (`view`). Run again, it brings all of that up to date, the program included. `share` and
//! `unshare`, with sudo, keep the grants and the unit in step (`after_share`, `after_unshare`).

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use crate::config::Config;
use crate::service::systemd_quote;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The user the program runs as, and its group.
pub(crate) const USER: &str = "director-machine";
/// Its home, where its git config and the coding CLIs' sign-ins go.
const HOME: &str = "/var/lib/director-machine";
/// The program, root's.
const PROGRAM: &str = "/usr/local/bin/director-machine";
/// The config: root's, readable by the user's group alone.
pub(crate) const CONFIG: &str = "/etc/director-machine/machine.json";
/// Paths given to one `setfacl`.
const BATCH: usize = 500;
/// The ACL entry a granted file or folder gets.
const GRANTED: &str = "u:director-machine:rwX";
/// The ACL entry a secret in a share gets: the user's own entry is checked before "other", so a
/// `.env` that every user may read stays out of its reach.
const DENIED: &str = "u:director-machine:---";
/// Where the homes are, which the service sees only the shares in (`ProtectHome=tmpfs`).
const HOMES: [&str; 3] = ["/home", "/root", "/run/user"];
#[cfg(not(target_os = "linux"))]
const NOT_HERE: &str = "install --own-user is for Linux so far; on Windows, docs/machine-isolation.md \
     sets it up by hand";

/// The system unit: `run` as `USER`, with the system config and `path` as its PATH (if any),
/// restarted 10 s after a failure and not after a removed machine's exit (0). `ProtectSystem=full`
/// keeps `/usr`, `/boot` and `/etc` read-only, and `view` hides the homes and the closed folders
/// above a share, but for the shares in them.
fn system_unit(path: Option<&str>, view: &View) -> String {
    let config = systemd_quote(&format!("DIRECTOR_MACHINE_CONFIG={CONFIG}"));
    let path = path
        .map(|path| format!("Environment={}\n", systemd_quote(&format!("PATH={path}"))))
        .unwrap_or_default();
    let hidden: String = view
        .hidden
        .iter()
        .map(|dir| {
            let dir = format!("{}:ro", dir.display());
            format!("TemporaryFileSystem={}\n", systemd_quote(&dir))
        })
        .collect();
    // `-`: a share deleted since doesn't keep the program from starting. A `:` would end the
    // path, so it is escaped.
    let bound: String = view
        .bound
        .iter()
        .map(|share| {
            let share = systemd_quote(&format!("-{}", share.display())).replace(':', "\\:");
            format!("BindPaths={share}\n")
        })
        .collect();
    format!(
        "[Unit]\n\
         Description=Director machine, as its own user\n\
         After=network-online.target\n\
         Wants=network-online.target\n\
         \n\
         [Service]\n\
         Type=exec\n\
         User={USER}\n\
         Group={USER}\n\
         Environment={config}\n\
         {path}\
         ExecStart={PROGRAM} run\n\
         Restart=on-failure\n\
         RestartSec=10\n\
         NoNewPrivileges=yes\n\
         PrivateTmp=yes\n\
         ProtectSystem=full\n\
         ProtectHome=tmpfs\n\
         {hidden}\
         {bound}\
         \n\
         [Install]\n\
         WantedBy=multi-user.target\n"
    )
}

/// What `walk` found under a share: what to grant, and what it left out as secrets.
#[derive(Debug, Default, PartialEq)]
struct Walked {
    folders: Vec<PathBuf>,
    files: Vec<PathBuf>,
    secrets: Vec<PathBuf>,
}

/// Every folder and file under `root`, `root` first, without what usually holds secrets
/// (`holds_secrets`: `.ssh`, keys, `.env` files...), which it lists apart and never goes into. A
/// link is neither listed nor followed: `setfacl` would change what it points to.
fn walk(root: &Path) -> Result<Walked, String> {
    let mut walked = Walked {
        folders: vec![root.to_path_buf()],
        ..Walked::default()
    };
    let mut next = vec![root.to_path_buf()];
    while let Some(folder) = next.pop() {
        let entries = std::fs::read_dir(&folder)
            .map_err(|err| format!("listing {}: {err}", folder.display()))?;
        for entry in entries {
            let entry = entry.map_err(|err| format!("listing {}: {err}", folder.display()))?;
            let path = entry.path();
            let kind = entry
                .file_type()
                .map_err(|err| format!("reading {}: {err}", path.display()))?;
            if kind.is_symlink() {
                continue;
            }
            if director_machine::holds_secrets(&path) {
                walked.secrets.push(path);
            } else if kind.is_dir() {
                walked.folders.push(path.clone());
                next.push(path);
            } else {
                walked.files.push(path);
            }
        }
    }
    walked.secrets.sort();
    Ok(walked)
}

/// The folders above `share`, nearest first, that `passable` says others can't pass through.
fn closed_above(share: &Path, passable: impl Fn(&Path) -> bool) -> Vec<PathBuf> {
    share
        .ancestors()
        .skip(1)
        .filter(|folder| !passable(folder))
        .map(Path::to_path_buf)
        .collect()
}

/// What the service sees beyond its user's permissions: the folders it hides besides `HOMES`,
/// and the shares mounted back into those and `HOMES`.
#[derive(Debug, Default, PartialEq)]
struct View {
    hidden: Vec<PathBuf>,
    bound: Vec<PathBuf>,
}

/// The `View` for `shares`. The user doesn't pass through a closed folder above a share, which
/// would let it read anything in there that every user may read (another project's `.env`): the
/// folder is hidden instead, the top-most such one, and the share mounted back. A share in
/// another share is reached through it.
fn view(shares: &[PathBuf], passable: impl Fn(&Path) -> bool) -> Result<View, String> {
    let mut view = View::default();
    for share in shares {
        if shares
            .iter()
            .any(|other| other != share && share.starts_with(other))
        {
            continue;
        }
        if HOMES.iter().any(|home| share.starts_with(home)) {
            view.bound.push(share.clone());
            continue;
        }
        let top = closed_above(share, &passable)
            .into_iter()
            .rfind(|folder| folder.parent().is_some());
        if let Some(top) = top {
            if top.to_string_lossy().contains(':') {
                return Err(format!(
                    "{} is above a share and has a `:` in its name, which a systemd unit can't \
                     hide: share a folder elsewhere",
                    top.display()
                ));
            }
            view.hidden.push(top);
            view.bound.push(share.clone());
        }
    }
    let hidden = std::mem::take(&mut view.hidden);
    view.hidden = hidden
        .iter()
        .filter(|dir| {
            !hidden
                .iter()
                .any(|other| other != *dir && dir.starts_with(other))
        })
        .cloned()
        .collect();
    view.hidden.sort();
    view.hidden.dedup();
    view.bound.sort();
    Ok(view)
}

/// `setfacl` runs that give `options` to `paths`, `BATCH` paths a run.
fn setfacl_runs(options: &[&str], paths: &[PathBuf]) -> Vec<Vec<OsString>> {
    paths
        .chunks(BATCH)
        .map(|batch| {
            options
                .iter()
                .map(OsString::from)
                .chain(batch.iter().map(|path| path.as_os_str().to_owned()))
                .collect()
        })
        .collect()
}

/// The `safe.directory` entries that let the user's git work in `share`'s repositories, which
/// its owner owns: the share, and (git 2.46 and later) every repository under it.
fn safe_directories(share: &Path) -> [String; 2] {
    let share = share.to_string_lossy();
    [
        share.to_string(),
        format!("{}/*", share.trim_end_matches('/')),
    ]
}

/// Whether a share is a home folder, all of whose files but its secrets the user then reaches.
fn is_home(share: &Path) -> bool {
    share == Path::new("/root")
        || share.parent() == Some(Path::new("/home"))
        || std::env::home_dir().is_some_and(|home| home == share)
}

#[cfg(target_os = "linux")]
pub(crate) use linux::{after_share, after_unshare, install, installed_system_service, uninstall};

#[cfg(not(target_os = "linux"))]
pub(crate) fn install() -> Result<(), String> {
    Err(NOT_HERE.to_owned())
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn after_share(_: &Path, _: &Config, _: &[PathBuf]) -> Result<(), String> {
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn after_unshare(_: &Path, _: &Config, _: &[PathBuf]) -> Result<(), String> {
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn uninstall() -> Result<(), String> {
    Err(NOT_HERE.to_owned())
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn installed_system_service() -> bool {
    false
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use crate::config::{load, save, user_config_path};
    use crate::service::install_path;
    use director_machine::service_files::{SYSTEM_UNIT, UNIT_NAME};
    use std::ffi::{CStr, CString};
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    /// An account from the password database.
    struct Account {
        uid: u32,
        gid: u32,
        home: PathBuf,
    }

    fn account(name: &str) -> Option<Account> {
        let name = CString::new(name).ok()?;
        // SAFETY: a NUL-terminated name; the entry is read before any other call could reuse
        // its static storage (this program is one thread here).
        unsafe {
            let entry = libc::getpwnam(name.as_ptr());
            if entry.is_null() {
                return None;
            }
            let home = CStr::from_ptr((*entry).pw_dir)
                .to_string_lossy()
                .into_owned();
            Some(Account {
                uid: (*entry).pw_uid,
                gid: (*entry).pw_gid,
                home: PathBuf::from(home),
            })
        }
    }

    fn is_root() -> bool {
        // SAFETY: no arguments, no failure.
        unsafe { libc::geteuid() == 0 }
    }

    /// Whether `program` is on PATH.
    fn found(program: &str) -> bool {
        std::env::var_os("PATH")
            .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(program).is_file()))
    }

    /// Runs `program` with `args`; its error output says why it failed.
    fn run(
        program: &str,
        args: impl IntoIterator<Item = impl Into<OsString>>,
    ) -> Result<(), String> {
        let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
        let output = std::process::Command::new(program)
            .args(&args)
            .output()
            .map_err(|err| format!("running {program}: {err}"))?;
        if output.status.success() {
            return Ok(());
        }
        let shown: Vec<_> = args
            .iter()
            .take(4)
            .map(|arg| arg.to_string_lossy())
            .collect();
        Err(format!(
            "`{program} {}{}` failed: {}",
            shown.join(" "),
            if args.len() > 4 { " ..." } else { "" },
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }

    /// The config to install from, the first that exists: the one `DIRECTOR_MACHINE_CONFIG`
    /// names, the sudo user's own, root's own, or the system config from an earlier run.
    fn source(sudo_user: Option<&Account>) -> Result<PathBuf, String> {
        if let Some(path) = std::env::var_os("DIRECTOR_MACHINE_CONFIG") {
            return Ok(PathBuf::from(path));
        }
        let theirs = sudo_user.map(|user| user.home.join(".config/director/machine.json"));
        theirs
            .into_iter()
            .chain([user_config_path()?, PathBuf::from(CONFIG)])
            .find(|path| path.is_file())
            .ok_or_else(|| {
                "this computer hasn't joined a server: run `director-machine join <server> <code>` \
                 first, then this"
                    .to_owned()
            })
    }

    /// `install --own-user`.
    pub(crate) fn install() -> Result<(), String> {
        if !is_root() {
            return Err(
                "install --own-user makes a user and a system service: run it with sudo".into(),
            );
        }
        let sudo_user = std::env::var("SUDO_USER")
            .ok()
            .and_then(|name| account(&name));
        if let Some(user) = &sudo_user {
            let unit = user.home.join(".config/systemd/user").join(UNIT_NAME);
            if unit.exists() {
                return Err(format!(
                    "director-machine already runs as you ({}): run `director-machine uninstall` \
                     without sudo first, so two copies don't run on one machine's token",
                    unit.display()
                ));
            }
        }
        let from = source(sudo_user.as_ref())?;
        let config = load(&from)?;
        if let Some(root) = config.roots.iter().find(|root| root.parent().is_none()) {
            return Err(format!(
                "{} is shared: granting its user the whole filesystem is for you to do by hand. \
                 Share the folders it works in instead (`director-machine unshare {0}`)",
                root.display()
            ));
        }
        let mut missing: Vec<&str> = ["setfacl", "systemctl"]
            .into_iter()
            .filter(|program| !found(program))
            .collect();
        if account(USER).is_none() && !found("useradd") {
            missing.push("useradd");
        }
        if !missing.is_empty() {
            return Err(format!(
                "{} isn't installed (setfacl is in the `acl` package); nothing was changed",
                missing.join(", ")
            ));
        }

        let user = match account(USER) {
            Some(user) => user,
            None => {
                let shell = ["/usr/sbin/nologin", "/sbin/nologin", "/bin/false"]
                    .into_iter()
                    .find(|shell| Path::new(shell).exists())
                    .unwrap_or("/bin/false");
                run(
                    "useradd",
                    [
                        "--system",
                        "--create-home",
                        "--home-dir",
                        HOME,
                        "--shell",
                        shell,
                        USER,
                    ],
                )?;
                println!("Made the user {USER}, with its home {HOME}.");
                account(USER).ok_or("useradd made no user")?
            }
        };

        install_program()?;
        install_config(&config, user.gid)?;
        for share in &config.roots {
            grant(share, &user)?;
        }
        write_unit(&config)?;
        run("systemctl", ["daemon-reload"])?;
        run("systemctl", ["enable", UNIT_NAME])?;
        run("systemctl", ["restart", UNIT_NAME])?;
        if from != Path::new(CONFIG) {
            std::fs::remove_file(&from)
                .map_err(|err| format!("removing {} after copying it: {err}", from.display()))?;
            println!("Moved {} to {CONFIG}.", from.display());
        }
        println!(
            "Installed {SYSTEM_UNIT}: director-machine runs as {USER} now and at each boot, and \
             restarts after a failure.\nIts log: journalctl -u director-machine\n\
             Change what it shares with sudo (`sudo director-machine share <folder>`), which \
             grants {USER} the folder too and restarts it. To update it, run this again with \
             the new program.\n\
             Claude Code or Codex, if it offers them, need signing in as {USER}: \
             sudo -u {USER} -H claude auth login, or codex login."
        );
        Ok(())
    }

    /// Copies this program to `PROGRAM`, root's, through a temp file, so a copy running from
    /// there isn't changed under it. Nothing to do when this is that copy.
    fn install_program() -> Result<(), String> {
        let own = std::env::current_exe()
            .and_then(std::fs::canonicalize)
            .map_err(|err| format!("finding this program's own path: {err}"))?;
        if own == Path::new(PROGRAM) {
            return Ok(());
        }
        let dir = Path::new(PROGRAM).parent().expect("PROGRAM is in a folder");
        std::fs::create_dir_all(dir).map_err(|err| format!("creating {}: {err}", dir.display()))?;
        let temp = Path::new(PROGRAM).with_extension("new");
        std::fs::copy(&own, &temp)
            .and_then(|_| std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o755)))
            .and_then(|()| std::os::unix::fs::chown(&temp, Some(0), Some(0)))
            .and_then(|()| std::fs::rename(&temp, PROGRAM))
            .map_err(|err| format!("installing the program at {PROGRAM}: {err}"))?;
        println!("Installed the program at {PROGRAM}.");
        Ok(())
    }

    /// Writes `config` to `CONFIG`: its folder `0750` and the file `0640`, root's, with group
    /// `gid`, so the user reads it and only root changes it.
    fn install_config(config: &Config, gid: u32) -> Result<(), String> {
        let config_file = Path::new(CONFIG);
        let dir = config_file.parent().expect("CONFIG is in a folder");
        let set = |path: &Path, mode: u32| {
            std::os::unix::fs::chown(path, Some(0), Some(gid))
                .and_then(|()| {
                    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
                })
                .map_err(|err| format!("setting who may read {}: {err}", path.display()))
        };
        std::fs::create_dir_all(dir).map_err(|err| format!("creating {}: {err}", dir.display()))?;
        set(dir, 0o750)?;
        save(config_file, config)?;
        set(config_file, 0o640)
    }

    /// Grants `user` `share`: read and write on all in it but its secrets (`walk`), which it denies
    /// them; the same for what is made in it later, with its owner keeping the same on what `user`
    /// makes; and git's trust in its repositories. The folders above it stay as they are: the
    /// unit mounts the share where the user reaches it (`view`).
    fn grant(share: &Path, user: &Account) -> Result<(), String> {
        if is_home(share) {
            println!(
                "Note: {} is a home folder. {USER} reaches everything in it but its secrets; share \
                 the folders it works in instead to keep the rest from it.",
                share.display()
            );
        }
        let walked = walk(share)?;
        let owner = std::fs::metadata(share)
            .map_err(|err| format!("reading {}: {err}", share.display()))?
            .uid();
        let everything: Vec<PathBuf> = walked
            .folders
            .iter()
            .chain(&walked.files)
            .cloned()
            .collect();
        for args in setfacl_runs(&["-m", GRANTED], &everything) {
            run("setfacl", args)?;
        }
        let inherited = format!("{GRANTED},u:{owner}:rwX");
        for args in setfacl_runs(&["-d", "-m", &inherited], &walked.folders) {
            run("setfacl", args)?;
        }
        for args in setfacl_runs(&["-m", DENIED], &walked.secrets) {
            run("setfacl", args)?;
        }
        trust_in_git(share, user)?;
        println!(
            "Granted {USER} {} ({} folders, {} files){}.",
            share.display(),
            walked.folders.len(),
            walked.files.len(),
            match walked.secrets.len() {
                0 => String::new(),
                n => format!(
                    ", but denied the {n} that hold secrets, such as {}",
                    walked.secrets[0].display()
                ),
            }
        );
        Ok(())
    }

    /// Adds `share`'s `safe_directories` the user's git config lacks, if git is here: without
    /// them its git refuses repositories it doesn't own ("dubious ownership").
    fn trust_in_git(share: &Path, user: &Account) -> Result<(), String> {
        if !found("git") {
            return Ok(());
        }
        let file = user.home.join(".gitconfig");
        let listed = std::process::Command::new("git")
            .arg("config")
            .arg("--file")
            .arg(&file)
            .args(["--get-all", "safe.directory"])
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
            .unwrap_or_default();
        for entry in safe_directories(share) {
            if !listed.lines().any(|line| line == entry) {
                run(
                    "git",
                    [
                        OsString::from("config"),
                        "--file".into(),
                        file.clone().into(),
                        "--add".into(),
                        "safe.directory".into(),
                        entry.into(),
                    ],
                )?;
            }
        }
        std::os::unix::fs::chown(&file, Some(user.uid), Some(user.gid))
            .map_err(|err| format!("giving {} to {USER}: {err}", file.display()))
    }

    /// Writes the system unit for `config`'s shares; whether it changed.
    fn write_unit(config: &Config) -> Result<bool, String> {
        let passable =
            |folder: &Path| std::fs::metadata(folder).is_ok_and(|meta| meta.mode() & 0o001 != 0);
        let unit = system_unit(install_path().as_deref(), &view(&config.roots, passable)?);
        if std::fs::read_to_string(SYSTEM_UNIT).is_ok_and(|old| old == unit) {
            return Ok(false);
        }
        std::fs::write(SYSTEM_UNIT, unit).map_err(|err| format!("writing {SYSTEM_UNIT}: {err}"))?;
        Ok(true)
    }

    /// After a change to the shares: with the service installed, its unit rewritten for them, and
    /// the service restarted if that changed what it sees.
    fn refresh_unit(config: &Config) -> Result<(), String> {
        if !Path::new(SYSTEM_UNIT).exists() || !write_unit(config)? {
            return Ok(());
        }
        run("systemctl", ["daemon-reload"])?;
        run("systemctl", ["restart", UNIT_NAME])?;
        println!("Restarted director-machine, so it sees the change.");
        Ok(())
    }

    /// Whether `config_file` is the system config, which `install --own-user` made.
    fn is_system(config_file: &Path) -> bool {
        config_file == Path::new(CONFIG)
    }

    /// After `share` saved `config_file`: with the system config, grants the user `shared` (again,
    /// for one shared already: files moved in since keep their own permissions), then refreshes
    /// the unit.
    pub(crate) fn after_share(
        config_file: &Path,
        config: &Config,
        shared: &[PathBuf],
    ) -> Result<(), String> {
        if !is_system(config_file) {
            return Ok(());
        }
        let user = account(USER).ok_or_else(|| format!("there is no user {USER}"))?;
        shared.iter().try_for_each(|share| grant(share, &user))?;
        refresh_unit(config)
    }

    /// After `unshare` saved `config_file`: with the system config, takes the user's entries
    /// from `removed`, grants again each share still in `config` that is inside one of them, or
    /// holds one, then refreshes the unit.
    pub(crate) fn after_unshare(
        config_file: &Path,
        config: &Config,
        removed: &[PathBuf],
    ) -> Result<(), String> {
        if !is_system(config_file) {
            return Ok(());
        }
        let user = account(USER).ok_or_else(|| format!("there is no user {USER}"))?;
        for folder in removed.iter().filter(|folder| folder.exists()) {
            run(
                "setfacl",
                [
                    OsString::from("-R"),
                    "-x".into(),
                    "u:director-machine,d:u:director-machine".into(),
                    folder.clone().into(),
                ],
            )?;
            println!("Took {} from {USER}.", folder.display());
        }
        config
            .roots
            .iter()
            .filter(|share| {
                removed
                    .iter()
                    .any(|gone| share.starts_with(gone) || gone.starts_with(share))
            })
            .try_for_each(|share| grant(share, &user))?;
        refresh_unit(config)
    }

    /// Whether `uninstall` is for the system service: run as root where it is installed.
    pub(crate) fn installed_system_service() -> bool {
        is_root() && Path::new(SYSTEM_UNIT).exists()
    }

    /// `uninstall`, as root, where `install --own-user` ran: stops and removes the system
    /// service, and says how to remove the rest.
    pub(crate) fn uninstall() -> Result<(), String> {
        run("systemctl", ["disable", "--now", UNIT_NAME])?;
        std::fs::remove_file(SYSTEM_UNIT)
            .map_err(|err| format!("removing {SYSTEM_UNIT}: {err}"))?;
        run("systemctl", ["daemon-reload"])?;
        let shares = load(Path::new(CONFIG))
            .map(|config| config.roots)
            .unwrap_or_default();
        let ungrant: Vec<String> = shares
            .iter()
            .map(|share| format!("  setfacl -R -x u:{USER},d:u:{USER} {}", share.display()))
            .collect();
        println!(
            "Uninstalled {SYSTEM_UNIT}. Left as they were:\n\
             - the user and its home: userdel --remove {USER}\n\
             - the program: rm {PROGRAM}\n\
             - the config, with the machine's token: {CONFIG}. To run the program as yourself \
             again, move it to ~/.config/director/machine.json, owned by you, then run \
             `director-machine install` without sudo.\n\
             - the grants on the shares:\n{}",
            ungrant.join("\n")
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unit_runs_the_program_as_its_user_with_the_system_config() {
        let view = View {
            hidden: vec![PathBuf::from("/srv/team")],
            bound: vec![
                PathBuf::from("/home/ann/My Work"),
                PathBuf::from("/home/ann/a:b"),
                PathBuf::from("/srv/team/app"),
            ],
        };
        let unit = system_unit(Some("/usr/local/bin:/usr/bin"), &view);
        for part in [
            "\nUser=director-machine\nGroup=director-machine\n",
            "\nEnvironment=\"DIRECTOR_MACHINE_CONFIG=/etc/director-machine/machine.json\"\n",
            "\nEnvironment=\"PATH=/usr/local/bin:/usr/bin\"\n",
            "\nExecStart=/usr/local/bin/director-machine run\n",
            "\nRestart=on-failure\nRestartSec=10\n",
            "\nNoNewPrivileges=yes\nPrivateTmp=yes\nProtectSystem=full\nProtectHome=tmpfs\n",
            // As tried on systemd 257: quoted, `-` inside, a `:` escaped.
            "\nTemporaryFileSystem=\"/srv/team:ro\"\n\
             BindPaths=\"-/home/ann/My Work\"\n\
             BindPaths=\"-/home/ann/a\\:b\"\n\
             BindPaths=\"-/srv/team/app\"\n",
            "\nWantedBy=multi-user.target\n",
        ] {
            assert!(unit.contains(part), "{part}\n{unit}");
        }
        let bare = system_unit(None, &View::default());
        assert!(!bare.contains("PATH=") && !bare.contains("BindPaths"));
    }

    #[test]
    fn the_view_hides_the_homes_and_closed_folders_but_mounts_the_shares_back() {
        let open = |folder: &Path| !folder.starts_with("/srv/team") && folder != Path::new("/data");
        let shares: Vec<PathBuf> = [
            "/home/ann/dev",
            "/home/ann/dev/app",
            "/srv/team/a",
            "/srv/team/b/deep",
            "/data/x",
            "/opt/work",
        ]
        .map(PathBuf::from)
        .into();
        assert_eq!(
            view(&shares, open).unwrap(),
            View {
                // The top-most closed folder, once; `/opt` is open, so `/opt/work` needs nothing.
                hidden: vec![PathBuf::from("/data"), PathBuf::from("/srv/team")],
                // `/home/ann/dev/app` is reached through `/home/ann/dev`.
                bound: [
                    "/data/x",
                    "/home/ann/dev",
                    "/srv/team/a",
                    "/srv/team/b/deep"
                ]
                .map(PathBuf::from)
                .into(),
            }
        );
        let colon = view(&[PathBuf::from("/srv/a:b/c")], |folder| {
            folder != Path::new("/srv/a:b")
        });
        assert!(colon.unwrap_err().contains("`:`"));
        // `/` is never hidden, closed or not.
        assert_eq!(
            view(&[PathBuf::from("/x")], |_| false).unwrap(),
            View::default()
        );
    }

    #[test]
    fn the_walk_leaves_out_links_and_secrets_and_never_goes_into_them() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for folder in ["src/deep", ".ssh", ".config/gh", ".git"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        for file in [
            "a.txt",
            "src/deep/b.rs",
            ".env",
            ".ssh/id_ed25519",
            ".config/gh/hosts.yml",
            ".git/config",
            "server.pem",
        ] {
            std::fs::write(root.join(file), "x").unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink("/", root.join("everything")).unwrap();
        let walked = walk(root).unwrap();
        let relative = |paths: &[PathBuf]| {
            let mut paths: Vec<String> = paths
                .iter()
                // With `/` between names on Windows too.
                .map(|path| {
                    path.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/")
                })
                .collect();
            paths.sort();
            paths
        };
        assert_eq!(
            relative(&walked.folders),
            ["", ".config", ".git", "src", "src/deep"]
        );
        // `.git/config` holds no secret, and git needs it.
        assert_eq!(
            relative(&walked.files),
            [".git/config", "a.txt", "src/deep/b.rs"]
        );
        assert_eq!(
            relative(&walked.secrets),
            [".config/gh", ".env", ".ssh", "server.pem"]
        );
    }

    #[test]
    fn the_folders_others_cant_pass_above_a_share_are_listed_nearest_first() {
        let open = [Path::new("/"), Path::new("/home")];
        let closed = closed_above(Path::new("/home/ann/dev/app"), |folder| {
            open.contains(&folder)
        });
        assert_eq!(closed, [Path::new("/home/ann/dev"), Path::new("/home/ann")]);
    }

    #[test]
    fn setfacl_gets_its_paths_in_batches() {
        let paths: Vec<PathBuf> = (0..BATCH + 2)
            .map(|n| PathBuf::from(format!("/s/{n}")))
            .collect();
        let runs = setfacl_runs(&["-m", GRANTED], &paths);
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].len(), BATCH + 2);
        assert_eq!(runs[0][..3], ["-m", GRANTED, "/s/0"].map(OsString::from));
        assert_eq!(
            runs[1],
            ["-m", GRANTED, "/s/500", "/s/501"].map(OsString::from)
        );
        assert!(setfacl_runs(&["-m", GRANTED], &[]).is_empty());
    }

    #[test]
    fn git_trusts_the_share_and_the_repositories_under_it() {
        assert_eq!(
            safe_directories(Path::new("/home/ann/dev")),
            ["/home/ann/dev", "/home/ann/dev/*"]
        );
        assert!(is_home(Path::new("/home/ann")));
        assert!(is_home(Path::new("/root")));
        assert!(!is_home(Path::new("/home/ann/dev")));
    }
}
