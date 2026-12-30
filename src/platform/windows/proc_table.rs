//! The Win32 process table: Toolhelp, process handles, start times, image paths, command lines and
//! the multi-process wait. Moved out of `jobwatch`, which is OS-free.

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Threading::{GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW, WaitForMultipleObjects};

use std::cell::RefCell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::super::proc_table::Row;

const SYNCHRONIZE: u32 = 0x0010_0000;
const SYSTEM_BASIC_PROCESS_INFORMATION: u32 = 252;
const STATUS_NOT_IMPLEMENTED: i32 = 0xC000_0002u32 as i32;
const STATUS_INVALID_INFO_CLASS: i32 = 0xC000_0003u32 as i32;
const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004u32 as i32;

type NtQuerySystemInfoFn = unsafe extern "system" fn(u32, *mut core::ffi::c_void, u32, *mut u32) -> i32;
type NtQueryInfoProcessFn = unsafe extern "system" fn(HANDLE, u32, *mut core::ffi::c_void, u32, *mut u32) -> i32;

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

#[repr(C)]
struct SystemBasicProcessInfo {
    next_entry_offset: u32,
    unique_process_id: usize,
    inherited_from_unique_process_id: usize,
    sequence_number: u64,
    image_name: UnicodeString,
}

fn nt_query_system_info() -> Option<NtQuerySystemInfoFn> {
    static FN: OnceLock<Option<NtQuerySystemInfoFn>> = OnceLock::new();
    *FN.get_or_init(|| {
        let ntdll: Vec<u16> = "ntdll.dll".encode_utf16().chain(Some(0)).collect();
        // SAFETY: ntdll is always loaded; the resolved symbol matches the NT syscall prototype.
        unsafe {
            let f = GetProcAddress(GetModuleHandleW(ntdll.as_ptr()), c"NtQuerySystemInformation".as_ptr().cast())?;
            Some(std::mem::transmute::<_, NtQuerySystemInfoFn>(f))
        }
    })
}

fn nt_query_info_process() -> Option<NtQueryInfoProcessFn> {
    static FN: OnceLock<Option<NtQueryInfoProcessFn>> = OnceLock::new();
    *FN.get_or_init(|| {
        let ntdll: Vec<u16> = "ntdll.dll".encode_utf16().chain(Some(0)).collect();
        // SAFETY: ntdll is always loaded; the resolved symbol matches the NT syscall prototype.
        unsafe {
            let f = GetProcAddress(GetModuleHandleW(ntdll.as_ptr()), c"NtQueryInformationProcess".as_ptr().cast())?;
            Some(std::mem::transmute::<_, NtQueryInfoProcessFn>(f))
        }
    })
}

static BASIC_UNSUPPORTED: AtomicBool = AtomicBool::new(false);

thread_local! {
    static BASIC_BUF: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}

pub(super) fn os_err(what: &str) -> String {
    format!("{what} failed: {}", std::io::Error::last_os_error())
}

pub(super) struct Handle(pub(super) HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

/// A process opened for queries.
pub struct Opened(pub(super) Handle);

impl Opened {
    /// Creation time (FILETIME ticks); 0 when it cannot be read.
    pub fn created(&self) -> u64 {
        created(&self.0)
    }

    pub fn image(&self) -> Option<String> {
        image_path(&self.0)
    }

    pub fn cmdline(&self) -> Option<String> {
        command_line(&self.0)
    }
}

/// Opens `pid` with the given access; None when it is gone or off limits.
pub(super) fn open_with(pid: u32, access: u32) -> Option<Handle> {
    let h = unsafe { OpenProcess(access, 0, pid) };
    (!h.is_null()).then_some(Handle(h))
}

/// The process that hosts the console `pid` is attached to: the same for every program in one pane.
/// None without a console, or when it cannot be asked.
pub fn console_host(pid: u32) -> Option<u32> {
    let h = open_with(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    let query = nt_query_info_process()?;
    let mut host = 0usize;
    // ProcessConsoleHostProcess. SAFETY: the buffer is the size passed; the handle is open.
    let status = unsafe { query(h.0, 49, (&mut host as *mut usize).cast(), size_of::<usize>() as u32, std::ptr::null_mut()) };
    // The low two bits are flags.
    let host = host as u32 & !3;
    (status == 0 && host != 0).then_some(host)
}

/// The folder process `pid` is in now, read from its process environment block (the current
/// directory the process keeps in its own parameters). Termurion's own shells and what they run are
/// the same user's at the same level, so the read is allowed; a process that is gone, off limits or a
/// 32-bit one (WoW64: its 64-bit block is not what it keeps its folder in) gives None. Read once per new session, never polled.
pub fn cwd_of(pid: u32) -> Option<std::path::PathBuf> {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    // PROCESS_QUERY_INFORMATION | PROCESS_VM_READ.
    let h = open_with(pid, 0x0400 | 0x0010)?;
    let query = nt_query_info_process()?;
    // A 32-bit process keeps its folder in a block of its own layout: no answer, never a stale one.
    let (mut machine, mut native) = (0u16, 0u16);
    // SAFETY: both outputs are valid for the call; the handle is open.
    if unsafe { windows_sys::Win32::System::Threading::IsWow64Process2(h.0, &mut machine, &mut native) } == 0 || machine != 0 {
        return None;
    }
    // PROCESS_BASIC_INFORMATION: exit status, the PEB's address, then four more machine words.
    let mut info = [0usize; 6];
    // SAFETY: the buffer is the size passed; the handle is open for the call.
    let status = unsafe { query(h.0, 0, info.as_mut_ptr().cast(), std::mem::size_of_val(&info) as u32, std::ptr::null_mut()) };
    if status != 0 || info[1] == 0 || !cfg!(target_pointer_width = "64") {
        return None;
    }
    let read = |from: usize, into: *mut core::ffi::c_void, len: usize| -> bool {
        let mut got = 0usize;
        // SAFETY: `into` points at `len` writable bytes; the call fails safely on a bad source address.
        unsafe { ReadProcessMemory(h.0, from as *const _, into, len, &mut got) != 0 && got == len }
    };
    // PEB.ProcessParameters is at 0x20, and RTL_USER_PROCESS_PARAMETERS.CurrentDirectory.DosPath
    // (a UNICODE_STRING) at 0x38, on 64-bit Windows.
    let mut params = 0usize;
    if !read(info[1] + 0x20, (&mut params as *mut usize).cast(), 8) || params == 0 {
        return None;
    }
    let mut dos = UnicodeString { length: 0, maximum_length: 0, buffer: std::ptr::null() };
    if !read(params + 0x38, (&mut dos as *mut UnicodeString).cast(), std::mem::size_of::<UnicodeString>()) || dos.buffer.is_null() {
        return None;
    }
    // The length is the child's to say: an odd or oversized one is refused, and exactly that many
    // units are read into a buffer of exactly that many.
    let units = super::super::proc_table::dos_path_units(dos.length)?;
    let mut text = vec![0u16; units];
    if !read(dos.buffer as usize, text.as_mut_ptr().cast(), units * 2) {
        return None;
    }
    Some(super::super::proc_table::dos_path_from_units(&text))
}

pub fn open(pid: u32) -> Option<Opened> {
    open_with(pid, PROCESS_QUERY_LIMITED_INFORMATION).map(Opened)
}

/// Every process's pid, parent, image name, and sequence number. Uses the lightweight
/// `SystemBasicProcessInformation` (class 252) query when available, falling back to Toolhelp.
pub fn rows() -> Result<Vec<Row>, String> {
    if !BASIC_UNSUPPORTED.load(Ordering::Relaxed)
        && let Some(rows) = rows_basic()
    {
        return Ok(rows);
    }
    rows_toolhelp()
}

/// Same as `rows()` on Windows: class 252 returns the whole table in one ~40 us call.
pub fn rows_under(_roots: &[u32]) -> Result<Vec<Row>, String> {
    rows()
}

/// Parses a `SystemBasicProcessInformation` (class 252) buffer filled by `NtQuerySystemInformation`.
fn rows_basic() -> Option<Vec<Row>> {
    let query = nt_query_system_info()?;
    BASIC_BUF.with(|cell| {
        let mut buf = cell.borrow_mut();
        if buf.len() < 8192 {
            buf.resize(8192, 0);
        }
        let mut used = 0usize;
        for _ in 0..6 {
            let mut need = 0u32;
            let bytes = (buf.len() * 8) as u32;
            // SAFETY: `buf` is 8-byte aligned and holds `bytes` writable bytes.
            let status = unsafe { query(SYSTEM_BASIC_PROCESS_INFORMATION, buf.as_mut_ptr().cast(), bytes, &mut need) };
            if status == 0 {
                used = (need as usize).min(buf.len() * 8);
                break;
            }
            if status == STATUS_INFO_LENGTH_MISMATCH {
                let want_bytes = (need as usize).max(buf.len() * 16) + 4096;
                buf.resize(want_bytes.div_ceil(8), 0);
                continue;
            }
            if status == STATUS_INVALID_INFO_CLASS || status == STATUS_NOT_IMPLEMENTED {
                BASIC_UNSUPPORTED.store(true, Ordering::Relaxed);
            }
            return None;
        }
        if used < std::mem::size_of::<SystemBasicProcessInfo>() {
            return None;
        }
        let base = buf.as_ptr() as *const u8;
        let base_addr = base as usize;
        let end_addr = base_addr.checked_add(used)?;
        let stride = std::mem::size_of::<SystemBasicProcessInfo>();
        let align = std::mem::align_of::<SystemBasicProcessInfo>();
        let mut out = Vec::with_capacity(512);
        let mut off = 0usize;
        while off + stride <= used && off.is_multiple_of(align) {
            // SAFETY: `off` is aligned and `off + stride <= used <= buf.len() * 8`.
            let info = unsafe { (base.add(off) as *const SystemBasicProcessInfo).read() };
            let name = if info.image_name.length > 0 && !info.image_name.buffer.is_null() {
                let ptr_addr = info.image_name.buffer as usize;
                let byte_len = info.image_name.length as usize;
                if byte_len.is_multiple_of(2)
                    && ptr_addr.is_multiple_of(2)
                    && ptr_addr >= base_addr
                    && ptr_addr.checked_add(byte_len).is_some_and(|e| e <= end_addr)
                {
                    // SAFETY: verified aligned and fully inside `buf[..used]`.
                    let slice = unsafe { std::slice::from_raw_parts(info.image_name.buffer, byte_len / 2) };
                    String::from_utf16_lossy(slice)
                } else {
                    String::new()
                }
            } else {
                String::new()
            };
            out.push(Row {
                pid: info.unique_process_id as u32,
                ppid: info.inherited_from_unique_process_id as u32,
                name,
                background: false,
                created: None,
                identity: Some(info.sequence_number),
            });
            if info.next_entry_offset == 0 {
                break;
            }
            let Some(next) = off.checked_add(info.next_entry_offset as usize) else { break };
            if next <= off {
                break;
            }
            off = next;
        }
        Some(out)
    })
}

/// Every process's pid, parent, and image name via Toolhelp (fallback when class 252 is absent).
fn rows_toolhelp() -> Result<Vec<Row>, String> {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return Err(os_err("CreateToolhelp32Snapshot"));
        }
        let snap = Handle(snap);
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut out = Vec::new();
        let mut ok = Process32FirstW(snap.0, &mut e);
        while ok != 0 {
            let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            out.push(Row {
                pid: e.th32ProcessID,
                ppid: e.th32ParentProcessID,
                name: String::from_utf16_lossy(&e.szExeFile[..len]),
                background: false,
                created: None,
                identity: None,
            });
            ok = Process32NextW(snap.0, &mut e);
        }
        Ok(out)
    }
}

pub(super) fn created(h: &Handle) -> u64 {
    let z = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut c, mut x, mut k, mut u) = (z, z, z, z);
    if unsafe { GetProcessTimes(h.0, &mut c, &mut x, &mut k, &mut u) } == 0 {
        return 0;
    }
    ((c.dwHighDateTime as u64) << 32) | c.dwLowDateTime as u64
}

pub(super) fn image_path(h: &Handle) -> Option<String> {
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    (unsafe { QueryFullProcessImageNameW(h.0, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) } != 0).then(|| String::from_utf16_lossy(&buf[..len as usize]))
}

/// A process's command line (NtQueryInformationProcess, ProcessCommandLineInformation).
fn command_line(h: &Handle) -> Option<String> {
    let query = nt_query_info_process()?;
    let mut size = 1024u32;
    for _ in 0..4 {
        // A UNICODE_STRING (length, max length, pointer) followed by the text it points to.
        let mut buf = vec![0u64; size as usize / 8 + 1];
        let mut need = 0u32;
        let status = unsafe { query(h.0, 60, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, &mut need) };
        if status == 0 {
            let len = (buf[0] & 0xFFFF) as usize / 2;
            let ptr = buf[1] as *const u16;
            if ptr.is_null() {
                return None;
            }
            // SAFETY: the pointer is into `buf`, which the call filled.
            let text = unsafe { std::slice::from_raw_parts(ptr, len) };
            return Some(String::from_utf16_lossy(text));
        }
        // STATUS_INFO_LENGTH_MISMATCH and friends: grow and retry.
        size = need.max(size * 2);
    }
    None
}

/// Waits until any of `pids` exits or `gap` passes. Handles are opened fresh and closed on
/// return, so no pid is held past its process's end; a pid that cannot be opened (gone, or
/// not ours) is skipped, and with no handle this is a plain sleep.
pub fn wait_any(pids: &[u32], gap: Duration) {
    let handles: Vec<HANDLE> = pids.iter().take(crate::jobwatch::MAX_WAIT).filter_map(|&pid| {
        let h = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
        (!h.is_null()).then_some(h)
    }).collect();
    if handles.is_empty() {
        std::thread::sleep(gap);
        return;
    }
    let ms = gap.as_millis().min(u128::from(u32::MAX - 1)) as u32;
    unsafe {
        WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, ms);
        for h in handles {
            CloseHandle(h);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobwatch::console_targets;
    use std::collections::HashMap;
    use std::sync::Arc;

    #[test]
    fn watcher_wakes_on_job_exit() {
        use std::time::Instant;
        let mut child = std::process::Command::new("powershell.exe").args(["-NoProfile", "-Command", "Start-Sleep -Milliseconds 300"]).spawn().expect("spawn");
        let t = Instant::now();
        // A 60 s gap: PowerShell can take seconds to start under the full suite, and a wake on the
        // gap would take the whole minute.
        wait_any(&[child.id()], Duration::from_secs(60));
        assert!(t.elapsed() < Duration::from_secs(40), "woke on exit, not on the gap: {:?}", t.elapsed());
        let _ = child.wait();
        let t = Instant::now();
        wait_any(&[4_000_000_000], Duration::from_millis(100));
        let e = t.elapsed();
        assert!(e >= Duration::from_millis(90) && e < Duration::from_secs(1), "a gone pid waits the gap: {e:?}");
        let t = Instant::now();
        wait_any(&[], Duration::from_millis(50));
        let e = t.elapsed();
        assert!(e >= Duration::from_millis(40) && e < Duration::from_secs(1), "{e:?}");
    }

    #[test]
    fn an_unreadable_console_is_not_a_prompt() {
        // No such process: the mode is unknown, which the watcher reads as no prompt.
        let got = crate::platform::pty::console_mode(0xFFFF_FFF0);
        assert!(got.is_err(), "{got:?}");
        assert!(!got.is_ok_and(crate::pwm_prompt::at_prompt));
        let w = crate::jobwatch::JobWatch::start(std::sync::Arc::new(|| {}));
        assert!(!w.password_input(0xFFFF_FFF0), "an unwatched shell is not at a prompt");
    }

    /// A paused local console (Undo Close, or output held for an inline file question) is
    /// never read: it is left out of each look, and one paused after the look is refused under
    /// `CONSOLE` by `console_mode_unless`.
    #[test]
    fn a_paused_console_is_not_read() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (running, paused) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(true)));
        let budget = crate::pty_budget::Budget::new;
        let consoles: HashMap<u32, crate::jobwatch::Console> = [(1, (running.clone(), budget())), (2, (paused, budget()))].into_iter().collect();
        let ids = |c: &HashMap<u32, crate::jobwatch::Console>| console_targets(c).into_iter().map(|t| t.0).collect::<Vec<_>>();
        assert_eq!(ids(&consoles), vec![1]);
        let targets = console_targets(&consoles);
        running.store(true, Ordering::Release);
        assert_eq!(crate::platform::pty::console_mode_unless(targets[0].0, &targets[0].1), Err("the console is paused".to_string()));
    }

    #[test]
    fn real_programs_are_told_gui_from_console() {
        assert!(crate::jobwatch::is_gui_exe(r"C:\Windows\notepad.exe"));
        assert!(!crate::jobwatch::is_gui_exe(r"C:\Windows\System32\cmd.exe"));
    }

    #[test]
    fn basic_process_table_matches_toolhelp() {
        let mut child = std::process::Command::new("cmd.exe").args(["/d", "/c", "ping -n 4 127.0.0.1 >NUL"]).spawn().unwrap();
        let me = std::process::id();
        let cid = child.id();
        let fast = rows().unwrap();
        let slow = rows_toolhelp().unwrap();
        let _ = child.kill();
        let _ = child.wait();
        for pid in [me, cid] {
            let a = fast.iter().find(|r| r.pid == pid).expect("in rows");
            let b = slow.iter().find(|r| r.pid == pid).expect("in toolhelp");
            assert_eq!(a.ppid, b.ppid, "ppid for {pid}");
            assert!(a.name.eq_ignore_ascii_case(&b.name), "name mismatch: {:?} vs {:?}", a.name, b.name);
        }
    }
}
