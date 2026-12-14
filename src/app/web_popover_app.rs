//! Web popovers on the App (milestone 13x, Task 3): a status bar component's HTML popover and URL
//! Quick Look. One popover at a time, app-wide (it goes with its pane, or when it loses the
//! foreground). The window is a popup that is never registered as a terminal window; its view is
//! made when the Default environment exists. What a page posts is judged by `web_popover`'s closed
//! set and only from the popover's own document (P6); every COM callback is the host's, behind its
//! unwind guard.

use std::time::{Duration, Instant};

use super::*;
use crate::api_vars::Values;
use crate::expr::{Failure, Value};
use crate::script_eval::Timeout;
use crate::platform::browser::{self as popover_host, WebPopover};
use crate::web_popover::{self, Act, Kind};
use crate::webhost::{self, Event, Runtime, ViewId};
use crate::platform::browser::WebView;

/// How long a popover waits for its environment before it gives up.
const VIEW_WAIT: Duration = Duration::from_secs(15);

/// What an answered invocation does for the page (`WVW:237-268`, `BASE:433-436`).
#[derive(Debug, PartialEq)]
pub(super) enum BridgeAnswer {
    /// Run this in the page.
    Script(String),
    /// Log this to the connection that hosts the function.
    Log(String),
}

/// A success runs the callback with the value as JSON; a failure, or a missing callback, is logged.
pub(super) fn bridge_answer(callback: &str, r: &Result<Value, Failure>) -> BridgeAnswer {
    match r {
        Err(f) => BridgeAnswer::Log(f.reason.clone()),
        Ok(_) if callback.is_empty() => BridgeAnswer::Log("missing callback".to_string()),
        Ok(v) => BridgeAnswer::Script(webhost::return_script(callback, &crate::expr::json_text(v))),
    }
}

/// What an external protocol a popover's page asked for does (B4).
#[derive(Debug, PartialEq)]
pub(super) enum ExternalRun {
    Nothing,
    /// A web or mail link: opened by the system.
    Open(String),
    /// Refused: the text to show.
    Notice(String),
}

/// The view always cancels an external protocol; the app opens it only for a person's gesture and
/// only through `semantic::guard_open` (http, https, mailto, ftp).
pub(super) fn external_uri_run(url: &str, user: bool) -> ExternalRun {
    if !user {
        return ExternalRun::Nothing;
    }
    match crate::semantic::guard_open(url, false) {
        crate::semantic::Run::Open(t) => ExternalRun::Open(t),
        crate::semantic::Run::Blocked(why) => ExternalRun::Notice(why),
        _ => ExternalRun::Notice(format!("Termurion does not open {}: links.", webhost::scheme_of(url))),
    }
}

impl App {
    /// Whether a status bar component's HTML can be shown in a web popover: the runtime exists and
    /// the HTML is within the bound (else the text popover, with a log line for a large one).
    pub(super) fn web_popover_possible(&self, html: &str) -> bool {
        if self.web_runtime() == Runtime::Missing {
            return false;
        }
        match web_popover::popover_document(html) {
            Ok(_) => true,
            Err(why) => {
                // `why` is one of popover_document's fixed reasons, never the HTML.
                crate::dlog!("webhost: {}; showing the plain popover", why);
                false
            }
        }
    }

    /// The popover is anchored in the current window (its session is one of this window's panes).
    fn popover_in_current_window(&self) -> bool {
        self.web_popover.as_ref().and_then(|(p, _)| *p).is_some_and(|pane| self.tabs.iter().any(|t| t.layout.panes().contains(&pane)))
    }

    /// The window was made again: a popover anchored on it closes (its anchor is gone). A Quick
    /// Look is the person's own pointer and stays; its parent is its own window, never this one.
    pub(super) fn popovers_remade(&mut self, _new_hwnd: isize) {
        if self.popover_in_current_window() {
            self.close_web_popover();
        }
    }

    /// The window is closing: a popover anchored on it closes with it.
    pub(super) fn popovers_window_closing(&mut self, _hwnd: isize) {
        if self.popover_in_current_window() {
            self.close_web_popover();
        }
    }

    /// Opens a popover (replacing any open one) of `kind` at `size` points with its bottom
    /// centered on `at` (screen pixels). `pane` is the session whose scope the bridge runs in.
    pub(super) fn open_web_popover(&mut self, pane: Option<PaneId>, kind: Kind, size: (f64, f64), at: (f64, f64), event_loop: &ActiveEventLoop) {
        self.open_web_popover_with_focus(pane, kind, size, at, true, event_loop);
    }

    fn open_web_popover_with_focus(&mut self, pane: Option<PaneId>, kind: Kind, size: (f64, f64), at: (f64, f64), focus: bool, event_loop: &ActiveEventLoop) {
        self.close_web_popover();
        self.text_popover = None;
        let work = self.monitor_rects().map(|(w, _)| w);
        let scale = f64::from(self.scale());
        let Some(g) = self.gpu.as_ref() else { return };
        let size = web_popover::content_size(&kind, size, work, scale, f64::from(g.win.max_texture_side()));
        match WebPopover::open(event_loop, &g.shared(), kind, size, at, work, focus) {
            Ok(p) => self.web_popover = Some((pane, p)),
            Err(e) => {
                self.quick_look_suppress = None;
                self.quick_look_hover_opened = false;
                self.banners.set("window", format!("Could not open the window: {e}"));
            }
        }
    }

    pub(super) fn close_web_popover(&mut self) {
        self.web_popover = None;
        self.quick_look_suppress = None;
        if std::mem::take(&mut self.quick_look_hover_opened) {
            self.ql_hover.preview_closed();
            self.redraw();
        }
    }

    fn quick_look_open_buttons(&self) -> Vec<web_popover::OpenButton> {
        let (allowed, _) = self.browser_gate();
        let links_in_builtin = allowed && self.saved_choice(crate::browser::OPEN_LINKS_ID) == Some(1);
        let ext_name = popover_host::default_browser_name();
        web_popover::open_buttons(
            links_in_builtin,
            false,
            ext_name.as_deref(),
            self.globals.bool("BrowserProfiles"),
            crate::platform::browser::available().is_ok() && self.web_runtime() != Runtime::Missing,
        )
    }

    /// Quick Look of `url` (`ARC:976-994`) at `at` (screen pixels). Without the runtime, or for a
    /// URL Quick Look may not show, the link opens in the default app as before.
    pub(super) fn quick_look_url(&mut self, url: &str, at: (f64, f64), event_loop: &ActiveEventLoop) {
        // Only an http or https URL with a host is ever shown or opened here.
        let Some(url) = web_popover::quick_look_target(url) else { return };
        if self.web_runtime() == Runtime::Missing {
            match external_uri_run(&url, true) {
                ExternalRun::Open(t) => {
                    if let Err(e) = super::semantic_ui::shell_open(&t, false) {
                        self.banners.set("action", format!("Could not open {t}: {e}"));
                    }
                }
                ExternalRun::Notice(n) => self.banners.set("action", n),
                ExternalRun::Nothing => {}
            }
            return;
        }
        let kind = match web_popover::engine_selector(self.globals.bool(crate::quick_look_hover::USES_BROWSER_ENGINE_KEY), self.browser_gate().0) {
            web_popover::QuickLookEngine::Legacy => Kind::QuickLook { url, browser: popover_host::default_browser_name() },
            web_popover::QuickLookEngine::Browser => Kind::BrowserQuickLook { url, hover: false, buttons: self.quick_look_open_buttons() },
        };
        self.open_web_popover(None, kind, web_popover::QUICK_LOOK_SIZE, at, event_loop);
    }

    /// Opens a hover-triggered Quick Look preview (always InPrivate, non-focus-stealing,
    /// suppressed until clicked). Returns false if a deliberate preview is open or refused.
    pub(super) fn quick_look_hover_open(&mut self, pane: PaneId, url: &str, at: (f64, f64), event_loop: &ActiveEventLoop) -> bool {
        if self.web_runtime() == Runtime::Missing || !self.app_active {
            return false;
        }
        if self.web_popover.is_some() && !self.quick_look_hover_opened {
            return false;
        }
        let Some(url) = web_popover::quick_look_target(url) else { return false };
        let allowlist = crate::quick_look_hover::Allowlist::from_globals(&self.globals);
        if !allowlist.allows(&url) {
            return false;
        }
        let suppress = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let kind = Kind::BrowserQuickLook { url, hover: true, buttons: self.quick_look_open_buttons() };
        self.open_web_popover_with_focus(Some(pane), kind, web_popover::QUICK_LOOK_SIZE, at, false, event_loop);
        if self.web_popover.is_some() {
            self.quick_look_suppress = Some(suppress);
            self.quick_look_hover_opened = true;
            true
        } else {
            false
        }
    }

    fn quick_look_user_interacted(&mut self) {
        if let Some(flag) = &self.quick_look_suppress {
            flag.store(false, std::sync::atomic::Ordering::SeqCst);
        }
        if let Some((_, p)) = &self.web_popover
            && let Some(v) = p.view()
        {
            v.allow_script_dialogs();
        }
        self.ql_hover.preview_clicked();
    }

    /// The pointer in screen pixels.
    pub(super) fn pointer_screen(&self) -> (f64, f64) {
        let origin = self.gpu.as_ref().and_then(|g| g.window.inner_position().ok()).unwrap_or_default();
        (f64::from(origin.x) + f64::from(self.cursor.0), f64::from(origin.y) + f64::from(self.cursor.1))
    }

    /// Makes the popover's view once the environment exists; closes the popover that waited too
    /// long, and the one that lost the foreground. Called from `web_tick`.
    pub(super) fn web_popover_tick(&mut self) {
        let Some((_, p)) = self.web_popover.as_mut() else { return };
        if p.lost_foreground() {
            self.close_web_popover();
            return;
        }
        if p.has_view() {
            let _ = p.tick();
            return;
        }
        if p.age() > VIEW_WAIT {
            crate::dlog!("webhost: a popover's web view did not start in time");
            self.banners.set("window", "The WebView2 Runtime did not start the popover.");
            self.close_web_popover();
            return;
        }
        let Some(hwnd) = p.hwnd() else { return };
        let kind = p.kind().clone();
        let bounds = webhost::physical_bounds(p.web_rect());
        let id = self.next_view_id();
        let sink = self.web_envs.sink();
        let ua = self.globals.string("WebUserAgent");
        let setup = match &kind {
            Kind::Html { .. } => popover_host::html_setup(),
            Kind::QuickLook { .. } => popover_host::quick_look_setup(&ua),
            Kind::BrowserQuickLook { hover: false, .. } => popover_host::browser_quick_look_setup(&ua),
            Kind::BrowserQuickLook { hover: true, .. } => popover_host::hover_quick_look_setup(
                &ua,
                crate::quick_look_hover::Allowlist::from_globals(&self.globals),
                self.quick_look_suppress.clone().unwrap_or_else(|| std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true))),
            ),
        };
        let Some(env) = self.web_env(web_popover::popover_store(&kind)) else { return };
        let view = WebView::create(env, hwnd, id, bounds, setup, sink);
        // A script's HTML is served by the host's one function on Termurion's own origin, never loaded
        // with NavigateToString; Quick Look is the page the person pointed at.
        let mut served = None;
        match &kind {
            Kind::Html { html } => match web_popover::popover_document(html) {
                Ok(doc) => {
                    view.navigate_termurion(doc.url());
                    served = Some(doc);
                }
                Err(_) => {
                    self.close_web_popover();
                    return;
                }
            },
            Kind::QuickLook { url, .. } | Kind::BrowserQuickLook { url, .. } => view.navigate(url),
        }
        if let Some((_, p)) = self.web_popover.as_mut() {
            p.attach(view, id);
            if let Some(doc) = served {
                p.set_doc(doc);
            }
        }
        self.redraw();
    }

    /// Events of the popover's window. False for other windows.
    pub(super) fn web_popover_event(&mut self, window: WindowId, event: &WindowEvent) -> bool {
        let Some((pane, p)) = self.web_popover.as_mut().filter(|(_, p)| p.id() == window) else { return false };
        let pane = *pane;
        let act = p.event(event);
        let target = p.open_in_target();
        let rect = p.screen_rect();
        match act {
            Act::Keep => {}
            Act::Close => self.close_web_popover(),
            Act::PointerEntered => self.ql_hover.pointer_entered_preview(),
            Act::PointerLeft => {
                let still_inside = rect.is_some_and(|(l, t, r, b)| {
                    super::mouse_ui::pointer_screen().is_some_and(|(px, py)| px >= l as f64 && px <= r as f64 && py >= t as f64 && py <= b as f64)
                });
                if still_inside {
                    self.ql_hover.pointer_entered_preview();
                } else {
                    self.ql_hover.pointer_left_preview(Instant::now(), false);
                }
            }
            Act::Interacted => self.quick_look_user_interacted(),
            Act::OpenInBrowser => {
                // Judged again, by the one judge: what the view says now reaches the shell only as
                // http or https (`guard_open`), and only for a person's click.
                if let Some(target) = target.filter(|t| web_popover::quick_look_scheme_ok(t)) {
                    match external_uri_run(&target, true) {
                        ExternalRun::Open(t) => {
                            if let Err(e) = super::semantic_ui::shell_open(&t, false) {
                                self.banners.set("action", format!("Could not open {t}: {e}"));
                            }
                        }
                        ExternalRun::Notice(n) => self.banners.set("action", n),
                        ExternalRun::Nothing => {}
                    }
                }
            }
            Act::OpenInTab | Act::OpenInWindow => {
                let style = if act == Act::OpenInWindow { crate::browser::Style::Window } else { crate::browser::Style::Tab };
                if let Some(target) = target.and_then(|t| web_popover::quick_look_target(&t)) {
                    if self.browser_gate().0 {
                        self.open_url_in_browser(&target, style, pane);
                    } else if let ExternalRun::Open(t) = external_uri_run(&target, true)
                        && let Err(e) = super::semantic_ui::shell_open(&t, false)
                    {
                        self.banners.set("action", format!("Could not open {t}: {e}"));
                    }
                }
            }
        }
        true
    }

    /// The popover's view failed: it closes with a notice.
    fn web_popover_failed(&mut self) {
        crate::rlog!("webhost: a popover's web view failed");
        self.banners.set("window", "The popover's web view could not be shown.");
        self.close_web_popover();
    }

    /// A popover view's event. True when the view is the popover's (the event is consumed).
    pub(super) fn web_popover_view_event(&mut self, event: &Event) -> bool {
        let view = event.view();
        let Some((_, p)) = self.web_popover.as_mut().filter(|(_, p)| p.view_id() == view && view != 0) else { return false };
        match event {
            Event::Source(_, url) => p.set_current(url),
            // Every request of the view goes to the one serving function: the document, or 403.
            Event::Request { token, url, .. } => p.answer(*token, url),
            Event::Message { json, source, .. } => {
                if p.trusts(source) && p.limiter.allow(Instant::now()) {
                    let json = json.clone();
                    self.web_invoke(view, &json);
                }
            }
            // The one script this module runs is the callback; its failure text is the page's, so only its size is kept.
            Event::ScriptDone { json: Err(e), .. } => {
                let n = e.len();
                crate::dlog!("webhost: popover callback failed (error length {})", n);
            }
            Event::Key { vk: 0x1B, .. } => self.close_web_popover(),
            Event::Failed(..) => self.web_popover_failed(),
            // A process the runtime recovers on its own (a utility process) leaves the popover open.
            Event::ProcessFailed { kind, .. } if crate::webhost::failure_action(*kind) != crate::webhost::FailAction::Log => {
                let store = web_popover::popover_store(p.kind());
                self.web_view_lost(store, *kind);
                self.web_popover_failed();
            }
            Event::Focus(_, true) => {
                if p.is_foreground() {
                    self.quick_look_user_interacted();
                }
            }
            Event::Focus(_, false) => {
                if p.lost_foreground() {
                    self.close_web_popover();
                }
            }
            Event::NewWindow { url, .. } => {
                let suppressed = self.quick_look_suppress.as_ref().is_some_and(|f| f.load(std::sync::atomic::Ordering::SeqCst));
                if !suppressed
                    && let Some(target) = web_popover::quick_look_target(url)
                    && let Some(v) = p.view()
                {
                    v.navigate(&target);
                }
            }
            // An external protocol, or a link the person clicked that the view refused: both are
            // opened only on a person's gesture and only through `guard_open`.
            Event::ExternalUri { url, user, .. } | Event::Refused { url, user, .. } => {
                let suppressed = self.quick_look_suppress.as_ref().is_some_and(|f| f.load(std::sync::atomic::Ordering::SeqCst));
                if !suppressed {
                    match external_uri_run(url, *user) {
                        ExternalRun::Open(t) => {
                            if let Err(e) = super::semantic_ui::shell_open(&t, false) {
                                self.banners.set("action", format!("Could not open {t}: {e}"));
                            }
                        }
                        ExternalRun::Notice(n) => self.banners.set("action", n),
                        ExternalRun::Nothing => {}
                    }
                }
            }
            _ => {}
        }
        true
    }

    /// The bridge (`WVW:189-215`): a page's `iterm2Invoke` message, already known to come from the
    /// popover's own document. A call runs in the component's session scope with no timeout and
    /// side effects on; the answer goes back through `web_invoke_answered`.
    pub(super) fn web_invoke(&mut self, view: ViewId, json: &str) {
        let Some((pane, p)) = self.web_popover.as_ref().filter(|(_, p)| p.view_id() == view) else { return };
        let pane = *pane;
        match web_popover::bridge_call(matches!(p.kind(), Kind::Html { .. }), json) {
            web_popover::BridgeCall::Ignore => {}
            web_popover::BridgeCall::Missing { reply, log } => {
                if let (Some(js), Some(v)) = (reply, p.view()) {
                    v.execute_script(&js, 1);
                }
                self.script_log(None, log.to_string());
            }
            web_popover::BridgeCall::Invoke { invocation, callback } => {
                let Some(pane) = pane else { return };
                let signature = crate::expr::parse_calls(&invocation).ok().and_then(|c| c.first().map(|c| c.signature())).unwrap_or_default();
                let callback = callback.unwrap_or_default();
                let scope = script_ui::ScopeSpec::Session { pane, frame: Values::new() };
                self.invoke(&invocation, scope, Timeout::Never, true, script_ui::Origin::WebView { view, callback, signature });
            }
        }
    }

    /// An invocation the bridge started finished.
    pub(super) fn web_invoke_answered(&mut self, view: ViewId, callback: &str, signature: &str, r: Result<Value, Failure>) {
        match bridge_answer(callback, &r) {
            BridgeAnswer::Log(text) => {
                let owner = self.api_fns.owner(signature);
                self.script_log(owner, text);
            }
            BridgeAnswer::Script(js) => {
                // The popover may be gone, or another one may have replaced it.
                if let Some(v) = self.web_popover.as_ref().filter(|(_, p)| p.view_id() == view).and_then(|(_, p)| p.view()) {
                    v.execute_script(&js, 1);
                }
            }
        }
    }

    pub(super) fn quick_look_hover_bar(&mut self, _pane: PaneId, id: &str, button: Option<&str>) -> bool {
        if id != crate::quick_look_hover::OFFER_BAR_ID {
            return false;
        }
        match button {
            Some(b) if b.starts_with("Allow ") => {
                if let Some(domain) = b.strip_prefix("Allow ") {
                    crate::quick_look_hover::Allowlist::save_domain(&mut self.globals, domain);
                    self.globals_changed(true);
                }
            }
            Some("Don\u{2019}t Ask Again") | Some("Don't Ask Again") => {
                self.globals.set(crate::quick_look_hover::NEVER_OFFER_KEY, toml::Value::Boolean(true));
                self.globals_changed(true);
            }
            _ => {}
        }
        true
    }

    pub(super) fn ql_hover_pointer_moved(&mut self) {
        use crate::quick_look_hover::{HoverMode, ImmediateLookup};
        if self.ql_hover.mode() == HoverMode::Off && !self.ql_hover.is_open() {
            return;
        }
        let mods = self.pointer_mods();
        let window_active = self.focused && self.app_active;
        let has_deliberate = self.web_popover.is_some() && !self.quick_look_hover_opened;
        if has_deliberate {
            if self.ql_hover.next_deadline().is_some() {
                self.ql_hover.pointer_moved(Instant::now(), None, mods.cmd, mods.alt, window_active, true, |_, _| {
                    ImmediateLookup::NoLink { range: None }
                });
            }
            return;
        }
        let hover_possible = match self.ql_hover.mode() {
            HoverMode::Off => false,
            HoverMode::Hover => window_active,
            HoverMode::CommandHover => window_active && mods.cmd && !mods.alt,
        };
        if !hover_possible && !self.ql_hover.is_open() && self.ql_hover.next_deadline().is_none() && self.ql_hover.cue().is_none() {
            return;
        }
        let cell_info = self.ql_hover_cell();
        let target = cell_info.map(|(pane, cursor, _, cell)| (pane, cursor, cell));
        let point = cell_info.map(|(_, _, pt, _)| pt);
        let before_cue = self.ql_hover.cue().cloned();
        let instant = Instant::now();
        let includes_plain = self.ql_hover.includes_plain_text_urls();
        let panes = &self.panes;
        self.ql_hover.pointer_moved(instant, target, mods.cmd, mods.alt, window_active, false, |pane, _| {
            let Some(point) = point else { return ImmediateLookup::NoLink { range: None } };
            let Some(p) = panes.get(&pane) else { return ImmediateLookup::NoLink { range: None } };
            let screen = p.screen();
            let grid = screen.term().grid();
            let Some(link) = grid[point].hyperlink() else {
                return if includes_plain {
                    ImmediateLookup::Unknown
                } else {
                    ImmediateLookup::NoLink { range: None }
                };
            };
            let range = osc8_match(&screen, point, link.id());
            match web_popover::quick_look_target(link.uri()) {
                Some(url) => ImmediateLookup::Link { url, range },
                None => ImmediateLookup::NoLink { range: Some(range) },
            }
        });
        if self.ql_hover.cue() != before_cue.as_ref() {
            self.redraw();
        }
    }

    pub(super) fn ql_hover_modifiers_changed(&mut self) {
        use crate::quick_look_hover::HoverMode;
        if self.ql_hover.mode() == HoverMode::Off && !self.ql_hover.is_open() {
            return;
        }
        let mods = self.pointer_mods();
        self.ql_hover.modifiers_changed(mods.cmd, mods.alt);
        if self.ql_hover.mode() == HoverMode::CommandHover && mods.cmd && !mods.alt {
            self.ql_hover_pointer_moved();
        }
    }

    pub(super) fn ql_hover_cursor_left(&mut self) {
        if !self.ql_hover.is_open() && self.ql_hover.next_deadline().is_none() && self.ql_hover.cue().is_none() {
            return;
        }
        let in_popover = self.web_popover.as_ref().and_then(|(_, p)| p.screen_rect()).is_some_and(|(l, t, r, b)| {
            super::mouse_ui::pointer_screen().is_some_and(|(px, py)| px >= l as f64 && px <= r as f64 && py >= t as f64 && py <= b as f64)
        });
        if in_popover {
            self.ql_hover.pointer_entered_preview();
        } else {
            if let Some(crate::quick_look_hover::HoverEvent::ClosePreview) = self.ql_hover.cursor_left(Instant::now()) {
                self.close_web_popover();
            }
            self.redraw();
        }
    }

    pub(super) fn ql_hover_deactivated(&mut self) {
        let in_popover = self.web_popover.as_ref().is_some_and(|(_, p)| p.is_foreground());
        if in_popover {
            return;
        }
        let before = self.ql_hover.cue().is_some();
        if let Some(crate::quick_look_hover::HoverEvent::ClosePreview) = self.ql_hover.deactivated() {
            self.close_web_popover();
        } else if before {
            self.redraw();
        }
    }

    pub(super) fn ql_hover_tick(&mut self, event_loop: &ActiveEventLoop) -> Option<Instant> {
        if self.ql_hover.next_deadline().is_none() {
            return None;
        }
        let before_cue = self.ql_hover.cue().cloned();
        let events = self.ql_hover.tick(Instant::now());
        for ev in events {
            self.handle_ql_hover_event(ev, event_loop);
        }
        if self.ql_hover.cue() != before_cue.as_ref() {
            self.redraw();
        }
        self.ql_hover.next_deadline()
    }

    fn handle_ql_hover_event(&mut self, ev: crate::quick_look_hover::HoverEvent, event_loop: &ActiveEventLoop) {
        use crate::quick_look_hover::{HoverEvent, NEVER_OFFER_KEY, OFFER_BAR_ID};
        match ev {
            HoverEvent::NeedResolve { pane, point, for_cue, generation } => {
                let (url, range) = self.ql_full_resolve(pane, point);
                if let Some(next_ev) = self.ql_hover.finish_resolve(generation, pane, point, for_cue, url, range) {
                    self.handle_ql_hover_event(next_ev, event_loop);
                }
            }
            HoverEvent::OpenPreview { pane, url, point, range } => {
                let origin = self.gpu.as_ref().and_then(|g| g.window.inner_position().ok()).unwrap_or_default();
                let at = (f64::from(origin.x) + f64::from(point.0), f64::from(origin.y) + f64::from(point.1));
                if self.quick_look_hover_open(pane, &url, at, event_loop) {
                    self.ql_hover.mark_preview_opened(pane, url, range);
                }
            }
            HoverEvent::ClosePreview => {
                let in_popover = self.web_popover.as_ref().and_then(|(_, p)| p.screen_rect()).is_some_and(|(l, t, r, b)| {
                    super::mouse_ui::pointer_screen().is_some_and(|(px, py)| px >= l as f64 && px <= r as f64 && py >= t as f64 && py <= b as f64)
                });
                if in_popover {
                    self.ql_hover.pointer_entered_preview();
                } else {
                    self.close_web_popover();
                }
            }
            HoverEvent::DeclinedLink { pane, url } => {
                if let Some(domain) = self.ql_hover_offers.should_offer(&url, self.globals.bool(NEVER_OFFER_KEY)) {
                    let msg = format!("Links to {domain} don\u{2019}t preview on hover because it isn\u{2019}t one of your allowed domains.");
                    let allow = format!("Allow {domain}");
                    self.ask(pane, OFFER_BAR_ID, &msg, &[&allow, "Don\u{2019}t Ask Again"], true);
                }
            }
        }
    }

    fn ql_hover_cell(&self) -> Option<(PaneId, (f32, f32), alacritty_terminal::index::Point, crate::quick_look_hover::HoverCell)> {
        if !matches!(self.drag, Drag::None) {
            return None;
        }
        let (x, y) = self.cursor;
        let (pane, rect) = self.pane_at(x, y)?;
        if self.is_browser_pane(pane) {
            return None;
        }
        let (col, row, _) = self.cell_at(pane, rect, x, y);
        let point = self.grid_point(pane, col, row);
        let screen = self.panes.get(&pane)?.screen();
        Some((pane, (x, y), point, hover_cell_for_screen(&screen, pane, point)))
    }

    pub(super) fn ql_hover_target(&self) -> Option<(PaneId, (f32, f32), crate::quick_look_hover::HoverCell)> {
        self.ql_hover_cell().map(|(pane, cursor, _, cell)| (pane, cursor, cell))
    }

    fn ql_full_resolve(&self, pane: PaneId, cursor: (f32, f32)) -> (Option<String>, Option<crate::find::Match>) {
        let Some(tab) = self.tabs.get(self.active) else { return (None, None) };
        let Some((_, rect)) = self.visible(tab).into_iter().find(|(id, _)| *id == pane) else {
            return (None, None);
        };
        let (col, row, _) = self.cell_at(pane, rect, cursor.0, cursor.1);
        let point = self.grid_point(pane, col, row);
        let Some((_, target, cells)) = self.target_at(pane, point) else {
            return (None, None);
        };
        let (is_osc8, raw) = match &target {
            crate::semantic::Target::Link(u) => (true, u.as_str()),
            crate::semantic::Target::Url(u) => (false, u.as_str()),
            _ => return (None, None),
        };
        if !crate::quick_look_hover::should_hover_preview(is_osc8, self.ql_hover.includes_plain_text_urls()) {
            return (None, None);
        }
        match web_popover::quick_look_target(raw) {
            Some(url) => (Some(url), Some(cells)),
            None => (None, None),
        }
    }
}

fn hover_cell_for_screen(screen: &crate::screen::Screen, pane: PaneId, point: alacritty_terminal::index::Point) -> crate::quick_look_hover::HoverCell {
    let pos = super::find_ui::to_pos(screen, point);
    crate::quick_look_hover::HoverCell {
        pane,
        line: pos.row as i32,
        col: pos.col,
        alt_screen: screen.alt_screen(),
    }
}

fn osc8_match(screen: &crate::screen::Screen, point: alacritty_terminal::index::Point, link_id: &str) -> crate::find::Match {
    use alacritty_terminal::grid::Dimensions;
    let grid = screen.term().grid();
    let cols = grid.columns();
    let at = super::find_ui::to_pos(screen, point);
    let mut start_col = point.column.0;
    while start_col > 0 {
        let prev = alacritty_terminal::index::Point::new(point.line, alacritty_terminal::index::Column(start_col - 1));
        if grid[prev].hyperlink().is_some_and(|h| h.id() == link_id) {
            start_col -= 1;
        } else {
            break;
        }
    }
    let mut end_col = point.column.0;
    while end_col + 1 < cols {
        let next = alacritty_terminal::index::Point::new(point.line, alacritty_terminal::index::Column(end_col + 1));
        if grid[next].hyperlink().is_some_and(|h| h.id() == link_id) {
            end_col += 1;
        } else {
            break;
        }
    }
    crate::find::Match {
        start: crate::find::Pos { row: at.row, col: start_col },
        end: crate::find::Pos { row: at.row, col: end_col },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expr::Failure;
    use serde_json::json;

    /// `WVW:211-215`, `BASE:433-436`: a success runs the callback in the page; a failure is logged.
    #[test]
    fn bridge_answers_follow_iterm2() {
        let ok: Result<serde_json::Value, Failure> = Ok(json!({"a": 1}));
        assert_eq!(bridge_answer("cb", &ok), BridgeAnswer::Script(crate::webhost::return_script("cb", r#"{"a":1}"#)));
        let err: Result<serde_json::Value, Failure> = Err(Failure::plain("no such function"));
        assert_eq!(bridge_answer("cb", &err), BridgeAnswer::Log("no such function".to_string()));
        // No callback to answer: the value cannot be returned (`WVW:225-231`).
        assert_eq!(bridge_answer("", &ok), BridgeAnswer::Log("missing callback".to_string()));
    }

    /// B4: an external protocol a Quick Look page or redirect asked for is handled by the one guard.
    #[test]
    fn external_uris_go_through_the_guard() {
        assert_eq!(external_uri_run("mailto:a@b.c", true), ExternalRun::Open("mailto:a@b.c".to_string()));
        assert_eq!(external_uri_run("https://a.b/", true), ExternalRun::Open("https://a.b/".to_string()));
        assert_eq!(external_uri_run("mailto:a@b.c", false), ExternalRun::Nothing, "only a person's gesture");
        for bad in ["ms-msdt:id", "search-ms:query=x", "ms-officecmd:x", "file:///C:/Windows/system32/calc.exe", "file://srv/share/x", "ssh://host"] {
            match external_uri_run(bad, true) {
                ExternalRun::Notice(n) => assert!(n.contains("Termurion"), "{bad}: {n}"),
                other => panic!("{bad}: {other:?}"),
            }
        }
    }

    /// Review fix (Task 3, Important 2 and Minor 3): a link a person clicks in a popover is refused
    /// by the view and offered to the app, which opens it only through `guard_open`; "Open in" and
    /// the no-runtime Quick Look fallback ask the same judge.
    #[test]
    fn popover_links_and_open_in_go_through_guard_open() {
        let me = include_str!("web_popover_app.rs");
        let prod = &me[..me.find("#[cfg(test)]\nmod tests").unwrap()];
        let arm = &prod[prod.find("fn web_popover_view_event").unwrap()..];
        let arm = &arm[..arm.find("\n    }\n").unwrap()];
        assert!(arm.contains("Event::Refused"), "the refused click is routed");
        assert!(arm.contains("external_uri_run(url, *user)"));
        let open = &prod[prod.find("fn web_popover_event").unwrap()..];
        let open = &open[..open.find("\n    }\n").unwrap()];
        assert!(open.contains("external_uri_run(") && !open.contains("shell_open(&target"), "Open in asks guard_open");
        let ql = &prod[prod.find("fn quick_look_url").unwrap()..];
        let ql = &ql[..ql.find("\n    }\n").unwrap()];
        assert!(ql.contains("external_uri_run("), "the fallback asks guard_open");
        let host = include_str!("../webhost_win.rs");
        // The production part only: the probe harness records the event too.
        let host = &host[..host.find("#[cfg(test)]\nmod tests").unwrap()];
        assert_eq!(host.matches("Event::Refused").count(), 1, "one place posts it");
        assert!(host.find("refused_click(").unwrap() < host.find("Event::Refused").unwrap());
        assert_eq!(external_uri_run("https://a.example/x", true), ExternalRun::Open("https://a.example/x".to_string()));
        assert!(matches!(external_uri_run("file:///C:/x.html", true), ExternalRun::Notice(_)));
    }

    /// The popover's state is app-wide, its windows are not terminal windows (13w seam S9), and
    /// the pieces the brief names exist.
    #[test]
    fn popovers_are_app_wide_and_not_terminal_windows() {
        let swap = include_str!("windows_ui.rs");
        assert!(!swap.contains("web_popover"), "not per window");
        let m = include_str!("mod.rs");
        assert!(m.contains("web_popover: Option<(Option<PaneId>, crate::platform::browser::WebPopover)>"));
        assert!(m.contains("self.web_popover_event(id, &event)"), "the window-event chain");
        let me = include_str!("web_popover_app.rs");
        let prod = &me[..me.find("#[cfg(test)]\nmod tests").unwrap()];
        assert!(!prod.contains("registry"), "a popover is never registered as a terminal window");
        // 13w's taskbar badge loop reads only terminal windows (the current one and the parked
        // ones), so a popover, Quick Look or the icon rasterizer window never gets a badge.
        let b = include_str!("bell_ui.rs");
        let badge = &b[b.find("pub(super) fn tick_badge(").unwrap()..];
        let badge = &badge[..badge.find("\n    }\n").unwrap()];
        assert!(badge.contains("self.hwnd().into_iter().chain(self.windows.parked()"), "the badge goes on terminal windows only");
        assert!(!badge.contains("web_popover") && !badge.contains("tool_views"));
        assert!(include_str!("script_ui.rs").contains("WebView { view: ViewId, callback: String, signature: String }"));
        // The pane's going closes its popover.
        let pg = &m[m.find("fn pane_gone").unwrap()..];
        assert!(pg[..pg.find("\n    }\n").unwrap()].contains("web_popover"));
    }

    /// P18 and the class ruling: no text from a program, a page or a model is ever loaded with
    /// NavigateToString; a status bar component's HTML is served by `LocalDoc` and nothing else.
    #[test]
    fn program_content_is_served_never_navigated_to_string() {
        let me = include_str!("web_popover_app.rs");
        let prod = &me[..me.find("#[cfg(test)]\nmod tests").unwrap()];
        assert_eq!(prod.matches(".navigate_to_string(").count(), 0);
        assert!(prod.contains("navigate_termurion(doc.url())") && prod.contains("popover_document("));
        assert_eq!(prod.matches("WebView::create(").count(), 1);
        assert!(prod.contains("quick_look_setup(") && prod.contains("html_setup()"));
        assert!(prod.contains("quick_look_scheme_ok(") , "what 'Open in' reads back is judged again");
        // Nowhere in the application's own code.
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut stack = vec![dir];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap() {
                let path = e.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|x| x == "rs") && !path.ends_with("webhost_win.rs") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    let prod = &text[..text.find("#[cfg(test)]").unwrap_or(text.len())];
                    assert!(!prod.contains(".navigate_to_string("), "{}", path.display());
                }
            }
        }
    }

    /// Every popover COM-facing step runs behind the host's unwind guard: this module makes no
    /// handler of its own.
    #[test]
    fn hover_cell_and_osc8_match_share_buffer_absolute_rows_with_scrollback() {
        use alacritty_terminal::index::{Column, Line, Point};
        use crate::quick_look_hover::{Allowlist, HoverEvent, HoverMode, HoverState, ImmediateLookup};
        let mut s = crate::screen::Screen::new(40, 4);
        s.feed(b"h1\r\nh2\r\nh3\r\nh4\r\n");
        s.feed(b"go \x1b]8;;https://example.com/p\x07link\x1b]8;;\x07 end\r\nlast");
        assert!(s.term().grid().history_size() > 0, "pane has scrollback");
        // Viewport line 2 holds "go link end", where cols 3..=6 are the OSC 8 link.
        let pt = Point::new(Line(2), Column(4));
        let link = s.term().grid()[pt].hyperlink().expect("osc8 link at pt").clone();
        let range = osc8_match(&s, pt, link.id());
        let cell = hover_cell_for_screen(&s, 1, pt);
        assert_eq!(cell.line as usize, range.start.row);
        assert!(crate::quick_look_hover::match_contains(&range, cell.line, cell.col));

        let mut st = HoverState::default();
        st.configure(HoverMode::Hover, Duration::from_millis(50), Duration::from_millis(500), Allowlist::new(&["example.com"], false), false);
        let t0 = Instant::now();
        st.pointer_moved(t0, Some((1, (20.0, 20.0), cell)), false, false, true, false, |_, _| {
            ImmediateLookup::Link { url: link.uri().to_string(), range }
        });
        assert!(st.cue().is_some(), "cue activates when scrollback > 0");
        assert_eq!(st.tick(t0 + Duration::from_millis(50)), vec![HoverEvent::OpenPreview { pane: 1, url: "https://example.com/p".into(), point: (20.0, 20.0), range }]);
        st.mark_preview_opened(1, "https://example.com/p".into(), range);

        // Moving to another cell inside the same link does NOT arm auto-close.
        let pt2 = Point::new(Line(2), Column(6));
        let cell2 = hover_cell_for_screen(&s, 1, pt2);
        st.pointer_moved(t0 + Duration::from_millis(60), Some((1, (24.0, 20.0), cell2)), false, false, true, false, |_, _| ImmediateLookup::NoLink { range: None });
        assert_eq!(st.next_deadline(), None, "is_inside_open_link matches with scrollback");

        // Scrolling content shifts the buffer-absolute row under the same viewport point, so content_shifted triggers replay.
        s.feed(b"\r\nscrolled");
        let cell_after_scroll = hover_cell_for_screen(&s, 1, pt);
        assert_ne!(cell_after_scroll.line, cell.line);
        assert!(st.content_shifted(Some(cell_after_scroll)), "open preview replays on scroll shift");
        st.preview_closed();
        st.pointer_moved(t0 + Duration::from_millis(110), Some((1, (20.0, 20.0), cell)), false, false, true, false, |_, _| {
            ImmediateLookup::Link { url: link.uri().to_string(), range }
        });
        assert!(st.content_shifted(Some(cell_after_scroll)), "pending preview detects scroll shift");
    }

    #[test]
    fn popovers_add_no_com_handlers() {
        let me = include_str!("web_popover_app.rs");
        let prod = &me[..me.find("#[cfg(test)]\nmod tests").unwrap()];
        assert!(!prod.contains("::create(Box::new"));
        let wp = include_str!("../web_popover.rs");
        let prod = &wp[..wp.find("#[cfg(test)]\nmod tests").unwrap()];
        assert!(!prod.contains("Handler::create"));
    }
}
