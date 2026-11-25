//! How this program starts and stops the programs it runs for a chat or its owner (shell
//! commands, Python kernels, MCP servers, coding CLIs): what they inherit (`allowed_env`), how
//! they start (`sandboxed`), and how everything they started is killed (`Tree`, `KillOnDrop`).
//! A terminal's shell starts in `pty`, which has its own way of starting (`setsid`) and stops it
//! with `Tree::kill_session` on Unix, background jobs included.

use std::ffi::{OsStr, OsString};
use std::io;
use std::process::{Child, Command};

/// The environment variables a program gets, from the serving program's own; names are matched
/// ignoring case on Windows. Paths and locale only: nothing that holds a secret.
pub(crate) const ALLOWED_VARS: &[&str] = if cfg!(windows) {
    &[
        "PATH",
        "PATHEXT",
        "SystemRoot",
        "SystemDrive",
        "windir",
        "ComSpec",
        "TEMP",
        "TMP",
        "USERPROFILE",
        "HOMEDRIVE",
        "HOMEPATH",
        "APPDATA",
        "LOCALAPPDATA",
        "ProgramData",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
        "CommonProgramFiles",
        "CommonProgramFiles(x86)",
        "CommonProgramW6432",
        "USERNAME",
        "USERDOMAIN",
        "COMPUTERNAME",
        "OS",
        "PROCESSOR_ARCHITECTURE",
        "NUMBER_OF_PROCESSORS",
        "LANG",
        "TERM",
    ]
} else {
    &[
        "PATH", "HOME", "USER", "LOGNAME", "SHELL", "TMPDIR", "LANG", "LC_ALL", "LC_CTYPE", "TERM",
        "TZ",
    ]
};

/// The serving program's environment variables that `ALLOWED_VARS` names.
pub(crate) fn allowed_env() -> Vec<(OsString, OsString)> {
    std::env::vars_os()
        .filter(|(name, _)| {
            let name = name.to_string_lossy();
            ALLOWED_VARS.iter().any(|allowed| {
                if cfg!(windows) {
                    allowed.eq_ignore_ascii_case(&name)
                } else {
                    *allowed == name
                }
            })
        })
        .collect()
}

/// `program` ready to start: with the allowed environment and nothing else of this program's, no
/// console window popping up on the machine (Windows), and a process group of its own, which
/// `Tree` kills whole (elsewhere). The caller sets the arguments, the folder and the pipes, and
/// takes its `Tree` once it has started (`Tree::of`). Its async callers make a `tokio` command of
/// it with `From`.
pub(crate) fn sandboxed(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    command.env_clear().envs(allowed_env());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    command
}

/// A program's process tree, killed whole.
#[cfg(windows)]
pub(crate) struct Tree {
    job: windows_sys::Win32::Foundation::HANDLE,
}

// SAFETY: a job's handle is a kernel object's, usable from any thread, and only `Tree` holds it.
#[cfg(windows)]
unsafe impl Send for Tree {}
// SAFETY: as above; `kill` (TerminateJobObject) may run on several threads at once, and closing
// the handle needs `&mut` (`drop`).
#[cfg(windows)]
unsafe impl Sync for Tree {}

#[cfg(windows)]
impl Tree {
    /// A Job Object holding `child`. Closing it kills whatever is still in it.
    pub(crate) fn of(child: &Child) -> io::Result<Tree> {
        use std::os::windows::io::AsRawHandle;
        Self::holding(child.as_raw_handle())
    }

    /// `of`, for a child started with `tokio`.
    pub(crate) fn of_async(child: &tokio::process::Child) -> io::Result<Tree> {
        let process = child
            .raw_handle()
            .ok_or_else(|| io::Error::other("it exited at once"))?;
        Self::holding(process)
    }

    /// A Job Object holding the process `process` is a handle to.
    pub(crate) fn holding(process: std::os::windows::io::RawHandle) -> io::Result<Tree> {
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };
        // SAFETY: plain Win32 calls on a job this function creates and a process handle its
        // caller's child owns for the duration of the call; the limits struct outlives the call
        // that reads it.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err(io::Error::last_os_error());
            }
            // Dropped on every error below, which closes the job.
            let tree = Tree { job };
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let set = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if set == 0 || AssignProcessToJobObject(job, process) == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(tree)
        }
    }

    pub(crate) fn kill(&self) {
        // SAFETY: `job` is a live job handle until `drop`. A failure (the job is empty) is fine.
        unsafe {
            windows_sys::Win32::System::JobObjects::TerminateJobObject(self.job, 1);
        }
    }
}

#[cfg(windows)]
impl Drop for Tree {
    fn drop(&mut self) {
        // SAFETY: `job` was created by `holding` and is closed only here.
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.job);
        }
    }
}

#[cfg(unix)]
pub(crate) struct Tree {
    group: libc::pid_t,
}

#[cfg(unix)]
impl Tree {
    /// `child`'s process group, which it leads (`sandboxed`).
    pub(crate) fn of(child: &Child) -> io::Result<Tree> {
        Self::led_by(child.id())
    }

    /// `of`, for a child started with `tokio`.
    pub(crate) fn of_async(child: &tokio::process::Child) -> io::Result<Tree> {
        let pid = child
            .id()
            .ok_or_else(|| io::Error::other("it exited at once"))?;
        Self::led_by(pid)
    }

    /// The process group the process `pid` leads (`process_group(0)`).
    pub(crate) fn led_by(pid: u32) -> io::Result<Tree> {
        let group = libc::pid_t::try_from(pid)
            .map_err(|_| io::Error::other("the process id doesn't fit a pid_t"))?;
        Ok(Tree { group })
    }

    pub(crate) fn kill(&self) {
        // SAFETY: signals the group this command leads. A failure (the group is gone) is fine.
        unsafe {
            libc::kill(-self.group, libc::SIGKILL);
        }
    }

    /// `kill`, and every other process in the session the group's leader also leads (`setsid`,
    /// as a terminal's shell does), whatever its group: a shell with job control puts each job in
    /// a group of its own. A process that started a session of its own is out of reach.
    pub(crate) fn kill_session(&self) {
        self.kill();
        let mut killed = Vec::new();
        // A process can start another between the listing and its kill; a few passes take those.
        for _ in 0..4 {
            let found: Vec<libc::pid_t> = all_pids()
                .into_iter()
                // SAFETY: getsid only reads a process's session; -1 (gone) matches no session.
                .filter(|pid| !killed.contains(pid) && unsafe { libc::getsid(*pid) } == self.group)
                .collect();
            if found.is_empty() {
                return;
            }
            for pid in &found {
                // SAFETY: signals a process of that session. A failure (it's gone) is fine.
                unsafe {
                    libc::kill(*pid, libc::SIGKILL);
                }
            }
            killed.extend(found);
        }
    }
}

/// Every running process's id.
#[cfg(target_os = "linux")]
fn all_pids() -> Vec<libc::pid_t> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .collect()
}

/// Every running process's id.
#[cfg(target_os = "macos")]
fn all_pids() -> Vec<libc::pid_t> {
    // SAFETY: a null buffer asks only for the count.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    let Ok(count) = usize::try_from(count) else {
        return Vec::new();
    };
    // Room for the processes started since the count.
    let mut pids: Vec<libc::pid_t> = vec![0; count + 64];
    let bytes = libc::c_int::try_from(pids.len() * size_of::<libc::pid_t>()).unwrap_or(0);
    // SAFETY: `pids` holds `bytes` bytes, which the call fills with at most that many.
    let listed = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    pids.truncate(usize::try_from(listed).unwrap_or(0));
    pids
}

/// Every running process's id: none on a Unix this program doesn't list them on, where
/// `kill_session` takes only the leader's group.
#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn all_pids() -> Vec<libc::pid_t> {
    Vec::new()
}

/// A process tree, killed when dropped, however its owner ends.
pub(crate) struct KillOnDrop(pub(crate) Tree);

impl KillOnDrop {
    pub(crate) fn kill(&self) {
        self.0.kill();
    }
}

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        self.0.kill();
    }
}
