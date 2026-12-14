use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;
use termurion_web_ipc::msg::{MAX_TITLE, MAX_URL};
use termurion_web_ipc::{EventWire, FromHelper, Op, ViewSetupWire};
use webkit2gtk::{
    HardwareAccelerationPolicy, LoadEvent, Settings, SettingsExt, WebView, WebViewExt,
};

use crate::conn::Conn;
use crate::env::Env;
use crate::frames::FrameBuffers;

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

pub struct View {
    pub offscreen: gtk::OffscreenWindow,
    pub webview: WebView,
    pub frames: Rc<RefCell<FrameBuffers>>,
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
        if let Some(ua) = setup.user_agent.as_deref().filter(|s| !s.contains('\0')) {
            settings.set_user_agent(Some(ua));
        }
        if setup.devtools {
            settings.set_enable_developer_extras(true);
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

        let offscreen = gtk::OffscreenWindow::new();
        offscreen.set_default_size(w as i32, h as i32);
        offscreen.set_size_request(w as i32, h as i32);
        webview.set_size_request(w as i32, h as i32);
        offscreen.add(&webview);

        let frames = Rc::new(RefCell::new(FrameBuffers::new(id, w, h)));

        {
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
        }

        {
            let conn_cb = conn.clone();
            let loop_cb = main_loop.clone();
            webview.connect_load_changed(move |wv, ev| match ev {
                LoadEvent::Started => {
                    crate::send_packet(
                        &conn_cb,
                        &loop_cb,
                        &FromHelper::Event {
                            view: id,
                            ev: EventWire::Loading { loading: true },
                        },
                        None,
                    );
                }
                LoadEvent::Finished => {
                    let url = truncate_bytes(&wv.uri().map(|s| s.to_string()).unwrap_or_default(), MAX_URL);
                    crate::send_packet(
                        &conn_cb,
                        &loop_cb,
                        &FromHelper::Event {
                            view: id,
                            ev: EventWire::Loading { loading: false },
                        },
                        None,
                    );
                    crate::send_packet(
                        &conn_cb,
                        &loop_cb,
                        &FromHelper::Event {
                            view: id,
                            ev: EventWire::Navigated {
                                ok: true,
                                status: 0,
                                http: 200,
                                url,
                                nav: 0,
                            },
                        },
                        None,
                    );
                }
                _ => {}
            });
        }

        {
            let conn_cb = conn.clone();
            let loop_cb = main_loop.clone();
            webview.connect_title_notify(move |wv| {
                let title = truncate_chars(&wv.title().map(|s| s.to_string()).unwrap_or_default(), MAX_TITLE);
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
                let url = truncate_bytes(&wv.uri().map(|s| s.to_string()).unwrap_or_default(), MAX_URL);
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

        offscreen.show_all();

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
            offscreen,
            webview,
            frames,
        }
    }

    pub fn call(
        id: u64,
        offscreen: &gtk::OffscreenWindow,
        webview: &WebView,
        frames: &Rc<RefCell<FrameBuffers>>,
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
                offscreen.set_size_request(w as i32, h as i32);
                webview.set_size_request(w as i32, h as i32);
                offscreen.resize(w as i32, h as i32);
                offscreen.queue_draw();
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
        offscreen: &gtk::OffscreenWindow,
        frames: &Rc<RefCell<FrameBuffers>>,
        buf: u8,
        conn: &Rc<RefCell<Conn>>,
        main_loop: &glib::MainLoop,
    ) {
        let surface = offscreen.surface();
        frames.borrow_mut().on_ack(buf, surface.as_ref(), |msg, fd| {
            crate::send_packet(conn, main_loop, msg, fd)
        });
    }

    pub fn close(self) {
        unsafe {
            self.offscreen.destroy();
        }
    }
}
