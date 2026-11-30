//! A machine's own program: which build it is (`this_build`), so its server can tell whether it
//! runs the build the server offers, and replacing it with that build (`Op::Update`,
//! `plans/machine-self-update.md`).
//!
//! An update is allowed only where the server could already replace the program through the
//! shell: the shell on, the machine unlocked, and the program's folder writable by the user it
//! runs as (`refusal`, then `install`'s first step). So it gives a server no reach it didn't
//! have. The new file is checked twice before it replaces anything: its SHA-256 must be the one
//! the server named, and it must run and say so (`version`). The old program stays beside it as
//! `<program>.old`, the way back by hand.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::file_tools::rename_durably;
use crate::protocol::{Answer, Build, Running, Shared};

/// Most bytes a new program may be: a release's is about 10 MB, but a Linux debug build, which
/// QA runs, is 169 MB with its debug info. It goes to disk as it arrives, not into memory.
const MAX_PROGRAM_BYTES: u64 = 256 << 20;
/// How long the download may take, to its last byte.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(240);
/// How long the new program has to answer `version`.
const VERSION_WAIT: Duration = Duration::from_secs(10);

/// Why a machine with the shell off isn't updated from its server.
const SHELL_OFF: &str = "the shell is off on this machine, so it isn't updated from its server: \
                         update it at the computer, or turn the shell on there \
                         (`director-machine shell on`)";

/// This program's target as the server names builds: `std::env::consts::OS`-`ARCH`.
pub fn target() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// What `director-machine version` prints for `build`: `director-machine <version> <target>
/// <sha256>`.
pub fn version_line(build: &Build) -> String {
    format!(
        "director-machine {} {} {}",
        env!("CARGO_PKG_VERSION"),
        build.target,
        build.sha256
    )
}

/// The build in the file at `exe`: this program's target, and the file's SHA-256. Reads the whole
/// file (about 10 MB for a release).
pub fn this_build(exe: &Path) -> io::Result<Build> {
    Ok(Build {
        target: target(),
        sha256: sha256_of_file(exe)?,
    })
}

/// The SHA-256 of the file at `path`, as 64 lowercase hex digits: a `Build`'s, for a server to
/// hash the builds it offers.
pub fn sha256_of_file(path: &Path) -> io::Result<String> {
    sha256_of(File::open(path)?)
}

/// The SHA-256 of what `reader` holds, as 64 lowercase hex digits.
fn sha256_of(mut reader: impl Read) -> io::Result<String> {
    let mut hasher = Sha256::new();
    let mut chunk = vec![0u8; 64 << 10];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => hasher.update(&chunk[..read]),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// What an update would stop on this machine now.
pub fn running(shared: &Shared) -> Running {
    let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    Running {
        shells: count(shared.shells.running()),
        jobs: count(shared.jobs.running()),
        harnesses: count(shared.harness_runs.running()),
        kernels: count(shared.kernels.owners().len()),
        terminals: count(shared.terminals.owners().len()),
    }
}

/// Why an update that has its build must not put it in place now: the machine is locked (since
/// `refusal` let it start), or serves nothing.
pub fn refusal_to_swap(shared: &Shared) -> Option<String> {
    match refusal(shared, true) {
        None => None,
        Some(Answer::NeedsUnlock) => Some(
            "the machine was locked while the build downloaded; unlock it and update again"
                .to_owned(),
        ),
        Some(Answer::Refused(why)) => Some(why),
        Some(_) => Some("the machine can't take the update now".to_owned()),
    }
}

/// Why this machine won't update now, as the answer to send; `None`: it may go ahead
/// (`install`). `force`: even if something is running.
pub fn refusal(shared: &Shared, force: bool) -> Option<Answer> {
    let serving = match shared.serving() {
        Ok(serving) => serving,
        Err(why) => return Some(Answer::Refused(why)),
    };
    let locked = serving
        .limits
        .lock
        .as_ref()
        .is_some_and(|lock| !lock.is_open(Instant::now()));
    gate(serving.limits.shell, locked, running(shared), force)
}

/// `refusal`'s order: the shell off, then locked, then busy (unless `force`).
fn gate(shell: bool, locked: bool, running: Running, force: bool) -> Option<Answer> {
    if !shell {
        return Some(Answer::Refused(SHELL_OFF.to_owned()));
    }
    if locked {
        return Some(Answer::NeedsUnlock);
    }
    if !force && running != Running::default() {
        return Some(Answer::Busy(running));
    }
    None
}

/// Replaces the program at `exe` with the build `want` names, fetched by `download` (the
/// server's build for this target, with this machine's token): `<exe>.new` is written beside it,
/// its SHA-256 must be `want`'s, and it must run and say it is `want` (`version`). Only then is
/// the program kept as `<exe>.old` and `<exe>.new` put in its place. Any failure leaves the
/// program as it was and removes `<exe>.new`, and says why, for its owner. `refused` is asked
/// right before the swap, so a machine locked while the build downloaded keeps its program.
pub async fn install(
    download: reqwest::RequestBuilder,
    exe: &Path,
    want: &Build,
    refused: impl FnOnce() -> Option<String>,
) -> Result<(), String> {
    let new = beside(exe, ".new");
    // First, so a folder only an administrator may write to is refused before a download.
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&new)
        .map_err(|err| match err.kind() {
            io::ErrorKind::PermissionDenied => format!(
                "only an administrator can replace the program in {}: update it at the computer \
                 as one",
                folder_of(exe).display()
            ),
            _ => format!("writing {}: {err}", new.display()),
        })?;
    let installed = async {
        let mut file = file;
        fetch_into(download, &mut file, &new, want).await?;
        let finished = tokio::task::spawn_blocking(move || finish_program(file))
            .await
            .expect("finishing the new program panicked");
        finished.map_err(|err| format!("writing {}: {err}", new.display()))?;
        check_runs(&new, want).await?;
        if let Some(why) = refused() {
            return Err(why);
        }
        let (exe, new) = (exe.to_owned(), new.clone());
        tokio::task::spawn_blocking(move || swap(&exe, &new))
            .await
            .expect("swapping the program panicked")
    }
    .await;
    if installed.is_err() {
        // Gone already once it's in place; nothing else would remove it.
        let _ = fs::remove_file(&new);
    }
    installed
}

/// Writes the server's build into `file`, which is `new`, as it arrives, hashing it: a 200 within
/// `DOWNLOAD_TIMEOUT`, at most `MAX_PROGRAM_BYTES`, whose SHA-256 is `want`'s.
async fn fetch_into(
    download: reqwest::RequestBuilder,
    file: &mut File,
    new: &Path,
    want: &Build,
) -> Result<(), String> {
    let failed = |err: reqwest::Error| format!("downloading the new program failed: {err}");
    let mut response = download
        .timeout(DOWNLOAD_TIMEOUT)
        .send()
        .await
        .map_err(failed)?;
    if !response.status().is_success() {
        return Err(format!(
            "downloading the new program failed: the server answered {}",
            response.status()
        ));
    }
    let too_big = || format!("the new program is over {} MB", MAX_PROGRAM_BYTES >> 20);
    if response
        .content_length()
        .is_some_and(|length| length > MAX_PROGRAM_BYTES)
    {
        return Err(too_big());
    }
    let (mut hasher, mut length) = (Sha256::new(), 0u64);
    while let Some(chunk) = response.chunk().await.map_err(failed)? {
        length += chunk.len() as u64;
        if length > MAX_PROGRAM_BYTES {
            return Err(too_big());
        }
        hasher.update(&chunk);
        // Into the page cache: a chunk's write doesn't wait on the disk (`finish_program` does).
        file.write_all(&chunk)
            .map_err(|err| format!("writing {}: {err}", new.display()))?;
    }
    if hex(&hasher.finalize()) != want.sha256 {
        return Err(
            "the download isn't the build the server named (its SHA-256 differs); nothing was \
             replaced"
                .to_owned(),
        );
    }
    Ok(())
}

/// The new program, written: runnable, and on disk.
fn finish_program(file: File) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o755))?;
    }
    file.sync_all()
}

/// Whether the program at `new` runs here and says it is `want`: `version` must exit 0 within
/// `VERSION_WAIT` and print `want`'s target and SHA-256. That catches a file the OS won't run (the
/// wrong architecture, Windows' Smart App Control) before anything is replaced.
async fn check_runs(new: &Path, want: &Build) -> Result<(), String> {
    let output = tokio::time::timeout(VERSION_WAIT, version_of(new))
        .await
        .map_err(|_| {
            format!(
                "the new program didn't answer `version` within {} s",
                VERSION_WAIT.as_secs()
            )
        })?
        .map_err(|err| format!("the new program won't run here: {err}"))?;
    if !output.status.success() {
        return Err(format!(
            "the new program's `version` failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let said = String::from_utf8_lossy(&output.stdout);
    match said.split_whitespace().collect::<Vec<_>>()[..] {
        ["director-machine", _, target, sha256]
            if target == want.target && sha256 == want.sha256 =>
        {
            Ok(())
        }
        _ => Err(format!(
            "the new program says it is {:?}, not the build the server named",
            said.trim()
        )),
    }
}

/// What `<new> version` writes and how it exits.
async fn version_of(new: &Path) -> io::Result<std::process::Output> {
    let run = || async {
        let mut command = tokio::process::Command::new(new);
        command
            .arg("version")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        command.output().await
    };
    // Linux refuses to run a file some process still has open for writing (ETXTBSY): a child
    // that another thread forked while `<new>` was being written holds it until that child's
    // own exec closes it, a moment later. So it's tried again, for up to a second.
    #[cfg(target_os = "linux")]
    for _ in 0..20 {
        match run().await {
            Err(err) if err.raw_os_error() == Some(libc::ETXTBSY) => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            output => return output,
        }
    }
    run().await
}

/// Puts `new` where `exe` is, keeping `exe`'s file as `<exe>.old` (replacing an older one).
/// A rename over a running program works here, and `exe` is never missing.
#[cfg(unix)]
fn swap(exe: &Path, new: &Path) -> Result<(), String> {
    let old = beside(exe, ".old");
    fs::copy(exe, &old)
        .map_err(|err| format!("keeping the program as {}: {err}", old.display()))?;
    rename_durably(new, exe).map_err(|err| format!("putting the new program in place: {err}"))
}

/// Puts `new` where `exe` is, keeping `exe`'s file as `<exe>.old` (replacing an older one). A
/// running program can't be replaced here, but it can be renamed: it moves to `.old`, then `new`
/// moves in, and if that fails, `.old` moves back.
#[cfg(windows)]
fn swap(exe: &Path, new: &Path) -> Result<(), String> {
    let old = beside(exe, ".old");
    rename_durably(exe, &old)
        .map_err(|err| format!("moving the program to {}: {err}", old.display()))?;
    rename_durably(new, exe).map_err(|err| match rename_durably(&old, exe) {
        Ok(()) => format!("putting the new program in place: {err}"),
        Err(back) => format!(
            "putting the new program in place: {err}; and moving the old one back failed \
             ({back}): it is {}",
            old.display()
        ),
    })
}

/// Starts the program at `exe` in this one's place, with the same arguments and environment:
/// on Unix it replaces this process (`exec`), keeping its id, so a service manager, a terminal or
/// tmux keep it. Returns only if that fails. On Windows, which has no `exec`, it starts the new
/// program in this one's console and exits.
pub fn restart(exe: &Path) -> io::Error {
    let mut command = std::process::Command::new(exe);
    command.args(std::env::args_os().skip(1));
    start_in_place(command)
}

#[cfg(unix)]
fn start_in_place(mut command: std::process::Command) -> io::Error {
    use std::os::unix::process::CommandExt;
    command.exec()
}

#[cfg(windows)]
fn start_in_place(mut command: std::process::Command) -> io::Error {
    match command.spawn() {
        Ok(_) => std::process::exit(0),
        Err(err) => err,
    }
}

/// `exe` with `suffix` added to its name: `<exe>.new`, `<exe>.old`. Beside it, so a rename
/// stays on one filesystem.
fn beside(exe: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(exe.as_os_str());
    name.push(suffix);
    PathBuf::from(name)
}

fn folder_of(exe: &Path) -> &Path {
    exe.parent().unwrap_or(exe)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_build_is_the_target_and_the_file_s_sha256() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("program");
        // Longer than one read, so the chunks are joined.
        let bytes: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&exe, &bytes).unwrap();
        let build = this_build(&exe).unwrap();
        assert_eq!(build.target, target());
        assert_eq!(build.sha256, hex(&Sha256::digest(&bytes)));
        assert_eq!(build.sha256.len(), 64);
        // A known vector: SHA-256 of nothing.
        std::fs::write(&exe, b"").unwrap();
        assert_eq!(
            this_build(&exe).unwrap().sha256,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert!(this_build(&dir.path().join("missing")).is_err());
    }

    /// The shell off comes first, then the lock, then what's running, which `force` overrides.
    #[test]
    fn an_update_is_refused_with_the_shell_off_then_locked_then_busy() {
        let busy = Running {
            terminals: 1,
            ..Running::default()
        };
        let idle = Running::default();
        let refused = |answer: Option<Answer>| match answer {
            Some(Answer::Refused(why)) => why,
            other => panic!("{other:?}"),
        };
        assert_eq!(refused(gate(false, true, busy, false)), SHELL_OFF);
        assert_eq!(refused(gate(false, false, idle, true)), SHELL_OFF);
        assert!(matches!(
            gate(true, true, busy, true),
            Some(Answer::NeedsUnlock)
        ));
        assert!(matches!(gate(true, false, busy, false), Some(Answer::Busy(r)) if r == busy));
        assert!(gate(true, false, busy, true).is_none());
        assert!(gate(true, false, idle, false).is_none());
    }

    #[test]
    fn new_and_old_files_sit_beside_the_program() {
        let exe = Path::new("dir").join("director-machine.exe");
        assert_eq!(
            beside(&exe, ".new"),
            Path::new("dir").join("director-machine.exe.new")
        );
        assert_eq!(folder_of(&exe), Path::new("dir"));
    }
}
