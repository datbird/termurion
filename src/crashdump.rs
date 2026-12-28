//! Crash capture: an unhandled SEH exception writes a minidump and one line in host.log, then
//! lets Windows Error Reporting see the crash as before. Both programs that must survive a
//! post-mortem (termurion.exe and termurion-host.exe) install it first thing in `main`. The dump
//! is written by a crash helper, a copy of the same program started at install time, from
//! outside the crashed process.
//!
//! Dumps go to `%LOCALAPPDATA%\Termurion\crashes\<exe>-<pid>-<unixsecs>.dmp`; the newest
//! `KEEP` stay. dbghelp.dll is loaded from System32 only, by the helper, only when a crash
//! happens.

use std::path::{Path, PathBuf};

/// How many dumps the crashes folder keeps.
pub const KEEP: usize = 5;

/// `%LOCALAPPDATA%\Termurion\crashes` (the temp folder when the variable is missing).
pub fn crashes_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("Termurion").join("crashes")
}

/// A dump's file name.
pub fn dump_name(exe: &str, pid: u32, secs: u64) -> String {
    format!("{exe}-{pid}-{secs}.dmp")
}

/// Deletes all but the newest `keep` `.dmp` files in `dir` (by modified time, then name).
pub fn prune(dir: &Path, keep: usize) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = rd
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("dmp")))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    files.sort();
    let drop_n = files.len().saturating_sub(keep);
    for (_, p) in files.into_iter().take(drop_n) {
        let _ = std::fs::remove_file(p);
    }
}

/// The log line for a crash.
pub fn crash_line(exe: &str, code: u32, module: &str, offset: usize, dump: &str) -> String {
    format!("crash: {exe} code 0x{code:08x} at {module}+0x{offset:x}, dump {dump}")
}

#[cfg(windows)]
pub use win::{HELPER_ARG, describe, install, run_as_helper};

/// Starts the crash helper on its own thread (Windows; nothing elsewhere). Called once a start is
/// known to be a real one: not a hand-off to a running Termurion, `--version` or another short
/// command-line start. A crash before the helper is up starts one for its dump.
pub fn start_helper() {
    #[cfg(windows)]
    win::start_helper_in_background();
}

/// Windows only: on Linux and macOS Termurion writes no dump of its own. A crash there is the
/// default signal action, and the core file or the macOS crash report is written by the kernel
/// or ReportCrash, outside the crashed process, so nothing in it can wait on a lock it holds.
#[cfg(windows)]
mod win {
    use super::*;
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::windows::io::AsRawHandle;
    use std::ffi::{OsStr, OsString};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::OwnedHandle;
    use std::process::Command;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows_sys::Win32::Foundation::{BOOL, CloseHandle, HANDLE};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        EXCEPTION_POINTERS, MINIDUMP_EXCEPTION_INFORMATION, MiniDumpWithDataSegs, MiniDumpWithIndirectlyReferencedMemory, MiniDumpWithThreadInfo, MiniDumpWithUnloadedModules,
        SetUnhandledExceptionFilter,
    };
    use windows_sys::Win32::System::LibraryLoader::{GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW, GetModuleHandleExW, GetProcAddress};
    use windows_sys::Win32::System::Threading::{GetCurrentThreadId, GetExitCodeProcess, GetProcessId, OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ, WaitForSingleObject};

    /// The first argument that makes termurion.exe or termurion-host.exe the crash helper of the
    /// process that started it (`run_as_helper`).
    pub const HELPER_ARG: &str = "--crash-dump-helper";
    /// What the helper dumps: the process id and the program name, a tab between.
    pub(crate) const HELPER_ENV: &str = "TERMURION_CRASH_HELPER";
    /// The crashes folder the helper writes to.
    pub(crate) const HELPER_DIR_ENV: &str = "TERMURION_CRASH_HELPER_DIR";
    /// The helper's answer starts with this (`ok <path>` or `err <why>` follows).
    const ANSWER: &str = "crash-helper: ";
    /// How long a crash waits for its dump.
    pub(crate) const HELPER_WAIT_MS: u32 = 120_000;
    /// How long a crash waits for its host.log line once the dump is done.
    pub(crate) const REPORT_WAIT_MS: u32 = 10_000;
    /// How long a crash with no helper up allows for starting one. A budget, not a bound: a start
    /// slower than this eats into the helper's own wait, and the crashed thread may then return
    /// while the fresh helper is still writing (a partial dump). Every wait still ends.
    const FRESH_START_MS: u32 = 20_000;
    /// CREATE_NO_WINDOW: a console build's helper gets no console window.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    /// Folder and program name, prepared at install time so the filter allocates little.
    static SETUP: OnceLock<(PathBuf, String)> = OnceLock::new();
    /// The crash helper, once its thread has started it.
    static HELPER: OnceLock<Helper> = OnceLock::new();
    /// A crash inside the filter itself is not handled twice.
    static BUSY: AtomicBool = AtomicBool::new(false);

    type WriteFn = unsafe extern "system" fn(HANDLE, u32, HANDLE, i32, *const MINIDUMP_EXCEPTION_INFORMATION, *const core::ffi::c_void, *const core::ffi::c_void) -> BOOL;

    /// A crash helper: a second process that waits, from the start, to write this process's dump.
    /// MiniDumpWriteDump suspends every other thread of the process it dumps, and in the dumped
    /// process itself a suspended thread holding a lock the dump needs (the heap's) stops the
    /// dump for good. From another process the dump needs none of the crashed process's locks,
    /// and the crash only writes a line to a pipe and waits. Both pipes let only this user in.
    pub(crate) struct Helper {
        /// The helper's process.
        pub(crate) process: OwnedHandle,
        pub(crate) stdin: File,
        stdout: std::sync::Mutex<File>,
    }

    /// Why a crash could not hand over to the helper.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum NotHanded {
        /// The helper has ended (its pipe is closed): a fresh helper writes the dump.
        NotRunning,
        /// The helper took the crash and did not end in time: no second dump is tried.
        TimedOut,
    }

    /// Starts `cmd` (its program, arguments and environment) as the crash helper of this
    /// process, dumping as `exe` into `dir`. It inherits its two pipe ends and NUL, nothing
    /// else: it lives as long as this process, so an inheritable handle another spawn holds
    /// open for a moment (a pty's or git's pipe end) would be held for good.
    pub(crate) fn start_helper(cmd: Command, dir: &Path, exe: &str) -> std::io::Result<Helper> {
        let pipe = |what| crate::platform::windows::ipc::owner_only_pipe().map_err(|e| std::io::Error::other(format!("{what}: {e}")));
        let (in_read, in_write) = pipe("stdin")?;
        let (out_read, out_write) = pipe("stdout")?;
        let null = std::fs::OpenOptions::new().write(true).open("NUL")?;
        let program = PathBuf::from(cmd.get_program());
        let mut line = crate::git_run_win::quote_arg(&program.to_string_lossy());
        for a in cmd.get_args() {
            line.push(' ');
            line.push_str(&crate::git_run_win::quote_arg(&a.to_string_lossy()));
        }
        // This process's environment, the command's own changes, then the helper's two.
        let mut vars: Vec<(OsString, OsString)> = std::env::vars_os().collect();
        let mut set = |k: &OsStr, v: Option<&OsStr>| {
            vars.retain(|(n, _)| !n.eq_ignore_ascii_case(k));
            if let Some(v) = v {
                vars.push((k.to_owned(), v.to_owned()));
            }
        };
        for (k, v) in cmd.get_envs() {
            set(k, v);
        }
        set(OsStr::new(HELPER_ENV), Some(OsStr::new(&format!("{}\t{exe}", std::process::id()))));
        set(OsStr::new(HELPER_DIR_ENV), Some(dir.as_os_str()));
        vars.sort_by_key(|(k, _)| k.to_string_lossy().to_uppercase());
        let mut env: Vec<u16> = Vec::new();
        for (k, v) in vars {
            env.extend(k.encode_wide());
            env.push(u16::from(b'='));
            env.extend(v.encode_wide());
            env.push(0);
        }
        env.push(0);
        let handles = [in_read.as_raw_handle() as HANDLE, out_write.as_raw_handle() as HANDLE, null.as_raw_handle() as HANDLE];
        // SAFETY: the three handles are open for the whole call.
        let process = unsafe { spawn_with(&program, &line, &env, handles) }.map_err(std::io::Error::other)?;
        // The child has its own copies of its ends.
        drop((in_read, out_write, null));
        Ok(Helper { process, stdin: File::from(in_write), stdout: std::sync::Mutex::new(File::from(out_read)) })
    }

    /// CreateProcessW with a handle list: only `handles` (stdin, stdout, stderr) are inherited,
    /// and they are inheritable only during the call.
    unsafe fn spawn_with(app: &Path, line: &str, env: &[u16], handles: [HANDLE; 3]) -> Result<OwnedHandle, String> {
        use std::os::windows::io::FromRawHandle;
        use std::ptr::{null, null_mut};
        use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
        use windows_sys::Win32::System::Threading::{
            CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOEXW, UpdateProcThreadAttribute,
        };
        let os_err = |what: &str| format!("{what} failed: {}", std::io::Error::last_os_error());
        let wide = |s: &OsStr| s.encode_wide().chain(Some(0)).collect::<Vec<u16>>();
        unsafe {
            let mut size = 0usize;
            InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut size);
            let mut buf = vec![0u8; size];
            let attrs = buf.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST;
            if InitializeProcThreadAttributeList(attrs, 1, 0, &mut size) == 0 {
                return Err(os_err("InitializeProcThreadAttributeList"));
            }
            if UpdateProcThreadAttribute(attrs, 0, PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize, handles.as_ptr().cast(), std::mem::size_of_val(&handles), null_mut(), null()) == 0 {
                DeleteProcThreadAttributeList(attrs);
                return Err(os_err("UpdateProcThreadAttribute"));
            }
            let mut si: STARTUPINFOEXW = std::mem::zeroed();
            si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
            si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            si.StartupInfo.hStdInput = handles[0];
            si.StartupInfo.hStdOutput = handles[1];
            si.StartupInfo.hStdError = handles[2];
            si.lpAttributeList = attrs;
            let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
            let app = wide(app.as_os_str());
            let mut cmd = wide(OsStr::new(line));
            for h in handles {
                SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT);
            }
            let flags = EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT;
            let ok = CreateProcessW(app.as_ptr(), cmd.as_mut_ptr(), null(), null(), 1, flags, env.as_ptr().cast(), null(), &si.StartupInfo, &mut pi);
            for h in handles {
                SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0);
            }
            DeleteProcThreadAttributeList(attrs);
            if ok == 0 {
                return Err(os_err("CreateProcessW (crash helper)"));
            }
            CloseHandle(pi.hThread);
            Ok(OwnedHandle::from_raw_handle(pi.hProcess as _))
        }
    }

    impl Helper {
        /// Gives the helper the crashed thread and its `EXCEPTION_POINTERS` address (0 for none)
        /// and waits for it to end. Nothing here allocates: the crashed thread may hold the heap.
        pub(crate) fn hand_over(&self, thread: u32, ptrs: usize) -> Result<(), NotHanded> {
            let mut line = [0u8; 48];
            let mut n = put_number(&mut line, 0, thread as u64);
            line[n] = b' ';
            n = put_number(&mut line, n + 1, ptrs as u64);
            line[n] = b'\n';
            if (&self.stdin).write_all(&line[..n + 1]).is_err() {
                return Err(NotHanded::NotRunning);
            }
            // SAFETY: the process handle lives as long as `self`.
            if unsafe { WaitForSingleObject(self.process.as_raw_handle() as HANDLE, HELPER_WAIT_MS) } != 0 {
                return Err(NotHanded::TimedOut);
            }
            Ok(())
        }

        /// The helper's answer once it ended: the dump's path, or why there is none.
        pub(crate) fn answer(&self) -> Result<PathBuf, String> {
            // Only what is in the pipe now: the helper has ended, and a process that inherited a
            // copy of its write end by chance (a raw CreateProcess on another thread during the
            // spawn) must not hold the read open until that process ends.
            let mut bytes = Vec::new();
            if let Ok(mut pipe) = self.stdout.lock() {
                loop {
                    let mut avail = 0u32;
                    // SAFETY: a peek of the pipe's byte count only.
                    let ok = unsafe { windows_sys::Win32::System::Pipes::PeekNamedPipe(pipe.as_raw_handle() as HANDLE, std::ptr::null_mut(), 0, std::ptr::null_mut(), &mut avail, std::ptr::null_mut()) };
                    if ok == 0 || avail == 0 {
                        break;
                    }
                    let mut buf = vec![0u8; avail as usize];
                    match pipe.read(&mut buf) {
                        Ok(n) if n > 0 => bytes.extend_from_slice(&buf[..n]),
                        _ => break,
                    }
                }
            }
            let out = String::from_utf8_lossy(&bytes).into_owned();
            let mut code = 0u32;
            // SAFETY: the process handle lives as long as `self`.
            unsafe { GetExitCodeProcess(self.process.as_raw_handle() as HANDLE, &mut code) };
            parse_answer(&out, code)
        }
    }

    /// The answer in what the helper printed (a test harness prints its own text too, on the
    /// same line).
    fn parse_answer(out: &str, code: u32) -> Result<PathBuf, String> {
        let Some(line) = out.lines().find_map(|l| l.find(ANSWER).map(|i| &l[i + ANSWER.len()..])) else {
            let said: String = out.chars().take(300).collect();
            return Err(format!("the crash helper ended without an answer (exit code {code}): {said:?}"));
        };
        match line.split_once(' ') {
            Some(("ok", path)) => Ok(PathBuf::from(path)),
            Some(("err", why)) => Err(why.to_string()),
            _ => Err(format!("the crash helper answered {line:?}")),
        }
    }

    /// Writes `v` in decimal at `at` and returns where it ends.
    fn put_number(buf: &mut [u8], at: usize, mut v: u64) -> usize {
        let mut digits = [0u8; 20];
        let mut len = 0;
        loop {
            digits[len] = b'0' + (v % 10) as u8;
            len += 1;
            v /= 10;
            if v == 0 {
                break;
            }
        }
        for i in 0..len {
            buf[at + i] = digits[len - 1 - i];
        }
        at + len
    }

    /// The helper's whole life: it opens its parent (refused access ends it at once), waits for
    /// the crash line on stdin (the parent's exit closes it first, the usual end), writes the
    /// parent's dump and prints its answer. The exit code.
    pub(crate) fn run_helper() -> i32 {
        let spec = std::env::var(HELPER_ENV).unwrap_or_default();
        let Some(dir) = std::env::var_os(HELPER_DIR_ENV) else { return 2 };
        let Some((pid, exe)) = spec.split_once('\t').and_then(|(p, e)| Some((p.parse::<u32>().ok()?, e.to_string()))) else { return 2 };
        // Opened now, while the parent is surely the process that started this one (it holds the
        // other end of stdin), and kept: the pid can never name another process later.
        // SAFETY: a plain open; the handle is closed at the end.
        let process = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid) };
        // SAFETY: a plain query of the handle just opened.
        if process.is_null() || unsafe { GetProcessId(process) } != pid {
            return 3;
        }
        let mut line = String::new();
        let code = if std::io::stdin().read_line(&mut line).unwrap_or(0) == 0 {
            0
        } else {
            let mut nums = line.split_whitespace().map(|n| n.parse::<u64>().ok());
            match (nums.next(), nums.next()) {
                (Some(Some(thread)), Some(Some(ptrs))) => {
                    let exception = (ptrs != 0).then_some((thread as u32, ptrs as usize));
                    let answer = match write_dump(Path::new(&dir), &exe, Target::Process(process, pid), exception) {
                        Ok(p) => format!("{ANSWER}ok {}", p.display()),
                        Err(e) => format!("{ANSWER}err {e}"),
                    };
                    let mut out = std::io::stdout().lock();
                    let _ = writeln!(out, "{answer}");
                    let _ = out.flush();
                    0
                }
                _ => 2,
            }
        };
        // SAFETY: opened above, closed once.
        unsafe { CloseHandle(process) };
        code
    }

    /// Started with `HELPER_ARG`, this process is a crash helper: it runs as one and returns
    /// the exit code. None for any other start. Call first thing in `main`, before `install`.
    pub fn run_as_helper() -> Option<i32> {
        std::env::args_os().nth(1).is_some_and(|a| a == HELPER_ARG).then(run_helper)
    }

    /// Installs the filter and creates the crashes folder. Call once, right after
    /// `dll::harden_process()`. The crash helper comes later (`start_helper`); until it is up a
    /// crash starts one for its dump.
    pub fn install() {
        let exe = std::env::current_exe().ok().and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned())).unwrap_or_else(|| "termurion".into());
        let dir = crashes_dir();
        let _ = std::fs::create_dir_all(&dir);
        if SETUP.set((dir, exe)).is_ok() {
            // SAFETY: the filter is a plain `extern "system"` function that lives for the whole process.
            unsafe { SetUnhandledExceptionFilter(Some(filter)) };
        }
    }

    /// Starts the crash helper on a short-lived thread, so no start waits for a process spawn.
    pub(super) fn start_helper_in_background() {
        let Some((dir, exe)) = SETUP.get() else { return };
        if HELPER.get().is_some() {
            return;
        }
        let _ = std::thread::Builder::new().name("crash helper".into()).spawn(move || {
            match own_helper(dir, exe) {
                // A second start (a race of two calls) drops its helper, whose closed pipe ends it.
                Ok(h) => {
                    let _ = HELPER.set(h);
                }
                Err(e) => crate::host_base::log(&format!("the crash helper did not start ({e}): a crash will try to start one then")),
            }
        });
    }

    /// This program's own exe started as the crash helper of this process.
    fn own_helper(dir: &Path, exe: &str) -> std::io::Result<Helper> {
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.arg(HELPER_ARG);
        start_helper(cmd, dir, exe)
    }

    unsafe extern "system" fn filter(info: *const EXCEPTION_POINTERS) -> i32 {
        const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
        if BUSY.swap(true, Ordering::SeqCst) || info.is_null() {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let (thread, ptrs) = (unsafe { GetCurrentThreadId() }, info as usize);
        // The hand-over to the helper needs no heap: a line to its pipe and a wait.
        let handed = HELPER.get().map(|h| h.hand_over(thread, ptrs));
        // The log line (and, with no helper up, a fresh helper's start) may use the heap, so it
        // runs on its own thread, waited on for a bounded time. The crashed thread waits, so the
        // pointers stay valid.
        if let Some(wait) = report_wait(handed) {
            run_bounded(wait, move || report(thread, ptrs, handed));
        }
        EXCEPTION_CONTINUE_SEARCH
    }

    /// How long the crashed thread waits for its report, or None for no report at all. Every
    /// wait has an end, because no dump is ever written from inside this process: such a dump
    /// suspends every other thread, the waiting crashed thread too, and a suspended thread
    /// holding the heap's lock would stop it, and the crash, for good.
    /// - The helper wrote the dump: its threads are resumed, so the report gets a short wait.
    /// - The helper took the crash and did not finish: it may still hold this process's threads
    ///   suspended, and starting a thread allocates, so no report is made. The dump is the
    ///   helper's; only the host.log line is lost.
    /// - No helper is up: the report starts one, which waits `HELPER_WAIT_MS` for its dump, so
    ///   the crashed thread waits for that and the start and the log line on top.
    pub(crate) fn report_wait(handed: Option<Result<(), NotHanded>>) -> Option<u32> {
        match handed {
            Some(Ok(())) => Some(REPORT_WAIT_MS),
            Some(Err(NotHanded::TimedOut)) => None,
            None | Some(Err(NotHanded::NotRunning)) => Some(FRESH_START_MS + HELPER_WAIT_MS + REPORT_WAIT_MS),
        }
    }

    /// Runs `work` on a fresh thread (it has stack to spare, which a stack overflow's own
    /// thread does not) and waits at most `ms` for it; false when it did not end in time. A
    /// thread that cannot start or finish (the crashed thread holds the loader lock, a heap
    /// lock or the log's) must never hang the crash: Windows Error Reporting then ends the
    /// process, the stuck thread with it. With no thread to be had, `work` is skipped: on the
    /// crashed thread it could wait on a lock that thread holds itself, with no bound.
    pub(crate) fn run_bounded(ms: u32, work: impl FnOnce() + Send + 'static) -> bool {
        match std::thread::Builder::new().spawn(work) {
            Ok(h) => {
                // SAFETY: the thread's handle lives as long as `h`.
                if unsafe { WaitForSingleObject(h.as_raw_handle() as HANDLE, ms) } != 0 {
                    return false;
                }
                let _ = h.join();
                true
            }
            Err(_) => false,
        }
    }

    /// Starts a crash helper with `start`, hands it the crash and returns its answer. A crash
    /// with no helper up takes this path, so its dump is still written from outside. With no
    /// helper to be had there is no dump.
    pub(crate) fn dump_from_outside(start: impl FnOnce() -> std::io::Result<Helper>, thread: u32, ptrs: usize) -> Result<PathBuf, String> {
        let helper = start().map_err(|e| format!("the crash helper did not start: {e}"))?;
        match helper.hand_over(thread, ptrs) {
            Ok(()) => helper.answer(),
            Err(NotHanded::NotRunning) => Err("the crash helper ended before it took the crash".to_string()),
            Err(NotHanded::TimedOut) => Err("the crash helper did not finish in time".to_string()),
        }
    }

    /// The dump path a crash took, for host.log.
    pub(crate) fn path_line(handed: Option<Result<(), NotHanded>>) -> &'static str {
        match handed {
            Some(Ok(())) => "crash dump: written by the crash helper",
            Some(Err(NotHanded::TimedOut)) => "crash dump: the crash helper did not finish in time",
            Some(Err(NotHanded::NotRunning)) => "crash dump: written by a crash helper started for it (the crash helper had ended)",
            None => "crash dump: written by a crash helper started for it (the crash helper was not up yet)",
        }
    }

    fn report(thread: u32, ptrs: usize, handed: Option<Result<(), NotHanded>>) {
        let Some((dir, exe)) = SETUP.get() else { return };
        let info = ptrs as *const EXCEPTION_POINTERS;
        // SAFETY: Windows passes valid pointers to the filter, which this thread reads while the crashed thread waits.
        let (code, addr) = unsafe {
            let rec = (*info).ExceptionRecord;
            if rec.is_null() { (0, 0) } else { ((*rec).ExceptionCode as u32, (*rec).ExceptionAddress as usize) }
        };
        let dump = match (handed, HELPER.get()) {
            (Some(Ok(())), Some(h)) => h.answer(),
            (Some(Err(NotHanded::TimedOut)), _) => Err("the crash helper did not finish in time".to_string()),
            // No helper to take it: one is started for this crash, so the dump is still
            // written from outside.
            _ => dump_from_outside(|| own_helper(dir, exe), thread, ptrs),
        };
        crate::host_base::log(path_line(handed));
        let (module, offset) = describe(addr);
        let shown = match &dump {
            Ok(p) => p.display().to_string(),
            Err(e) => format!("none ({e})"),
        };
        crate::host_base::log(&crash_line(exe, code, &module, offset, &shown));
    }

    /// The module file name holding `addr` and the offset in it ("?" and the address when none).
    pub fn describe(addr: usize) -> (String, usize) {
        let mut module = std::ptr::null_mut();
        // SAFETY: FROM_ADDRESS takes the address as the "name"; UNCHANGED_REFCOUNT takes no reference.
        let ok = unsafe { GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, addr as *const u16, &mut module) };
        if ok == 0 || module.is_null() {
            return ("?".into(), addr);
        }
        let mut buf = [0u16; 520];
        // SAFETY: `buf` is as long as stated.
        let n = unsafe { GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) } as usize;
        let path = String::from_utf16_lossy(&buf[..n.min(buf.len())]);
        let name = path.rsplit(['\\', '/']).next().unwrap_or("?").to_string();
        (if name.is_empty() { "?".into() } else { name }, addr.wrapping_sub(module as usize))
    }

    /// The process a dump is of: always another one (the helper's parent), by a handle with
    /// query and read access. A dump is never written from inside the process it is of.
    #[derive(Clone, Copy)]
    pub(crate) enum Target {
        Process(HANDLE, u32),
    }

    /// Writes a minidump of `target` into `dir` (created when missing) as
    /// `<exe>-<pid>-<unixsecs>.dmp` and prunes the folder to `KEEP`. `exception` is the crashed
    /// thread's id and its `EXCEPTION_POINTERS` address in that process; None writes a dump with
    /// no exception record.
    pub(crate) fn write_dump(dir: &Path, exe: &str, target: Target, exception: Option<(u32, usize)>) -> Result<PathBuf, String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        let lib = crate::dll::load_system("dbghelp.dll").ok_or("dbghelp.dll did not load from System32")?;
        // SAFETY: the name is NUL-terminated; the function has this signature in dbghelp.
        let write: WriteFn = unsafe {
            let p = GetProcAddress(lib, c"MiniDumpWriteDump".as_ptr().cast()).ok_or("no MiniDumpWriteDump")?;
            std::mem::transmute::<unsafe extern "system" fn() -> isize, WriteFn>(p)
        };
        // ClientPointers: the pointers are in the dumped process, not this one.
        let Target::Process(process, pid) = target;
        let client = 1;
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let path = dir.join(dump_name(exe, pid, secs));
        let kind = MiniDumpWithDataSegs | MiniDumpWithThreadInfo | MiniDumpWithIndirectlyReferencedMemory | MiniDumpWithUnloadedModules;
        let exc = exception.map(|(thread, ptrs)| MINIDUMP_EXCEPTION_INFORMATION { ThreadId: thread, ExceptionPointers: ptrs as *mut EXCEPTION_POINTERS, ClientPointers: client });
        let exc_ptr = exc.as_ref().map_or(std::ptr::null(), |e| e as *const _);
        // Following pointers into memory that is going away can fail with a partial copy; the
        // second try leaves the pointer-following out and still has every stack and module.
        let mut last = String::new();
        for flags in [kind, kind & !MiniDumpWithIndirectlyReferencedMemory] {
            let file = match std::fs::File::create(&path) {
                Ok(f) => f,
                Err(e) => {
                    last = format!("create {}: {e}", path.display());
                    break;
                }
            };
            // SAFETY: the file and process handles outlive the call; `exc` names memory in `process`.
            let ok = unsafe { write(process, pid, file.as_raw_handle() as HANDLE, flags, exc_ptr, std::ptr::null(), std::ptr::null()) };
            if ok != 0 {
                last.clear();
                break;
            }
            last = format!("MiniDumpWriteDump: {}", std::io::Error::last_os_error());
        }
        if !last.is_empty() {
            let _ = std::fs::remove_file(&path);
            return Err(last);
        }
        prune(dir, KEEP);
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use crate::test_tmp::TempDir;
    use super::*;

    fn temp(name: &str) -> TempDir {
        TempDir::new(&format!("crashdump-{name}"))
    }

    #[test]
    fn names_and_lines() {
        assert_eq!(dump_name("termurion", 12, 34), "termurion-12-34.dmp");
        assert_eq!(crash_line("termurion", 0xc0000005, "icu.dll", 0x1a2b, r"C:\x\a.dmp"), r"crash: termurion code 0xc0000005 at icu.dll+0x1a2b, dump C:\x\a.dmp");
    }

    #[test]
    fn prune_keeps_the_newest() {
        let d = temp("prune");
        let base = std::time::SystemTime::now();
        for i in 0..8u64 {
            let f = std::fs::File::create(d.join(format!("t-{i}.dmp"))).unwrap();
            f.set_modified(base - std::time::Duration::from_secs(100 - i)).unwrap();
        }
        std::fs::write(d.join("note.txt"), b"x").unwrap();
        prune(&d, KEEP);
        let mut left: Vec<String> = std::fs::read_dir(&d).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, vec!["note.txt", "t-3.dmp", "t-4.dmp", "t-5.dmp", "t-6.dmp", "t-7.dmp"]);
    }

    /// The Windows half: the dump and the module names.
    #[cfg(windows)]
    mod win {
        use super::*;

        /// The production path: a crash helper started for this process writes its dump from
        /// outside. This test process runs the other tests' threads meanwhile, the case where a
        /// dump written from inside stopped for good (a suspended thread held the heap's lock).
        #[test]
        fn a_crash_helper_writes_the_dump_and_prunes_the_folder() {
            let d = temp("dump");
            for i in 0..7u64 {
                let f = std::fs::File::create(d.join(format!("old-{i}.dmp"))).unwrap();
                f.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(1000 - i)).unwrap();
            }
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args(["--exact", "crashdump::tests::win::helper_child", "--ignored", "--test-threads=1", "--nocapture"]);
            let helper = super::super::win::start_helper(cmd, &d, "unit").expect("the helper starts");
            helper.hand_over(0, 0).expect("the helper takes the crash and ends");
            let p = helper.answer().expect("the dump");
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            assert!(name.starts_with(&format!("unit-{}-", std::process::id())), "this process's dump: {name}");
            let bytes = std::fs::read(&p).unwrap();
            assert!(bytes.len() > 1024 && &bytes[..4] == b"MDMP", "a minidump file");
            let n = std::fs::read_dir(&d).unwrap().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "dmp")).count();
            assert_eq!(n, KEEP);
        }

        /// The crash path itself: a real `EXCEPTION_POINTERS` of this process, read by the helper
        /// across processes (ClientPointers), lands as the dump's exception stream with the
        /// thread and the code.
        #[test]
        fn a_crash_helper_dumps_the_exception_record() {
            use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, EXCEPTION_POINTERS, EXCEPTION_RECORD, RtlCaptureContext};
            let d = temp("exception");
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args(["--exact", "crashdump::tests::win::helper_child", "--ignored", "--test-threads=1", "--nocapture"]);
            let helper = super::super::win::start_helper(cmd, &d, "unit").expect("the helper starts");
            // SAFETY: plain structs filled here and read by the helper while this thread waits.
            // RtlCaptureContext stores with aligned moves: the CONTEXT must sit on 16 bytes.
            #[repr(C, align(16))]
            struct Aligned(CONTEXT);
            let mut ctx = Aligned(unsafe { std::mem::zeroed() });
            unsafe { RtlCaptureContext(&mut ctx.0) };
            let mut rec: EXCEPTION_RECORD = unsafe { std::mem::zeroed() };
            rec.ExceptionCode = 0xE0C0_FFEEu32 as i32;
            rec.ExceptionAddress = a_crash_helper_dumps_the_exception_record as *mut core::ffi::c_void;
            let ptrs = EXCEPTION_POINTERS { ExceptionRecord: &mut rec, ContextRecord: &mut ctx.0 };
            let thread = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
            helper.hand_over(thread, &ptrs as *const EXCEPTION_POINTERS as usize).expect("the helper takes the crash and ends");
            let p = helper.answer().expect("the dump");
            let bytes = std::fs::read(&p).unwrap();
            let u = |at: usize| bytes.get(at..at + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap()));
            let (n, dir) = (u(8).unwrap() as usize, u(12).unwrap() as usize);
            // The stream directory: (type, size, rva) entries; type 6 is ExceptionStream.
            let at = (0..n).find_map(|i| (u(dir + i * 12) == Some(6)).then(|| u(dir + i * 12 + 8).unwrap() as usize)).expect("an exception stream");
            assert_eq!(u(at), Some(thread), "the crashed thread");
            assert_eq!(u(at + 8), Some(0xE0C0_FFEE), "the exception code");
        }

        /// A helper whose stdin closes (what its parent's exit does) ends, with no dump.
        #[test]
        fn a_crash_helper_ends_when_its_pipe_closes() {
            let d = temp("idle");
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args(["--exact", "crashdump::tests::win::helper_child", "--ignored", "--test-threads=1", "--nocapture"]);
            let super::super::win::Helper { process, stdin, .. } = super::super::win::start_helper(cmd, &d, "unit").expect("the helper starts");
            drop(stdin);
            use std::os::windows::io::AsRawHandle;
            // SAFETY: the process handle is open until the end of the test.
            let waited = unsafe { windows_sys::Win32::System::Threading::WaitForSingleObject(process.as_raw_handle() as _, 120_000) };
            assert_eq!(waited, 0, "the helper never ended");
            assert_eq!(std::fs::read_dir(&d).unwrap().count(), 0, "no dump");
        }

        /// The helper inherits only its own pipe ends: an inheritable handle of this process
        /// (a pty's pipe end during its spawn) is not held open by it.
        #[test]
        fn the_helper_inherits_no_other_handle() {
            use windows_sys::Win32::Foundation::CloseHandle;
            use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
            use windows_sys::Win32::System::Pipes::{CreatePipe, PeekNamedPipe};
            let d = temp("inherit");
            let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: std::ptr::null_mut(), bInheritHandle: 1 };
            let (mut r, mut w) = (std::ptr::null_mut(), std::ptr::null_mut());
            // SAFETY: plain out parameters.
            assert_ne!(unsafe { CreatePipe(&mut r, &mut w, &sa, 0) }, 0);
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args(["--exact", "crashdump::tests::win::helper_child", "--ignored", "--test-threads=1", "--nocapture"]);
            let helper = super::super::win::start_helper(cmd, &d, "unit").expect("the helper starts");
            // SAFETY: closed once; the read end is closed at the end.
            unsafe { CloseHandle(w) };
            // The helper waits on its stdin for the whole check. Another test's short-lived
            // child may hold a copy for a moment, so the pipe has a while to break.
            let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
            loop {
                let mut avail = 0u32;
                // SAFETY: a peek of the byte count only.
                let ok = unsafe { PeekNamedPipe(r, std::ptr::null_mut(), 0, std::ptr::null_mut(), &mut avail, std::ptr::null_mut()) };
                if ok == 0 {
                    break;
                }
                assert!(std::time::Instant::now() < end, "the crash helper holds a handle it was not given");
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            // SAFETY: closed once.
            unsafe { CloseHandle(r) };
            drop(helper);
        }

        /// A report that never ends (its thread cannot start, or blocks on a lock the crashed
        /// thread holds) does not hold the crash past the bound.
        #[test]
        fn a_stuck_report_never_holds_the_crash() {
            use super::super::win::run_bounded;
            let (tx, rx) = std::sync::mpsc::channel::<()>();
            let rx = std::sync::Arc::new(std::sync::Mutex::new(rx));
            let start = std::time::Instant::now();
            let ended = run_bounded(300, move || {
                let _ = rx.lock().unwrap().recv();
            });
            assert!(!ended, "the stuck report was waited for");
            assert!(start.elapsed() < std::time::Duration::from_secs(10), "waited {:?}", start.elapsed());
            drop(tx);
            assert!(run_bounded(10_000, || {}), "a report that ends is waited for");
        }

        /// The helper half of the tests above: runs as the crash helper does.
        #[test]
        #[ignore]
        fn helper_child() {
            if std::env::var_os(super::super::win::HELPER_ENV).is_none() {
                return;
            }
            std::process::exit(super::super::win::run_helper());
        }

        /// The helper's pipes let only this user in.
        #[test]
        fn the_helper_pipes_are_owner_only() {
            let d = temp("pipes");
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args(["--exact", "crashdump::tests::win::helper_child", "--ignored", "--test-threads=1", "--nocapture"]);
            let helper = super::super::win::start_helper(cmd, &d, "unit").expect("the helper starts");
            let sid = crate::platform::windows::ipc::user_sid().unwrap();
            let dacl = crate::platform::windows::ipc::object_dacl_sddl(&helper.stdin).unwrap();
            assert_eq!(dacl, format!("D:P(A;;FA;;;{sid})"), "only this user");
        }

        /// The dump path a crash took is named in host.log.
        #[test]
        fn the_dump_path_is_logged() {
            use super::super::win::{NotHanded, path_line};
            assert_eq!(path_line(Some(Ok(()))), "crash dump: written by the crash helper");
            assert_eq!(path_line(None), "crash dump: written by a crash helper started for it (the crash helper was not up yet)");
            assert_eq!(path_line(Some(Err(NotHanded::NotRunning))), "crash dump: written by a crash helper started for it (the crash helper had ended)");
        }

        /// Every wait of the crashed thread has an end. A helper that took the crash and did not
        /// finish may still hold this process's threads suspended, so no thread is started for
        /// it (a thread start allocates, and a suspended thread may hold the heap). With no
        /// helper up, the report starts one and waits for it, so the crashed thread waits longer
        /// than that, and never for a dump written from inside this process.
        #[test]
        fn every_crash_wait_is_bounded() {
            use super::super::win::{HELPER_WAIT_MS, NotHanded, REPORT_WAIT_MS, report_wait};
            assert_eq!(report_wait(Some(Err(NotHanded::TimedOut))), None, "no thread while the helper may hold threads suspended");
            assert_eq!(report_wait(Some(Ok(()))), Some(REPORT_WAIT_MS));
            for handed in [None, Some(Err(NotHanded::NotRunning))] {
                let ms = report_wait(handed).expect("a report");
                assert!(ms > HELPER_WAIT_MS, "{handed:?}: the crash outwaits the fresh helper ({ms} ms)");
            }
        }

        /// With no helper up, a crash starts one and its dump is still written from outside, so
        /// the waiting crashed thread is never suspended by a dump of its own process.
        #[test]
        fn a_crash_with_no_helper_up_is_dumped_from_outside() {
            let d = temp("fresh");
            let start = || {
                let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
                cmd.args(["--exact", "crashdump::tests::win::helper_child", "--ignored", "--test-threads=1", "--nocapture"]);
                super::super::win::start_helper(cmd, &d, "unit")
            };
            let p = super::super::win::dump_from_outside(start, 0, 0).expect("the dump");
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            assert!(name.starts_with(&format!("unit-{}-", std::process::id())), "this process's dump: {name}");
            assert!(std::fs::read(&p).unwrap().starts_with(b"MDMP"));
            let failed = super::super::win::dump_from_outside(|| Err(std::io::Error::other("no spawn")), 0, 0);
            assert!(failed.unwrap_err().contains("no spawn"), "no in-process dump in its place");
        }

        #[test]
        fn an_address_names_its_module() {
            let here = an_address_names_its_module as fn() as usize;
            let (module, offset) = describe(here);
            let exe = std::env::current_exe().unwrap().file_name().unwrap().to_string_lossy().into_owned();
            assert_eq!(module, exe);
            assert!(offset > 0);
        }
    }
}
