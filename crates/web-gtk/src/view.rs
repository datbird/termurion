use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::Read as _;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use glib::prelude::*;
use gtk::prelude::*;
use termurion_web_ipc::msg::{MAX_TITLE, MAX_URL};
use termurion_web_ipc::{EventWire, FromHelper, MAX_BLOB, Op, PayloadWire, ViewSetupWire, map_ro};
use webkit2gtk::{
    HardwareAccelerationPolicy, PrintOperation, PrintOperationExt, Settings, SettingsExt,
    SnapshotOptions, SnapshotRegion, WebView, WebViewExt, WebsiteDataManager,
    WebsiteDataManagerExtManual, WebsiteDataTypes, gio,
};

use crate::adblock::{self, AdblockState};
use crate::conn::Conn;
use crate::downloads::{self, DownloadRegistry};
use crate::env::Env;
use crate::frames::FrameBuffers;
use crate::perms::{self, PermsState};
use crate::policy::{self, PolicyState};
use crate::schemes::{self, SchemeRegistry};

pub const LINUX_EXTENSIONS_NOTICE: &str = "Browser extensions are not available on Linux yet";
const MAX_CAPTURE_BYTES: usize = 16 * 1024 * 1024;
const MAX_INFLIGHT_PRINTS: usize = 8;
static PRINT_SEQ: AtomicU64 = AtomicU64::new(1);
static PRINT_DIR_OWNED: AtomicBool = AtomicBool::new(false);

pub struct ActivePrint {
    op: Option<PrintOperation>,
    done: Rc<Cell<bool>>,
    pdf_path: PathBuf,
}

pub type PrintRegistry = HashMap<u64, ActivePrint>;

pub fn print_dir_in(base: &Path, pid: u32) -> PathBuf {
    base.join(format!("termurion-print-{pid}"))
}

pub fn cleanup_print_dir_in(base: &Path, pid: u32) {
    let dir = print_dir_in(base, pid);
    let Ok(meta) = std::fs::symlink_metadata(&dir) else {
        return;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return;
    }
    let euid = unsafe { libc::geteuid() };
    if meta.uid() != euid {
        return;
    }
    let _ = std::fs::remove_dir_all(&dir);
}

pub fn cleanup_owned_print_dir() {
    if PRINT_DIR_OWNED.swap(false, Ordering::SeqCst) {
        cleanup_print_dir_in(&adblock::runtime_temp_base(), std::process::id());
    }
}

pub fn cleanup_prints(prints: &Rc<RefCell<PrintRegistry>>) {
    let drained: Vec<ActivePrint> = prints.borrow_mut().drain().map(|(_, j)| j).collect();
    for mut job in drained {
        job.done.set(true);
        job.op.take();
        let _ = std::fs::remove_file(&job.pdf_path);
    }
}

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
    pub data_manager: WebsiteDataManager,
    pub frames: Rc<RefCell<FrameBuffers>>,
    pub policy: Rc<RefCell<PolicyState>>,
    pub perms: Rc<RefCell<PermsState>>,
    pub schemes: Rc<RefCell<SchemeRegistry>>,
    pub downloads: Rc<RefCell<DownloadRegistry>>,
    pub adblock: Rc<RefCell<AdblockState>>,
    pub prints: Rc<RefCell<PrintRegistry>>,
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
        let downloads = env.downloads.clone();
        let adblock = env.adblock.clone();
        let prints = Rc::new(RefCell::new(HashMap::new()));

        schemes::register_view(&schemes, webview.as_ptr() as usize, id, policy.clone());
        downloads::ensure_connected(&env.context, &downloads, &conn, &main_loop);
        downloads::register_view(&downloads, webview.as_ptr() as usize, id, setup.downloads);
        adblock::register_view(&adblock, id, &webview, setup.adblock);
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
            data_manager: env.data_manager.clone(),
            frames,
            policy,
            perms,
            schemes,
            downloads,
            adblock,
            prints,
            closed: false,
        }
    }

    pub fn call(
        id: u64,
        host: &HostWindow,
        webview: &WebView,
        data_manager: &WebsiteDataManager,
        frames: &Rc<RefCell<FrameBuffers>>,
        perms: &Rc<RefCell<PermsState>>,
        downloads: &Rc<RefCell<DownloadRegistry>>,
        adblock: &Rc<RefCell<AdblockState>>,
        prints: &Rc<RefCell<PrintRegistry>>,
        token: u64,
        op: Op,
        fd: Option<OwnedFd>,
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
            Op::DeleteAllCookies => {
                data_manager.clear(
                    WebsiteDataTypes::COOKIES,
                    glib::TimeSpan::from_seconds(0),
                    gio::Cancellable::NONE,
                    |_| {},
                );
            }
            Op::ClearBrowsingData => {
                let guard = glib::thread_guard::ThreadGuard::new((id, conn.clone(), main_loop.clone()));
                data_manager.clear(
                    WebsiteDataTypes::ALL,
                    glib::TimeSpan::from_seconds(0),
                    gio::Cancellable::NONE,
                    move |res| {
                        let (vid, conn_cb, loop_cb) = guard.into_inner();
                        crate::send_packet(
                            &conn_cb,
                            &loop_cb,
                            &FromHelper::Event {
                                view: vid,
                                ev: EventWire::DataCleared { ok: res.is_ok() },
                            },
                            None,
                        );
                    },
                );
            }
            Op::AddExtension { .. } => {
                crate::send_packet(
                    conn,
                    main_loop,
                    &FromHelper::Event {
                        view: id,
                        ev: EventWire::ExtensionAdded {
                            token,
                            ok: false,
                            id: String::new(),
                            name: String::new(),
                            why: LINUX_EXTENSIONS_NOTICE.to_string(),
                        },
                    },
                    None,
                );
            }
            Op::ListExtensions | Op::SetExtensionEnabled { .. } | Op::RemoveExtension { .. } => {
                crate::send_packet(
                    conn,
                    main_loop,
                    &FromHelper::Event {
                        view: id,
                        ev: EventWire::Extensions { list: Vec::new() },
                    },
                    None,
                );
            }
            Op::Capture { jpeg } => {
                capture_view(id, webview, frames, token, jpeg, conn, main_loop);
            }
            Op::PrintPdf => {
                print_view_pdf(id, webview, prints, token, conn, main_loop);
            }
            Op::SetMuted { on } => {
                webview.set_is_muted(on);
            }
            Op::NotificationReport { report_token, report } => {
                perms::notification_report(perms, report_token, report);
            }
            Op::CancelDownload { id: dl_id } => {
                downloads::cancel_download(downloads, id, dl_id);
            }
            Op::SetAdblockRules { json } => match json {
                None => adblock::set_rules(adblock, None),
                Some(PayloadWire::Inline { text }) => adblock::set_rules(adblock, Some(&text)),
                Some(PayloadWire::Blob { len }) => {
                    if len <= adblock::MAX_LIST_BYTES
                        && let Some(mfd) = fd
                        && let Ok(mapping) = map_ro(mfd.as_fd(), len)
                        && let Ok(text) = std::str::from_utf8(&mapping.as_slice()[..len])
                    {
                        adblock::set_rules(adblock, Some(text));
                    }
                }
            },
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
        downloads::close_view(&self.downloads, self.webview.as_ptr() as usize, self.id);
        adblock::close_view(&self.adblock, self.id);
        cleanup_prints(&self.prints);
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

fn write_all_fd(fd: BorrowedFd<'_>, mut bytes: &[u8]) -> Result<(), ()> {
    while !bytes.is_empty() {
        let n = unsafe { libc::write(fd.as_raw_fd(), bytes.as_ptr().cast(), bytes.len()) };
        if n > 0 {
            bytes = &bytes[n as usize..];
            continue;
        }
        if n < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return Err(());
    }
    Ok(())
}

fn send_blob_err(
    view: u64,
    token: u64,
    why: &str,
    conn: &Rc<RefCell<Conn>>,
    main_loop: &glib::MainLoop,
) {
    crate::send_packet(
        conn,
        main_loop,
        &FromHelper::Event {
            view,
            ev: EventWire::ResourceReadFailed {
                token,
                why: truncate_bytes(why, termurion_web_ipc::msg::MAX_WHY),
            },
        },
        None,
    );
}

fn send_blob(
    view: u64,
    token: u64,
    name: &str,
    bytes: &[u8],
    cap: usize,
    conn: &Rc<RefCell<Conn>>,
    main_loop: &glib::MainLoop,
) {
    if bytes.len() > cap || bytes.len() > MAX_BLOB {
        send_blob_err(view, token, "blob exceeds size limit", conn, main_loop);
        return;
    }
    let Ok(mfd) = termurion_web_ipc::memfd_unsealed(name, bytes.len()) else {
        send_blob_err(view, token, "memfd allocation failed", conn, main_loop);
        return;
    };
    if write_all_fd(mfd.as_fd(), bytes).is_err() {
        send_blob_err(view, token, "memfd write failed", conn, main_loop);
        return;
    }
    if termurion_web_ipc::seal_ro(mfd.as_fd()).is_err() {
        send_blob_err(view, token, "memfd seal failed", conn, main_loop);
        return;
    }
    crate::send_packet(
        conn,
        main_loop,
        &FromHelper::Blob {
            view,
            token,
            len: bytes.len(),
        },
        Some(mfd.as_fd()),
    );
}

fn encode_surface(
    surface: cairo::Surface,
    jpeg: bool,
    fallback_w: u32,
    fallback_h: u32,
) -> Result<Vec<u8>, &'static str> {
    let pixbuf = match cairo::ImageSurface::try_from(surface) {
        Ok(img) => {
            let w = img.width().max(1);
            let h = img.height().max(1);
            gdk::pixbuf_get_from_surface(&img, 0, 0, w, h)
        }
        Err(orig) => {
            let w = fallback_w.clamp(1, 16384) as i32;
            let h = fallback_h.clamp(1, 16384) as i32;
            let img = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h)
                .map_err(|_| "surface alloc failed")?;
            let cr = cairo::Context::new(&img).map_err(|_| "cairo context failed")?;
            cr.set_source_surface(&orig, 0.0, 0.0)
                .map_err(|_| "source surface failed")?;
            cr.paint().map_err(|_| "paint failed")?;
            img.flush();
            gdk::pixbuf_get_from_surface(&img, 0, 0, w, h)
        }
    };
    let pb = pixbuf.ok_or("pixbuf conversion failed")?;
    if jpeg {
        pb.save_to_bufferv("jpeg", &[("quality", "90")])
            .map_err(|_| "jpeg encode failed")
    } else {
        pb.save_to_bufferv("png", &[])
            .map_err(|_| "png encode failed")
    }
}

fn capture_view(
    id: u64,
    webview: &WebView,
    frames: &Rc<RefCell<FrameBuffers>>,
    token: u64,
    jpeg: bool,
    conn: &Rc<RefCell<Conn>>,
    main_loop: &glib::MainLoop,
) {
    let (fallback_w, fallback_h) = frames.borrow().size();
    let conn_cb = conn.clone();
    let loop_cb = main_loop.clone();
    webview.snapshot(
        SnapshotRegion::Visible,
        SnapshotOptions::NONE,
        gio::Cancellable::NONE,
        move |res| match res {
            Ok(surface) => match encode_surface(surface, jpeg, fallback_w, fallback_h) {
                Ok(bytes) => {
                    send_blob(
                        id,
                        token,
                        "web-capture",
                        &bytes,
                        MAX_CAPTURE_BYTES,
                        &conn_cb,
                        &loop_cb,
                    );
                }
                Err(why) => send_blob_err(id, token, why, &conn_cb, &loop_cb),
            },
            Err(_) => send_blob_err(id, token, "snapshot failed", &conn_cb, &loop_cb),
        },
    );
}

fn read_regular_bounded(path: &std::path::Path, max_len: usize) -> Result<Vec<u8>, &'static str> {
    let meta = std::fs::symlink_metadata(path).map_err(|_| "print output missing")?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("invalid print output file");
    }
    let len = usize::try_from(meta.len()).unwrap_or(usize::MAX);
    if len == 0 || len > max_len {
        return Err("print output empty or too large");
    }
    let f = std::fs::File::open(path).map_err(|_| "print output open failed")?;
    let mut buf = Vec::with_capacity(len);
    f.take((max_len as u64).saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|_| "print output read failed")?;
    if buf.is_empty() || buf.len() > max_len {
        return Err("print output empty or too large");
    }
    Ok(buf)
}

fn print_view_pdf(
    id: u64,
    webview: &WebView,
    prints: &Rc<RefCell<PrintRegistry>>,
    token: u64,
    conn: &Rc<RefCell<Conn>>,
    main_loop: &glib::MainLoop,
) {
    {
        let st = prints.borrow();
        if st.len() >= MAX_INFLIGHT_PRINTS || st.contains_key(&token) {
            send_blob_err(id, token, "too many pending print jobs", conn, main_loop);
            return;
        }
    }
    let dir = print_dir_in(&adblock::runtime_temp_base(), std::process::id());
    if !adblock::ensure_private_dir(&dir) {
        send_blob_err(id, token, "print directory unavailable", conn, main_loop);
        return;
    }
    PRINT_DIR_OWNED.store(true, Ordering::SeqCst);
    let seq = PRINT_SEQ.fetch_add(1, Ordering::Relaxed);
    let pdf_path = dir.join(format!("print-{id}-{token}-{seq}.pdf"));
    let _ = std::fs::remove_file(&pdf_path);

    let settings = gtk::PrintSettings::new();
    let uri = gdk::gio::File::for_path(&pdf_path).uri();
    settings.set_printer("Print to File");
    settings.set(gtk::PRINT_SETTINGS_OUTPUT_FILE_FORMAT.as_str(), Some("pdf"));
    settings.set(gtk::PRINT_SETTINGS_OUTPUT_URI.as_str(), Some(uri.as_str()));

    let print_op = PrintOperation::new(webview);
    print_op.set_print_settings(&settings);

    let done = Rc::new(Cell::new(false));
    prints.borrow_mut().insert(
        token,
        ActivePrint {
            op: Some(print_op.clone()),
            done: done.clone(),
            pdf_path: pdf_path.clone(),
        },
    );

    {
        let prints_weak = Rc::downgrade(prints);
        let done_fin = done.clone();
        let path_fin = pdf_path.clone();
        let conn_fin = conn.clone();
        let loop_fin = main_loop.clone();
        print_op.connect_finished(move |_| {
            if let Some(reg) = prints_weak.upgrade()
                && let Some(mut job) = reg.borrow_mut().remove(&token)
            {
                job.op.take();
            }
            if done_fin.replace(true) {
                return;
            }
            let res = read_regular_bounded(&path_fin, MAX_BLOB);
            let _ = std::fs::remove_file(&path_fin);
            match res {
                Ok(bytes) => send_blob(
                    id,
                    token,
                    "web-print-pdf",
                    &bytes,
                    MAX_BLOB,
                    &conn_fin,
                    &loop_fin,
                ),
                Err(why) => send_blob_err(id, token, why, &conn_fin, &loop_fin),
            }
        });
    }

    {
        let prints_weak = Rc::downgrade(prints);
        let done_fail = done.clone();
        let path_fail = pdf_path.clone();
        let conn_fail = conn.clone();
        let loop_fail = main_loop.clone();
        print_op.connect_failed(move |_, _| {
            if let Some(reg) = prints_weak.upgrade()
                && let Some(mut job) = reg.borrow_mut().remove(&token)
            {
                job.op.take();
            }
            if done_fail.replace(true) {
                return;
            }
            let _ = std::fs::remove_file(&path_fail);
            send_blob_err(id, token, "print failed", &conn_fail, &loop_fail);
        });
    }

    print_op.print();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn print_cleanup_removes_inflight_pdfs_and_owned_dir() {
        let base = std::env::temp_dir().join(format!("termurion-print-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir = print_dir_in(&base, std::process::id());
        assert!(adblock::ensure_private_dir(&dir));

        let pdf1 = dir.join("print-1-1-1.pdf");
        let pdf2 = dir.join("print-1-2-2.pdf");
        std::fs::write(&pdf1, b"%PDF-1.4\n").unwrap();
        std::fs::write(&pdf2, b"%PDF-1.4\n").unwrap();

        let prints: Rc<RefCell<PrintRegistry>> = Rc::new(RefCell::new(HashMap::new()));
        let done1 = Rc::new(Cell::new(false));
        let done2 = Rc::new(Cell::new(false));
        prints.borrow_mut().insert(
            1,
            ActivePrint {
                op: None,
                done: done1.clone(),
                pdf_path: pdf1.clone(),
            },
        );
        prints.borrow_mut().insert(
            2,
            ActivePrint {
                op: None,
                done: done2.clone(),
                pdf_path: pdf2.clone(),
            },
        );

        cleanup_prints(&prints);
        assert!(prints.borrow().is_empty());
        assert!(done1.get());
        assert!(done2.get());
        assert!(!pdf1.exists());
        assert!(!pdf2.exists());

        cleanup_print_dir_in(&base, std::process::id());
        assert!(!dir.exists());
        let _ = std::fs::remove_dir_all(&base);
    }
}
