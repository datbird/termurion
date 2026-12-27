//! Win32 calls of the hotkey window.

/// The hotkey window works on Windows.
pub fn available() -> Result<(), super::super::Unsupported> {
    Ok(())
}

pub fn cloak(hwnd: isize, on: bool) {
    use windows_sys::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
    let v: i32 = on as i32;
    unsafe { DwmSetWindowAttribute(hwnd as _, DWMWA_CLOAK as u32, (&v as *const i32).cast(), 4) };
}

/// Sets the window's opacity for a fade: `WS_EX_LAYERED` is added for the animation and
/// removed again at full opacity, so the swap chain keeps its normal path outside a fade.
/// False when Windows refused the attribute (the fade then stops).
pub fn set_alpha(hwnd: isize, alpha: f32) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, GetWindowLongPtrW, IsWindow, LWA_ALPHA, SetLayeredWindowAttributes, SetWindowLongPtrW, WS_EX_LAYERED};
    unsafe {
        if IsWindow(hwnd as _) == 0 {
            return false;
        }
        let ex = GetWindowLongPtrW(hwnd as _, GWL_EXSTYLE);
        let layered = ex & WS_EX_LAYERED as isize != 0;
        if alpha >= 1.0 {
            if layered {
                SetWindowLongPtrW(hwnd as _, GWL_EXSTYLE, ex & !(WS_EX_LAYERED as isize));
                // The style change takes effect at once, so no stale layered frame shows after the fade.
                use windows_sys::Win32::UI::WindowsAndMessaging::{SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos};
                SetWindowPos(hwnd as _, std::ptr::null_mut(), 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER);
            }
            return true;
        }
        if !layered {
            SetWindowLongPtrW(hwnd as _, GWL_EXSTYLE, ex | WS_EX_LAYERED as isize);
        }
        SetLayeredWindowAttributes(hwnd as _, 0, (alpha.clamp(0.0, 1.0) * 255.0).round() as u8, LWA_ALPHA) != 0
    }
}

/// A layered fade presents no frame while it runs: on Intel a present then waited up to 440 ms
/// for its drawable. DWM keeps the frame the window last presented, which shows during the fade.
pub const FADE_SKIPS_PRESENTS: bool = true;

/// A fade that steps the window's opacity on a thread of its own, once per desktop composition
/// (DwmFlush), so a busy or blocked UI thread (a frame waiting for its drawable) never holds a step
/// back. The UI thread adds the layered style before and takes it off after; this thread only sets
/// the alpha.
pub struct Fader {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    failed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Closed by the thread as it ends (its sender drops), so a drop can wait for it with a bound.
    ended: std::sync::mpsc::Receiver<()>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// The longest a dropped fader waits for its thread: a DwmFlush can wait while DWM composes nothing
/// (monitors off, a GPU reset), and the UI thread must not.
pub const FADER_JOIN: std::time::Duration = std::time::Duration::from_millis(500);

impl Fader {
    /// Windows refused an alpha step.
    pub fn failed(&self) -> bool {
        self.failed.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Stops the steps (the last one already ran when the motion is over) and waits for the thread.
    pub fn finish(self) {}
}

/// A fader dropped any way (a window closed mid-fade) stops and waits for its thread, up to
/// `FADER_JOIN`. The thread checks the stop flag before each step, so one still waiting in DwmFlush
/// past the bound is let go and ends without another step when the flush returns.
impl Drop for Fader {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        match self.ended.recv_timeout(FADER_JOIN) {
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| crate::host_base::log("hotkey fade: the fade thread did not end in 500 ms; it was let go"));
                drop(self.thread.take());
            }
            _ => {
                if let Some(t) = self.thread.take() {
                    let _ = t.join();
                }
            }
        }
    }
}

/// Starts stepping `hwnd`'s opacity along `motion` from `start`. The window must already be
/// layered (`set_alpha` below 1). None when the thread could not start (the UI thread then steps).
pub fn start_fader(hwnd: isize, motion: crate::hotkey_motion::Motion, start: std::time::Instant) -> Option<Fader> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{LWA_ALPHA, SetLayeredWindowAttributes};
    // SAFETY: a plain call on a window handle; a destroyed window just refuses.
    let step = move |a: u8| unsafe { SetLayeredWindowAttributes(hwnd as _, 0, a, LWA_ALPHA) } != 0;
    let wait = || {
        // One step per composed frame; a refused flush (composition off) falls back to a timer.
        // SAFETY: no arguments.
        if unsafe { windows_sys::Win32::Graphics::Dwm::DwmFlush() } != 0 {
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
    };
    spawn_fader(motion, start, step, wait)
}

/// The fade thread: `step` sets an alpha (false when refused), `wait` waits for the next frame.
fn spawn_fader(motion: crate::hotkey_motion::Motion, start: std::time::Instant, step: impl Fn(u8) -> bool + Send + 'static, wait: impl Fn() + Send + 'static) -> Option<Fader> {
    use std::sync::atomic::{AtomicBool, Ordering};
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let failed = std::sync::Arc::new(AtomicBool::new(false));
    let (s, f) = (stop.clone(), failed.clone());
    let (tx, ended) = std::sync::mpsc::channel::<()>();
    let thread = std::thread::Builder::new()
        .name("hotkey fade".into())
        .spawn(move || {
            // Dropped as the thread ends, which is what the bounded wait in Drop hears.
            let _ended = tx;
            let mut last = None;
            loop {
                if s.load(Ordering::Relaxed) {
                    return;
                }
                let (_, alpha, done) = motion.at(start.elapsed());
                let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
                if last != Some(a) {
                    if !step(a) {
                        f.store(true, Ordering::Relaxed);
                        return;
                    }
                    last = Some(a);
                }
                if done {
                    return;
                }
                wait();
            }
        })
        .ok()?;
    Some(Fader { stop, failed, ended, thread: Some(thread) })
}

pub fn foreground() -> isize {
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() as isize }
}

/// Windows follows the desktop through `desktops::follows`, so there is nothing to set.
pub fn join_active_space(_hwnd: isize) {}

/// FullScreenAuxiliary is a macOS Space flag; nothing to set on Windows.
pub fn allow_fullscreen_auxiliary(_hwnd: isize) {}

/// The window takes focus through winit's own request here, so there is nothing more to ask.
pub fn take_focus(_hwnd: isize) {}

/// No per-window state is kept here.
pub fn forget(_view: isize) {}

/// A window of this process (a terminal window, Settings, a dialog).
pub fn ours(hwnd: isize) -> bool {
    let mut pid = 0u32;
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(hwnd as _, &mut pid) };
    pid == std::process::id()
}

/// The handle still names a window.
pub fn is_window(hwnd: isize) -> bool {
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(hwnd as _) != 0 }
}

/// Puts the window on top of the others without activating it; a minimized one is restored the
/// same way.
pub fn order_front(hwnd: isize, minimized: bool) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{HWND_TOP, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos, ShowWindow};
    if minimized {
        unsafe { ShowWindow(hwnd as _, SW_SHOWNOACTIVATE) };
    }
    unsafe { SetWindowPos(hwnd as _, HWND_TOP, 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    #[test]
    fn window_alpha_adds_and_removes_the_layered_style() {
        unsafe {
            let class: Vec<u16> = "TermurionAlphaTest\0".encode_utf16().collect();
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(DefWindowProcW), lpszClassName: class.as_ptr(), ..std::mem::zeroed() });
            // A tool window that is never shown, off every monitor.
            let h = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, class.as_ptr(), class.as_ptr(), WS_POPUP, -30000, -30000, 16, 16, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null());
            assert!(!h.is_null());
            let layered = || GetWindowLongPtrW(h, GWL_EXSTYLE) & WS_EX_LAYERED as isize != 0;
            assert!(!layered());
            assert!(set_alpha(h as isize, 0.5));
            assert!(layered(), "a fade adds the layered style");
            let (mut key, mut alpha, mut flags) = (0u32, 0u8, 0u32);
            GetLayeredWindowAttributes(h, &mut key, &mut alpha, &mut flags);
            assert_eq!((alpha, flags), (128, LWA_ALPHA));
            // Later steps of a fade are the same call; a desktop-less ssh session (0) refuses a second
            // `SetLayeredWindowAttributes` on a window (error 31), so they are checked on the checklist.
            assert!(set_alpha(h as isize, 1.0));
            assert!(!layered(), "full opacity removes the style");
            assert!(set_alpha(h as isize, 1.0), "removing twice is fine");
            DestroyWindow(h);
            assert!(!set_alpha(h as isize, 0.5), "a destroyed window refuses");
        }
    }

    /// The fade thread runs to the motion's end on its own, and a refused step (here a window that
    /// is gone) ends it and says so. A desktop-less ssh session refuses repeated steps on a live
    /// window (error 31), so the steps on a shown window are checked on the desktop.
    #[test]
    fn a_fader_ends_and_reports_a_refused_step() {
        use crate::hotkey_motion::Motion;
        let motion = Motion { from: (0.0, 0.0), to: (0.0, 0.0), duration: std::time::Duration::from_millis(50), alpha: (0.0, 1.0), ease: false };
        let gone = start_fader(0x7fff_0001, motion, std::time::Instant::now()).expect("the thread starts");
        let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !gone.failed() {
            assert!(std::time::Instant::now() < end, "the refused step is reported");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        gone.finish();
    }

    /// R2-M1: a fader whose thread is stuck in its frame wait (DWM composing nothing) is let go
    /// after `FADER_JOIN`, never held for the wait; a quick one is joined.
    #[test]
    fn a_dropped_fader_waits_for_its_thread_with_a_bound() {
        use crate::hotkey_motion::Motion;
        let motion = Motion { from: (0.0, 0.0), to: (0.0, 0.0), duration: std::time::Duration::from_secs(10), alpha: (0.0, 1.0), ease: false };
        let stuck = spawn_fader(motion, std::time::Instant::now(), |_| true, || std::thread::sleep(std::time::Duration::from_secs(5))).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        let t = std::time::Instant::now();
        drop(stuck);
        let took = t.elapsed();
        assert!(took >= FADER_JOIN - std::time::Duration::from_millis(50) && took < FADER_JOIN + std::time::Duration::from_millis(1500), "{took:?}");
        let quick = spawn_fader(motion, std::time::Instant::now(), |_| true, || std::thread::sleep(std::time::Duration::from_millis(5))).unwrap();
        let t = std::time::Instant::now();
        drop(quick);
        assert!(t.elapsed() < std::time::Duration::from_millis(400), "joined at its next step: {:?}", t.elapsed());
    }
}
