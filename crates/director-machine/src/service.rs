//! `install` and `uninstall`: running `run` at login through the OS's service manager.

use crate::config::{config_path, load};
use director_machine::service_files::{AGENT_LABEL, UNIT_NAME, agent_path, home, systemd_dir};
use std::path::Path;

/// The scheduled task `install` writes on Windows (the unit and the agent are in
/// `service_files`).
const TASK_NAME: &str = "director-machine";
/// The script the task runs (`task_script`), beside the config.
const SCRIPT_NAME: &str = "director-machine-task.cmd";
/// Set by the task's script: this `run` is the task's (`under_task`).
const TASK_ENV: &str = "DIRECTOR_MACHINE_TASK";
/// What `run` under the task exits with after an update: its script then starts the new program
/// at once.
pub(crate) const UPDATED_EXIT: i32 = 75;
/// The job `hold_task_job` puts the task's processes in, named in the user's session.
#[cfg(windows)]
const TASK_JOB: &str = r"Local\director-machine-task";
/// winnt.h's; windows-sys has it only behind a feature nothing else here needs.
#[cfg(windows)]
const JOB_OBJECT_QUERY: u32 = 0x0004;
const NOT_HERE: &str = "install is for Linux, macOS and Windows";

/// `install`: starts `run` at login with the config in use now, through the OS's own service
/// manager: a systemd user unit on Linux, a launchd agent on macOS, a per-user scheduled task on
/// Windows (no administrator needed). Each restarts it after a failure, and not after a removed
/// machine's exit (0).
pub(crate) fn install() -> Result<(), String> {
    let config_file = config_path()?;
    // Something to run: a machine that has joined.
    load(&config_file)?;
    let config_file = dunce::canonicalize(&config_file)
        .map_err(|err| format!("resolving {}: {err}", config_file.display()))?;
    let exe_file = std::env::current_exe()
        .and_then(dunce::canonicalize)
        .map_err(|err| format!("finding this program's own path: {err}"))?;
    let (exe, config) = (plain_path(&exe_file)?, plain_path(&config_file)?);
    match std::env::consts::OS {
        "windows" => {
            // Beside the config, so a copy of this program joined elsewhere logs elsewhere. The
            // config's folder is never served, so no chat can change what the task runs.
            let log_file = config_file.with_file_name("director-machine.log");
            let script_file = config_file.with_file_name(SCRIPT_NAME);
            let script = task_script(
                cmd_path(&exe_file)?,
                cmd_path(&config_file)?,
                cmd_path(&log_file)?,
            );
            let xml = task_xml(cmd_path(&script_file)?, &windows_user()?);
            // Registered already, from an earlier install: ending it ends all it runs
            // (`hold_task_job`), before its script is replaced. `/end` returns before that, and
            // a `/run` right after it leaves nothing running, so the end is waited for.
            let _ = command("schtasks", &["/end", "/tn", TASK_NAME]);
            #[cfg(windows)]
            task_ended()?;
            write_file(&script_file, &script)?;
            let xml_file = config_file.with_file_name("director-machine-task.xml");
            std::fs::write(&xml_file, utf16_with_bom(&xml))
                .map_err(|err| format!("writing {}: {err}", xml_file.display()))?;
            let created = command(
                "schtasks",
                &[
                    "/create",
                    "/tn",
                    TASK_NAME,
                    "/xml",
                    plain_path(&xml_file)?,
                    "/f",
                ],
            );
            let removed = remove_file(&xml_file);
            created.and(removed)?;
            command("schtasks", &["/run", "/tn", TASK_NAME])?;
            println!(
                "Installed the scheduled task {TASK_NAME}: director-machine runs now and at each \
                 logon, and restarts after a failure.\nIts log: {}",
                log_file.display()
            );
            Ok(())
        }
        "linux" => {
            let unit = systemd_dir()?.join(UNIT_NAME);
            write_file(&unit, &systemd_unit(exe, config, install_path().as_deref()))?;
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
            write_file(
                &plist,
                &launchd_plist(exe, config, plain_path(&log)?, install_path().as_deref()),
            )?;
            let domain = format!("gui/{}", user_id()?);
            let service = format!("{domain}/{AGENT_LABEL}");
            // Loaded already, from an earlier install: it is replaced. `bootout` returns before
            // it has stopped, and a `bootstrap` until then fails, so the stop is waited for.
            let _ = command("launchctl", &["bootout", &service]);
            agent_gone(&service)?;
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

/// `uninstall`: stops it and undoes `install`; as root where `install --own-user` ran, undoes that
/// (`own_user::uninstall`).
pub(crate) fn uninstall() -> Result<(), String> {
    match std::env::consts::OS {
        "windows" => {
            // The one `install` wrote beside the config in use.
            let script = config_path()?.with_file_name(SCRIPT_NAME);
            // `schtasks` says why not in the user's language, so a failed query is taken to mean
            // there is no such task, with its own message shown in case it is something else.
            if let Err(why) = command("schtasks", &["/query", "/tn", TASK_NAME]) {
                return Err(format!(
                    "it isn't installed, as far as schtasks says: {why}"
                ));
            }
            // Ending it ends all it runs (`hold_task_job`). Not running: nothing to end.
            let _ = command("schtasks", &["/end", "/tn", TASK_NAME]);
            #[cfg(windows)]
            task_ended()?;
            command("schtasks", &["/delete", "/tn", TASK_NAME, "/f"])?;
            println!("Uninstalled the scheduled task {TASK_NAME}.");
            if script.exists() {
                remove_file(&script)?;
                println!("Removed {}.", script.display());
            }
            Ok(())
        }
        "linux" if crate::own_user::installed_system_service() => crate::own_user::uninstall(),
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
            let service = format!("gui/{}/{AGENT_LABEL}", user_id()?);
            // Not loaded (stopped by hand already): nothing to stop.
            let _ = command("launchctl", &["bootout", &service]);
            agent_gone(&service)?;
            remove_file(&plist)?;
            println!("Uninstalled {}.", plist.display());
            Ok(())
        }
        _ => Err(NOT_HERE.to_owned()),
    }
}

/// The installing shell's `PATH`, for the service to run with: a service manager starts it with a
/// bare one, without Homebrew, `npx` or the user's `claude`. None if it is unset, isn't Unicode or
/// holds a control character (a line break would end a unit file's line).
pub(crate) fn install_path() -> Option<String> {
    std::env::var("PATH")
        .ok()
        .filter(|path| !path.is_empty() && !path.chars().any(char::is_control))
}

/// The unit `install` writes on Linux: `run` with the config at `config` and `path` as its PATH
/// (if any), restarted 10 s after a failure.
fn systemd_unit(exe: &str, config: &str, path: Option<&str>) -> String {
    // `$` starts a variable in a command line only.
    let exe = systemd_quote(&exe.replace('$', "$$"));
    let config = systemd_quote(&format!("DIRECTOR_MACHINE_CONFIG={config}"));
    let path = path
        .map(|path| format!("Environment={}\n", systemd_quote(&format!("PATH={path}"))))
        .unwrap_or_default();
    format!(
        "[Unit]\n\
         Description=Director machine: serves this computer to a Director server\n\
         \n\
         [Service]\n\
         ExecStart={exe} run\n\
         Environment={config}\n\
         {path}\
         Restart=on-failure\n\
         RestartSec=10\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n"
    )
}

/// `value` as one quoted word in a unit file: `\` and `"` escaped, `%` (a specifier) doubled.
pub(crate) fn systemd_quote(value: &str) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    format!("\"{escaped}\"")
}

/// The agent `install` writes on macOS: `run` with the config at `config` and `path` as its PATH
/// (if any), its output in `log`, started again only after an exit that isn't 0. `Interactive`: it
/// and all it starts run as an app's processes do. Without a `ProcessType`, launchd holds an agent
/// below apps (priority 20 to an app's 31), and a busy computer starves its commands.
fn launchd_plist(exe: &str, config: &str, log: &str, path: Option<&str>) -> String {
    let [exe, config, log] = [exe, config, log].map(xml_escape);
    let path = path
        .map(|path| {
            format!(
                "\t\t<key>PATH</key>\n\t\t<string>{}</string>\n",
                xml_escape(path)
            )
        })
        .unwrap_or_default();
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
{path}	</dict>
	<key>RunAtLoad</key>
	<true/>
	<key>ProcessType</key>
	<string>Interactive</string>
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

/// The script the task runs on Windows: `run` with the config at `config` and its output appended
/// to `log`, started again a minute after a failure (`ping` waits) and at once after an update
/// (`UPDATED_EXIT`), and not after an exit of 0 (a removed machine). Task Scheduler can't do
/// these: it can't set a variable or redirect output, and `conhost --headless` exits 0 whatever
/// its child did, so the task never sees a failure. UTF-8: `cmd` reads the lines after `chcp
/// 65001` so, and a path with a letter like é is lost without it. `exe`, `config` and `log` are
/// checked by `cmd_path`.
fn task_script(exe: &str, config: &str, log: &str) -> String {
    format!(
        "@echo off\r\n\
         rem director-machine install wrote this for its scheduled task.\r\n\
         chcp 65001 >nul\r\n\
         set \"DIRECTOR_MACHINE_CONFIG={config}\"\r\n\
         set \"{TASK_ENV}=1\"\r\n\
         :run\r\n\
         \"{exe}\" run >> \"{log}\" 2>&1\r\n\
         if %errorlevel% equ 0 exit /b 0\r\n\
         if %errorlevel% equ {UPDATED_EXIT} goto run\r\n\
         ping -n 61 127.0.0.1 >nul\r\n\
         goto run\r\n"
    )
}

/// The task `install` registers on Windows, for `user`: at their logon, the script at `script`
/// (`task_script`), with no console window: `conhost --headless` keeps it from showing. `call`:
/// without it, `cmd /c` takes the quotes off a path with a space and an `@` in it. The task has
/// no time limit (the default, 72 hours, would end it), runs on battery, and is never started
/// twice. Priority 4: it and all it starts run at normal priority, CPU, I/O and memory alike; the
/// default, 7, is below normal and low for I/O and memory, which every process it starts
/// inherits. `script` is checked by `cmd_path`.
fn task_xml(script: &str, user: &str) -> String {
    let user = xml_escape(user);
    let arguments = xml_escape(&format!(r#"--headless cmd.exe /d /c call "{script}""#));
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Director machine: serves this computer to a Director server</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <UserId>{user}</UserId>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <StartWhenAvailable>true</StartWhenAvailable>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>conhost.exe</Command>
      <Arguments>{arguments}</Arguments>
    </Exec>
  </Actions>
</Task>
"#
    )
}

/// Whether this program is the one the scheduled task runs: its script says so.
pub(crate) fn under_task() -> bool {
    cfg!(windows) && std::env::var_os(TASK_ENV).is_some()
}

/// For `run` under the task, first: puts the task's `cmd` and this program in a job that only the
/// task's `conhost` holds open, and that kills all in it once closed. Ending the task (`uninstall`,
/// a new `install`, End in Task Scheduler) kills only `conhost`, so it then ends the script, this
/// program and all it started too. A run the script starts again is in the job already, and one
/// that isn't is a second copy, which is refused.
#[cfg(windows)]
pub(crate) fn hold_task_job() -> Result<(), String> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectExtendedLimitInformation, OpenJobObjectW, SetInformationJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
    };
    let failed = |what: &str| format!("{what}: {}", std::io::Error::last_os_error());
    // A handle that is closed when dropped, or the error that `raw` (null) stands for.
    let owned = |raw: HANDLE, what: &str| {
        // SAFETY: a handle just returned to this function, owned by nothing else.
        (!raw.is_null())
            .then(|| unsafe { OwnedHandle::from_raw_handle(raw) })
            .ok_or_else(|| failed(what))
    };
    let name: Vec<u16> = TASK_JOB.encode_utf16().chain([0]).collect();
    // SAFETY: plain Win32 calls on handles opened here and closed on drop, a NUL-terminated name,
    // and local out-parameters and limits that outlive the calls that use them.
    unsafe {
        let existing = OpenJobObjectW(JOB_OBJECT_QUERY, 0, name.as_ptr());
        if !existing.is_null() {
            let job = OwnedHandle::from_raw_handle(existing);
            let mut inside = 0;
            if IsProcessInJob(GetCurrentProcess(), job.as_raw_handle(), &mut inside) == 0 {
                return Err(failed("checking the task's job"));
            }
            return match inside {
                0 => Err("another director-machine runs under the task already".to_owned()),
                _ => Ok(()),
            };
        }
        let (script, host) = task_processes()?;
        let job = owned(
            CreateJobObjectW(std::ptr::null(), name.as_ptr()),
            "creating the task's job",
        )?;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        // Breakaway for a child that asks for it, as it may outside the job.
        limits.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
        let set = SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        if set == 0 {
            return Err(failed("setting up the task's job"));
        }
        let script = owned(
            OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, script),
            "opening the task's cmd",
        )?;
        if AssignProcessToJobObject(job.as_raw_handle(), script.as_raw_handle()) == 0 {
            return Err(failed("putting the task's cmd in its job"));
        }
        // Until `conhost` holds the job, an error closes it with the script in it, which ends the
        // task: a task its own End can't stop shouldn't run. After, a failure to join leaves the
        // script to start this program again, in the job then.
        let host = owned(
            OpenProcess(PROCESS_DUP_HANDLE, 0, host),
            "opening the task's conhost",
        )?;
        let mut held = std::ptr::null_mut();
        let duplicated = DuplicateHandle(
            GetCurrentProcess(),
            job.as_raw_handle(),
            host.as_raw_handle(),
            &mut held,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        );
        if duplicated == 0 {
            return Err(failed("handing the task's job to its conhost"));
        }
        if AssignProcessToJobObject(job.as_raw_handle(), GetCurrentProcess()) == 0 {
            return Err(failed("joining the task's job"));
        }
        Ok(())
    }
}

/// The task's `cmd` (this program's parent) and `conhost` (its parent), by process id, from a
/// snapshot of the processes running.
#[cfg(windows)]
fn task_processes() -> Result<(u32, u32), String> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    // (id, parent's id, program file name)
    let mut all: Vec<(u32, u32, String)> = Vec::new();
    // SAFETY: a snapshot handle opened here and closed on drop, and an entry whose size field is
    // set as the calls require.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(format!(
                "listing the processes running: {}",
                std::io::Error::last_os_error()
            ));
        }
        let snapshot = OwnedHandle::from_raw_handle(snapshot);
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(snapshot.as_raw_handle(), &mut entry);
        while more != 0 {
            let end = entry.szExeFile.iter().position(|&unit| unit == 0);
            let file =
                String::from_utf16_lossy(&entry.szExeFile[..end.unwrap_or(entry.szExeFile.len())]);
            all.push((entry.th32ProcessID, entry.th32ParentProcessID, file));
            more = Process32NextW(snapshot.as_raw_handle(), &mut entry);
        }
    }
    let parent = |id: u32, file: &str| {
        let (_, parent, _) = all.iter().find(|(each, ..)| *each == id)?;
        all.iter()
            .find(|(each, _, name)| each == parent && name.eq_ignore_ascii_case(file))
            .map(|(each, ..)| *each)
    };
    let script = parent(std::process::id(), "cmd.exe");
    let host = script.and_then(|script| parent(script, "conhost.exe"));
    match (script, host) {
        (Some(script), Some(host)) => Ok((script, host)),
        _ => Err(format!(
            "{TASK_ENV} is set, but this program wasn't started by the task's script (cmd.exe \
             under conhost.exe)"
        )),
    }
}

/// Waits until the task's job is gone, which its `conhost` holds (`hold_task_job`): the task has
/// ended, with all it ran. Gives up after 10 s.
#[cfg(windows)]
fn task_ended() -> Result<(), String> {
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND};
    use windows_sys::Win32::System::JobObjects::OpenJobObjectW;
    let name: Vec<u16> = TASK_JOB.encode_utf16().chain([0]).collect();
    let limit = Instant::now() + Duration::from_secs(10);
    loop {
        // SAFETY: a NUL-terminated name.
        let job = unsafe { OpenJobObjectW(JOB_OBJECT_QUERY, 0, name.as_ptr()) };
        if job.is_null() {
            let err = std::io::Error::last_os_error();
            return match err.raw_os_error() {
                Some(code) if code == ERROR_FILE_NOT_FOUND as i32 => Ok(()),
                _ => Err(format!("checking whether the task has ended: {err}")),
            };
        }
        // SAFETY: the handle just opened, closed once.
        unsafe { CloseHandle(job) };
        if Instant::now() >= limit {
            return Err("the task running didn't end within 10 s".to_owned());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Waits until launchd has no `service` (`gui/<uid>/<label>`): the agent a `bootout` asked to stop
/// has stopped, and its label can be loaded again. Gives up after 30 s; launchd kills an agent
/// still running 20 s after asking.
fn agent_gone(service: &str) -> Result<(), String> {
    use std::time::{Duration, Instant};
    let limit = Instant::now() + Duration::from_secs(30);
    // `print` fails once there is no such service.
    while command("launchctl", &["print", service]).is_ok() {
        if Instant::now() >= limit {
            return Err(format!("{service} didn't stop within 30 s"));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

/// `path` as text the task's `cmd` line and script can hold inside double quotes. `plain_path`'s
/// checks, and no character `cmd` would act on there (`%` expands a variable, `!` may, the rest
/// are refused rather than escaped, and a `"` can't be).
fn cmd_path(path: &Path) -> Result<&str, String> {
    let text = plain_path(path)?;
    match text
        .chars()
        .find(|c| matches!(c, '"' | '%' | '^' | '&' | '|' | '<' | '>' | '!'))
    {
        Some(bad) => Err(format!(
            "{text} has a {bad} in it, which the command the task runs can't hold; use a path \
             without it"
        )),
        None => Ok(text),
    }
}

/// `text` as the UTF-16 file `schtasks /xml` reads: little-endian, with a byte order mark.
fn utf16_with_bom(text: &str) -> Vec<u8> {
    let mut bytes = vec![0xFF, 0xFE];
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// `path` as text a unit file, a plist or a task's file can hold: Unicode, with no control characters (a line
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

/// This user as Task Scheduler names them: `DOMAIN\name`, the domain being this computer's name
/// on a computer that isn't in one.
fn windows_user() -> Result<String, String> {
    let name = std::env::var("USERNAME").map_err(|_| "USERNAME isn't set".to_owned())?;
    Ok(match std::env::var("USERDOMAIN") {
        Ok(domain) if !domain.is_empty() => format!("{domain}\\{name}"),
        _ => name,
    })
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
            Some("/opt/homebrew/bin:/usr/bin"),
        );
        assert!(
            unit.contains("\nEnvironment=\"PATH=/opt/homebrew/bin:/usr/bin\"\n"),
            "{unit}"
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
        let odd = systemd_unit(
            r#"/opt/my "odd" \dir/100%/$HOME/dm"#,
            "/c/50%/$x.json",
            None,
        );
        assert!(!odd.contains("PATH="), "{odd}");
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
            Some("/opt/homebrew/bin:/usr/bin"),
        );
        for part in [
            "<key>PATH</key>\n\t\t<string>/opt/homebrew/bin:/usr/bin</string>",
            "<key>Label</key>\n\t<string>com.director.machine</string>",
            "<string>/Users/ann/bin/director-machine</string>\n\t\t<string>run</string>",
            "<key>DIRECTOR_MACHINE_CONFIG</key>\n\t\t<string>/Users/ann/.config/director/machine.json</string>",
            "<key>RunAtLoad</key>\n\t<true/>",
            "<key>ProcessType</key>\n\t<string>Interactive</string>",
            "<key>SuccessfulExit</key>\n\t\t<false/>",
            "<key>StandardErrorPath</key>\n\t<string>/Users/ann/Library/Logs/director-machine.log</string>",
        ] {
            assert!(plist.contains(part), "{part}\n{plist}");
        }
        let odd = launchd_plist(
            "/Apps/R&D <x>/dm",
            "/c/'q'.json",
            "/l",
            Some(r#"/a&b:/c"d:/100%"#),
        );
        assert!(
            odd.contains("<string>/a&amp;b:/c&quot;d:/100%</string>"),
            "{odd}"
        );
        let unit = systemd_unit("/dm", "/c", Some(r#"/a&b:/c"d:/100%"#));
        assert!(
            unit.contains(r#"Environment="PATH=/a&b:/c\"d:/100%%""#),
            "{unit}"
        );
        assert!(!launchd_plist("/dm", "/c", "/l", None).contains("PATH"));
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

    #[test]
    fn the_tasks_script_runs_this_program_with_its_config_and_log_and_restarts_it() {
        let script = task_script(
            r"C:\Tools\director-machine.exe",
            r"C:\Users\Ann Lee\AppData\Roaming\Director\machine.json",
            r"C:\Users\Ann Lee\AppData\Roaming\Director\director-machine.log",
        );
        let expected = "@echo off\r\n\
             rem director-machine install wrote this for its scheduled task.\r\n\
             chcp 65001 >nul\r\n\
             set \"DIRECTOR_MACHINE_CONFIG=C:\\Users\\Ann Lee\\AppData\\Roaming\\Director\\machine.json\"\r\n\
             set \"DIRECTOR_MACHINE_TASK=1\"\r\n\
             :run\r\n\
             \"C:\\Tools\\director-machine.exe\" run >> \"C:\\Users\\Ann Lee\\AppData\\Roaming\\Director\\director-machine.log\" 2>&1\r\n\
             if %errorlevel% equ 0 exit /b 0\r\n\
             if %errorlevel% equ 75 goto run\r\n\
             ping -n 61 127.0.0.1 >nul\r\n\
             goto run\r\n";
        assert_eq!(script, expected);
    }

    #[test]
    fn the_task_runs_its_script_hidden_at_logon() {
        let xml = task_xml(
            r"C:\Users\ann\AppData\Roaming\Director\director-machine-task.cmd",
            r"PC\ann",
        );
        let expected = r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Director machine: serves this computer to a Director server</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <UserId>PC\ann</UserId>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>PC\ann</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <StartWhenAvailable>true</StartWhenAvailable>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>conhost.exe</Command>
      <Arguments>--headless cmd.exe /d /c call &quot;C:\Users\ann\AppData\Roaming\Director\director-machine-task.cmd&quot;</Arguments>
    </Exec>
  </Actions>
</Task>
"#;
        assert_eq!(xml, expected);
    }

    #[test]
    fn a_path_with_a_space_is_quoted_in_the_tasks_command() {
        let xml = task_xml(r"C:\Users\Ann Lee (x)\@d\task.cmd", r"PC\Ann Lee");
        for part in [
            r"<Arguments>--headless cmd.exe /d /c call &quot;C:\Users\Ann Lee (x)\@d\task.cmd&quot;</Arguments>",
            r"<UserId>PC\Ann Lee</UserId>",
        ] {
            assert!(xml.contains(part), "{part}\n{xml}");
        }
    }

    #[test]
    fn a_path_the_tasks_command_cant_quote_safely_is_refused() {
        for bad in [
            r#"C:\a"b"#,
            r"C:\100%\x",
            r"C:\a^b",
            r"C:\a&b",
            r"C:\a|b",
            r"C:\a<b",
            r"C:\a>b",
            r"C:\a!b",
        ] {
            let err = cmd_path(Path::new(bad)).unwrap_err();
            assert!(err.contains(bad), "{err}");
        }
        assert!(cmd_path(Path::new("C:\\a\nb")).is_err());
        let fine = r"C:\Program Files (x86)\Ann's\Director";
        assert_eq!(cmd_path(Path::new(fine)), Ok(fine));
    }

    #[test]
    fn the_tasks_file_is_utf16_with_a_byte_order_mark() {
        assert_eq!(
            utf16_with_bom("<a>é"),
            [0xFF, 0xFE, 0x3C, 0, 0x61, 0, 0x3E, 0, 0xE9, 0]
        );
    }

    /// As `install` replaces its agent: one that takes a second to stop after `bootout`, which a
    /// `bootstrap` right after it fails on.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_booted_out_agent_is_waited_for_so_its_label_loads_again() {
        let dir = tempfile::tempdir().unwrap();
        let domain = format!("gui/{}", user_id().unwrap());
        let label = format!("local.director-machine.test.{}", std::process::id());
        let service = format!("{domain}/{label}");
        let plist = dir.path().join(format!("{label}.plist"));
        std::fs::write(
            &plist,
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
	<key>Label</key><string>{label}</string>
	<key>ProgramArguments</key><array><string>/bin/sh</string><string>-c</string>
		<string>trap 'sleep 1; exit 0' TERM; while :; do sleep 0.1; done</string></array>
	<key>RunAtLoad</key><true/>
</dict></plist>
"#
            ),
        )
        .unwrap();
        let plist = plain_path(&plist).unwrap();
        command("launchctl", &["bootstrap", &domain, plist]).unwrap();
        // Running, so the bootout below has something to stop.
        std::thread::sleep(std::time::Duration::from_millis(500));
        command("launchctl", &["bootout", &service]).unwrap();
        agent_gone(&service).unwrap();
        let again = command("launchctl", &["bootstrap", &domain, plist]);
        let _ = command("launchctl", &["bootout", &service]);
        let _ = agent_gone(&service);
        again.unwrap();
    }
}
