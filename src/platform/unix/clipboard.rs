//! Unix clipboard: plain text through arboard, styled copies (HTML and RTF) as their own pasteboard
//! types or selection targets, and on Linux the primary selection.

/// What a copy puts on the clipboard.
#[derive(Debug, PartialEq, Eq)]
pub enum Plan {
    Plain,
    /// The HTML document and the RTF, either or both, set beside the plain text.
    Styled { html: Option<String>, rtf: Option<String> },
}

/// Decides a copy from what the caller has.
pub fn plan(_text: &str, html: &str, rtf: &str) -> Plan {
    // "HTML Format" text with a header we cannot read is never offered as it is.
    let html = match (html_part(html), html.contains("StartHTML:")) {
        (Some(doc), _) => Some(doc),
        (None, true) => None,
        (None, false) => Some(html).filter(|h| !h.is_empty()),
    };
    let rtf = Some(rtf).filter(|r| !r.is_empty());
    match (html, rtf) {
        (None, None) => Plan::Plain,
        _ => Plan::Styled { html: html.map(str::to_string), rtf: rtf.map(str::to_string) },
    }
}

/// The pasteboard types (macOS) or selection targets (Linux) a copy offers, with their bytes.
fn flavors(text: &str, plan: &Plan) -> Vec<(&'static str, Vec<u8>)> {
    let (texts, html_type, rtf_type): (&[&str], _, _) = if cfg!(target_os = "macos") {
        (&["public.utf8-plain-text"], "public.html", "public.rtf")
    } else {
        (&["UTF8_STRING", "text/plain;charset=utf-8", "text/plain", "TEXT", "STRING"], "text/html", "text/rtf")
    };
    let mut out: Vec<(&'static str, Vec<u8>)> = Vec::new();
    for name in texts {
        let name: &'static str = match *name {
            "public.utf8-plain-text" => "public.utf8-plain-text",
            "UTF8_STRING" => "UTF8_STRING",
            "text/plain;charset=utf-8" => "text/plain;charset=utf-8",
            "text/plain" => "text/plain",
            "TEXT" => "TEXT",
            _ => "STRING",
        };
        out.push((name, text.as_bytes().to_vec()));
    }
    if let Plan::Styled { html, rtf } = plan {
        if let Some(h) = html {
            // Without it readers take the bytes for Latin-1.
            out.push((html_type, format!("<meta charset=\"utf-8\">{h}").into_bytes()));
        }
        if let Some(r) = rtf {
            out.push((rtf_type, r.clone().into_bytes()));
        }
    }
    out
}

/// The document part of Windows "HTML Format" text, read from its `StartHTML:` and `EndHTML:` offsets.
pub fn html_part(cf_html: &str) -> Option<&str> {
    let field = |name: &str| -> Option<usize> {
        let at = cf_html.find(name)? + name.len();
        let digits: String = cf_html[at..].chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    };
    let start = field("StartHTML:")?;
    let end = field("EndHTML:").filter(|e| *e >= start).unwrap_or(cf_html.len()).min(cf_html.len());
    cf_html.get(start..end).filter(|d| !d.is_empty())
}

/// Why Copy with Styles is refused on a Wayland desktop without data-control. It names the setting
/// that makes every copy a styled one, since with it on no copy works there.
#[cfg(not(target_os = "macos"))]
const STYLES_REFUSED: &str = "Copy with styles needs the data-control protocol, which this Wayland desktop does not have. Plain Copy works; if Settings > Advanced > \u{201c}Copy to pasteboard on selection includes color and font style\u{201d} is on, turn it off to copy.";

/// Plain text, or HTML and RTF with the plain text beside them.
pub fn set(text: &str, html: &str, rtf: &str) -> Result<(), String> {
    let plan = plan(text, html, rtf);
    if plan != Plan::Plain {
        // The window's connection carries plain text only: styles are refused rather than dropped.
        #[cfg(not(target_os = "macos"))]
        if window::attached() {
            return Err(STYLES_REFUSED.to_string());
        }
        #[cfg(target_os = "macos")]
        return super::super::macos::pasteboard::write(&flavors(text, &plan));
        #[cfg(target_os = "linux")]
        return super::super::linux::clipboard_styled::offer(flavors(text, &plan));
    }
    #[cfg(not(target_os = "macos"))]
    if window::attached() {
        window::store(text);
        return Ok(());
    }
    let mut cb = arboard::Clipboard::new().map_err(|e| format!("could not open the clipboard ({e})"))?;
    #[cfg(target_os = "macos")]
    let done = again(&mut cb, arboard::Clipboard::new, |cb| cb.set_text(text));
    #[cfg(not(target_os = "macos"))]
    let done = cb.set_text(text);
    done.map_err(|e| format!("could not set the clipboard ({e})"))
}

/// No file list on the clipboard is read on Unix yet, so there is none to report.
pub fn files() -> Vec<std::path::PathBuf> {
    Vec::new()
}

/// Runs a write, and if it fails, runs it once more on a fresh handle from `fresh`. The Mac
/// pasteboard sometimes refuses a write (writeObjects returns false, seen after an unlock), and
/// a second try on a new handle goes through. The first error is kept when no new handle opens.
#[cfg(any(target_os = "macos", test))]
fn again<C, T, E>(slot: &mut C, fresh: impl FnOnce() -> Result<C, E>, mut write: impl FnMut(&mut C) -> Result<T, E>) -> Result<T, E> {
    let first = match write(slot) {
        Ok(v) => return Ok(v),
        Err(e) => e,
    };
    match fresh() {
        Ok(c) => {
            *slot = c;
            write(slot)
        }
        Err(_) => Err(first),
    }
}

/// The Mac pasteboard through arboard. Writes get a second try on a fresh handle (`again`).
#[cfg(target_os = "macos")]
pub struct Clipboard(arboard::Clipboard);

#[cfg(target_os = "macos")]
impl Clipboard {
    pub fn new() -> Result<Self, arboard::Error> {
        arboard::Clipboard::new().map(Self)
    }

    pub fn set_text<'a, T: Into<std::borrow::Cow<'a, str>>>(&mut self, text: T) -> Result<(), arboard::Error> {
        let text = text.into();
        again(&mut self.0, arboard::Clipboard::new, |c| c.set_text(text.clone()))
    }

    pub fn get_text(&mut self) -> Result<String, arboard::Error> {
        self.0.get_text()
    }

    pub fn get_image(&mut self) -> Result<arboard::ImageData<'static>, arboard::Error> {
        self.0.get_image()
    }

    pub fn set_image(&mut self, image: arboard::ImageData<'_>) -> Result<(), arboard::Error> {
        again(&mut self.0, arboard::Clipboard::new, |c| c.set_image(image.clone()))
    }
}

/// Nothing to attach on macOS.
#[cfg(target_os = "macos")]
pub fn attach(_display: &dyn winit::raw_window_handle::HasDisplayHandle) {}

/// Nothing to let go of on macOS.
#[cfg(target_os = "macos")]
pub fn detach() -> bool {
    false
}

/// Which way the clipboard's text goes.
#[cfg(not(target_os = "macos"))]
#[derive(Debug, PartialEq, Eq)]
enum Route {
    /// arboard: X11, or Wayland's data-control protocol.
    Arboard,
    /// The window's own Wayland connection (wl_data_device), which every compositor has.
    Window,
}

/// A Wayland session without data-control (GNOME, weston) would leave arboard on X11, which the
/// window's paste never sees there (or, with no Xwayland, no clipboard at all).
#[cfg(not(target_os = "macos"))]
fn route(wayland: bool, data_control: bool) -> Route {
    if wayland && !data_control { Route::Window } else { Route::Arboard }
}

/// The clipboard through the window's Wayland connection, one for the process, from `attach` to `detach`.
#[cfg(not(target_os = "macos"))]
mod window {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    /// The board, shared between the UI thread (stores) and the loader thread (reads).
    struct Shared(smithay_clipboard::Clipboard);

    // SAFETY: only `load` and `load_primary` touch the board's reply receiver (the one part that
    // is not Sync), and only the loader thread calls them, one at a time. Stores and the drop use
    // the request sender, which is Sync.
    unsafe impl Sync for Shared {}

    /// The lock is held only to clone the board out, never across a read: a read that never ends
    /// (an owner that does not answer) holds up no Copy and no Quit, only later reads, which time out.
    static BOARD: Mutex<Option<Arc<Shared>>> = Mutex::new(None);

    /// How long a read waits for the selection's owner before it is called failed.
    const LOAD_WAIT: Duration = Duration::from_secs(2);

    fn board() -> Option<Arc<Shared>> {
        BOARD.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn attach(display: &dyn winit::raw_window_handle::HasDisplayHandle) {
        use winit::raw_window_handle::RawDisplayHandle;
        let Ok(handle) = display.display_handle() else { return };
        let RawDisplayHandle::Wayland(w) = handle.as_raw() else { return };
        let data_control = wl_clipboard_rs::utils::is_primary_selection_supported().is_ok();
        if super::route(true, data_control) != super::Route::Window {
            return;
        }
        crate::dlog!("No data-control protocol: copy and paste go through the window's Wayland connection");
        // SAFETY: the display is winit's and outlives this: `detach` lets go of the board in `exiting`, before the loop closes it.
        *BOARD.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(Shared(unsafe { smithay_clipboard::Clipboard::new(w.display.as_ptr()) })));
    }

    /// True when a read still holds the board (stuck, or waiting behind a stuck one): its worker
    /// then lives on, and the caller must end the process before winit closes the display.
    pub fn detach() -> bool {
        let board = BOARD.lock().unwrap_or_else(|e| e.into_inner()).take();
        board.is_some_and(|b| Arc::strong_count(&b) > 1)
    }

    pub fn attached() -> bool {
        board().is_some()
    }

    /// False when nothing is attached.
    pub fn store(text: &str) -> bool {
        board().map(|b| b.0.store(text)).is_some()
    }

    pub fn store_primary(text: &str) -> bool {
        board().map(|b| b.0.store_primary(text)).is_some()
    }

    /// None when nothing is attached. An empty clipboard reads as arboard's ContentNotAvailable.
    pub fn load() -> Option<Result<String, arboard::Error>> {
        let b = board()?;
        Some(match super::loader::run(move || b.0.load(), LOAD_WAIT) {
            Some(r) => r.map_err(to_arboard),
            None => Err(arboard::Error::Unknown { description: "the program that owns the clipboard did not answer".into() }),
        })
    }

    pub fn load_primary() -> Option<Option<String>> {
        let b = board()?;
        Some(super::loader::run(move || b.0.load_primary().ok(), LOAD_WAIT).flatten())
    }

    fn to_arboard(e: std::io::Error) -> arboard::Error {
        let empty = e.kind() == std::io::ErrorKind::NotFound || e.to_string() == "selection is empty";
        if empty { arboard::Error::ContentNotAvailable } else { arboard::Error::Unknown { description: e.to_string() } }
    }
}

/// One thread runs the clipboard reads in turn (they share one reply channel), and a caller waits
/// for its answer only so long: a read the owner never answers leaves that thread waiting, not the app.
#[cfg(not(target_os = "macos"))]
mod loader {
    use std::sync::mpsc::{sync_channel, SyncSender};
    use std::sync::{Mutex, OnceLock};
    use std::time::Duration;

    type Job = Box<dyn FnOnce() + Send>;

    /// Reads that may wait behind one that is running; more are refused at once.
    pub const MAX_WAITING: usize = 4;

    fn jobs() -> &'static Mutex<SyncSender<Job>> {
        static JOBS: OnceLock<Mutex<SyncSender<Job>>> = OnceLock::new();
        JOBS.get_or_init(|| {
            let (tx, rx) = sync_channel::<Job>(MAX_WAITING);
            std::thread::spawn(move || {
                for job in rx {
                    job();
                }
            });
            Mutex::new(tx)
        })
    }

    /// `work`'s answer, or None when it did not come within `wait`.
    pub fn run<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static, wait: Duration) -> Option<T> {
        let (tx, rx) = sync_channel(1);
        let job: Job = Box::new(move || {
            let _ = tx.send(work());
        });
        // A full queue (reads behind a stuck one): refused at once, never run later.
        jobs().lock().unwrap_or_else(|e| e.into_inner()).try_send(job).ok()?;
        rx.recv_timeout(wait).ok()
    }
}

/// Starts the window-connection clipboard where the session needs it (Wayland without data-control).
#[cfg(not(target_os = "macos"))]
pub fn attach(display: &dyn winit::raw_window_handle::HasDisplayHandle) {
    window::attach(display);
}

/// Ends it while winit's display still lives. Twice is safe. True when a read that never ended
/// keeps it alive: the caller ends the process before the display closes.
#[cfg(not(target_os = "macos"))]
pub fn detach() -> bool {
    #[cfg(target_os = "linux")]
    super::super::linux::clipboard_styled::hand_off();
    window::detach()
}

/// The app's clipboard: text through the window's connection when attached, else arboard.
/// Images (and text where nothing is attached) stay arboard's.
#[cfg(not(target_os = "macos"))]
pub struct Clipboard {
    arboard: Option<arboard::Clipboard>,
}

#[cfg(not(target_os = "macos"))]
impl Clipboard {
    /// Fails only when neither way works (no X server and no attached window).
    pub fn new() -> Result<Self, arboard::Error> {
        match arboard::Clipboard::new() {
            Ok(c) => Ok(Self { arboard: Some(c) }),
            Err(_) if window::attached() => Ok(Self { arboard: None }),
            Err(e) => Err(e),
        }
    }

    fn arboard(&mut self) -> Result<&mut arboard::Clipboard, arboard::Error> {
        self.arboard.as_mut().ok_or(arboard::Error::ClipboardNotSupported)
    }

    pub fn set_text<'a, T: Into<std::borrow::Cow<'a, str>>>(&mut self, text: T) -> Result<(), arboard::Error> {
        let text = text.into();
        if window::store(&text) {
            return Ok(());
        }
        self.arboard()?.set_text(text)
    }

    pub fn get_text(&mut self) -> Result<String, arboard::Error> {
        if let Some(got) = window::load() {
            return got;
        }
        self.arboard()?.get_text()
    }

    pub fn get_image(&mut self) -> Result<arboard::ImageData<'static>, arboard::Error> {
        self.arboard()?.get_image()
    }

    pub fn set_image(&mut self, image: arboard::ImageData<'_>) -> Result<(), arboard::Error> {
        self.arboard()?.set_image(image)
    }
}

/// Macs have no primary selection: nothing to set (a call with no meaning here).
#[cfg(target_os = "macos")]
pub fn set_selection(_text: &str) -> Result<(), String> {
    Ok(())
}

/// Macs have no primary selection: nothing to read.
#[cfg(target_os = "macos")]
pub fn request_selection(done: Box<dyn FnOnce(Option<String>) + Send>) {
    done(None);
}

/// One thread owns the clipboard handle for good: X11 serves a selection only while its owner lives.
/// The queue is bounded: only the newest set waits, and a few reads, so a stuck X connect cannot pile up text.
#[cfg(not(target_os = "macos"))]
mod primary {
    use arboard::{Clipboard, GetExtLinux, LinuxClipboardKind, SetExtLinux};
    use std::sync::{Condvar, Mutex, OnceLock};

    type Done = Box<dyn FnOnce(Option<String>) + Send>;
    const MAX_READS: usize = 4;

    #[derive(Default)]
    struct Queue {
        set: Option<String>,
        reads: Vec<Done>,
    }

    fn queue() -> &'static (Mutex<Queue>, Condvar) {
        static Q: OnceLock<(Mutex<Queue>, Condvar)> = OnceLock::new();
        Q.get_or_init(|| {
            std::thread::spawn(|| {
                let (lock, cv) = queue();
                let mut cb: Option<Clipboard> = None;
                loop {
                    let work = {
                        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
                        while q.set.is_none() && q.reads.is_empty() {
                            q = cv.wait(q).unwrap_or_else(|e| e.into_inner());
                        }
                        std::mem::take(&mut *q)
                    };
                    // The window's connection, when attached, holds the primary selection too.
                    if super::window::attached() {
                        if let Some(text) = &work.set {
                            super::window::store_primary(text);
                        }
                        for done in work.reads {
                            done(super::window::load_primary().flatten());
                        }
                        continue;
                    }
                    if cb.is_none() {
                        cb = Clipboard::new().ok();
                    }
                    if let Some(text) = work.set {
                        let ok = cb.as_mut().is_some_and(|c| c.set().clipboard(LinuxClipboardKind::Primary).text(text).is_ok());
                        if !ok {
                            crate::dlog!("The primary selection could not be set");
                        }
                    }
                    for done in work.reads {
                        done(cb.as_mut().and_then(|c| c.get().clipboard(LinuxClipboardKind::Primary).text().ok()));
                    }
                }
            });
            (Mutex::new(Queue::default()), Condvar::new())
        })
    }

    pub fn set(text: &str) -> Result<(), String> {
        let (lock, cv) = queue();
        lock.lock().unwrap_or_else(|e| e.into_inner()).set = Some(text.to_string());
        cv.notify_one();
        Ok(())
    }

    pub fn request(done: Done) {
        let (lock, cv) = queue();
        let full = {
            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
            if q.reads.len() >= MAX_READS { Some(done) } else { q.reads.push(done); None }
        };
        match full {
            Some(done) => done(None),
            None => cv.notify_one(),
        }
    }
}

/// Puts `text` in the PRIMARY selection. The worker does the X work, so this returns at once.
#[cfg(not(target_os = "macos"))]
pub fn set_selection(text: &str) -> Result<(), String> {
    primary::set(text)
}

/// Reads the PRIMARY selection on the worker and calls `done` there (None when it is empty or unreadable).
#[cfg(not(target_os = "macos"))]
pub fn request_selection(done: Box<dyn FnOnce(Option<String>) + Send>) {
    primary::request(done);
}

/// A secret copy kept out of clipboard-manager history: the KDE password hint on Linux, the
/// concealed-type mark on macOS.
pub fn set_private_text(cb: &mut Clipboard, text: &str) -> Result<(), arboard::Error> {
    #[cfg(target_os = "macos")]
    {
        use arboard::SetExtApple;
        again(&mut cb.0, arboard::Clipboard::new, |c| c.set().exclude_from_history().text(text))
    }
    #[cfg(not(target_os = "macos"))]
    {
        use arboard::SetExtLinux;
        // The window's connection offers plain text only, with no hint (a gap, docs/port/unix-test-gaps.md).
        if window::store(text) {
            return Ok(());
        }
        cb.arboard()?.set().exclude_from_history().text(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A handle whose writes fail while `refuses` is set; `id` tells handles apart.
    struct Fake {
        id: u32,
        refuses: bool,
    }

    fn put(c: &mut Fake) -> Result<u32, String> {
        if c.refuses { Err(format!("refused by {}", c.id)) } else { Ok(c.id) }
    }

    #[test]
    fn a_refused_write_goes_through_on_a_fresh_handle() {
        let mut slot = Fake { id: 1, refuses: true };
        assert_eq!(again(&mut slot, || Ok::<_, String>(Fake { id: 2, refuses: false }), put), Ok(2));
        // The fresh handle stays for the next write.
        assert_eq!(slot.id, 2);
    }

    #[test]
    fn a_good_write_opens_no_new_handle() {
        let mut slot = Fake { id: 1, refuses: false };
        assert_eq!(again(&mut slot, || -> Result<Fake, String> { panic!("opened a new handle") }, put), Ok(1));
    }

    #[test]
    fn two_refusals_report_the_second() {
        let mut slot = Fake { id: 1, refuses: true };
        assert_eq!(again(&mut slot, || Ok::<_, String>(Fake { id: 2, refuses: true }), put), Err("refused by 2".into()));
    }

    #[test]
    fn no_new_handle_keeps_the_first_error() {
        let mut slot = Fake { id: 1, refuses: true };
        assert_eq!(again(&mut slot, || Err::<Fake, _>("no pasteboard".to_string()), put), Err("refused by 1".into()));
        assert_eq!(slot.id, 1);
    }

    #[test]
    fn html_part_finds_the_document() {
        let doc = crate::styled_copy::cf_html("<b>x</b>");
        assert!(html_part(&doc).unwrap().starts_with("<html>"));
        assert!(html_part("junk").is_none());
    }

    #[test]
    fn styled_copy_plans() {
        assert_eq!(plan("a", "", ""), Plan::Plain);
        let doc = crate::styled_copy::cf_html("<b>a</b>");
        match plan("a", &doc, "{\\rtf1}") {
            Plan::Styled { html: Some(h), rtf: Some(r) } => assert!(h.starts_with("<html>") && h.contains("<b>a</b>") && r == "{\\rtf1}", "{h}"),
            other => panic!("{other:?}"),
        }
        // A header that cannot be read never reaches the clipboard as HTML.
        assert_eq!(plan("a", "Version:0.9\r\nStartHTML:xx\r\n<b>a</b>", ""), Plan::Plain);
        assert_eq!(plan("a", "<b>a</b>", ""), Plan::Styled { html: Some("<b>a</b>".into()), rtf: None });
    }

    #[test]
    fn copy_with_styles_offers_rtf() {
        let offered = flavors("a\u{e9}", &plan("a\u{e9}", "<b>a</b>", "{\\rtf1}"));
        let get = |name: &str| offered.iter().find(|(n, _)| *n == name).map(|(_, d)| String::from_utf8(d.clone()).unwrap());
        let (text, html, rtf) = if cfg!(target_os = "macos") { ("public.utf8-plain-text", "public.html", "public.rtf") } else { ("UTF8_STRING", "text/html", "text/rtf") };
        assert_eq!(get(text).as_deref(), Some("a\u{e9}"));
        assert_eq!(get(rtf).as_deref(), Some("{\\rtf1}"));
        assert!(get(html).unwrap().contains("charset=\"utf-8\""));
        assert!(flavors("a", &Plan::Plain).iter().all(|(n, _)| *n != rtf && *n != html));
    }

    #[test]
    fn unix_clipboard_files_empty() {
        assert!(files().is_empty());
    }

    /// The loader is one for the process: its tests take turns.
    #[cfg(not(target_os = "macos"))]
    static LOADER_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A read nobody answers times out, the next read waits behind it and times out too, and once
    /// the stuck one ends a new read is answered.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_clipboard_read_that_never_ends_holds_up_no_caller() {
        let _one = LOADER_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        use std::time::{Duration, Instant};
        let (release, stuck) = std::sync::mpsc::channel::<()>();
        let t = Instant::now();
        assert_eq!(loader::run(move || stuck.recv().is_ok(), Duration::from_millis(200)), None);
        assert_eq!(loader::run(|| 5, Duration::from_millis(200)), None, "waits behind the stuck read");
        assert!(t.elapsed() < Duration::from_secs(2));
        release.send(()).unwrap();
        assert_eq!(loader::run(|| 7, Duration::from_secs(5)), Some(7));
    }

    /// Reads that time out do not pile up: behind a stuck read only a few wait, the rest are
    /// refused at once, and only those few run once it ends.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn reads_behind_a_stuck_one_are_capped() {
        let _one = LOADER_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use std::time::{Duration, Instant};
        let (release, stuck) = std::sync::mpsc::channel::<()>();
        assert_eq!(loader::run(move || stuck.recv().is_ok(), Duration::from_millis(50)), None);
        let ran = Arc::new(AtomicUsize::new(0));
        let t = Instant::now();
        for _ in 0..20 {
            let r = ran.clone();
            assert_eq!(loader::run(move || r.fetch_add(1, Ordering::SeqCst), Duration::from_millis(20)), None);
        }
        assert!(t.elapsed() < Duration::from_secs(2));
        release.send(()).unwrap();
        // Once the queue has drained, a read is taken again.
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut got = None;
        while got.is_none() && Instant::now() < deadline {
            got = loader::run(|| 1, Duration::from_secs(1));
        }
        assert_eq!(got, Some(1));
        assert!(ran.load(Ordering::SeqCst) <= loader::MAX_WAITING, "{} waiting reads ran", ran.load(Ordering::SeqCst));
    }

    // GNOME and weston have no data-control: arboard would fall back to X11, which a Wayland
    // window's paste never sees, so text goes through the window's own connection there.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn wayland_without_data_control_uses_the_window() {
        assert_eq!(route(true, false), Route::Window);
        assert_eq!(route(true, true), Route::Arboard);
        assert_eq!(route(false, false), Route::Arboard);
    }
}
