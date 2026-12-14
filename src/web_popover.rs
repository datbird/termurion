//! Web popovers (milestone 13x, Task 3): a script status bar component's HTML popover
//! (`BASE:363-389`) and URL Quick Look (`ARC:976-994`), each a borderless, taskbar-less popup
//! window holding a WebView2 child. The HTML a script supplies and the URL a person points at are
//! untrusted: the HTML loads under a Content-Security-Policy that allows no network, nothing
//! navigates after the first load (P6), the bridge is a closed set from the popover's own
//! document (an exact URL on Termurion's own origin, `webhost::LocalDoc`), and Quick Look is an InPrivate view that may reach http and https only, through the
//! one navigation verdict (B4, P7).
//!
//! This file is the part with no OS in it (the plan, the policy, the bridge rules). The window and the
//! WebView2 child live in `platform/windows/web_popover.rs`, reached through `platform::browser`.

use std::time::{Duration, Instant};

use crate::layout::Rect;
use crate::webhost;

/// Quick Look's content size, points (`WVW:44`).
pub const QUICK_LOOK_SIZE: (f64, f64) = (800.0, 600.0);
/// Browser Quick Look's top bar height, points (`iTermBrowserQuickLookViewController.barHeight`).
pub const BROWSER_BAR_HEIGHT: f64 = 32.0;
/// The button's margin from the left, the top and the page, points (`WVW:55-73`).
pub const BUTTON_MARGIN: f64 = 8.0;
/// The "Open in ..." button's height, points (a textured rounded push button; Decision).
pub const BUTTON_HEIGHT: f64 = 22.0;
/// The most HTML a popover loads, bytes: well under NavigateToString's 2 MB.
pub const MAX_HTML: usize = 1024 * 1024;
/// Bridge calls a popover may make in one second (P6).
pub const BRIDGE_PER_SECOND: usize = 20;
/// The policy every popover document is served under, as a response header: no network, no frames,
/// no forms, no base, images only as data. The bridge needs the page's own inline script, which the
/// policy allows.
pub const POPOVER_CSP: &str = "default-src 'none'; img-src data:; style-src 'unsafe-inline'; script-src 'unsafe-inline'; frame-src 'none'; connect-src 'none'; form-action 'none'; base-uri 'none'";

/// Removes WebRTC before any page script runs, in every frame: a content policy does not govern
/// it, and a STUN request is network traffic (review fix, Minor 1).
pub const WEBRTC_OFF_JS: &str = "(function(){['RTCPeerConnection','webkitRTCPeerConnection','RTCDataChannel','RTCRtpSender'].forEach(function(n){try{Object.defineProperty(window,n,{value:undefined,configurable:false,writable:false});}catch(e){}});})();";

/// Which engine renders deliberate web Quick Look (`iTermQuickLookEngineSelector`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickLookEngine {
    Legacy,
    Browser,
}

/// Picks the Quick Look engine: Browser only when `setting_enabled` and `browser_available`.
/// Hover previews ignore this and always stay isolated (InPrivate).
pub fn engine_selector(setting_enabled: bool, browser_available: bool) -> QuickLookEngine {
    if setting_enabled && browser_available { QuickLookEngine::Browser } else { QuickLookEngine::Legacy }
}

/// Explanation under the Quick Look browser engine checkbox (`QuickLookSettings.*` / Unix staging).
pub fn engine_row_note(browser_available: Result<(), String>, browser_profiles_on: bool, browser_engine_on: bool) -> Option<String> {
    if let Err(msg) = browser_available {
        return Some(msg);
    }
    if !browser_engine_on {
        return None;
    }
    if !browser_profiles_on {
        return Some("\u{201c}Enable browser-style profiles\u{201d} is off in Settings > Advanced; using the basic preview.".to_string());
    }
    None
}

/// Right-aligned bar buttons for `BrowserQuickLook` (`iTermBrowserQuickLookViewController.makeOpenButtons`).
/// Returned in right-to-left layout order (the place links usually open first).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenButton {
    OpenInWindow,
    OpenInTab,
    OpenInExternalBrowser(String),
    OpenInTermurionBrowser,
}

impl OpenButton {
    pub fn title(&self) -> &str {
        match self {
            OpenButton::OpenInWindow => "Open in Window",
            OpenButton::OpenInTab => "Open in Tab",
            OpenButton::OpenInExternalBrowser(title) => title,
            OpenButton::OpenInTermurionBrowser => "Open in Termurion Browser",
        }
    }
}

pub fn open_buttons(
    links_open_in_built_in_browser: bool,
    external_browser_is_termurion: bool,
    external_browser_name: Option<&str>,
    browser_profiles_on: bool,
    browser_available: bool,
) -> Vec<OpenButton> {
    let mut buttons = Vec::new();
    let add_external = |out: &mut Vec<OpenButton>| {
        if !external_browser_is_termurion {
            out.push(OpenButton::OpenInExternalBrowser(open_in_title(external_browser_name)));
        }
    };
    if links_open_in_built_in_browser {
        buttons.push(OpenButton::OpenInWindow);
        buttons.push(OpenButton::OpenInTab);
        add_external(&mut buttons);
        return buttons;
    }
    add_external(&mut buttons);
    if browser_profiles_on && browser_available {
        buttons.push(OpenButton::OpenInTermurionBrowser);
    }
    buttons
}

/// What a popover shows.
#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    /// A script component's HTML (iTerm2's `loadHTMLString:baseURL:nil`), no button row.
    Html { html: String },
    /// A page the person pointed at (legacy engine), with an "Open in <browser>" button above it.
    QuickLook { url: String, browser: Option<String> },
    /// Browser-engine Quick Look or Hover Quick Look, with the 32pt Close + URL + open-buttons bar.
    BrowserQuickLook { url: String, hover: bool, buttons: Vec<OpenButton> },
}

/// Which WebView2 store a popover uses (`Store::Browser` shares sign-ins on deliberate
/// browser-engine Quick Look; hover previews ALWAYS use `Store::Default` + `in_private: true`).
pub fn popover_store(kind: &Kind) -> webhost::Store {
    match kind {
        Kind::BrowserQuickLook { hover: false, .. } => webhost::Store::Browser,
        Kind::Html { .. } | Kind::QuickLook { .. } | Kind::BrowserQuickLook { hover: true, .. } => webhost::Store::Default,
    }
}

/// Builds `(Store, ViewSetup)` for a popover kind (hover previews are always InPrivate).
pub fn popover_store_and_setup(
    kind: &Kind,
    user_agent: &str,
    allowlist: Option<crate::quick_look_hover::Allowlist>,
    suppress_interruptions: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
) -> (webhost::Store, crate::platform::browser::ViewSetup) {
    let store = popover_store(kind);
    let setup = match kind {
        Kind::Html { .. } => crate::platform::browser::html_setup(),
        Kind::QuickLook { .. } => crate::platform::browser::quick_look_setup(user_agent),
        Kind::BrowserQuickLook { hover: false, .. } => crate::platform::browser::browser_quick_look_setup(user_agent),
        Kind::BrowserQuickLook { hover: true, .. } => crate::platform::browser::hover_quick_look_setup(
            user_agent,
            allowlist.unwrap_or_default(),
            suppress_interruptions.unwrap_or_else(|| std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true))),
        ),
    };
    (store, setup)
}

/// What a popover event asks of the app.
#[derive(Debug, PartialEq)]
pub enum Act {
    Keep,
    Close,
    OpenInBrowser,
    OpenInTab,
    OpenInWindow,
    PointerEntered,
    PointerLeft,
    Interacted,
}

/// "Open in <name>", else "Open in Default Browser" (`WVW:53`, `:98`). The name comes from the
/// registry: shown without control or bidi characters, at most 64 characters.
pub fn open_in_title(browser: Option<&str>) -> String {
    // A control character is a space (as before the merge), then THE display sanitizer.
    let spaced = |b: &str| b.chars().take(256).map(|c| if c.is_control() { ' ' } else { c }).collect::<String>();
    let name: String = browser.map(|b| crate::inert_files::display_text(&spaced(b), 64, false)).unwrap_or_default().trim().to_string();
    if name.is_empty() { "Open in Default Browser".to_string() } else { format!("Open in {name}") }
}

/// Whether Quick Look may show `url`: its scheme is http or https (`ARC:2682-2684`).
pub fn quick_look_scheme_ok(url: &str) -> bool {
    matches!(webhost::scheme_of(url).as_str(), "http" | "https")
}

/// The URL a selection or a link names, when Quick Look may show it: http or https with a host,
/// no white space, control or bidi characters. None otherwise.
pub fn quick_look_target(text: &str) -> Option<String> {
    let t = text.trim();
    let clean = !t.is_empty() && crate::inert_files::display_text(t, usize::MAX, false) == t && !t.chars().any(char::is_whitespace);
    (clean && quick_look_scheme_ok(t) && crate::toolbelt::url_host(t).is_some()).then(|| t.to_string())
}

/// A selection of `len` characters is short in a pane `columns` wide (`PTYTextView.m:3893-3896`).
pub fn short_selection(len: usize, columns: usize) -> bool {
    len <= columns.max(80)
}

/// Whether the context menu offers "Quick Look Link" for `selected` (`CMH:557-558`).
pub fn quick_look_offered(selected: &str, columns: usize) -> bool {
    short_selection(selected.chars().count(), columns) && quick_look_target(selected).is_some()
}

/// The popover's content size in points: HTML at the size asked for, Quick Look at its own, both
/// kept inside `work` and the device's largest surface.
pub fn content_size(kind: &Kind, requested: (f64, f64), work: Option<Rect>, scale: f64, max_px: f64) -> (f64, f64) {
    let asked = match kind {
        Kind::Html { .. } => requested,
        Kind::QuickLook { .. } | Kind::BrowserQuickLook { .. } => QUICK_LOOK_SIZE,
    };
    crate::status_popover_ui::popover_size(asked, work, scale, max_px)
}

/// The popover's layout in points: the button (Quick Look: a margin in and down from the top
/// left, `WVW:55-73`, a flipped view) and where the page starts (below the button and a margin).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    pub button: Option<Rect>,
    pub web_top: f64,
}

pub fn layout(kind: &Kind, size: (f64, f64)) -> Layout {
    match kind {
        Kind::Html { .. } => Layout { button: None, web_top: 0.0 },
        Kind::QuickLook { .. } => {
            let w = (size.0 - 2.0 * BUTTON_MARGIN).clamp(1.0, 160.0) as f32;
            let button = Rect { x: BUTTON_MARGIN as f32, y: BUTTON_MARGIN as f32, w, h: BUTTON_HEIGHT as f32 };
            Layout { button: Some(button), web_top: f64::from(button.y + button.h) + BUTTON_MARGIN }
        }
        Kind::BrowserQuickLook { .. } => Layout { button: None, web_top: BROWSER_BAR_HEIGHT },
    }
}

/// The document a status bar popover is served: the script's HTML, byte for byte, under the policy
/// as a response header (nothing is parsed or inserted). Refused over `MAX_HTML` (the caller falls
/// back to the text popover with a log line).
pub fn popover_document(html: &str) -> Result<webhost::LocalDoc, &'static str> {
    if html.len() > MAX_HTML {
        return Err("the popover's HTML is too large");
    }
    Ok(webhost::LocalDoc::new(html.to_string(), POPOVER_CSP))
}

/// What the invoke bridge does with one message (`WVW:189-215`).
#[derive(Clone, Debug, PartialEq)]
pub enum BridgeCall {
    /// Not a message the bridge answers (a view with no delegate, or outside the closed set).
    Ignore,
    /// No invocation: the callback (when given) is answered with null and `log` goes to the log.
    Missing { reply: Option<String>, log: &'static str },
    Invoke { invocation: String, callback: Option<String> },
}

pub fn bridge_call(is_html: bool, json: &str) -> BridgeCall {
    if !is_html {
        return BridgeCall::Ignore;
    }
    match webhost::invoke_request(json) {
        None => BridgeCall::Ignore,
        Some((None, callback)) => BridgeCall::Missing { reply: callback.map(|cb| webhost::return_script(&cb, "null")), log: "missing invocation" },
        Some((Some(invocation), callback)) => BridgeCall::Invoke { invocation, callback },
    }
}

/// At most `BRIDGE_PER_SECOND` calls in any one second.
#[derive(Debug, Default)]
pub struct BridgeLimiter {
    window: Option<(Instant, usize)>,
}

impl BridgeLimiter {
    pub fn allow(&mut self, now: Instant) -> bool {
        match &mut self.window {
            Some((start, n)) if now.duration_since(*start) < Duration::from_secs(1) => {
                if *n >= BRIDGE_PER_SECOND {
                    return false;
                }
                *n += 1;
                true
            }
            _ => {
                self.window = Some((now, 1));
                true
            }
        }
    }
}

/// The semitransient rule, read from the foreground window (the page's child window takes the
/// keyboard, so winit's `Focused(false)` is not a loss): once the popover has been in front, it
/// closes when another window root is. No foreground window at all is a transition.
pub fn closes_for_foreground(own: isize, had_focus: &mut bool, foreground_root: Option<isize>) -> bool {
    match foreground_root {
        Some(r) if r == own => {
            *had_focus = true;
            false
        }
        Some(_) => *had_focus,
        None => false,
    }
}

/// What "Open in ..." opens: the page now showing, else the original (`WVW:76-86`). What the view
/// says is judged again: only http and https reach the shell.
pub fn open_in_url(current: Option<&str>, original: &str) -> String {
    match current {
        Some(c) if !c.is_empty() && c != "about:blank" && quick_look_scheme_ok(c) => c.to_string(),
        _ => original.to_string(),
    }
}

/// Paints the shared Quick Look / BrowserQuickLook header chrome inside `host`.
pub fn paint_chrome(
    host: &mut crate::egui_host::EguiHost,
    kind: &Kind,
    layout: Layout,
    current: Option<&str>,
    close_rect: &mut Option<egui::Rect>,
) -> Act {
    paint_chrome_with(host, kind, layout, current, close_rect, |_| {})
}

/// Paints the shared Quick Look / BrowserQuickLook header chrome inside `host`, running
/// `web_body` inside the central panel before the header controls.
pub fn paint_chrome_with(
    host: &mut crate::egui_host::EguiHost,
    kind: &Kind,
    layout: Layout,
    current: Option<&str>,
    close_rect: &mut Option<egui::Rect>,
    mut web_body: impl FnMut(&mut egui::Ui),
) -> Act {
    let mut act = Act::Keep;
    let title = match kind {
        Kind::QuickLook { browser, .. } => Some(open_in_title(browser.as_deref())),
        Kind::Html { .. } | Kind::BrowserQuickLook { .. } => None,
    };
    let browser_bar = match kind {
        Kind::BrowserQuickLook { url, buttons, .. } => {
            let shown = crate::inert_files::display_text(&open_in_url(current, url), 512, false);
            Some((shown, buttons.clone()))
        }
        _ => None,
    };
    let mut next_close_rect = *close_rect;
    host.paint(|ui| {
        egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| {
            web_body(ui);
            if let (Some(b), Some(t)) = (layout.button, &title) {
                let r = egui::Rect::from_min_size(egui::pos2(b.x, b.y), egui::vec2(b.w, b.h));
                if ui.put(r, egui::Button::new(t.as_str())).clicked() {
                    act = Act::OpenInBrowser;
                }
            } else if let Some((shown_url, buttons)) = &browser_bar {
                let bar_rect = egui::Rect::from_min_size(
                    egui::pos2(0.0, 0.0),
                    egui::vec2(ui.available_width(), BROWSER_BAR_HEIGHT as f32),
                );
                ui.allocate_ui_with_layout(
                    bar_rect.size(),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.add_space(BUTTON_MARGIN as f32);
                        let close_resp = ui.button("\u{00d7}").on_hover_text("Close preview");
                        next_close_rect = Some(close_resp.rect);
                        if close_resp.clicked() {
                            act = Act::Close;
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.add_space(BUTTON_MARGIN as f32);
                            for b in buttons {
                                if ui.button(b.title()).clicked() {
                                    act = match b {
                                        OpenButton::OpenInWindow => Act::OpenInWindow,
                                        OpenButton::OpenInTab | OpenButton::OpenInTermurionBrowser => {
                                            Act::OpenInTab
                                        }
                                        OpenButton::OpenInExternalBrowser(_) => Act::OpenInBrowser,
                                    };
                                }
                            }
                            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(shown_url)
                                            .small()
                                            .color(ui.visuals().weak_text_color()),
                                    )
                                    .truncate(),
                                );
                            });
                        });
                    },
                );
            }
        });
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            act = Act::Close;
        }
    });
    *close_rect = next_close_rect;
    act
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Rect;
    use std::time::{Duration, Instant};

    fn html(s: &str) -> Kind {
        Kind::Html { html: s.to_string() }
    }
    fn quick(url: &str) -> Kind {
        Kind::QuickLook { url: url.to_string(), browser: None }
    }

    /// Review Focus 3: sizes and the button row (`BASE:363-373`, `WVW:44-73`).
    #[test]
    fn popover_plan_follows_iterm2() {
        let work = Some(Rect { x: 0.0, y: 0.0, w: 1920.0, h: 1040.0 });
        // An HTML popover keeps the requested size after the usual cap and has no button row.
        let size = content_size(&html("<p>x</p>"), (300.0, 200.0), work, 1.0, 8192.0);
        assert_eq!(size, (300.0, 200.0));
        let l = layout(&html("<p>x</p>"), size);
        assert_eq!(l.button, None);
        assert_eq!(l.web_top, 0.0);
        // A hostile size is capped as a text popover's is.
        assert_eq!(content_size(&html(""), (2147483647.0, 2147483647.0), work, 1.0, 8192.0), (1920.0, 1040.0));
        // Quick Look is 800 by 600 with the button at the top (a flipped view) and the page below it.
        assert_eq!(QUICK_LOOK_SIZE, (800.0, 600.0));
        assert_eq!(BUTTON_MARGIN, 8.0);
        let size = content_size(&quick("https://a.b"), (1.0, 1.0), work, 1.0, 8192.0);
        assert_eq!(size, QUICK_LOOK_SIZE, "the requested size is not used for Quick Look");
        let l = layout(&quick("https://a.b"), size);
        let b = l.button.expect("a button row");
        assert_eq!((b.x, b.y), (BUTTON_MARGIN as f32, BUTTON_MARGIN as f32));
        assert_eq!(l.web_top, f64::from(b.y + b.h) + BUTTON_MARGIN, "the web view starts a margin below the button");
        // A small monitor shrinks it.
        let small = Some(Rect { x: 0.0, y: 0.0, w: 640.0, h: 480.0 });
        assert_eq!(content_size(&quick("https://a.b"), (1.0, 1.0), small, 1.0, 8192.0), (640.0, 480.0));
        // Titles.
        assert_eq!(open_in_title(Some("Microsoft Edge")), "Open in Microsoft Edge");
        assert_eq!(open_in_title(None), "Open in Default Browser");
        assert_eq!(open_in_title(Some("")), "Open in Default Browser");
        // A name from the registry is shown without control or bidi characters and is bounded.
        assert_eq!(open_in_title(Some("Br\u{202e}ow\nser")), "Open in Brow ser");
        assert!(open_in_title(Some(&"x".repeat(500))).chars().count() <= "Open in ".len() + 64);
    }


    #[test]
    fn quick_look_follows_iterm2() {
        for ok in ["https://x", "HTTP://x", "http://x", "HtTpS://x/y"] {
            assert!(quick_look_scheme_ok(ok), "{ok}");
        }
        for bad in ["ftp://x", "example.com", "file:///c:/x", "javascript:alert(1)", "", "mailto:a@b", "https", "ms-msdt:id", "data:text/html,x"] {
            assert!(!quick_look_scheme_ok(bad), "{bad}");
        }
        // What the person points at is judged before a view exists: a host, no spaces or controls.
        assert_eq!(quick_look_target("  https://a.b/c  ").as_deref(), Some("https://a.b/c"));
        for bad in ["https://", "https:///x", "https://a b", "https://a\u{7}b", "ftp://a.b", "a.b/c", "https://a.b/\u{202e}x"] {
            assert_eq!(quick_look_target(bad), None, "{bad}");
        }
    }


    /// `CMH:557-558`, `PTYTextView.m:3893-3896`.
    #[test]
    fn quick_look_link_offered_as_iterm2() {
        assert!(quick_look_offered("https://a.b/c", 80));
        assert!(!quick_look_offered("a.b/c", 80));
        let long = format!("https://a.b/{}", "x".repeat(188));
        assert_eq!(long.chars().count(), 200);
        assert!(!quick_look_offered(&long, 80), "not a short selection");
        let hundred = format!("https://a.b/{}", "x".repeat(88));
        assert_eq!(hundred.chars().count(), 100);
        assert!(quick_look_offered(&hundred, 120));
        assert!(!quick_look_offered(&hundred, 80));
        assert!(short_selection(80, 80) && short_selection(81, 120) && !short_selection(121, 120) && !short_selection(81, 80));
        assert!(!quick_look_offered("ftp://a.b/c", 80));
    }


    /// `WVW:189-215`: what the bridge does with a message.
    #[test]
    fn invoke_bridge_follows_iterm2() {
        // No invocation: the callback gets null and "missing invocation" is logged.
        match bridge_call(true, r#"{"callback":"cb"}"#) {
            BridgeCall::Missing { reply, log } => {
                assert_eq!(reply.as_deref(), Some("try { cb(null); } catch(err) { alert('Caught error while sending return value to javascript: ' + err.message + '\\n' + err.stack); }"));
                assert_eq!(log, "missing invocation");
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(bridge_call(true, "{}"), BridgeCall::Missing { reply: None, .. }));
        // With an invocation: a call, the callback kept.
        assert_eq!(
            bridge_call(true, r#"{"invocation":"f(x: 1)","callback":"cb"}"#),
            BridgeCall::Invoke { invocation: "f(x: 1)".into(), callback: Some("cb".into()) }
        );
        assert_eq!(bridge_call(true, r#"{"invocation":"f()"}"#), BridgeCall::Invoke { invocation: "f()".into(), callback: None });
        // A Quick Look or tool view has no delegate: ignored (`WVW:189`).
        assert_eq!(bridge_call(false, r#"{"invocation":"f()","callback":"cb"}"#), BridgeCall::Ignore);
        // The closed set (B5): anything else is ignored.
        for bad in ["not json", r#"{"invocation":"f()","extra":"x"}"#, r#"{"invocation":1}"#, r#"{"invocation":"f()","callback":"a b"}"#, r#"["f()"]"#, r#"{"error":"x"}"#] {
            assert_eq!(bridge_call(true, bad), BridgeCall::Ignore, "{bad}");
        }
    }


    /// P6 and the class ruling: the popover's HTML is served as it is, under its policy as a header,
    /// and only its own document's exact URL may call the bridge (no markup parsing anywhere).
    #[test]
    fn popover_documents_are_served_not_rewritten() {
        let hostile = "<!-- --!><img src=\"https://x.test/p\"><script>fetch('https://x.test')</script><!-- --><!doctype html>";
        let mut d = popover_document(hostile).unwrap();
        let webhost::Answer::Respond { body, headers, .. } = d.answer(d.url()) else { panic!("served") };
        assert_eq!(body, hostile.as_bytes(), "byte for byte: no meta tag, no doctype scan");
        assert!(headers.iter().any(|(k, v)| k == "Content-Security-Policy" && v == POPOVER_CSP));
        assert_eq!(d.answer("https://x.test/p"), webhost::Answer::Block);
        assert_eq!(d.answer("https://x.test/"), webhost::Answer::Block);
        let url = d.url().to_string();
        d.saw_source(&url);
        assert!(d.trusts(&url) && !d.trusts("data:text/html;charset=utf-8,x") && !d.trusts("about:blank"));
    }


    #[test]
    fn bridge_calls_are_rate_limited() {
        let mut l = BridgeLimiter::default();
        let t0 = Instant::now();
        for _ in 0..BRIDGE_PER_SECOND {
            assert!(l.allow(t0));
        }
        assert!(!l.allow(t0), "the 21st in one second");
        assert!(!l.allow(t0 + Duration::from_millis(900)));
        assert!(l.allow(t0 + Duration::from_millis(1100)), "a new second");
    }


    /// The HTML a script supplies is untrusted: it loads nothing and goes nowhere.
    #[test]
    fn popover_html_is_sandboxed() {
        let doc = popover_document("<p>hello</p>").unwrap();
        let webhost::Answer::Respond { body, .. } = doc.answer(doc.url()) else { panic!("served") };
        assert_eq!(body, b"<p>hello</p>");
        for must in ["default-src 'none'", "img-src data:", "style-src 'unsafe-inline'", "form-action 'none'", "base-uri 'none'", "frame-src 'none'", "connect-src 'none'"] {
            assert!(POPOVER_CSP.contains(must), "{must}");
        }
        for never in ["http:", "https:", "'unsafe-eval'", "*"] {
            assert!(!POPOVER_CSP.contains(never), "{never}");
        }
        assert!(popover_document(&"x".repeat(MAX_HTML + 1)).is_err(), "over the bound");
        assert!(popover_document(&"x".repeat(MAX_HTML - 1000)).is_ok());
    }


    /// The semitransient rule reads the foreground window, not winit's focus (the page's child window takes it).
    #[test]
    fn popover_closes_when_it_loses_the_foreground() {
        let mut had = false;
        // Not yet in front: the popover is still being made.
        assert!(!closes_for_foreground(100, &mut had, Some(7)));
        assert!(!had);
        assert!(!closes_for_foreground(100, &mut had, Some(100)), "in front");
        assert!(had);
        assert!(!closes_for_foreground(100, &mut had, Some(100)), "the page's child window has the keyboard; the root is still the popover");
        assert!(!closes_for_foreground(100, &mut had, None), "between windows: asked again next tick");
        assert!(closes_for_foreground(100, &mut had, Some(7)), "another window is in front");
    }


    #[test]
    fn open_in_browser_opens_the_page_it_is_showing() {
        assert_eq!(open_in_url(Some("https://b.c/next"), "https://a.b/"), "https://b.c/next");
        assert_eq!(open_in_url(None, "https://a.b/"), "https://a.b/");
        assert_eq!(open_in_url(Some(""), "https://a.b/"), "https://a.b/");
        assert_eq!(open_in_url(Some("about:blank"), "https://a.b/"), "https://a.b/");
        // What the view says now is judged again before it reaches the shell.
        assert_eq!(open_in_url(Some("file:///C:/Windows/system32/calc.exe"), "https://a.b/"), "https://a.b/");
        assert_eq!(open_in_url(Some("ms-msdt:id"), "https://a.b/"), "https://a.b/");
    }

    #[test]
    fn hover_previews_never_send_cookies() {
        let kind = Kind::BrowserQuickLook { url: "https://example.com".into(), hover: true, buttons: Vec::new() };
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let al = crate::quick_look_hover::Allowlist::new(&["example.com"], false);
        let (store, setup) = popover_store_and_setup(&kind, "", Some(al), Some(flag));
        assert_eq!(store, webhost::Store::Default, "hover never uses persistent Store::Browser");
        assert!(setup.in_private, "hover previews always run InPrivate with a throwaway store");
        assert!(setup.suppress_interruptions.is_some());
        assert!(setup.hover_allowlist.is_some());
        assert_eq!(setup.allowed_schemes, Some(vec!["http".to_string(), "https".to_string()]));
    }

    #[test]
    fn engine_previews_share_sign_ins_except_on_hover() {
        assert_eq!(engine_selector(false, true), QuickLookEngine::Legacy);
        assert_eq!(engine_selector(true, false), QuickLookEngine::Legacy);
        assert_eq!(engine_selector(true, true), QuickLookEngine::Browser);

        let deliberate = Kind::BrowserQuickLook { url: "https://example.com".into(), hover: false, buttons: Vec::new() };
        let (store, setup) = popover_store_and_setup(&deliberate, "", None, None);
        assert_eq!(store, webhost::Store::Browser, "deliberate browser-engine Quick Look shares persistent browser store");
        assert!(!setup.in_private);
        assert!(setup.new_windows);

        let hover = Kind::BrowserQuickLook { url: "https://example.com".into(), hover: true, buttons: Vec::new() };
        let (hover_store, hover_setup) = popover_store_and_setup(&hover, "", None, None);
        assert_eq!(hover_store, webhost::Store::Default);
        assert!(hover_setup.in_private, "hover stays isolated even when browser engine is enabled");
    }

    #[test]
    fn quick_look_browser_engine_available_where_browser_is() {
        let avail = crate::platform::browser::available().map_err(|e| e.to_string());
        if matches!(crate::platform::OS_NAME, "Windows" | "macOS") {
            assert!(avail.is_ok(), "Windows and macOS always have a browser engine");
        }
        if avail.is_ok() {
            assert_eq!(engine_selector(true, true), QuickLookEngine::Browser);
            assert_eq!(engine_row_note(avail.clone(), true, true), None);
            assert!(engine_row_note(avail, false, true).is_some_and(|n| n.contains("Enable browser-style profiles")));
        } else {
            let err = avail.clone().unwrap_err();
            assert!(err.starts_with("Browser is not available on ") && err.ends_with(" yet"), "{err}");
            assert_eq!(engine_selector(true, false), QuickLookEngine::Legacy);
            assert_eq!(engine_row_note(avail, true, false), Some(err));
        }
    }

    #[test]
    fn open_buttons_follow_iterm2() {
        // When links open in built-in browser: Open in Window, Open in Tab, Open in <browser>
        let b1 = open_buttons(true, false, Some("Firefox"), true, true);
        assert_eq!(
            b1.iter().map(OpenButton::title).collect::<Vec<_>>(),
            ["Open in Window", "Open in Tab", "Open in Firefox"]
        );
        // External browser omitted if Termurion is already the external browser.
        let b2 = open_buttons(true, true, Some("Termurion"), true, true);
        assert_eq!(b2.iter().map(OpenButton::title).collect::<Vec<_>>(), ["Open in Window", "Open in Tab"]);
        // When links open in external browser, and built-in browser is available:
        let b3 = open_buttons(false, false, Some("Safari"), true, true);
        assert_eq!(
            b3.iter().map(OpenButton::title).collect::<Vec<_>>(),
            ["Open in Safari", "Open in Termurion Browser"]
        );
        // When built-in browser is off/unavailable:
        let b4 = open_buttons(false, false, None, false, true);
        assert_eq!(b4.iter().map(OpenButton::title).collect::<Vec<_>>(), ["Open in Default Browser"]);
    }
}
