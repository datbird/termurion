//! Windows notifications (a tray icon's balloon, which Windows shows as a toast). A hidden
//! top-level window owns the tray icon (a message-only window never hears the taskbar's
//! `TaskbarCreated` broadcast), so a click on the notification can reveal the session it came
//! from.

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use super::super::notify::{still_shown, Click};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS, CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, DrawTextW, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, Ellipse, FF_DONTCARE, FW_BOLD, GetStockObject, NULL_PEN, OUT_DEFAULT_PRECIS, SelectObject, SetBkMode,
    SetTextColor, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIIF_NOSOUND, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW};
use windows_sys::Win32::UI::WindowsAndMessaging::{CreateIcon, CreateWindowExW, DefWindowProcW, DestroyIcon, HICON, IDI_APPLICATION, LoadIconW, RegisterClassW, RegisterWindowMessageW, WM_APP, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP};

const ICON_ID: u32 = 0x7A4D;
/// The tray icon's callback message.
const CALLBACK: u32 = WM_APP + 0x4D;
/// Shell_NotifyIcon's balloon click (NIN_BALLOONUSERCLICK).
const BALLOON_CLICK: u32 = 0x0405;
/// Every notification shown, so a click can tell whether the one it means is still the last.
static SHOWN: AtomicU64 = AtomicU64::new(0);
static ADDED: AtomicBool = AtomicBool::new(false);
/// An add failed or timed out: the icon may exist anyway, so the next try modifies first.
static ADD_UNSURE: AtomicBool = AtomicBool::new(false);
static WINDOW: AtomicIsize = AtomicIsize::new(0);
static ON_CLICK: OnceLock<Box<dyn Fn(Click) + Send + Sync>> = OnceLock::new();
static ON_TRAY: OnceLock<Box<dyn Fn(bool) + Send + Sync>> = OnceLock::new();
/// Told when Explorer restarted (TaskbarCreated): the app owns the tray, so it re-adds the icon.
static ON_TASKBAR: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();
/// Termurion's icon, made once (an HICON handle).
static ICON: AtomicIsize = AtomicIsize::new(0);
/// Dynamic badged HICON currently installed (0 when using the base ICON).
static DYNAMIC_ICON: AtomicIsize = AtomicIsize::new(0);
static DISPLAY: Mutex<crate::menu_bar_item::Display> = Mutex::new(crate::menu_bar_item::Display { text: String::new(), badge: None, error: false });
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONUP: u32 = 0x0205;

/// A tray click from the callback's low word: Some(true) for a right click, Some(false) for a
/// left click.
fn click_of(low: u32) -> Option<bool> {
    match low {
        WM_LBUTTONUP => Some(false),
        WM_RBUTTONUP => Some(true),
        _ => None,
    }
}

fn copy(dst: &mut [u16], s: &str) {
    let mut wide: Vec<u16> = s.encode_utf16().take(dst.len() - 1).collect();
    if wide.last().is_some_and(|u| (0xD800..=0xDBFF).contains(u)) {
        wide.pop();
    }
    dst[..wide.len()].copy_from_slice(&wide);
    dst[wide.len()] = 0;
}

/// What a click on a notification does (called on the window's thread). The balloon holds one
/// notification, so the click is always the newest show's.
pub fn on_click(f: Box<dyn Fn(Click) + Send + Sync>) {
    let _ = ON_CLICK.set(f);
}

pub const MENU_AT_ICON: bool = false;

/// What a left or right click on the resident icon does (true for a right click).
pub fn on_tray(f: Box<dyn Fn(bool) + Send + Sync>) {
    let _ = ON_TRAY.set(f);
}

/// What Explorer restarting does (called on the window's thread): the app adds the icon again.
pub fn on_taskbar_created(f: Box<dyn Fn() + Send + Sync>) {
    let _ = ON_TASKBAR.set(f);
}

/// Tray menu picks come back as menu events here; nothing else to hear.
pub fn on_tray_pick(_f: Box<dyn Fn(String) + Send + Sync>) {}

/// The icon counts as up here: a failed add is retried as before, and nothing quits for it.
pub fn icon_state() -> crate::resident::Icon {
    crate::resident::Icon::Up
}

/// Nothing to hear: the icon's state never changes the resident rule here.
pub fn on_icon_lost(_f: Box<dyn Fn(Option<String>) + Send + Sync>) {}

/// No activation tokens here.
pub fn take_tray_token() -> Option<String> {
    None
}

/// Termurion's icon (the 32 px art from docs/assets/termurion, `presence::icon_rgba`), the generic application icon if
/// Windows refuses to make it.
fn icon() -> HICON {
    let h = ICON.load(Ordering::SeqCst);
    if h != 0 {
        return h as _;
    }
    let (rgba, size) = crate::presence::icon_rgba(32);
    if rgba.is_empty() {
        return unsafe { LoadIconW(std::ptr::null_mut(), IDI_APPLICATION) };
    }
    let bgra: Vec<u8> = rgba.chunks(4).flat_map(|p| [p[2], p[1], p[0], p[3]]).collect();
    let mask = vec![0u8; (size / 8 * size) as usize];
    let made = unsafe { CreateIcon(std::ptr::null_mut(), size as i32, size as i32, 1, 32, mask.as_ptr(), bgra.as_ptr()) };
    if made.is_null() {
        return unsafe { LoadIconW(std::ptr::null_mut(), IDI_APPLICATION) };
    }
    ICON.store(made as isize, Ordering::SeqCst);
    made
}

/// Draws a 32x32 icon with an orange badge and `label` in white bold Segoe UI over Termurion's 32x32 art.
fn draw_badge_icon(label: &str) -> Option<HICON> {
    let (rgba, size) = crate::presence::icon_rgba(32);
    if rgba.is_empty() || size == 0 {
        return None;
    }
    let s = size as i32;
    let wide: Vec<u16> = label.encode_utf16().collect();
    // Draw the badge circle + glyph onto a clean 32bpp DIB so GDI alpha does not disturb the base icon.
    let mut badge_px = vec![0u32; (size * size) as usize];
    unsafe {
        let dc = CreateCompatibleDC(std::ptr::null_mut());
        if dc.is_null() {
            return None;
        }
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: s,
            biHeight: -s,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..std::mem::zeroed()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let color = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        if color.is_null() || bits.is_null() {
            DeleteDC(dc);
            return None;
        }
        let old = SelectObject(dc, color);
        let brush = CreateSolidBrush(0x0000_7CF5); // BGR: orange (#F57C00)
        let old_brush = SelectObject(dc, brush);
        let old_pen = SelectObject(dc, GetStockObject(NULL_PEN));
        let left = (s * 5) / 16;
        let top = (s * 5) / 16;
        Ellipse(dc, left, top, s + 1, s + 1);
        let face: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
        let height = if wide.len() <= 1 { (s * 17) / 32 } else { (s * 13) / 32 };
        let font = CreateFontW(-height, 0, 0, 0, FW_BOLD as i32, 0, 0, 0, DEFAULT_CHARSET as u32, OUT_DEFAULT_PRECIS as u32, CLIP_DEFAULT_PRECIS as u32, ANTIALIASED_QUALITY as u32, (DEFAULT_PITCH | FF_DONTCARE) as u32, face.as_ptr());
        let old_font = SelectObject(dc, font);
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, 0x00FF_FFFF);
        let mut rect = windows_sys::Win32::Foundation::RECT { left, top, right: s, bottom: s };
        DrawTextW(dc, wide.as_ptr(), wide.len() as i32, &mut rect, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
        let src = std::slice::from_raw_parts(bits as *const u32, (size * size) as usize);
        for (dst, &px) in badge_px.iter_mut().zip(src.iter()) {
            if px & 0x00FF_FFFF != 0 {
                *dst = px | 0xFF00_0000;
            }
        }
        SelectObject(dc, old_font);
        SelectObject(dc, old_pen);
        SelectObject(dc, old_brush);
        SelectObject(dc, old);
        DeleteObject(font);
        DeleteObject(brush);
        DeleteObject(color);
        DeleteDC(dc);
    }
    let mut bgra = Vec::with_capacity((size * size * 4) as usize);
    for (p, &ov) in rgba.chunks_exact(4).zip(badge_px.iter()) {
        if ov != 0 {
            bgra.extend_from_slice(&[(ov & 0xFF) as u8, ((ov >> 8) & 0xFF) as u8, ((ov >> 16) & 0xFF) as u8, 255]);
        } else {
            bgra.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
    }
    let mask = vec![0u8; (size / 8 * size) as usize];
    let made = unsafe { CreateIcon(std::ptr::null_mut(), s, s, 1, 32, mask.as_ptr(), bgra.as_ptr()) };
    (!made.is_null()).then_some(made)
}

fn active_icon() -> HICON {
    let d = DYNAMIC_ICON.load(Ordering::SeqCst);
    if d != 0 { d as HICON } else { icon() }
}

fn destroy_dynamic_icon(handle: isize) {
    if handle != 0 {
        unsafe { DestroyIcon(handle as HICON) };
    }
}

fn current_display() -> crate::menu_bar_item::Display {
    DISPLAY.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn hicon_for_display(display: &crate::menu_bar_item::Display) -> isize {
    if display.error {
        return 0;
    }
    display.badge.as_deref().and_then(draw_badge_icon).map_or(0, |h| h as isize)
}

/// Updates the notification area icon's tooltip and optional badge icon via `NIM_MODIFY`,
/// freeing any prior dynamic `HICON` with `DestroyIcon`.
pub fn set_display(display: &crate::menu_bar_item::Display) {
    *DISPLAY.lock().unwrap_or_else(|e| e.into_inner()) = display.clone();
    let w = WINDOW.load(Ordering::SeqCst);
    if w == 0 || !ADDED.load(Ordering::SeqCst) {
        return;
    }
    let new_dyn = hicon_for_display(display);
    let mut nid = base(w as HWND);
    nid.uFlags = NIF_ICON | NIF_TIP;
    nid.hIcon = if new_dyn != 0 { new_dyn as HICON } else { icon() };
    copy(&mut nid.szTip, &crate::menu_bar_item::tooltip(display));
    if unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) } != 0 {
        let old = DYNAMIC_ICON.swap(new_dyn, Ordering::SeqCst);
        if old != new_dyn {
            destroy_dynamic_icon(old);
        }
    } else {
        destroy_dynamic_icon(new_dyn);
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == CALLBACK {
        let low = lparam as u32 & 0xFFFF;
        if low == BALLOON_CLICK {
            if let Some(f) = ON_CLICK.get() {
                f(Click { shown: shown_count(), activation: None });
            }
        } else if let (Some(right), Some(f)) = (click_of(low), ON_TRAY.get()) {
            f(right);
        }
        return 0;
    }
    let created = TASKBAR_CREATED.load(Ordering::SeqCst);
    if created != 0 && msg == created {
        // Explorer restarted and dropped every icon: the app (the one owner of the tray) adds the
        // resident one again, with its retries.
        ADDED.store(false, Ordering::SeqCst);
        if let Some(f) = ON_TASKBAR.get() {
            f();
        }
        return 0;
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// The hidden notification window's handle, once it exists (it owns the tray menu when no terminal
/// window does).
pub fn window_handle() -> Option<isize> {
    Some(WINDOW.load(Ordering::SeqCst)).filter(|h| *h != 0)
}

/// The hidden notification window, made on first use (on the window thread, whose message loop
/// serves it).
fn window() -> Result<HWND, String> {
    let w = WINDOW.load(Ordering::SeqCst);
    if w != 0 {
        return Ok(w as HWND);
    }
    let class: Vec<u16> = "TermurionNotifications\0".encode_utf16().collect();
    unsafe {
        let module = GetModuleHandleW(std::ptr::null());
        let wc = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: module, lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
        RegisterClassW(&wc);
        // A hidden top-level window (never shown, a tool window so no taskbar button): only a
        // top-level window receives the TaskbarCreated broadcast.
        let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW, class.as_ptr(), class.as_ptr(), WS_POPUP, 0, 0, 0, 0, std::ptr::null_mut(), std::ptr::null_mut(), module, std::ptr::null());
        if hwnd.is_null() {
            return Err(format!("Windows did not make the notification window ({})", std::io::Error::last_os_error()));
        }
        WINDOW.store(hwnd as isize, Ordering::SeqCst);
        let name: Vec<u16> = "TaskbarCreated\0".encode_utf16().collect();
        TASKBAR_CREATED.store(RegisterWindowMessageW(name.as_ptr()), Ordering::SeqCst);
        Ok(hwnd)
    }
}

fn base(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = ICON_ID;
    nid
}

fn add_resident(hwnd: HWND) -> Result<(), String> {
    let display = current_display();
    let new_dyn = hicon_for_display(&display);
    let mut nid = base(hwnd);
    nid.uFlags = NIF_ICON | NIF_TIP | NIF_MESSAGE;
    nid.uCallbackMessage = CALLBACK;
    nid.hIcon = if new_dyn != 0 { new_dyn as HICON } else { icon() };
    copy(&mut nid.szTip, &crate::menu_bar_item::tooltip(&display));
    // Shell_NotifyIconW does not set the last error: the log names each operation, the window and
    // the BOOL it returned. A failed add may still have added the icon (it can time out), so the
    // next try modifies first.
    let mut tried = Vec::new();
    for op in crate::presence::tray_add_order(ADDED.load(Ordering::SeqCst), ADD_UNSURE.load(Ordering::SeqCst)) {
        let (code, name) = match op {
            crate::presence::TrayOp::Add => (NIM_ADD, "NIM_ADD"),
            crate::presence::TrayOp::Modify => (NIM_MODIFY, "NIM_MODIFY"),
        };
        let ok = unsafe { Shell_NotifyIconW(code, &nid) };
        if ok != 0 {
            let old = DYNAMIC_ICON.swap(new_dyn, Ordering::SeqCst);
            if old != new_dyn {
                destroy_dynamic_icon(old);
            }
            ADDED.store(true, Ordering::SeqCst);
            ADD_UNSURE.store(false, Ordering::SeqCst);
            return Ok(());
        }
        tried.push(format!("{name} returned {ok}"));
    }
    destroy_dynamic_icon(new_dyn);
    ADDED.store(false, Ordering::SeqCst);
    ADD_UNSURE.store(true, Ordering::SeqCst);
    Err(format!("Windows did not add the notification area icon (hwnd {:#x}: {})", hwnd as usize, tried.join(", ")))
}

/// Adds or removes the resident notification area icon (the way back for a Termurion that left
/// the taskbar). Removing always deletes the icon; a later balloon adds it again.
pub fn set_resident(on: bool) -> Result<(), String> {
    if on {
        return add_resident(window()?);
    }
    remove(0);
    Ok(())
}

/// How many notifications were shown (every `show_with` that Windows accepted, whoever called it).
pub fn shown_count() -> u64 {
    SHOWN.load(Ordering::SeqCst)
}

/// Shows a notification with `title` and `body`; `silent` plays no sound.
pub fn show_with(title: &str, body: &str, silent: bool) -> Result<(), String> {
    let hwnd = window()?;
    let display = current_display();
    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = ICON_ID;
    nid.uFlags = NIF_INFO | NIF_ICON | NIF_TIP | NIF_MESSAGE;
    nid.uCallbackMessage = CALLBACK;
    nid.hIcon = active_icon();
    nid.dwInfoFlags = NIIF_INFO | if silent { NIIF_NOSOUND } else { 0 };
    copy(&mut nid.szTip, &crate::menu_bar_item::tooltip(&display));
    copy(&mut nid.szInfoTitle, title);
    copy(&mut nid.szInfo, body);
    let op = if ADDED.swap(true, Ordering::SeqCst) { NIM_MODIFY } else { NIM_ADD };
    if unsafe { Shell_NotifyIconW(op, &nid) } == 0 {
        ADDED.store(false, Ordering::SeqCst);
        ADD_UNSURE.store(true, Ordering::SeqCst);
        return Err("Windows did not show the notification".into());
    }
    ADD_UNSURE.store(false, Ordering::SeqCst);
    SHOWN.fetch_add(1, Ordering::SeqCst);
    Ok(())
}

/// The balloon holds one notification: only the newest can still be up.
pub fn clear_shown(at: u64) {
    clear_if_shown(at);
}

pub fn clear_on_exit(ats: &[u64]) {
    ats.iter().for_each(|&at| clear_shown(at));
}

/// Dismisses the balloon (an empty `szInfo` removes it), but only while it is still the one shown
/// when `shown_count()` was `at`: a web notification can only ever close ITSELF, never a Termurion
/// alert (or another site's) shown after it. True when it was cleared. Nothing when no icon was
/// added.
pub fn clear_if_shown(at: u64) -> bool {
    if !still_shown(at, shown_count()) {
        return false;
    }
    let w = WINDOW.load(Ordering::SeqCst);
    if w != 0 && ADDED.load(Ordering::SeqCst) {
        let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = w as HWND;
        nid.uID = ICON_ID;
        nid.uFlags = NIF_INFO;
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) };
    }
    true
}

/// Shows a notification (the mark alert's older entry point; `_owner` is not needed).
pub fn show(_owner: isize, title: &str, body: &str) -> Result<(), String> {
    show_with(title, body, false)
}

/// Removes the tray icon, if one was added, and frees any dynamic badge icon.
pub fn remove(_owner: isize) {
    let w = WINDOW.load(Ordering::SeqCst);
    if w != 0 && ADDED.swap(false, Ordering::SeqCst) {
        let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = w as HWND;
        nid.uID = ICON_ID;
        unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
    }
    destroy_dynamic_icon(DYNAMIC_ICON.swap(0, Ordering::SeqCst));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The legacy callback's low word: a left button release is a left click, a right button
    /// release a right click, a balloon click is not a tray click.
    #[test]
    fn tray_clicks_decode() {
        assert_eq!(click_of(0x0202), Some(false));
        assert_eq!(click_of(0x0205), Some(true));
        assert_eq!(click_of(BALLOON_CLICK), None);
        assert_eq!(click_of(0x0200), None);
    }

    /// Task 6 review I1: the balloon is cleared only by the one who showed the last notification.
    #[test]
    fn only_the_last_shown_may_be_cleared() {
        assert!(still_shown(5, 5));
        assert!(!still_shown(5, 6), "something was shown since: not ours to clear");
        assert!(!still_shown(6, 5));
        let me = include_str!("notify.rs");
        let prod = me.split("#[cfg(test)]").next().unwrap();
        assert!(!prod.contains(concat!("pub fn clear_", "info(")), "no unguarded clear");
        let clear = &prod[prod.find("pub fn clear_if_shown(").unwrap()..];
        assert!(clear[..200].contains("if !still_shown(at, shown_count())"), "the guard comes first");
    }
}
