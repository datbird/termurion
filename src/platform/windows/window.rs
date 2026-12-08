//! Win32 handle operations.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::HWND as WinHwnd;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Shell::{ITaskbarList3, TaskbarList};
use windows::Win32::UI::WindowsAndMessaging::HICON as WinIcon;
use windows::core::PCWSTR;
use windows_sys::Win32::Foundation::{HWND, POINT};
use windows_sys::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS, CreateBitmap, CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH,
    DIB_RGB_COLORS, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, FF_DONTCARE, FW_BOLD, GetMonitorInfoW, GetStockObject, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromWindow, NULL_PEN, OUT_DEFAULT_PRECIS, RoundRect, ScreenToClient, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, DestroyIcon, GA_ROOT, GWL_EXSTYLE, GetAncestor, GetCursorPos, GetForegroundWindow, GetWindowLongPtrW, GetWindowLongW, GetWindowPlacement, ICONINFO, IsIconic, IsZoomed, SW_HIDE,
    SW_SHOW, SW_SHOWMAXIMIZED, SW_SHOWMINNOACTIVE, SW_SHOWNA, SW_SHOWNOACTIVATE, SetForegroundWindow, SetWindowLongPtrW, ShowWindow, WINDOWPLACEMENT, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TRANSPARENT, WindowFromPoint,
};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::Window;

use super::super::window::{Flash, Show};
use crate::layout::Rect;

/// Windows' title bar falls back to a font that has the character: the title as it is.
pub fn os_title(title: &str) -> std::borrow::Cow<'_, str> {
    std::borrow::Cow::Borrowed(title)
}

/// Nothing to work out on Windows.
pub fn prepare_os_title(_window: &Window) {}

pub fn hwnd_of(window: &Window) -> Option<isize> {
    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        _ => None,
    }
}

pub fn view_of(window: &Window) -> Option<isize> {
    hwnd_of(window)
}

/// Windows has no activation tokens: the caller raises the window as always.
pub fn activate(_window: &Window, _token: Option<&str>) -> Result<bool, String> {
    Ok(false)
}

/// Nothing is kept on Windows.
pub fn forget_activation() {}

pub fn cursor_pos() -> Option<(i32, i32)> {
    let mut p = POINT { x: 0, y: 0 };
    (unsafe { GetCursorPos(&mut p) } != 0).then_some((p.x, p.y))
}

pub fn root_at(x: i32, y: i32) -> Option<isize> {
    let under = unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) } as isize;
    (under != 0).then_some(under)
}

pub fn screen_to_client(hwnd: isize, x: i32, y: i32) -> Option<(i32, i32)> {
    let mut p = POINT { x, y };
    (unsafe { ScreenToClient(hwnd as HWND, &mut p) } != 0).then_some((p.x, p.y))
}

pub fn set_foreground(hwnd: isize) -> bool {
    unsafe { SetForegroundWindow(hwnd as HWND) != 0 }
}

pub fn is_foreground(hwnd: isize) -> bool {
    unsafe { GetForegroundWindow() == hwnd as HWND }
}

pub fn is_minimized(hwnd: isize) -> bool {
    unsafe { IsIconic(hwnd as HWND) != 0 }
}

pub fn is_maximized(hwnd: isize) -> bool {
    unsafe { IsZoomed(hwnd as HWND) != 0 }
}

pub fn show(hwnd: isize, how: Show) {
    let cmd = match how {
        Show::Hide => SW_HIDE,
        Show::Show => SW_SHOW,
        Show::ShowNoActivate => SW_SHOWNOACTIVATE,
        Show::ShowMaximized => SW_SHOWMAXIMIZED,
        Show::ShowMinimizedNoActivate => SW_SHOWMINNOACTIVE,
        Show::ShowAsIs => SW_SHOWNA,
    };
    unsafe { ShowWindow(hwnd as HWND, cmd) };
}

pub fn tool_style(hwnd: isize) -> bool {
    unsafe { GetWindowLongPtrW(hwnd as HWND, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW != 0 }
}

pub fn set_tool_style(hwnd: isize, want: bool) {
    unsafe {
        let style = GetWindowLongPtrW(hwnd as HWND, GWL_EXSTYLE);
        let style = if want { style | WS_EX_TOOLWINDOW as isize } else { style & !(WS_EX_TOOLWINDOW as isize) };
        SetWindowLongPtrW(hwnd as HWND, GWL_EXSTYLE, style);
    }
}

pub fn set_overlay_style(hwnd: isize) {
    unsafe { SetWindowLongPtrW(hwnd as _, GWL_EXSTYLE, GetWindowLongPtrW(hwnd as _, GWL_EXSTYLE) | (WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW) as isize) };
}

pub fn monitor_rects(hwnd: isize) -> Option<(Rect, Rect)> {
    let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    let m = unsafe { MonitorFromWindow(hwnd as _, MONITOR_DEFAULTTONEAREST) };
    if unsafe { GetMonitorInfoW(m, &mut info) } == 0 {
        return None;
    }
    let r = |r: windows_sys::Win32::Foundation::RECT| Rect { x: r.left as f32, y: r.top as f32, w: (r.right - r.left) as f32, h: (r.bottom - r.top) as f32 };
    Some((r(info.rcWork), r(info.rcMonitor)))
}

pub fn placement(hwnd: isize) -> Option<(u32, u32, [i32; 4], (i32, i32))> {
    let h = hwnd as HWND;
    let mut wp: WINDOWPLACEMENT = unsafe { std::mem::zeroed() };
    wp.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
    if unsafe { GetWindowPlacement(h, &mut wp) } == 0 {
        return None;
    }
    let tool = unsafe { GetWindowLongW(h, GWL_EXSTYLE) } as u32 & WS_EX_TOOLWINDOW != 0;
    let mut shift = (0, 0);
    if !tool {
        let mut mi: MONITORINFO = unsafe { std::mem::zeroed() };
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if unsafe { GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut mi) } != 0 {
            shift = (mi.rcWork.left - mi.rcMonitor.left, mi.rcWork.top - mi.rcMonitor.top);
        }
    }
    let r = wp.rcNormalPosition;
    Some((wp.showCmd, wp.flags, [r.left, r.top, r.right, r.bottom], shift))
}

/// `FlashWindowEx`: every flash of the app goes through here.
pub fn flash(hwnd: isize, how: Flash) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{FLASHW_ALL, FLASHW_STOP, FLASHW_TIMERNOFG, FLASHW_TRAY, FLASHWINFO, FlashWindowEx};
    let (flags, count) = match how {
        Flash::Once => (FLASHW_TRAY, 1),
        Flash::UntilFront => (FLASHW_TRAY | FLASHW_TIMERNOFG, 0),
        Flash::OnceAll => (FLASHW_ALL, 1),
        Flash::Stop => (FLASHW_STOP, 0),
    };
    let info = FLASHWINFO { cbSize: std::mem::size_of::<FLASHWINFO>() as u32, hwnd: hwnd as _, dwFlags: flags, uCount: count, dwTimeout: 0 };
    unsafe { FlashWindowEx(&info) };
}

/// `IsWindowArranged` (user32 on Windows 10 and later; looked up at run time, so an older Windows says no).
pub fn is_arranged(hwnd: isize) -> bool {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    type Arranged = unsafe extern "system" fn(HWND) -> i32;
    static ARRANGED: std::sync::OnceLock<Option<Arranged>> = std::sync::OnceLock::new();
    let f = ARRANGED.get_or_init(|| {
        let user32: Vec<u16> = "user32.dll".encode_utf16().chain(Some(0)).collect();
        let p = unsafe { GetProcAddress(GetModuleHandleW(user32.as_ptr()), c"IsWindowArranged".as_ptr().cast())? };
        Some(unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, Arranged>(p) })
    });
    f.is_some_and(|f| unsafe { f(hwnd as HWND) } != 0)
}

static SUITE_BADGES: OnceLock<Mutex<HashMap<isize, String>>> = OnceLock::new();

fn suite_badges() -> &'static Mutex<HashMap<isize, String>> {
    SUITE_BADGES.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Returns the active suite badge stored for `hwnd`, if any.
pub fn suite_badge_of(hwnd: isize) -> Option<String> {
    suite_badges().lock().ok()?.get(&hwnd).cloned()
}

fn draw_suite_icon(label: &str) -> Option<windows_sys::Win32::UI::WindowsAndMessaging::HICON> {
    const SIZE: i32 = 16;
    let short: String = label.chars().take(2).collect();
    if short.is_empty() {
        return None;
    }
    let wide: Vec<u16> = short.encode_utf16().collect();
    let height = if wide.len() <= 1 { 12 } else { 10 };
    // SAFETY: plain GDI objects created and released within this block.
    unsafe {
        let dc = CreateCompatibleDC(std::ptr::null_mut());
        if dc.is_null() {
            return None;
        }
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: SIZE,
            biHeight: -SIZE,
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
        let brush = CreateSolidBrush(0x00A0_5020);
        let old_brush = SelectObject(dc, brush);
        let old_pen = SelectObject(dc, GetStockObject(NULL_PEN));
        RoundRect(dc, 0, 0, SIZE + 1, SIZE + 1, 5, 5);
        let face: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
        let font = CreateFontW(
            -height,
            0,
            0,
            0,
            FW_BOLD as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            ANTIALIASED_QUALITY as u32,
            (DEFAULT_PITCH | FF_DONTCARE) as u32,
            face.as_ptr(),
        );
        let old_font = SelectObject(dc, font);
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, 0x00FF_FFFF);
        let mut rect = windows_sys::Win32::Foundation::RECT { left: 0, top: 0, right: SIZE, bottom: SIZE };
        DrawTextW(dc, wide.as_ptr(), wide.len() as i32, &mut rect, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
        let px = std::slice::from_raw_parts_mut(bits as *mut u32, (SIZE * SIZE) as usize);
        for p in px.iter_mut() {
            if *p & 0x00FF_FFFF != 0 {
                *p |= 0xFF00_0000;
            }
        }
        SelectObject(dc, old_font);
        SelectObject(dc, old_pen);
        SelectObject(dc, old_brush);
        SelectObject(dc, old);
        DeleteObject(font);
        DeleteObject(brush);
        let mask_bits = vec![0u8; (SIZE as usize).div_ceil(16) * 2 * SIZE as usize];
        let mask = CreateBitmap(SIZE, SIZE, 1, 1, mask_bits.as_ptr().cast());
        let icon_info = ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let icon = CreateIconIndirect(&icon_info);
        DeleteObject(mask);
        DeleteObject(color);
        DeleteDC(dc);
        (!icon.is_null()).then_some(icon)
    }
}

/// Applies or clears the suite overlay icon on an initialized `ITaskbarList3`.
pub fn apply_suite_overlay_on(list: &ITaskbarList3, hwnd: isize, badge: Option<&str>) {
    let h = WinHwnd(hwnd as *mut _);
    let clean = badge.map(crate::suite::badge_label).filter(|s| !s.is_empty());
    let Some(label) = clean else {
        // SAFETY: valid HWND of this process; null HICON clears the overlay.
        let _ = unsafe { list.SetOverlayIcon(h, WinIcon::default(), PCWSTR::null()) };
        return;
    };
    let Some(icon) = draw_suite_icon(&label) else { return };
    let desc: Vec<u16> = format!("suite {label}").encode_utf16().chain(Some(0)).collect();
    // SAFETY: icon and description outlive SetOverlayIcon; Explorer copies the HICON before returning.
    let _ = unsafe { list.SetOverlayIcon(h, WinIcon(icon as *mut _), PCWSTR::from_raw(desc.as_ptr())) };
    // SAFETY: handle created by CreateIconIndirect above and no longer needed after SetOverlayIcon.
    unsafe { DestroyIcon(icon) };
}

/// Sets or clears the Windows taskbar suite overlay icon for `handle` (`ShowSuiteNameInDockIcon`).
pub fn set_suite_badge(handle: isize, badge: Option<&str>) {
    let clean = badge.map(crate::suite::badge_label).filter(|s| !s.is_empty());
    if let Ok(mut map) = suite_badges().lock() {
        match &clean {
            Some(b) => {
                map.insert(handle, b.clone());
            }
            None => {
                map.remove(&handle);
            }
        }
    }
    if handle == 0 {
        return;
    }
    // SAFETY: initializes STA if not yet initialized; uninitialized only if we initialized it.
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let should_uninit = com.is_ok();
    if let Ok(list) = unsafe { CoCreateInstance::<_, ITaskbarList3>(&TaskbarList, None, CLSCTX_INPROC_SERVER) } {
        if unsafe { list.HrInit() }.is_ok() {
            apply_suite_overlay_on(&list, handle, clean.as_deref());
        }
    }
    if should_uninit {
        // SAFETY: paired with successful CoInitializeEx above on this thread.
        unsafe { CoUninitialize() };
    }
}
