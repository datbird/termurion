use std::cell::{Cell, RefCell};
use std::rc::Rc;

use glib::prelude::*;
use gtk::prelude::*;
use termurion_web_ipc::msg::{MAX_TITLE, MAX_URL};
use termurion_web_ipc::{EventWire, FromHelper, Op, ViewSetupWire};
use webkit2gtk::{
    HardwareAccelerationPolicy, Settings, SettingsExt, WebView, WebViewExt,
};

use crate::conn::Conn;
use crate::env::Env;
use crate::frames::FrameBuffers;
use crate::perms::{self, PermsState};
use crate::policy::{self, PolicyState};
use crate::schemes::{self, SchemeRegistry};

pub fn truncate_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => s[..idx].to_string(),
        None => s.to_string(),
    }
}

pub fn use_offscreen_window_for_display_type(type_name: &str) -> bool {
    type_name == "GdkWaylandDisplay"
}

fn is_wayland_display() -> bool {
    gdk::Display::default().is_some_and(|d| use_offscreen_window_for_display_type(d.type_().name()))
}

#[derive(Clone)]
pub enum HostWindow {
    Offscreen(gtk::OffscreenWindow),
    X11 {
        window: gtk::Window,
        surface: Rc<RefCell<Option<cairo::ImageSurface>>>,
    },
}

impl HostWindow {
    fn resize(&self, w: u32, h: u32) {
        match self {
            Self::Offscreen(win) => {
                win.set_size_request(w as i32, h as i32);
                win.resize(w as i32, h as i32);
                win.queue_draw();
            }
            Self::X11 { window, .. } => {
                window.set_size_request(w as i32, h as i32);
                window.resize(w as i32, h as i32);
                window.queue_draw();
            }
        }
    }

    fn destroy(&self) {
        unsafe {
            match self {
                Self::Offscreen(win) => win.destroy(),
                Self::X11 { window, .. } => window.destroy(),
            }
        }
    }
}

pub struct View {
    pub id: u64,
    pub host: HostWindow,
    pub webview: WebView,
    pub frames: Rc<RefCell<FrameBuffers>>,
    pub policy: Rc<RefCell<PolicyState>>,
    pub perms: Rc<RefCell<PermsState>>,
    pub schemes: Rc<RefCell<SchemeRegistry>>,
    closed: bool,
}

impl View {
    pub fn create(
        env: &Env,
        id: u64,
        setup: &ViewSetupWire,
        w: u32,
        h: u32,
        conn: Rc<RefCell<Conn>>,
        main_loop: glib::MainLoop,
    ) -> Self {
        let settings = Settings::new();
        settings.set_hardware_acceleration_policy(HardwareAccelerationPolicy::Never);
        settings.set_javascript_can_open_windows_automatically(false);
        settings.set_enable_media_stream(setup.permissions);
        if setup.permissions && std::env::var_os("TERMURION_WEB_GTK_MOCK_CAPTURE").is_some() {
            settings.set_enable_mock_capture_devices(true);
            settings.set_enable_webrtc(true);
        }
        if let Some(ua) = setup.user_agent.as_deref().filter(|s| !s.contains('\0')) {
            settings.set_user_agent(Some(ua));
        }
        if setup.devtools {
            settings.set_enable_developer_extras(true);
        }

        if setup.register_schemes {
            schemes::ensure_registered(
                &env.context,
                &env.schemes,
                &setup.resource_filters,
                &conn,
                &main_loop,
            );
        }

        let webview = WebView::builder()
            .web_context(&env.context)
            .settings(&settings)
            .build();

        if setup.transparent {
            let rgba = gdk::RGBA::new(0.0, 0.0, 0.0, 0.0);
            webview.set_background_color(&rgba);
        }
        if let Some(scale) = setup.scale {
            webview.set_zoom_level(scale);
        }

        let frames = Rc::new(RefCell::new(FrameBuffers::new(id, w, h)));
        let policy = Rc::new(RefCell::new(PolicyState::new()));
        let perms = Rc::new(RefCell::new(PermsState::new()));
        let schemes = env.schemes.clone();

        schemes::register_view(&schemes, webview.as_ptr() as usize, id, policy.clone());
        webview.set_size_request(w as i32, h as i32);

        let host = if is_wayland_display() {
            let offscreen = gtk::OffscreenWindow::new();
            offscreen.set_default_size(w as i32, h as i32);
            offscreen.set_size_request(w as i32, h as i32);
            offscreen.add(&webview);

            let frames_cb = frames.clone();
            let conn_cb = conn.clone();
            let loop_cb = main_loop.clone();
            offscreen.connect_damage_event(move |win, ev| {
                let Some(surface) = win.surface() else {
                    return glib::Propagation::Proceed.into();
                };
                let area = ev.area();
                let (vw, vh) = frames_cb.borrow().size();
                let x0 = area.x().max(0) as u32;
                let y0 = area.y().max(0) as u32;
                let x1 = area.x().saturating_add(area.width()).max(0) as u32;
                let y1 = area.y().saturating_add(area.height()).max(0) as u32;
                let x0 = x0.min(vw);
                let y0 = y0.min(vh);
                let x1 = x1.min(vw);
                let y1 = y1.min(vh);
                if x1 > x0 && y1 > y0 {
                    let rect = [x0, y0, x1 - x0, y1 - y0];
                    frames_cb.borrow_mut().on_damage(&surface, rect, |msg, fd| {
                        crate::send_packet(&conn_cb, &loop_cb, msg, fd)
                    });
                }
                glib::Propagation::Proceed.into()
            });
            offscreen.show_all();
            HostWindow::Offscreen(offscreen)
        } else {
            let window = gtk::Window::new(gtk::WindowType::Toplevel);
            window.set_decorated(false);
            window.set_skip_taskbar_hint(true);
            window.set_skip_pager_hint(true);
            window.set_accept_focus(false);
            window.set_type_hint(gdk::WindowTypeHint::Utility);
            window.set_default_size(w as i32, h as i32);
            window.set_size_request(w as i32, h as i32);
            window.move_(-10000, -10000);
            window.connect_realize(|win| {
                if let Some(gw) = win.window() {
                    gw.set_override_redirect(true);
                }
                win.move_(-10000, -10000);
            });
            window.add(&webview);

            let surface: Rc<RefCell<Option<cairo::ImageSurface>>> = Rc::new(RefCell::new(None));
            let in_draw = Rc::new(Cell::new(false));
            let frames_cb = frames.clone();
            let surf_cb = surface.clone();
            let in_draw_cb = in_draw.clone();
            let conn_cb = conn.clone();
            let loop_cb = main_loop.clone();
            webview.connect_draw(move |wv, cr| {
                if in_draw_cb.get() {
                    return glib::Propagation::Proceed;
                }
                let (vw, vh) = frames_cb.borrow().size();
                if vw == 0 || vh == 0 {
                    return glib::Propagation::Proceed;
                }
                let (x0, y0, x1, y1) = match cr.clip_extents() {
                    Ok(ext) => ext,
                    Err(_) => (0.0, 0.0, vw as f64, vh as f64),
                };
                let rx0 = (x0.floor().max(0.0) as u32).min(vw);
                let ry0 = (y0.floor().max(0.0) as u32).min(vh);
                let rx1 = (x1.ceil().max(0.0) as u32).min(vw);
                let ry1 = (y1.ceil().max(0.0) as u32).min(vh);
                if rx1 <= rx0 || ry1 <= ry0 {
                    return glib::Propagation::Proceed;
                }
                let img = {
                    let mut guard = surf_cb.borrow_mut();
                    let need_new = guard
                        .as_ref()
                        .is_none_or(|s| s.width() != vw as i32 || s.height() != vh as i32);
                    if need_new {
                        *guard = cairo::ImageSurface::create(
                            cairo::Format::ARgb32,
                            vw as i32,
                            vh as i32,
                        )
                        .ok();
                    }
                    guard.clone()
                };
                let Some(img) = img else {
                    return glib::Propagation::Proceed;
                };
                if let Ok(off_cr) = cairo::Context::new(&img) {
                    off_cr.rectangle(
                        f64::from(rx0),
                        f64::from(ry0),
                        f64::from(rx1 - rx0),
                        f64::from(ry1 - ry0),
                    );
                    off_cr.clip();
                    off_cr.set_operator(cairo::Operator::Clear);
                    let _ = off_cr.paint();
                    off_cr.set_operator(cairo::Operator::Over);
                    in_draw_cb.set(true);
                    wv.draw(&off_cr);
                    in_draw_cb.set(false);
                    img.flush();
                    let rect = [rx0, ry0, rx1 - rx0, ry1 - ry0];
                    frames_cb.borrow_mut().on_damage(&img, rect, |msg, fd| {
                        crate::send_packet(&conn_cb, &loop_cb, msg, fd)
                    });
                }
                glib::Propagation::Proceed
            });
            window.show_all();
            HostWindow::X11 { window, surface }
        };

        policy::connect_signals(id, &webview, &policy, &conn, &main_loop);
        perms::connect_signals(id, &webview, &perms, &policy, &conn, &main_loop);

        {
            let conn_cb = conn.clone();
            let loop_cb = main_loop.clone();
            webview.connect_title_notify(move |wv| {
                let title =
                    truncate_chars(&wv.title().map(|s| s.to_string()).unwrap_or_default(), MAX_TITLE);
                crate::send_packet(
                    &conn_cb,
                    &loop_cb,
                    &FromHelper::Event {
                        view: id,
                        ev: EventWire::Title { title },
                    },
                    None,
                );
            });
        }

        {
            let conn_cb = conn.clone();
            let loop_cb = main_loop.clone();
            webview.connect_uri_notify(move |wv| {
                let url =
                    truncate_bytes(&wv.uri().map(|s| s.to_string()).unwrap_or_default(), MAX_URL);
                crate::send_packet(
                    &conn_cb,
                    &loop_cb,
                    &FromHelper::Event {
                        view: id,
                        ev: EventWire::Source { url },
                    },
                    None,
                );
            });
        }

        crate::send_packet(
            &conn,
            &main_loop,
            &FromHelper::Event {
                view: id,
                ev: EventWire::Created,
            },
            None,
        );

        Self {
            id,
            host,
            webview,
            frames,
            policy,
            perms,
            schemes,
            closed: false,
        }
    }

    pub fn call(
        id: u64,
        host: &HostWindow,
        webview: &WebView,
        frames: &Rc<RefCell<FrameBuffers>>,
        perms: &Rc<RefCell<PermsState>>,
        token: u64,
        op: Op,
        conn: &Rc<RefCell<Conn>>,
        main_loop: &glib::MainLoop,
    ) {
        match op {
            Op::Navigate { url }
            | Op::NavigateModel { url }
            | Op::NavigateTermurion { url } => {
                if url.contains('\0') {
                    crate::send_packet(
                        conn,
                        main_loop,
                        &FromHelper::Event {
                            view: id,
                            ev: EventWire::Navigated {
                                ok: false,
                                status: 0,
                                http: 0,
                                url: String::new(),
                                nav: 0,
                            },
                        },
                        None,
                    );
                } else {
                    webview.load_uri(&url);
                }
            }
            Op::Resize { w, h } => {
                frames.borrow_mut().resize(w, h);
                webview.set_size_request(w as i32, h as i32);
                host.resize(w, h);
            }
            Op::SetVisible { on } => {
                webview.set_visible(on);
            }
            Op::Focus => {
                webview.grab_focus();
            }
            Op::GoBack => {
                webview.go_back();
            }
            Op::GoForward => {
                webview.go_forward();
            }
            Op::Reload => {
                webview.reload();
            }
            Op::Stop => {
                webview.stop_loading();
            }
            Op::SetZoom { factor } => {
                webview.set_zoom_level(factor);
            }
            Op::SetMuted { on } => {
                webview.set_is_muted(on);
            }
            Op::NotificationReport { report_token, report } => {
                perms::notification_report(perms, report_token, report);
            }
            _ => {
                crate::send_packet(
                    conn,
                    main_loop,
                    &FromHelper::Event {
                        view: id,
                        ev: EventWire::ScriptDone {
                            token,
                            ok: false,
                            text: "not implemented yet".to_string(),
                        },
                    },
                    None,
                );
            }
        }
    }

    pub fn frame_ack(
        host: &HostWindow,
        frames: &Rc<RefCell<FrameBuffers>>,
        buf: u8,
        conn: &Rc<RefCell<Conn>>,
        main_loop: &glib::MainLoop,
    ) {
        match host {
            HostWindow::Offscreen(offscreen) => {
                let surface = offscreen.surface();
                frames.borrow_mut().on_ack(buf, surface.as_ref(), |msg, fd| {
                    crate::send_packet(conn, main_loop, msg, fd)
                });
            }
            HostWindow::X11 { surface, .. } => {
                let img = surface.borrow().clone();
                frames.borrow_mut().on_ack(
                    buf,
                    img.as_deref(),
                    |msg, fd| crate::send_packet(conn, main_loop, msg, fd),
                );
            }
        }
    }

    fn cleanup(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        policy::close_view(&self.policy);
        schemes::close_view(&self.schemes, self.webview.as_ptr() as usize, self.id);
        perms::close_view(&self.perms);
        self.host.destroy();
    }

    pub fn close(mut self) {
        self.cleanup();
    }
}

impl Drop for View {
    fn drop(&mut self) {
        self.cleanup();
    }
}
