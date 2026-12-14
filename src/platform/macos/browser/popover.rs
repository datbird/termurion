//! Native macOS web popovers: a borderless floating winit window (`EguiHost`) that does not
//! activate the application, hosting a `WKWebView` subview.

use std::time::{Duration, Instant};

use objc2_app_kit::{NSFloatingWindowLevel, NSView};
use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::window::WindowId;

use super::WebView;
use crate::egui_host::EguiHost;
use crate::layout::Rect;
use crate::web_popover::{
    Act, BROWSER_BAR_HEIGHT, BridgeLimiter, Kind, Layout, closes_for_foreground, layout,
    paint_chrome,
};
use crate::webhost::{self, ViewId};

/// A popover window on macOS: borderless floating window, optional button row, and `WKWebView`
/// subview once the environment exists.
pub struct WebPopover {
    /// Listed before `host` so the `WKWebView` detaches before the `NSWindow` closes.
    view: Option<WebView>,
    host: EguiHost,
    kind: Kind,
    layout: Layout,
    view_id: ViewId,
    focused: bool,
    doc: Option<webhost::LocalDoc>,
    pub limiter: BridgeLimiter,
    current: Option<String>,
    opened: Instant,
    close_rect: Option<egui::Rect>,
    cursor_pt: Option<egui::Pos2>,
}

impl WebPopover {
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        event_loop: &ActiveEventLoop,
        gpu: &crate::gpu_shared::GpuShared,
        kind: Kind,
        size: (f64, f64),
        at: (f64, f64),
        work: Option<Rect>,
        focus: bool,
    ) -> Result<WebPopover, String> {
        let attrs = crate::status_popover_ui::popover_attributes("Popover", size.0, size.1)
            .with_active(focus)
            .with_window_level(winit::window::WindowLevel::AlwaysOnTop);
        let host = EguiHost::open_with(event_loop, gpu, attrs)?;
        let scale = host.window.scale_factor();
        let (x, y) = crate::status_popover_ui::place(at, size.0 * scale, size.1 * scale, work);
        host.window
            .set_outer_position(winit::dpi::PhysicalPosition::new(x, y));

        if let Some(view_ptr) = host.view() {
            let ns_view: &NSView = unsafe { &*(view_ptr as *const NSView) };
            if let Some(win) = ns_view.window() {
                win.setLevel(NSFloatingWindowLevel);
                if focus {
                    win.makeKeyAndOrderFront(None);
                } else {
                    win.orderFront(None);
                }
            }
        } else {
            host.window.set_visible(true);
        }

        let layout = layout(&kind, size);
        Ok(WebPopover {
            view: None,
            host,
            kind,
            layout,
            view_id: 0,
            focused: false,
            doc: None,
            limiter: BridgeLimiter::default(),
            current: None,
            opened: Instant::now(),
            close_rect: None,
            cursor_pt: None,
        })
    }

    pub fn id(&self) -> WindowId {
        self.host.id()
    }

    /// Native parent view handle (`NSView*` as `isize`, matching `foreground_root`).
    pub fn hwnd(&self) -> Option<isize> {
        self.host.view()
    }

    pub fn kind(&self) -> &Kind {
        &self.kind
    }

    pub fn view_id(&self) -> ViewId {
        self.view_id
    }

    pub fn has_view(&self) -> bool {
        self.view.is_some()
    }

    pub fn view(&self) -> Option<&WebView> {
        self.view.as_ref()
    }

    pub fn age(&self) -> Duration {
        self.opened.elapsed()
    }

    pub fn web_rect(&self) -> Rect {
        let size = self.host.window.inner_size();
        let top = (self.layout.web_top * self.host.window.scale_factor()) as f32;
        Rect {
            x: 0.0,
            y: top,
            w: size.width as f32,
            h: (size.height as f32 - top).max(0.0),
        }
    }

    pub fn attach(&mut self, view: WebView, id: ViewId) {
        view.set_bounds(webhost::physical_bounds(self.web_rect()));
        view.set_visible(true);
        self.view = Some(view);
        self.view_id = id;
    }

    pub fn set_current(&mut self, url: &str) {
        if let Some(d) = self.doc.as_mut() {
            d.saw_source(url);
        }
        self.current = Some(url.to_string());
        if matches!(self.kind, Kind::BrowserQuickLook { .. }) {
            self.host.request_redraw();
        }
    }

    pub fn set_doc(&mut self, doc: webhost::LocalDoc) {
        self.doc = Some(doc);
    }

    pub fn trusts(&self, source: &str) -> bool {
        self.doc.as_ref().is_some_and(|d| d.trusts(source))
    }

    pub fn answer(&self, token: u64, url: &str) {
        let answer = self
            .doc
            .as_ref()
            .map_or(webhost::Answer::Block, |d| d.answer(url));
        if let Some(v) = &self.view {
            v.answer_request(token, answer);
        }
    }

    pub fn open_in_target(&self) -> Option<String> {
        match &self.kind {
            Kind::QuickLook { url, .. } | Kind::BrowserQuickLook { url, .. } => {
                Some(crate::web_popover::open_in_url(self.current.as_deref(), url))
            }
            Kind::Html { .. } => None,
        }
    }

    pub fn is_foreground(&self) -> bool {
        self.hwnd()
            .is_some_and(|own| super::foreground_root() == Some(own))
    }

    pub fn tick(&mut self) -> bool {
        false
    }

    pub fn screen_rect(&self) -> Option<(i32, i32, i32, i32)> {
        let pos = self.host.window.outer_position().ok()?;
        let size = self.host.window.outer_size();
        Some((
            pos.x,
            pos.y,
            pos.x + size.width as i32,
            pos.y + size.height as i32,
        ))
    }

    pub fn lost_foreground(&mut self) -> bool {
        match self.hwnd() {
            Some(own) => closes_for_foreground(own, &mut self.focused, super::foreground_root()),
            None => false,
        }
    }

    pub fn event(&mut self, e: &WindowEvent) -> Act {
        match e {
            WindowEvent::CloseRequested => return Act::Close,
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                self.host.event(e);
                if let Some(v) = &self.view {
                    v.set_bounds(webhost::physical_bounds(self.web_rect()));
                }
                return Act::Keep;
            }
            WindowEvent::Focused(_) => {
                return if self.lost_foreground() {
                    Act::Close
                } else {
                    Act::Keep
                };
            }
            WindowEvent::CursorMoved { position, .. } => {
                let s = self.host.window.scale_factor() as f32;
                self.cursor_pt = Some(egui::pos2(position.x as f32 / s, position.y as f32 / s));
            }
            WindowEvent::CursorEntered { .. } => {
                self.host.event(e);
                return Act::PointerEntered;
            }
            WindowEvent::CursorLeft { .. } => {
                self.cursor_pt = None;
                self.host.event(e);
                return Act::PointerLeft;
            }
            WindowEvent::MouseInput {
                state: winit::event::ElementState::Pressed,
                ..
            } => {
                self.host.event(e);
                let on_close = self.cursor_pt.is_some_and(|p| {
                    self.close_rect.map_or_else(
                        || {
                            matches!(self.kind, Kind::BrowserQuickLook { .. })
                                && p.x <= 40.0
                                && p.y <= BROWSER_BAR_HEIGHT as f32
                        },
                        |r| r.contains(p),
                    )
                });
                return if on_close { Act::Keep } else { Act::Interacted };
            }
            WindowEvent::KeyboardInput { event: ke, .. }
                if ke.state == winit::event::ElementState::Pressed =>
            {
                if ke.logical_key == winit::keyboard::Key::Named(winit::keyboard::NamedKey::Escape)
                {
                    return Act::Close;
                }
                self.host.event(e);
                return Act::Interacted;
            }
            WindowEvent::RedrawRequested => return self.redraw(),
            _ => {}
        }
        self.host.event(e);
        Act::Keep
    }

    fn redraw(&mut self) -> Act {
        paint_chrome(
            &mut self.host,
            &self.kind,
            self.layout,
            self.current.as_deref(),
            &mut self.close_rect,
        )
    }
}
