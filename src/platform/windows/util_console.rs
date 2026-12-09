//! Windows console backend for `termurion-utils`: `CONIN$` / `CONOUT$`, VT output,
//! `SetConsoleCtrlHandler` and `ReadConsoleInputW`.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    BOOL, CloseHandle, FALSE, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, TRUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TYPE_CHAR, FILE_TYPE_DISK, FILE_TYPE_PIPE, GetFileType, OPEN_EXISTING, WriteFile,
};
use windows_sys::Win32::System::Console::{
    ATTACH_PARENT_PROCESS, AttachConsole, ENABLE_VIRTUAL_TERMINAL_PROCESSING, FOCUS_EVENT, FlushConsoleInputBuffer, GetConsoleMode,
    GetStdHandle, INPUT_RECORD, KEY_EVENT, ReadConsoleInputW, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE, SetConsoleCtrlHandler, SetConsoleMode,
};
use windows_sys::Win32::System::Threading::{INFINITE, WaitForSingleObject};

use crate::util_cli::{self, FOCUS_IN, KeyText, Mode, Tty};

static SAVED: Mutex<Vec<(usize, u32)>> = Mutex::new(Vec::new());
static PENDING_ST: Mutex<Option<&'static str>> = Mutex::new(None);
static CHILD_OWNS_CTRL_C: AtomicBool = AtomicBool::new(false);

fn write_handle(h: HANDLE, bytes: &[u8]) {
    let mut rest = bytes;
    while !rest.is_empty() {
        let mut n = 0u32;
        let len = rest.len().min(1 << 20) as u32;
        if unsafe { WriteFile(h, rest.as_ptr(), len, &mut n, std::ptr::null_mut()) } == 0 || n == 0 {
            return;
        }
        rest = &rest[n as usize..];
    }
}

fn remember(h: HANDLE, mode: u32) {
    let mut saved = SAVED.lock().unwrap_or_else(|e| e.into_inner());
    if !saved.iter().any(|(k, _)| *k == h as usize) {
        saved.push((h as usize, mode));
    }
}

fn restore_one(h: HANDLE) {
    let mut saved = SAVED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(i) = saved.iter().position(|(k, _)| *k == h as usize) {
        let (_, mode) = saved.remove(i);
        unsafe { SetConsoleMode(h, mode) };
    }
}

/// Puts back every saved mode, newest first.
pub fn restore_all() {
    let mut saved = SAVED.lock().unwrap_or_else(|e| e.into_inner());
    for (h, mode) in saved.drain(..).rev() {
        unsafe { SetConsoleMode(h as HANDLE, mode) };
    }
}

fn is_console_handle(h: HANDLE) -> bool {
    let mut mode = 0u32;
    !h.is_null() && h != INVALID_HANDLE_VALUE && unsafe { GetConsoleMode(h, &mut mode) } != 0
}

#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn vt_output(handle: HANDLE) -> Option<u32> {
    let mut mode = 0u32;
    if handle.is_null() || handle == INVALID_HANDLE_VALUE || unsafe { GetConsoleMode(handle, &mut mode) } == 0 {
        return None;
    }
    remember(handle, mode);
    unsafe { SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) };
    Some(mode)
}

/// Whether somebody can read what is written to this standard handle. A character device only
/// counts when it is a console: NUL is one too, and nobody reads it.
fn handle_has_reader(h: HANDLE) -> bool {
    if h.is_null() || h == INVALID_HANDLE_VALUE {
        return false;
    }
    match unsafe { GetFileType(h) } {
        FILE_TYPE_CHAR => is_console_handle(h),
        FILE_TYPE_PIPE | FILE_TYPE_DISK => true,
        _ => false,
    }
}

/// Writes a print-and-exit flag's text to whoever started Termurion, never to a window. The GUI
/// build has no console of its own: an inherited handle (a pipe, a file, or the console of a
/// console-subsystem build) takes it, else the starting program's console is attached. False when
/// no caller can read it (a start from Explorer or a shortcut).
pub fn write_to_caller(text: &str, err: bool) -> bool {
    let h = unsafe { GetStdHandle(if err { STD_ERROR_HANDLE } else { STD_OUTPUT_HANDLE }) };
    if handle_has_reader(h) {
        write_handle(h, text.as_bytes());
        return true;
    }
    if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) } == FALSE {
        return false;
    }
    let out = open_console("CONOUT$");
    if out.is_null() {
        return false;
    }
    // The caller's prompt was already printed (a console does not wait for a GUI program): start on a new line.
    write_handle(out, format!("\r\n{}", text.replace("\r\n", "\n").replace('\n', "\r\n")).as_bytes());
    unsafe { CloseHandle(out) };
    true
}

pub fn vt_stdout_if_tty(stdout_tty: bool) {
    if stdout_tty {
        vt_output(unsafe { GetStdHandle(STD_OUTPUT_HANDLE) });
    }
}

pub fn set_pending_st(s: Option<&'static str>) {
    *PENDING_ST.lock().unwrap_or_else(|e| e.into_inner()) = s;
}

pub fn set_child_owns_ctrl_c(owned: bool) {
    CHILD_OWNS_CTRL_C.store(owned, Ordering::SeqCst);
}

unsafe extern "system" fn ctrl_restore(_event: u32) -> BOOL {
    if CHILD_OWNS_CTRL_C.load(Ordering::SeqCst) {
        return TRUE;
    }
    if let Some(st) = *PENDING_ST.lock().unwrap_or_else(|e| e.into_inner()) {
        write_handle(unsafe { GetStdHandle(STD_OUTPUT_HANDLE) }, st.as_bytes());
    }
    restore_all();
    FALSE
}

pub fn install_restore() {
    unsafe { SetConsoleCtrlHandler(Some(ctrl_restore), TRUE) };
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_all();
        previous(info);
    }));
}

pub fn pathext_default() -> &'static str {
    ".COM;.EXE;.BAT;.CMD"
}

pub fn is_executable(p: &Path) -> bool {
    crate::localfs::is_local_file(p)
}

#[cfg(test)]
pub fn test_symlink_dir(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::windows::fs::symlink_dir(target, link)
}

fn open_console(name: &str) -> HANDLE {
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let h = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE { std::ptr::null_mut() } else { h }
}

/// Windows console handle pair (`CONIN$` and `CONOUT$`).
pub struct Console {
    conin: HANDLE,
    conout: HANDLE,
    saved: Option<u32>,
    queue: VecDeque<u8>,
    keys: KeyText,
    awaiting: bool,
}

impl Console {
    pub fn open() -> Console {
        Console {
            conin: open_console("CONIN$"),
            conout: open_console("CONOUT$"),
            saved: None,
            queue: VecDeque::new(),
            keys: KeyText::default(),
            awaiting: false,
        }
    }

    fn take_records(&mut self, records: &[INPUT_RECORD]) {
        let mut bytes = Vec::new();
        for r in records {
            let kind = u32::from(r.EventType);
            if kind == KEY_EVENT {
                let k = unsafe { r.Event.KeyEvent };
                let unit = unsafe { k.uChar.UnicodeChar };
                if k.bKeyDown != 0 && unit != 0 {
                    for _ in 0..k.wRepeatCount.max(1) {
                        self.keys.push(unit, &mut bytes);
                    }
                }
            } else if kind == FOCUS_EVENT && unsafe { r.Event.FocusEvent.bSetFocus } != 0 && self.awaiting {
                bytes.extend_from_slice(FOCUS_IN);
            }
        }
        self.queue.extend(bytes);
    }

    fn ran_out(&mut self) -> Option<u8> {
        let mut bytes = Vec::new();
        self.keys.flush(&mut bytes);
        self.queue.extend(bytes);
        self.queue.pop_front()
    }
}

impl Tty for Console {
    fn write(&mut self, bytes: &[u8]) {
        if self.conout.is_null() {
            return;
        }
        let known = SAVED.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|(k, _)| *k == self.conout as usize);
        if !known {
            vt_output(self.conout);
        }
        write_handle(self.conout, bytes);
    }

    fn read(&mut self, wait: Option<Duration>) -> Option<u8> {
        if self.conin.is_null() {
            return None;
        }
        let end = wait.map(|w| Instant::now() + w);
        loop {
            if let Some(b) = self.queue.pop_front() {
                return Some(b);
            }
            let ms = match end {
                None => INFINITE,
                Some(end) => end.saturating_duration_since(Instant::now()).as_millis().min(u128::from(INFINITE - 1)) as u32,
            };
            if unsafe { WaitForSingleObject(self.conin, ms) } != WAIT_OBJECT_0 {
                return self.ran_out();
            }
            let mut records: [INPUT_RECORD; 64] = unsafe { std::mem::zeroed() };
            let mut n = 0u32;
            if unsafe { ReadConsoleInputW(self.conin, records.as_mut_ptr(), records.len() as u32, &mut n) } == 0 {
                return self.ran_out();
            }
            self.take_records(&records[..n as usize]);
            if self.queue.is_empty() && end.is_some_and(|e| Instant::now() >= e) {
                return self.ran_out();
            }
        }
    }

    fn set_mode(&mut self, m: Mode) {
        let before = match self.saved {
            Some(s) => s,
            None => {
                let mut mode = 0u32;
                if self.conin.is_null() || unsafe { GetConsoleMode(self.conin, &mut mode) } == 0 {
                    return;
                }
                remember(self.conin, mode);
                self.saved = Some(mode);
                mode
            }
        };
        unsafe { SetConsoleMode(self.conin, util_cli::input_mode(m, before)) };
        self.awaiting = true;
    }

    fn discard_input(&mut self) {
        if !self.conin.is_null() {
            unsafe { FlushConsoleInputBuffer(self.conin) };
        }
        self.queue.clear();
    }

    fn restore(&mut self) {
        if self.saved.take().is_some() {
            restore_one(self.conin);
        }
        if !self.conout.is_null() {
            restore_one(self.conout);
        }
        self.awaiting = false;
    }

    fn is_console(&self) -> bool {
        is_console_handle(self.conin)
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        self.restore();
        for h in [self.conin, self.conout] {
            if !h.is_null() {
                unsafe { CloseHandle(h) };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::osc1337::Attention;
    use crate::platform::pty::conpty::{self, Source};
    use crate::platform::pty::{self, Read};
    use crate::screen::{Request, Screen};
    use crate::test_tmp::TempDir;
    use crate::util_cli::Io;
    use crate::util_console::with_console_io;
    use crate::util_osc::{b64, seq};

    fn shipped() -> conpty::Api {
        conpty::load(&Source::Shipped(conpty::dev_vendor_dir())).unwrap()
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn nul_is_not_a_reader() {
        let name: Vec<u16> = "NUL\0".encode_utf16().collect();
        let h = unsafe { CreateFileW(name.as_ptr(), GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut()) };
        assert!(h != INVALID_HANDLE_VALUE);
        assert_eq!(unsafe { GetFileType(h) }, FILE_TYPE_CHAR, "NUL is a character device");
        assert!(!handle_has_reader(h));
        unsafe { CloseHandle(h) };
        assert!(!handle_has_reader(std::ptr::null_mut()));
        assert!(!handle_has_reader(INVALID_HANDLE_VALUE));
    }

    fn mode_of(h: HANDLE) -> u32 {
        let mut m = 0u32;
        unsafe { GetConsoleMode(h, &mut m) };
        m
    }

    fn read_for(c: &mut Console, wait: Duration) -> Vec<u8> {
        let end = Instant::now() + wait;
        let mut got = Vec::new();
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return got;
            }
            if let Some(b) = c.read(Some(left)) {
                got.push(b);
            }
        }
    }

    fn say(io: &mut Io, line: &str) {
        let _ = io.out.write_all(format!("{line}\r\n").as_bytes());
        let _ = io.out.flush();
    }

    fn probe_out(io: &mut Io) -> i32 {
        let _ = io.out.write_all(seq(None, "1337;RequestAttention=once").as_bytes());
        let _ = io.out.write_all(seq(None, &format!("1337;Copy=:{}", b64(&[b'q'; 48 * 1024]))).as_bytes());
        let _ = io.out.flush();
        0
    }

    fn probe_in(io: &mut Io) -> i32 {
        let mut c = Console::open();
        let before = mode_of(c.conin);
        say(io, &format!("MODES {before:x}"));
        c.set_mode(Mode::Raw);
        say(io, &format!("MODE {:x}", mode_of(c.conin)));
        say(io, "READY");
        let got = read_for(&mut c, Duration::from_secs(2));
        say(io, &format!("GOT {}", hex(&got)));
        c.restore();
        say(io, &format!("AFTER {:x}", mode_of(c.conin)));
        0
    }

    fn probe_dsr(io: &mut Io) -> i32 {
        let mut c = Console::open();
        c.set_mode(Mode::Raw);
        let _ = io.out.write_all(b"\x1b[5n");
        let _ = io.out.flush();
        let got = read_for(&mut c, Duration::from_secs(1));
        c.restore();
        say(io, &format!("GOT {}", hex(&got)));
        0
    }

    fn probe_modes(io: &mut Io, args: &[String]) -> i32 {
        let c = Console::open();
        let before = mode_of(c.conin);
        let code = util_cli::run(&args[0], &args[1..], io);
        say(io, "");
        say(io, &format!("BEFORE {before:x} AFTER {:x}", mode_of(c.conin)));
        code
    }

    #[test]
    #[ignore]
    fn utility_child() {
        let Ok(hexed) = std::env::var("TERMURION_UTILITY_CHILD") else {
            return;
        };
        let value = String::from_utf8(unhex(&hexed)).unwrap();
        let mut parts = value.split('\u{1f}').map(str::to_string);
        let name = parts.next().unwrap_or_default();
        let args: Vec<String> = parts.collect();
        let code = with_console_io(&mut |io| match name.as_str() {
            "probe:out" => probe_out(io),
            "probe:in" => probe_in(io),
            "probe:dsr" => probe_dsr(io),
            "probe:modes" => probe_modes(io, &args),
            other => util_cli::run(other, &args, io),
        });
        std::process::exit(code);
    }

    fn drive(
        child: &[&str],
        replies: bool,
        answer: &mut dyn FnMut(&Request, &mut Vec<u8>),
        watch: &mut dyn FnMut(&Screen, &mut Vec<u8>),
    ) -> (Option<u32>, Vec<u8>, Screen) {
        let exe = std::env::current_exe().unwrap();
        let cmdline = format!(
            "cmd.exe /c set \"TERMURION_UTILITY_CHILD={}\"&& \"{}\" --exact platform::windows::util_console::tests::utility_child --ignored --nocapture --test-threads=1",
            hex(child.join("\u{1f}").as_bytes()),
            exe.display()
        );
        let (code, all, screen) = drive_command(&cmdline, Duration::from_secs(60), replies, answer, watch);
        assert!(code.is_some(), "the child {child:?} did not finish within 60 s; output {:?}", String::from_utf8_lossy(&all));
        (code, all, screen)
    }

    fn drive_command(
        cmdline: &str,
        limit: Duration,
        replies: bool,
        answer: &mut dyn FnMut(&Request, &mut Vec<u8>),
        watch: &mut dyn FnMut(&Screen, &mut Vec<u8>),
    ) -> (Option<u32>, Vec<u8>, Screen) {
        let pty = pty::spawn(&shipped(), cmdline, 200, 50).unwrap();
        let mut screen = Screen::new(200, 50);
        let mut all = Vec::new();
        let end = Instant::now() + limit;
        let mut exited_at: Option<Instant> = None;
        loop {
            let mut back = Vec::new();
            match pty.try_read() {
                Read::Data(d) => {
                    let mut reply = screen.feed(&d);
                    reply.extend(screen.allow_inline());
                    all.extend_from_slice(&d);
                    if replies {
                        back.extend(reply);
                        back.extend(screen.take_replies());
                    }
                    for r in screen.take_requests() {
                        answer(&r, &mut back);
                    }
                    watch(&screen, &mut back);
                }
                Read::Empty => std::thread::sleep(Duration::from_millis(10)),
                Read::Closed => break,
            }
            if !back.is_empty() {
                let _ = pty.write(&back);
            }
            match exited_at {
                None if pty.exit_code().is_some() => exited_at = Some(Instant::now()),
                Some(t) if t.elapsed() > Duration::from_millis(500) => break,
                _ => {}
            }
            if Instant::now() >= end {
                break;
            }
        }
        (pty.exit_code(), all, screen)
    }

    fn run_in_conpty(child: &[&str], answer: &mut dyn FnMut(&Request, &mut Vec<u8>)) -> (Option<u32>, Vec<u8>, Screen) {
        drive(child, true, answer, &mut |_, _| {})
    }

    fn contains(hay: &[u8], needle: &[u8]) -> bool {
        hay.windows(needle.len()).any(|w| w == needle)
    }

    fn field(screen: &Screen, key: &str) -> Option<String> {
        screen.text().lines().find_map(|l| {
            let words: Vec<&str> = l.split_whitespace().collect();
            words.iter().position(|w| *w == key).map(|i| words.get(i + 1).map_or(String::new(), |w| w.to_string()))
        })
    }

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len() / 2).filter_map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()).collect()
    }

    #[test]
    fn conpty_carries_utility_output() {
        let mut requests = Vec::new();
        let (code, bytes, _) = run_in_conpty(&["probe:out"], &mut |r, _| requests.push(r.clone()));
        assert_eq!(code, Some(0));
        let attention = seq(None, "1337;RequestAttention=once");
        let copy = seq(None, &format!("1337;Copy=:{}", b64(&[b'q'; 48 * 1024])));
        assert!(contains(&bytes, attention.as_bytes()), "the attention request arrives unchanged");
        assert!(contains(&bytes, copy.as_bytes()), "the 64 KB clipboard write arrives contiguous and unchanged");
        let wanted = vec![Request::Attention(Attention::Once), Request::ClipboardWrite("q".repeat(48 * 1024))];
        let seen: Vec<Request> = requests.into_iter().filter(|r| matches!(r, Request::Attention(_) | Request::ClipboardWrite(_))).collect();
        assert_eq!(seen, wanted);
    }

    #[test]
    fn imgcat_through_conpty() {
        let mut seed = 0x2545_F491_u32;
        let img = image::RgbImage::from_fn(200, 200, |_, _| {
            let mut px = [0u8; 3];
            for c in &mut px {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                *c = seed as u8;
            }
            image::Rgb(px)
        });
        let mut png = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let png = png.into_inner();
        assert!(png.len() > 100 * 1024, "{} bytes", png.len());
        let _td = TempDir::new("imgcat-100-conpt");
        let path = _td.file("x.png");
        std::fs::write(&path, &png).unwrap();
        let (code, _, screen) = run_in_conpty(&["imgcat", &path.to_string_lossy()], &mut |_, _| {});
        assert_eq!(code, Some(0));
        assert_eq!(screen.images.by_id.len(), 1);
        let shown = screen.images.by_id.values().next().unwrap();
        assert_eq!((shown.width_px, shown.height_px), (200, 200));
        assert!(!shown.broken);
    }

    #[test]
    fn queries_through_conpty() {
        use crate::prompted::{UPLOAD_OK, upload_archive, upload_lines, variable_reply};
        let restored = |screen: &Screen, what: &str| {
            let before = field(screen, "BEFORE").unwrap_or_else(|| panic!("{what}: no BEFORE in {:?}", screen.text()));
            assert_eq!(field(screen, "AFTER"), Some(before), "{what}: the console modes are put back");
        };
        let (code, _, screen) = run_in_conpty(&["probe:modes", "it2check"], &mut |_, _| {});
        assert_eq!(code, Some(0), "it2check: {:?}", screen.text());
        restored(&screen, "it2check");
        let (code, _, screen) = run_in_conpty(&["probe:modes", "it2check", "9.0"], &mut |_, _| {});
        assert_eq!(code, Some(1));
        restored(&screen, "it2check 9.0");

        let mut asked = Vec::new();
        let (code, _, screen) = run_in_conpty(&["probe:modes", "it2getvar", "profileName"], &mut |r, back| {
            if let Request::ReportVariable(name) = r {
                asked.push(name.clone());
                back.extend(variable_reply(Some("Default")));
            }
        });
        assert_eq!(code, Some(0), "it2getvar: {:?}", screen.text());
        assert_eq!(asked, [b64(b"profileName")]);
        assert!(screen.text().lines().any(|l| l.split_whitespace().any(|w| w == "Default")), "{:?}", screen.text());
        restored(&screen, "it2getvar");

        let _td = TempDir::new("it2ul-conpty");
        let root = _td.to_path_buf();
        let (from, to) = (root.join("from"), root.join("to dir"));
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        let bytes: Vec<u8> = (0..5000u32).map(|i| (i * 7 % 251) as u8).collect();
        std::fs::write(from.join("up.bin"), &bytes).unwrap();
        let archive = upload_archive(&[from.join("up.bin")]).unwrap();
        let mut requests = 0;
        let (code, _, screen) = run_in_conpty(&["probe:modes", "it2ul", &to.to_string_lossy()], &mut |r, back| {
            if let Request::RequestUpload(params) = r {
                requests += 1;
                assert!(params.starts_with("format=tgz;version="), "{params}");
                back.extend_from_slice(UPLOAD_OK);
                back.extend(upload_lines(&archive));
            }
        });
        let got = std::fs::read(to.join("up.bin"));
        assert_eq!(code, Some(0), "it2ul: {:?}", screen.text());
        assert_eq!(requests, 1);
        assert_eq!(got.ok(), Some(bytes), "the file arrives with its bytes");
        restored(&screen, "it2ul");
    }

    #[test]
    #[ignore]
    fn conpty_carries_replies() {
        const REPLY: &[u8] = b"\x1b[ITERM2 3.7.0n\x1b[0n";
        let mut sent = false;
        let (code, bytes, screen) = drive(&["probe:in"], true, &mut |_, _| {}, &mut |s, back| {
            if !sent && field(s, "READY").is_some() {
                sent = true;
                back.extend_from_slice(REPLY);
            }
        });
        assert_eq!(code, Some(0));
        let before = u32::from_str_radix(&field(&screen, "MODES").expect("MODES"), 16).unwrap();
        let mode = u32::from_str_radix(&field(&screen, "MODE").expect("MODE"), 16).unwrap();
        let after = u32::from_str_radix(&field(&screen, "AFTER").expect("AFTER"), 16).unwrap();
        let got = unhex(&field(&screen, "GOT").unwrap_or_default());
        assert_eq!(util_cli::restore_reply_prefix(&got), REPLY);
        assert!(!contains(&bytes, b"\x1b[?1004l"));
        assert_eq!(mode, util_cli::input_mode(Mode::Raw, before));
        assert_eq!(after, before);

        let (code, _, screen) = drive(&["probe:dsr"], false, &mut |_, _| {}, &mut |_, _| {});
        assert_eq!(code, Some(0));
        let got = unhex(&field(&screen, "GOT").unwrap_or_default());
        println!("MEASURED dsr answered by ConPTY: {} (got {:?})", !got.is_empty(), String::from_utf8_lossy(&got));
    }

    #[test]
    #[ignore]
    fn iterm2_it2check_through_conpty() {
        const GIT_BASH: &str = r"C:\Program Files\Git\bin\bash.exe";
        const READ_REPLY: &str =
            r"stty -echo raw min 0 time 10; printf '\033[1337n\033[5n'; x=$(dd bs=1 count=64 2>/dev/null | od -An -tx1 | tr -d ' \n'); stty sane; echo GOT $x";
        let _td = TempDir::new("it2check");
        let script = _td.to_path_buf();
        std::fs::write(&script, std::fs::read("tests/fixtures/iterm2/it2check").unwrap()).unwrap();
        let script_fwd = script.to_string_lossy().replace('\\', "/");
        let mut shells: Vec<(&str, String, String)> = Vec::new();
        if Path::new(GIT_BASH).is_file() {
            shells.push(("git-bash", format!("\"{GIT_BASH}\" --noprofile --norc \"{script_fwd}\""), format!("\"{GIT_BASH}\" --noprofile --norc -c \"{READ_REPLY}\"")));
        }
        let wsl_script = format!("/mnt/{}{}", script_fwd[..1].to_ascii_lowercase(), &script_fwd[2..]);
        if std::process::Command::new("wsl.exe").arg("-l").output().is_ok_and(|o| o.status.success()) {
            shells.push(("wsl", format!("wsl.exe -e bash --noprofile --norc {wsl_script}"), format!("wsl.exe -e bash --noprofile --norc -c \"{READ_REPLY}\"")));
        }
        assert!(!shells.is_empty(), "no bash on this machine");
        for (name, check, read) in &shells {
            let wait = Duration::from_secs(20);
            let (code, _, _) = drive_command(check, wait, true, &mut |_, _| {}, &mut |_, _| {});
            println!("MEASURED {name} it2check exit code: {code:?}");
            let (_, _, screen) = drive_command(read, wait, true, &mut |_, _| {}, &mut |_, _| {});
            let got = unhex(&field(&screen, "GOT").unwrap_or_default());
            println!("MEASURED {name} bytes read: {:?}", String::from_utf8_lossy(&got));
        }
    }
}
