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
pub use win::{HELPER_ARG, describe, install, run_as_helper, write_dump};

/// Windows only: on Linux and macOS Termurion writes no dump of its own. A crash there is the
/// default signal action, and the core file or the macOS crash report is written by the kernel
/// or ReportCrash, outside the crashed process, so nothing in it can wait on a lock it holds.
#[cfg(windows)]
mod win {
    use super::*;
    use std::io::Read;
    use std::os::windows::io::AsRawHandle;
    use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows_sys::Win32::Foundation::{BOOL, CloseHandle, HANDLE};
    use windows_sys::Win32::Storage::FileSystem::WriteFile;
    use windows_sys::Win32::System::Diagnostics::Debug::{
        EXCEPTION_POINTERS, MINIDUMP_EXCEPTION_INFORMATION, MiniDumpWithDataSegs, MiniDumpWithIndirectlyReferencedMemory, MiniDumpWithThreadInfo, MiniDumpWithUnloadedModules,
        SetUnhandledExceptionFilter,
    };
    use windows_sys::Win32::System::LibraryLoader::{GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW, GetModuleHandleExW, GetProcAddress};
    use windows_sys::Win32::System::Threading::{GetCurrentThreadId, OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ, WaitForSingleObject};

    /// The first argument that makes termurion.exe or termurion-host.exe the crash helper of the
    /// process that started it (`run_as_helper`).
    pub const HELPER_ARG: &str = "--crash-dump-helper";
    /// What the helper dumps: the process id and the program name, a tab between.
    pub(crate) const HELPER_ENV: &str = "TERMURION_CRASH_HELPER";
    /// The crashes folder the helper writes to.
    pub(crate) const HELPER_DIR_ENV: &str = "TERMURION_CRASH_HELPER_DIR";
    /// The helper's answer line starts with this (`ok <path>` or `err <why>` follows).
    const ANSWER: &str = "crash-helper: ";
    /// How long a crash waits for its dump.
    const HELPER_WAIT_MS: u32 = 120_000;
    /// CREATE_NO_WINDOW: a console build's helper gets no console window.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    /// Folder and program name, prepared at install time so the filter allocates little.
    static SETUP: OnceLock<(PathBuf, String)> = OnceLock::new();
    /// The helper started at install time, waiting for a crash.
    static HELPER: OnceLock<Helper> = OnceLock::new();
    /// A crash inside the filter itself is not handled twice.
    static BUSY: AtomicBool = AtomicBool::new(false);

    type WriteFn = unsafe extern "system" fn(HANDLE, u32, HANDLE, i32, *const MINIDUMP_EXCEPTION_INFORMATION, *const core::ffi::c_void, *const core::ffi::c_void) -> BOOL;

    /// A crash helper: a second process that waits, from the start, to write this process's dump.
    /// MiniDumpWriteDump suspends every other thread of the process it dumps, and in the dumped
    /// process itself a suspended thread holding a lock the dump needs (the heap's) stops the
    /// dump for good. From another process the dump needs none of the crashed process's locks,
    /// and the crash only writes a line to a pipe and waits.
    pub(crate) struct Helper {
        pub(crate) child: Child,
        pub(crate) stdin: ChildStdin,
        stdout: std::sync::Mutex<ChildStdout>,
    }

    /// Starts `cmd` as the crash helper of this process, dumping as `exe` into `dir`.
    pub(crate) fn start_helper(mut cmd: Command, dir: &Path, exe: &str) -> std::io::Result<Helper> {
        use std::os::windows::process::CommandExt;
        let mut child = cmd
            .env(HELPER_ENV, format!("{}\t{exe}", std::process::id()))
            .env(HELPER_DIR_ENV, dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            return Err(std::io::Error::other("the crash helper has no pipes"));
        };
        Ok(Helper { child, stdin, stdout: std::sync::Mutex::new(stdout) })
    }

    impl Helper {
        /// Gives the helper the crashed thread and its `EXCEPTION_POINTERS` address (0 for none)
        /// and waits for it to end. Nothing here allocates: the crashed thread may hold the heap.
        pub(crate) fn hand_over(&self, thread: u32, ptrs: usize) -> Result<(), &'static str> {
            let mut line = [0u8; 48];
            let mut n = put_number(&mut line, 0, thread as u64);
            line[n] = b' ';
            n = put_number(&mut line, n + 1, ptrs as u64);
            line[n] = b'\n';
            let mut written = 0u32;
            // SAFETY: the pipe handle lives as long as `self`; the buffer holds `n + 1` bytes.
            let ok = unsafe { WriteFile(self.stdin.as_raw_handle() as HANDLE, line.as_ptr(), n as u32 + 1, &mut written, std::ptr::null_mut()) };
            if ok == 0 || written as usize != n + 1 {
                return Err("the crash helper is not running");
            }
            // SAFETY: the process handle lives as long as `self`.
            if unsafe { WaitForSingleObject(self.child.as_raw_handle() as HANDLE, HELPER_WAIT_MS) } != 0 {
                return Err("the crash helper did not finish in time");
            }
            Ok(())
        }

        /// The helper's answer once it ended: the dump's path, or why there is none.
        pub(crate) fn answer(&self) -> Result<PathBuf, String> {
            let mut out = String::new();
            if let Ok(mut pipe) = self.stdout.lock() {
                let _ = pipe.read_to_string(&mut out);
            }
            let mut code = 0u32;
            // SAFETY: the process handle lives as long as `self`.
            unsafe { windows_sys::Win32::System::Threading::GetExitCodeProcess(self.child.as_raw_handle() as HANDLE, &mut code) };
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

    /// The helper's whole life: it waits for the crash line on stdin (the parent's exit closes it
    /// first, the usual end), writes the parent's dump and prints its answer. The exit code.
    pub(crate) fn run_helper() -> i32 {
        let spec = std::env::var(HELPER_ENV).unwrap_or_default();
        let Some(dir) = std::env::var_os(HELPER_DIR_ENV) else { return 2 };
        let Some((pid, exe)) = spec.split_once('\t').and_then(|(p, e)| Some((p.parse::<u32>().ok()?, e.to_string()))) else { return 2 };
        let mut line = String::new();
        if std::io::stdin().read_line(&mut line).unwrap_or(0) == 0 {
            return 0;
        }
        let mut nums = line.split_whitespace().map(|n| n.parse::<u64>().ok());
        let (Some(Some(thread)), Some(Some(ptrs))) = (nums.next(), nums.next()) else { return 2 };
        let exception = (ptrs != 0).then_some((thread as u32, ptrs as usize));
        let answer = match write_dump(Path::new(&dir), &exe, pid, exception) {
            Ok(p) => format!("{ANSWER}ok {}", p.display()),
            Err(e) => format!("{ANSWER}err {e}"),
        };
        use std::io::Write;
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{answer}");
        let _ = out.flush();
        0
    }

    /// Started with `HELPER_ARG`, this process is a crash helper: it runs as one and returns
    /// the exit code. None for any other start. Call first thing in `main`, before `install`.
    pub fn run_as_helper() -> Option<i32> {
        std::env::args_os().nth(1).is_some_and(|a| a == HELPER_ARG).then(run_helper)
    }

    /// Installs the filter, creates the crashes folder and starts the crash helper. Call once,
    /// right after `dll::harden_process()`.
    pub fn install() {
        let exe = std::env::current_exe().ok().and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned())).unwrap_or_else(|| "termurion".into());
        let dir = crashes_dir();
        let _ = std::fs::create_dir_all(&dir);
        let helper = std::env::current_exe().and_then(|me| {
            let mut cmd = Command::new(me);
            cmd.arg(HELPER_ARG);
            start_helper(cmd, &dir, &exe)
        });
        match helper {
            Ok(h) => {
                let _ = HELPER.set(h);
            }
            Err(e) => crate::host_base::log(&format!("the crash helper did not start ({e}): a crash will write no dump")),
        }
        if SETUP.set((dir, exe)).is_ok() {
            // SAFETY: the filter is a plain `extern "system"` function that lives for the whole process.
            unsafe { SetUnhandledExceptionFilter(Some(filter)) };
        }
    }

    unsafe extern "system" fn filter(info: *const EXCEPTION_POINTERS) -> i32 {
        const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
        if BUSY.swap(true, Ordering::SeqCst) || info.is_null() {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let (thread, ptrs) = (unsafe { GetCurrentThreadId() }, info as usize);
        // The dump first, on this thread: a line to the helper and a wait, little stack, no heap.
        let handed = HELPER.get().map(|h| h.hand_over(thread, ptrs));
        // A fresh thread has stack to spare for the log line, which a stack overflow's own thread
        // does not. The crashed thread waits, so the pointers stay valid.
        match std::thread::Builder::new().spawn(move || report(ptrs, handed)) {
            Ok(h) => {
                let _ = h.join();
            }
            Err(_) => report(ptrs, handed),
        }
        EXCEPTION_CONTINUE_SEARCH
    }

    fn report(ptrs: usize, handed: Option<Result<(), &'static str>>) {
        let Some((_, exe)) = SETUP.get() else { return };
        let info = ptrs as *const EXCEPTION_POINTERS;
        // SAFETY: Windows passes valid pointers to the filter, which this thread reads while the crashed thread waits.
        let (code, addr) = unsafe {
            let rec = (*info).ExceptionRecord;
            if rec.is_null() { (0, 0) } else { ((*rec).ExceptionCode as u32, (*rec).ExceptionAddress as usize) }
        };
        let dump = match (handed, HELPER.get()) {
            (Some(Ok(())), Some(h)) => h.answer(),
            (Some(Err(e)), _) => Err(e.to_string()),
            _ => Err("no crash helper".to_string()),
        };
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

    /// Writes a minidump of the process `pid` (another process: the helper's parent) into `dir`
    /// (created when missing) as `<exe>-<pid>-<unixsecs>.dmp` and prunes the folder to `KEEP`.
    /// `exception` is the crashed thread's id and its `EXCEPTION_POINTERS` address in that
    /// process; None writes a dump with no exception record.
    pub fn write_dump(dir: &Path, exe: &str, pid: u32, exception: Option<(u32, usize)>) -> Result<PathBuf, String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        let lib = crate::dll::load_system("dbghelp.dll").ok_or("dbghelp.dll did not load from System32")?;
        // SAFETY: the name is NUL-terminated; the function has this signature in dbghelp.
        let write: WriteFn = unsafe {
            let p = GetProcAddress(lib, c"MiniDumpWriteDump".as_ptr().cast()).ok_or("no MiniDumpWriteDump")?;
            std::mem::transmute::<unsafe extern "system" fn() -> isize, WriteFn>(p)
        };
        // SAFETY: a plain open; the handle is closed below.
        let process = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid) };
        if process.is_null() {
            return Err(format!("open process {pid}: {}", std::io::Error::last_os_error()));
        }
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let path = dir.join(dump_name(exe, pid, secs));
        let kind = MiniDumpWithDataSegs | MiniDumpWithThreadInfo | MiniDumpWithIndirectlyReferencedMemory | MiniDumpWithUnloadedModules;
        // ClientPointers: the pointers are in the dumped process, not this one.
        let exc = exception.map(|(thread, ptrs)| MINIDUMP_EXCEPTION_INFORMATION { ThreadId: thread, ExceptionPointers: ptrs as *mut EXCEPTION_POINTERS, ClientPointers: 1 });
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
        // SAFETY: opened above, closed once.
        unsafe { CloseHandle(process) };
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

        /// A helper whose parent ends without a crash ends too, with no dump.
        #[test]
        fn a_crash_helper_ends_with_its_parent() {
            let d = temp("idle");
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args(["--exact", "crashdump::tests::win::helper_child", "--ignored", "--test-threads=1", "--nocapture"]);
            let super::super::win::Helper { mut child, stdin, .. } = super::super::win::start_helper(cmd, &d, "unit").expect("the helper starts");
            drop(stdin);
            let end = std::time::Instant::now() + std::time::Duration::from_secs(120);
            while child.try_wait().unwrap().is_none() {
                assert!(std::time::Instant::now() < end, "the helper never ended");
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            assert_eq!(std::fs::read_dir(&d).unwrap().count(), 0, "no dump");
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
