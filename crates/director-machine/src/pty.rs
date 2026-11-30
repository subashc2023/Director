//! A program in a pseudo-terminal, for `terminal_send` (`plans/robust-tools.md`, §1): it reads
//! what is typed as a person's keys and draws on a screen, so REPLs, prompts, `ssh` and full-screen
//! programs work, which `shell`'s pipes can't drive. ConPTY on Windows (10 1809 or later) and
//! `openpty` on Unix, through the crates already in the build. Its process tree is killed whole
//! (`Tree`): on Unix its session, so its shell's background jobs too. Its output is read on a thread of its own, all the time: a console
//! whose output isn't read stops its program.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read as _, Write as _};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use crate::process::Tree;

/// The most output kept for a read to take: a program that prints while no one reads drops its
/// oldest output past this, rather than growing this program's memory until it is killed.
pub const KEPT_BYTES: usize = 1 << 20;

/// What reading a terminal found.
#[derive(Debug, PartialEq, Eq)]
pub enum Read {
    Data(Vec<u8>),
    /// Nothing came in the time given.
    Nothing,
    /// The output ended: the program and everything holding the terminal are gone.
    Ended,
}

/// A program running in a pseudo-terminal.
pub struct Pty {
    process: sys::Process,
    tree: Tree,
    input: File,
    output: Arc<Output>,
    #[cfg(windows)]
    console: sys::Console,
}

/// The program's output, from the reader thread to `Pty::read`.
#[derive(Default)]
struct Output {
    kept: Mutex<Kept>,
    came: Condvar,
}

#[derive(Default)]
struct Kept {
    data: VecDeque<u8>,
    /// Bytes dropped unread since `Pty::take_dropped` last asked.
    dropped: u64,
    ended: bool,
}

impl Kept {
    /// Adds `bytes`, then drops the oldest past `most`. The screen they would have drawn is
    /// drawn again by what follows, and `vt100` finds its place after a cut escape sequence.
    fn push(&mut self, bytes: &[u8], most: usize) {
        self.data.extend(bytes);
        let over = self.data.len().saturating_sub(most);
        self.data.drain(..over);
        self.dropped += over as u64;
    }
}

impl Output {
    fn lock(&self) -> MutexGuard<'_, Kept> {
        // Nothing that could panic runs while it is held.
        self.kept
            .lock()
            .expect("a terminal's output lock is never poisoned")
    }
}

impl Pty {
    /// Starts `program` with `args` in `dir`, with `env` and nothing else, on a terminal `rows`
    /// high and `cols` wide, in a process tree of its own.
    pub fn spawn(
        program: &str,
        args: &[&str],
        dir: &Path,
        env: &[(OsString, OsString)],
        (rows, cols): (u16, u16),
    ) -> io::Result<Pty> {
        let spawned = sys::spawn(program, args, dir, env, (rows, cols))?;
        let tree = match spawned.process.tree() {
            Ok(tree) => tree,
            Err(err) => {
                spawned.process.kill();
                return Err(err);
            }
        };
        let output = Arc::new(Output::default());
        let filling = Arc::clone(&output);
        let mut reading = spawned.output;
        std::thread::spawn(move || {
            let mut chunk = vec![0u8; 16 * 1024];
            loop {
                let read = reading.read(&mut chunk);
                let mut kept = filling.lock();
                match read {
                    Ok(0) | Err(_) => kept.ended = true,
                    Ok(read) => kept.push(&chunk[..read], KEPT_BYTES),
                }
                let ended = kept.ended;
                drop(kept);
                filling.came.notify_all();
                // Its `Pty` gone too, nothing will read it: the thread ends with the output.
                if ended || Arc::strong_count(&filling) == 1 {
                    return;
                }
            }
        });
        Ok(Pty {
            process: spawned.process,
            tree,
            input: spawned.input,
            output,
            #[cfg(windows)]
            console: spawned.console,
        })
    }

    /// Types `bytes`, as keys pressed.
    pub fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.input.write_all(bytes)?;
        self.input.flush()
    }

    /// What the program wrote since the last read (its newest `KEPT_BYTES` at most), waiting at
    /// most `wait` for the first of it.
    pub fn read(&self, wait: Duration) -> Read {
        let kept = self.output.lock();
        let (mut kept, _) = self
            .output
            .came
            .wait_timeout_while(kept, wait, |kept| kept.data.is_empty() && !kept.ended)
            .expect("a terminal's output lock is never poisoned");
        if !kept.data.is_empty() {
            Read::Data(kept.data.drain(..).collect())
        } else if kept.ended {
            Read::Ended
        } else {
            Read::Nothing
        }
    }

    /// How many bytes of output were dropped unread since this was last asked.
    pub fn take_dropped(&self) -> u64 {
        std::mem::take(&mut self.output.lock().dropped)
    }

    /// The program's exit code, once it has exited.
    pub fn exited(&mut self) -> Option<i64> {
        self.process.exited()
    }

    /// Kills the program and everything it started, the jobs it put in the background too.
    pub fn kill(&self) {
        #[cfg(unix)]
        self.tree.kill_session();
        #[cfg(windows)]
        self.tree.kill();
        self.process.kill();
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        self.kill();
        // Closing the console waits for its output to drain, which the reader thread keeps doing
        // until the output ends.
        #[cfg(windows)]
        self.console.close();
        self.process.wait();
    }
}

/// `program` and `args` as one Windows command line, each quoted as the C runtime reads it back.
#[cfg(any(windows, test))]
fn command_line(program: &str, args: &[&str]) -> String {
    let mut line = String::new();
    for (i, arg) in std::iter::once(&program).chain(args).enumerate() {
        if i > 0 {
            line.push(' ');
        }
        if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
            line.push_str(arg);
            continue;
        }
        line.push('"');
        let mut backslashes = 0;
        for c in arg.chars() {
            match c {
                '\\' => backslashes += 1,
                '"' => {
                    line.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                    line.push('"');
                    backslashes = 0;
                }
                _ => {
                    line.extend(std::iter::repeat_n('\\', backslashes));
                    line.push(c);
                    backslashes = 0;
                }
            }
        }
        line.extend(std::iter::repeat_n('\\', backslashes * 2));
        line.push('"');
    }
    line
}

/// What `sys::spawn` starts.
struct Spawned {
    process: sys::Process,
    input: File,
    output: File,
    #[cfg(windows)]
    console: sys::Console,
}

#[cfg(windows)]
mod sys {
    use std::ffi::{OsStr, OsString, c_void};
    use std::fs::File;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
    use std::path::Path;

    use windows_sys::Win32::Foundation::{
        CloseHandle, HANDLE, INVALID_HANDLE_VALUE, STILL_ACTIVE, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::System::Console::{
        COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON, SetConsoleCtrlHandler,
    };
    use windows_sys::Win32::System::Pipes::CreatePipe;
    use windows_sys::Win32::System::Threading::{
        CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
        EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, INFINITE,
        InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
        PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION, STARTF_USESTDHANDLES,
        STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
    };

    use super::{Spawned, Tree, command_line};

    /// A process, by its handle.
    pub struct Process(OwnedHandle);

    impl Process {
        pub fn tree(&self) -> io::Result<Tree> {
            Tree::holding(self.0.as_raw_handle())
        }

        pub fn exited(&mut self) -> Option<i64> {
            let mut code = 0u32;
            // SAFETY: a live process handle this value owns, and a local out-parameter.
            let read = unsafe { GetExitCodeProcess(self.handle(), &mut code) };
            (read != 0 && code != STILL_ACTIVE as u32).then_some(i64::from(code))
        }

        pub fn kill(&self) {
            // SAFETY: a live process handle; a process that already exited makes it fail, which
            // is fine.
            unsafe { TerminateProcess(self.handle(), 1) };
        }

        pub fn wait(&self) {
            // SAFETY: a live process handle; the process was just killed, so this returns.
            unsafe { WaitForSingleObject(self.handle(), INFINITE) };
        }

        fn handle(&self) -> HANDLE {
            self.0.as_raw_handle()
        }
    }

    /// A pseudo-console, closed once.
    pub struct Console(Option<HPCON>);

    // SAFETY: a console handle is a kernel object's, usable from any thread; only `Console` holds
    // it.
    unsafe impl Send for Console {}

    impl Console {
        pub fn close(&mut self) {
            if let Some(console) = self.0.take() {
                // SAFETY: a console this value created and hasn't closed.
                unsafe { ClosePseudoConsole(console) };
            }
        }
    }

    impl Drop for Console {
        fn drop(&mut self) {
            self.close();
        }
    }

    /// `text` as a NUL-terminated wide string.
    fn wide(text: &OsStr) -> Vec<u16> {
        text.encode_wide().chain(std::iter::once(0)).collect()
    }

    /// `env` as a Unicode environment block: `NAME=value` each, sorted by name, then a NUL.
    fn environment(env: &[(OsString, OsString)]) -> Vec<u16> {
        let mut sorted: Vec<&(OsString, OsString)> = env.iter().collect();
        sorted.sort_by_key(|(name, _)| name.to_string_lossy().to_uppercase());
        let mut block = Vec::new();
        for (name, value) in sorted {
            block.extend(name.encode_wide());
            block.push(u16::from(b'='));
            block.extend(value.encode_wide());
            block.push(0);
        }
        block.push(0);
        block
    }

    fn owned(handle: HANDLE) -> OwnedHandle {
        // SAFETY: a handle a Win32 call just gave this process, owned by nothing else.
        unsafe { OwnedHandle::from_raw_handle(handle as RawHandle) }
    }

    pub(super) fn spawn(
        program: &str,
        args: &[&str],
        dir: &Path,
        env: &[(OsString, OsString)],
        (rows, cols): (u16, u16),
    ) -> io::Result<Spawned> {
        let mut handles: [HANDLE; 4] = [std::ptr::null_mut(); 4];
        // SAFETY: plain Win32 calls with local out-parameters; every handle made is owned by an
        // `OwnedHandle` or closed below.
        unsafe {
            if CreatePipe(&mut handles[0], &mut handles[1], std::ptr::null(), 0) == 0 {
                return Err(io::Error::last_os_error());
            }
            let (console_in, input) = (owned(handles[0]), owned(handles[1]));
            if CreatePipe(&mut handles[2], &mut handles[3], std::ptr::null(), 0) == 0 {
                return Err(io::Error::last_os_error());
            }
            let (output, console_out) = (owned(handles[2]), owned(handles[3]));
            let size = COORD {
                X: i16::try_from(cols).unwrap_or(i16::MAX),
                Y: i16::try_from(rows).unwrap_or(i16::MAX),
            };
            let mut console: HPCON = 0;
            let made = CreatePseudoConsole(
                size,
                console_in.as_raw_handle(),
                console_out.as_raw_handle(),
                0,
                &mut console,
            );
            if made < 0 {
                return Err(io::Error::other(format!(
                    "couldn't make a pseudo-console (HRESULT {made:#x})"
                )));
            }
            let console = Console(Some(console));
            // The console holds its own copies of these.
            drop((console_in, console_out));
            // A process passes "ignore Ctrl+C" on to the processes it starts, and this one may
            // have been started with it (in a new process group): then the terminal's C-c would
            // stop nothing. Normal processing, for the child to inherit; this program handles
            // its own Ctrl+C with a handler, which this doesn't touch.
            SetConsoleCtrlHandler(None, 0);

            let mut size = 0usize;
            InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut size);
            let mut list_buffer = vec![0u8; size];
            let list = list_buffer.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST;
            if InitializeProcThreadAttributeList(list, 1, 0, &mut size) == 0 {
                return Err(io::Error::last_os_error());
            }
            let console_handle = console.0.expect("just made");
            let updated = UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                console_handle as *const c_void,
                size_of::<HPCON>(),
                std::ptr::null_mut(),
                std::ptr::null(),
            );
            if updated == 0 {
                let err = io::Error::last_os_error();
                DeleteProcThreadAttributeList(list);
                return Err(err);
            }
            let mut info: STARTUPINFOEXW = std::mem::zeroed();
            info.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            // Not this program's own stdio, which may be pipes: the console's.
            info.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            info.StartupInfo.hStdInput = INVALID_HANDLE_VALUE;
            info.StartupInfo.hStdOutput = INVALID_HANDLE_VALUE;
            info.StartupInfo.hStdError = INVALID_HANDLE_VALUE;
            info.lpAttributeList = list;
            let mut line = wide(OsStr::new(&command_line(program, args)));
            let block = environment(env);
            let dir = wide(dir.as_os_str());
            let mut process: PROCESS_INFORMATION = std::mem::zeroed();
            let created = CreateProcessW(
                std::ptr::null(),
                line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                block.as_ptr().cast(),
                dir.as_ptr(),
                &info.StartupInfo,
                &mut process,
            );
            let err = io::Error::last_os_error();
            DeleteProcThreadAttributeList(list);
            if created == 0 {
                return Err(err);
            }
            CloseHandle(process.hThread);
            let _ = WAIT_OBJECT_0;
            Ok(Spawned {
                process: Process(owned(process.hProcess)),
                input: File::from(input),
                output: File::from(output),
                console,
            })
        }
    }
}

#[cfg(unix)]
mod sys {
    use std::ffi::OsString;
    use std::fs::File;
    use std::io;
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::{Child, Command, Stdio};
    use std::sync::Mutex;

    use super::{Spawned, Tree};

    /// A child process.
    pub struct Process(Mutex<Child>);

    impl Process {
        pub fn tree(&self) -> io::Result<Tree> {
            Tree::led_by(self.lock().id())
        }

        pub fn exited(&mut self) -> Option<i64> {
            let status = self.lock().try_wait().ok()??;
            Some(status.code().map_or(-1, i64::from))
        }

        pub fn kill(&self) {
            let _ = self.lock().kill();
        }

        pub fn wait(&self) {
            let _ = self.lock().wait();
        }

        fn lock(&self) -> std::sync::MutexGuard<'_, Child> {
            self.0.lock().expect("no pty panics holding its child")
        }
    }

    pub(super) fn spawn(
        program: &str,
        args: &[&str],
        dir: &Path,
        env: &[(OsString, OsString)],
        (rows, cols): (u16, u16),
    ) -> io::Result<Spawned> {
        let (mut master, mut slave) = (-1, -1);
        let mut size = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: openpty fills two fds this function then owns; the rest are null or a local.
        // The last two are `*mut` on macOS and `*const` on Linux; `*mut` fits both.
        let opened = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &raw mut size,
            )
        };
        if opened != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fresh fds from openpty, owned by nothing else.
        let (master, slave) =
            unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
        // SAFETY: fcntl on a live fd this function owns.
        unsafe {
            use std::os::fd::AsRawFd;
            libc::fcntl(master.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
        }
        let mut command = Command::new(program);
        command
            .args(args)
            .current_dir(dir)
            .env_clear()
            .envs(env.iter().map(|(name, value)| (name, value)))
            .stdin(Stdio::from(slave.try_clone()?))
            .stdout(Stdio::from(slave.try_clone()?))
            .stderr(Stdio::from(slave));
        // SAFETY: async-signal-safe calls only, between fork and exec: a new session, which also
        // makes it a process group the kill takes whole, with the terminal as its own.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                if libc::ioctl(0, libc::TIOCSCTTY as _, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn()?;
        let input = File::from(master.try_clone()?);
        Ok(Spawned {
            process: Process(Mutex::new(child)),
            input,
            output: File::from(master),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    const SIZE: (u16, u16) = (40, 160);

    /// A quick shell, and Enter in it.
    fn shell() -> (&'static str, Vec<&'static str>) {
        if cfg!(windows) {
            ("cmd.exe", vec!["/Q"])
        } else {
            ("/bin/sh", vec![])
        }
    }

    fn start(dir: &Path) -> Pty {
        let (program, args) = shell();
        Pty::spawn(program, &args, dir, &crate::process::allowed_env(), SIZE).unwrap()
    }

    /// What the terminal wrote until `pattern` shows up in it, at most 15 s.
    fn read_until(pty: &Pty, pattern: &str) -> String {
        let started = Instant::now();
        let mut seen = String::new();
        while !seen.contains(pattern) {
            assert!(
                started.elapsed() < Duration::from_secs(15),
                "{pattern:?} didn't show; the terminal wrote {seen:?}"
            );
            match pty.read(Duration::from_millis(100)) {
                Read::Data(data) => seen.push_str(&String::from_utf8_lossy(&data)),
                Read::Nothing => {}
                Read::Ended => panic!("the output ended before {pattern:?}: {seen:?}"),
            }
        }
        seen
    }

    /// Past its limit the kept output loses its oldest bytes, and counts them.
    #[test]
    fn kept_output_drops_its_oldest_bytes_past_the_limit() {
        let mut kept = Kept::default();
        kept.push(b"abcdef", 4);
        assert_eq!(
            (kept.data.iter().copied().collect::<Vec<u8>>(), kept.dropped),
            (b"cdef".to_vec(), 2)
        );
        kept.push(b"gh", 4);
        assert_eq!(
            (kept.data.iter().copied().collect::<Vec<u8>>(), kept.dropped),
            (b"efgh".to_vec(), 4)
        );
        kept.push(b"0123456789", 4);
        assert_eq!(
            (kept.data.iter().copied().collect::<Vec<u8>>(), kept.dropped),
            (b"6789".to_vec(), 14)
        );
    }

    /// A program that prints while no one reads doesn't grow this one past `KEPT_BYTES`.
    #[cfg(unix)]
    #[test]
    fn output_nobody_reads_is_kept_to_a_limit() {
        let dir = tempfile::tempdir().unwrap();
        let mut pty = start(dir.path());
        pty.write(b"head -c 3000000 /dev/zero | tr '\\0' x; exit\r")
            .unwrap();
        let started = Instant::now();
        while pty.exited().is_none() {
            assert!(
                started.elapsed() < Duration::from_secs(30),
                "it didn't finish"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        // The reader may still be draining what was written last.
        std::thread::sleep(Duration::from_millis(300));
        let Read::Data(data) = pty.read(Duration::from_secs(5)) else {
            panic!("nothing was kept");
        };
        assert!(data.len() <= KEPT_BYTES, "{}", data.len());
        assert!(pty.take_dropped() >= 3_000_000 - KEPT_BYTES as u64);
        assert_eq!(pty.take_dropped(), 0, "counted once");
    }

    #[test]
    fn a_command_line_is_quoted_as_the_c_runtime_reads_it() {
        assert_eq!(command_line("pwsh", &["-NoLogo"]), "pwsh -NoLogo");
        assert_eq!(
            command_line(r"C:\Program Files\x.exe", &["a b", r#"say "hi""#, r"end\"]),
            r#""C:\Program Files\x.exe" "a b" "say \"hi\"" end\"#
        );
        assert_eq!(command_line("p", &["", r"dir\ "]), r#"p "" "dir\ ""#);
    }

    #[test]
    fn typed_text_runs_and_its_output_comes_back() {
        let dir = tempfile::tempdir().unwrap();
        let mut pty = start(dir.path());
        pty.write(b"echo hi-from-the-pty\r").unwrap();
        let seen = read_until(&pty, "hi-from-the-pty\r\n");
        assert!(seen.contains("hi-from-the-pty"), "{seen}");
    }

    #[test]
    fn an_exit_is_seen_and_a_kill_ends_what_it_started() {
        let dir = tempfile::tempdir().unwrap();
        let mut pty = start(dir.path());
        pty.write(b"exit\r").unwrap();
        let started = Instant::now();
        while pty.exited().is_none() {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "it didn't exit"
            );
            std::thread::sleep(Duration::from_millis(20));
        }

        let mut pty = start(dir.path());
        let python = if cfg!(windows) { "python" } else { "python3" };
        let sleeper = format!(
            "{python} -c \"import os, time; print('pid', os.getpid(), 'up'); time.sleep(60)\"\r"
        );
        pty.write(sleeper.as_bytes()).unwrap();
        let seen = read_until(&pty, " up");
        let pid: u32 = seen
            .rsplit("pid ")
            .next()
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|pid| pid.parse().ok())
            .unwrap_or_else(|| panic!("no pid in {seen:?}"));
        assert!(alive(pid));
        drop(pty);
        let started = Instant::now();
        while alive(pid) {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "{pid} outlived its terminal"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_kill_ends_the_jobs_its_shell_put_in_the_background() {
        // `set -m` turns job control on, as an interactive shell has it: each job runs in a
        // process group of its own, which closing the terminal doesn't signal.
        let dir = tempfile::tempdir().unwrap();
        let script = "set -m; sleep 60 & echo job $! shell $$ up; wait";
        let env = crate::process::allowed_env();
        let pty = Pty::spawn("/bin/sh", &["-c", script], dir.path(), &env, SIZE).unwrap();
        let seen = read_until(&pty, " up");
        let pids: Vec<u32> = seen
            .rsplit("job ")
            .next()
            .unwrap_or_default()
            .split_whitespace()
            .filter_map(|word| word.parse().ok())
            .collect();
        let [job, shell] = pids[..] else {
            panic!("no pids in {seen:?}")
        };
        // SAFETY: getpgid only reads the job's process group.
        let group = unsafe { libc::getpgid(job as libc::pid_t) };
        assert_ne!(
            group, shell as libc::pid_t,
            "the job is in the shell's group"
        );
        drop(pty);
        let started = Instant::now();
        while alive(job) {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "the background job {job} outlived its terminal"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Whether process `pid` is still running.
    fn alive(pid: u32) -> bool {
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
            use windows_sys::Win32::System::Threading::{
                GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            };
            // SAFETY: a handle opened and closed here, and a local out-parameter.
            unsafe {
                let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
                if process.is_null() {
                    return false;
                }
                let mut code = 0u32;
                let read = GetExitCodeProcess(process, &mut code);
                CloseHandle(process);
                read != 0 && code == STILL_ACTIVE as u32
            }
        }
        #[cfg(unix)]
        {
            // SAFETY: signal 0 only checks that the process exists.
            unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
        }
    }
}
