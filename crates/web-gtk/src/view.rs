use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;
use termurion_web_ipc::{EventWire, FromHelper, Op, ViewSetupWire};
use webkit2gtk::{
    HardwareAccelerationPolicy, LoadEvent, Settings, SettingsExt, WebView, WebViewExt,
};

use crate::conn::{Conn, SendOutcome};
use crate::env::Env;
use crate::frames::FrameBuffers;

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
        if let Some(ua) = setup.user_agent.as_deref() {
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
                    let mut closed = false;
                    frames_cb.borrow_mut().on_damage(&surface, rect, |msg, fd| {
                        if conn_cb.borrow_mut().send(msg, fd) == SendOutcome::Closed {
                            closed = true;
                        }
                    });
                    if closed {
                        loop_cb.quit();
                    } else {
                        crate::schedule_out_flush(&conn_cb, &loop_cb);
                    }
                }
                glib::Propagation::Proceed.into()
            });
        }

        {
            let conn_cb = conn.clone();
            let loop_cb = main_loop.clone();
            webview.connect_load_changed(move |wv, ev| {
                let msg = match ev {
                    LoadEvent::Started => FromHelper::Event {
                        view: id,
                        ev: EventWire::Loading { loading: true },
                    },
                    LoadEvent::Finished => {
                        let url = wv.uri().map(|s| s.to_string()).unwrap_or_default();
                        let _ = conn_cb.borrow_mut().send(
                            &FromHelper::Event {
                                view: id,
                                ev: EventWire::Loading { loading: false },
                            },
                            None,
                        );
                        FromHelper::Event {
                            view: id,
                            ev: EventWire::Navigated {
                                ok: true,
                                status: 0,
                                http: 200,
                                url,
                                nav: 0,
                            },
                        }
                    }
                    _ => return,
                };
                if conn_cb.borrow_mut().send(&msg, None) == SendOutcome::Closed {
                    loop_cb.quit();
                }
            });
        }

        {
            let conn_cb = conn.clone();
            let loop_cb = main_loop.clone();
            webview.connect_title_notify(move |wv| {
                let title = wv.title().map(|s| s.to_string()).unwrap_or_default();
                let msg = FromHelper::Event {
                    view: id,
                    ev: EventWire::Title { title },
                };
                if conn_cb.borrow_mut().send(&msg, None) == SendOutcome::Closed {
                    loop_cb.quit();
                }
            });
        }

        {
            let conn_cb = conn.clone();
            let loop_cb = main_loop.clone();
            webview.connect_uri_notify(move |wv| {
                let url = wv.uri().map(|s| s.to_string()).unwrap_or_default();
                let msg = FromHelper::Event {
                    view: id,
                    ev: EventWire::Source { url },
                };
                if conn_cb.borrow_mut().send(&msg, None) == SendOutcome::Closed {
                    loop_cb.quit();
                }
            });
        }

        offscreen.show_all();

        let _ = conn.borrow_mut().send(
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
    ) {
        match op {
            Op::Navigate { url }
            | Op::NavigateModel { url }
            | Op::NavigateTermurion { url } => {
                webview.load_uri(&url);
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
                let _ = conn.borrow_mut().send(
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
        let mut closed = false;
        frames.borrow_mut().on_ack(buf, surface.as_ref(), |msg, fd| {
            if conn.borrow_mut().send(msg, fd) == SendOutcome::Closed {
                closed = true;
            }
        });
        if closed {
            main_loop.quit();
        } else {
            crate::schedule_out_flush(conn, main_loop);
        }
    }

    pub fn close(self) {
        unsafe {
            self.offscreen.destroy();
        }
    }
}
