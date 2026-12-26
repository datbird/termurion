use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::io::Read as _;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use glib::prelude::*;
use gtk::prelude::*;
use termurion_web_ipc::msg::{
    MAX_MESSAGE, MAX_SCRIPTS, MAX_TITLE, MAX_TREE_BLOB, MAX_URL, MAX_WHY, WorldWire,
    decode_ext_resource_tree,
};
use termurion_web_ipc::{
    EventWire, FrameResourcesWire, FromHelper, MAX_BLOB, MAX_PACKET, Op, PayloadWire,
    ViewSetupWire, map_ro,
};
use webkit2gtk::{
    HardwareAccelerationPolicy, PrintOperation, PrintOperationExt, Settings, SettingsExt,
    SnapshotOptions, SnapshotRegion, UserContentInjectedFrames, UserContentManagerExt, UserMessage,
    UserMessageExt, UserScript, UserScriptInjectionTime, WebResourceExt, WebView, WebViewExt,
    WebsiteDataManager, WebsiteDataManagerExtManual, WebsiteDataTypes, gio,
};

use crate::adblock::{self, AdblockState};
use crate::conn::Conn;
use crate::downloads::{self, DownloadRegistry};
use crate::env::Env;
use crate::ext_proto::{
    self, ExtEvent, ExtReply, ExtWorld, HelperToExt, MAX_EVAL_SCRIPT, MAX_FRAME_KEYS,
};
use crate::frames::FrameBuffers;
use crate::perms::{self, PermsState};
use crate::policy::{self, PolicyState};
use crate::schemes::{self, SchemeRegistry};

pub const LINUX_EXTENSIONS_NOTICE: &str = "Browser extensions are not available on Linux yet";
const MAX_CAPTURE_BYTES: usize = 16 * 1024 * 1024;
const MAX_INFLIGHT_PRINTS: usize = 8;
const CROSS_ORIGIN_GUARD: &str = include_str!("../../../resources/browser/cross-origin-guard.js");
const PAGE_WEB_MESSAGE_SHIM: &str = "(function(){if(!window.chrome)window.chrome={};if(!window.chrome.webview){window.chrome.webview={postMessage:function(m){var h=window.webkit&&window.webkit.messageHandlers&&window.webkit.messageHandlers.termurionPage;var send=h&&h.postMessage;if(typeof send==='function')return send.call(h,m===undefined?null:m);}};}})();\n";
const CANARY_JS: &str = "globalThis.__termurionCanary = 1;";
static PRINT_SEQ: AtomicU64 = AtomicU64::new(1);
static PRINT_DIR_OWNED: AtomicBool = AtomicBool::new(false);

pub struct WorldState {
    pub world_open: bool,
    pub web_message: bool,
    pub ext_key: Option<[u8; 32]>,
    pub next_script_seq: u64,
    pub installed_scripts: HashMap<String, UserScript>,
    pub live_subframes: HashSet<u64>,
    pub main_frame_alive: bool,
}

impl WorldState {
    fn new(web_message: bool, ext_key: Option<[u8; 32]>) -> Self {
        Self {
            world_open: false,
            web_message,
            ext_key,
            next_script_seq: 1,
            installed_scripts: HashMap::new(),
            live_subframes: HashSet::new(),
            main_frame_alive: false,
        }
    }

    fn reset(&mut self) {
        self.main_frame_alive = false;
        self.live_subframes.clear();
    }
}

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
    pub world: Rc<RefCell<WorldState>>,
    closed: bool,
}

/// Whether a view of this size fits one frame blob.
pub fn fits_frame(w: u32, h: u32) -> bool {
    (w as u64) * (h as u64) * 4 <= MAX_BLOB as u64
}

/// The size itself, or with its height cut to the most that one frame blob holds.
pub fn frame_size(w: u32, h: u32) -> (u32, u32) {
    if fits_frame(w, h) {
        return (w, h);
    }
    let cut = termurion_web_ipc::max_rows(w);
    eprintln!("termurion-web-gtk: view {w}x{h} is over the frame cap, using {w}x{cut}");
    (w, cut)
}

pub fn validate_setup(ephemeral_env: bool, setup: &ViewSetupWire) -> Result<(), &'static str> {
    if setup.in_private && !ephemeral_env {
        return Err("private view requires an ephemeral env");
    }
    Ok(())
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
    ) -> Result<Self, &'static str> {
        validate_setup(env.ephemeral, setup)?;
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
        let world = Rc::new(RefCell::new(WorldState::new(
            setup.web_message,
            env.ext_key,
        )));

        if let Some(ucm) = webview.user_content_manager() {
            if setup.web_message {
                let shim = UserScript::new(
                    PAGE_WEB_MESSAGE_SHIM,
                    UserContentInjectedFrames::AllFrames,
                    UserScriptInjectionTime::Start,
                    &[],
                    &[],
                );
                ucm.add_script(&shim);
            }
            // Every frame: one of another origin gets no notifications and no location. WebKitGTK
            // names no frame in a permission request, so the app cannot refuse it there. The web
            // extension applies the same refusal on each new window object; this is the second layer.
            if setup.permissions {
                ucm.add_script(&UserScript::new(
                    CROSS_ORIGIN_GUARD,
                    UserContentInjectedFrames::AllFrames,
                    UserScriptInjectionTime::Start,
                    &[],
                    &[],
                ));
            }
            for s in setup.scripts.iter().take(MAX_SCRIPTS) {
                let us = UserScript::new(
                    s,
                    UserContentInjectedFrames::TopFrame,
                    UserScriptInjectionTime::Start,
                    &[],
                    &[],
                );
                ucm.add_script(&us);
            }
        }

        schemes::register_view(&schemes, webview.as_ptr() as usize, id, policy.clone());
        downloads::ensure_connected(&env.context, &downloads, &conn, &main_loop);
        downloads::register_view(&downloads, webview.as_ptr() as usize, id, setup.downloads);
        adblock::register_view(&adblock, id, &webview, setup.adblock);
        connect_user_messages(&webview, id, &world, &conn, &main_loop);
        if setup.web_message {
            send_to_ext(&webview, &HelperToExt::Config { web_message: true }, |_| {});
        }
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
                let title = truncate_chars(
                    &wv.title().map(|s| s.to_string()).unwrap_or_default(),
                    MAX_TITLE,
                );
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
                let url = truncate_bytes(
                    &wv.uri().map(|s| s.to_string()).unwrap_or_default(),
                    MAX_URL,
                );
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

        Ok(Self {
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
            world,
            closed: false,
        })
    }

    pub fn call(
        id: u64,
        host: &HostWindow,
        webview: &WebView,
        data_manager: &WebsiteDataManager,
        frames: &Rc<RefCell<FrameBuffers>>,
        policy: &Rc<RefCell<PolicyState>>,
        perms: &Rc<RefCell<PermsState>>,
        downloads: &Rc<RefCell<DownloadRegistry>>,
        adblock: &Rc<RefCell<AdblockState>>,
        prints: &Rc<RefCell<PrintRegistry>>,
        world: &Rc<RefCell<WorldState>>,
        token: u64,
        op: Op,
        fd: Option<OwnedFd>,
        conn: &Rc<RefCell<Conn>>,
        main_loop: &glib::MainLoop,
    ) {
        match op {
            Op::Navigate { url } | Op::NavigateModel { url } | Op::NavigateTermurion { url } => {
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
                    policy.borrow_mut().note_app_navigate(&url);
                    webview.load_uri(&url);
                }
            }
            Op::Resize { w, h } => {
                let (w, h) = frame_size(w, h);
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
                policy.borrow_mut().note_app_bf_or_reload();
                webview.go_back();
            }
            Op::GoForward => {
                policy.borrow_mut().note_app_bf_or_reload();
                webview.go_forward();
            }
            Op::Reload => {
                policy.borrow_mut().note_app_bf_or_reload();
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
                let guard =
                    glib::thread_guard::ThreadGuard::new((id, conn.clone(), main_loop.clone()));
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
            Op::SetPermissionState {
                kind,
                origin,
                state,
                ..
            } => {
                perms::set_permission_state(webview, kind, &origin, state);
            }
            Op::NotificationReport {
                report_token,
                report,
            } => {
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
            Op::OpenWorld => {
                open_world_op(id, webview, world, token, conn, main_loop);
            }
            Op::InstallWorldScript {
                world: target_world,
                source,
                all_frames,
            } => {
                install_world_script_op(
                    id,
                    webview,
                    world,
                    target_world,
                    source,
                    all_frames,
                    fd,
                    token,
                    conn,
                    main_loop,
                );
            }
            Op::RemoveWorldScript { id: script_id } => {
                remove_world_script_op(webview, world, &script_id);
            }
            Op::SetWorldOpen { open } => {
                world.borrow_mut().world_open = open;
            }
            Op::EvalInWorld { frame, script } => {
                eval_op(
                    id,
                    webview,
                    world,
                    ExtWorld::Client,
                    frame,
                    script,
                    fd,
                    true,
                    token,
                    conn,
                    main_loop,
                );
            }
            Op::EvalInPage {
                frame,
                script,
                await_promise,
                ..
            } => {
                eval_op(
                    id,
                    webview,
                    world,
                    ExtWorld::Page,
                    frame,
                    script,
                    fd,
                    await_promise,
                    token,
                    conn,
                    main_loop,
                );
            }
            Op::ResourceTree => {
                resource_tree_op(id, webview, world, token, conn, main_loop);
            }
            Op::ReadFrameResource { frame, url, cap } => {
                read_frame_resource_op(id, webview, world, frame, url, cap, token, conn, main_loop);
            }
            Op::WatchFrames
            | Op::PostJson { .. }
            | Op::AllowScriptDialogs
            | Op::ReadPermissionStates
            | Op::InsertText { .. }
            | Op::DispatchKey { .. }
            | Op::DispatchMouse { .. }
            | Op::ResetNavigationHistory
            | Op::SetSuppressInterruptions { .. } => {
                if token != 0 {
                    send_script_done(conn, main_loop, id, token, false, "not implemented yet");
                }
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
                frames
                    .borrow_mut()
                    .on_ack(buf, surface.as_ref(), |msg, fd| {
                        crate::send_packet(conn, main_loop, msg, fd)
                    });
            }
            HostWindow::X11 { surface, .. } => {
                let img = surface.borrow().clone();
                frames.borrow_mut().on_ack(buf, img.as_deref(), |msg, fd| {
                    crate::send_packet(conn, main_loop, msg, fd)
                });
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
        {
            let mut ws = self.world.borrow_mut();
            ws.world_open = false;
            ws.installed_scripts.clear();
            ws.reset();
        }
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

/// A read-only memfd holding `bytes`.
fn sealed_blob(name: &str, bytes: &[u8]) -> Result<OwnedFd, &'static str> {
    let mfd = termurion_web_ipc::memfd_unsealed(name, bytes.len())
        .map_err(|_| "memfd allocation failed")?;
    write_all_fd(mfd.as_fd(), bytes).map_err(|_| "memfd write failed")?;
    termurion_web_ipc::seal_ro(mfd.as_fd()).map_err(|_| "memfd seal failed")?;
    Ok(mfd)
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
    let mfd = match sealed_blob(name, bytes) {
        Ok(mfd) => mfd,
        Err(why) => {
            send_blob_err(view, token, why, conn, main_loop);
            return;
        }
    };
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

/// Opens the print output without following a link: the name is predictable.
fn open_print_output(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
}

fn read_regular_bounded(path: &std::path::Path, max_len: usize) -> Result<Vec<u8>, &'static str> {
    let f = open_print_output(path).map_err(|_| "print output missing")?;
    // Asked of the open file, so it is the one that is read.
    let meta = f.metadata().map_err(|_| "print output missing")?;
    if !meta.is_file() {
        return Err("invalid print output file");
    }
    let len = usize::try_from(meta.len()).unwrap_or(usize::MAX);
    if len == 0 || len > max_len {
        return Err("print output empty or too large");
    }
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

fn send_script_done(
    conn: &Rc<RefCell<Conn>>,
    main_loop: &glib::MainLoop,
    view: u64,
    token: u64,
    ok: bool,
    text: &str,
) {
    crate::send_packet(
        conn,
        main_loop,
        &FromHelper::Event {
            view,
            ev: EventWire::ScriptDone {
                token,
                ok,
                text: ext_proto::truncate_bytes(text, if ok { MAX_MESSAGE } else { MAX_WHY }),
            },
        },
        None,
    );
}

fn read_payload(
    p: PayloadWire,
    fd: Option<OwnedFd>,
    max_len: usize,
) -> Result<String, &'static str> {
    match p {
        PayloadWire::Inline { text } => {
            if text.len() > max_len {
                return Err("script exceeds maximum size");
            }
            Ok(text)
        }
        PayloadWire::Blob { len } => {
            if len > max_len || len > MAX_BLOB {
                return Err("script exceeds maximum size");
            }
            let Some(mfd) = fd else {
                return Err("missing script blob fd");
            };
            let mapping = map_ro(mfd.as_fd(), len).map_err(|_| "script blob map failed")?;
            let text = std::str::from_utf8(&mapping.as_slice()[..len])
                .map_err(|_| "script blob is not utf-8")?;
            Ok(text.to_string())
        }
    }
}

fn send_to_ext(
    webview: &WebView,
    req: &HelperToExt,
    cb: impl FnOnce(Result<UserMessage, glib::Error>) + 'static,
) {
    let Ok(json) = serde_json::to_string(req) else {
        return;
    };
    let params = json.to_variant();
    let msg = UserMessage::new(ext_proto::USER_MSG_NAME, Some(&params));
    webview.send_message_to_page(&msg, gio::Cancellable::NONE, cb);
}

/// The JSON of an extension reply that carries no blob, once its name and key are checked.
fn ext_reply_json(
    reply: &UserMessage,
    ext_key: &[u8; 32],
    max: usize,
) -> Result<String, &'static str> {
    if reply.name().as_deref() != Some(ext_proto::USER_MSG_NAME) {
        return Err("unexpected extension reply name");
    }
    let Some(params) = reply.parameters() else {
        return Err("missing extension reply parameters");
    };
    if params.type_().as_str() != "(ays)" {
        return Err("invalid extension reply signature");
    }
    let key_var = params.child_value(0);
    let Ok(key_bytes) = key_var.fixed_array::<u8>() else {
        return Err("invalid extension reply key");
    };
    if !ext_proto::ct_eq_32(key_bytes, ext_key) {
        return Err("extension key mismatch");
    }
    let json_var = params.child_value(1);
    let Some(json_str) = json_var.str() else {
        return Err("invalid extension reply json");
    };
    // Measured on the borrowed string, so an oversized reply is never copied.
    if json_str.len() > max {
        return Err("the resource tree is too large");
    }
    Ok(json_str.to_owned())
}

/// The tree of an extension reply, read within the tree's caps. A small reply that is no tree may
/// say why.
fn read_ext_tree(json: &str) -> Result<Vec<FrameResourcesWire>, String> {
    let bad = || "bad resource tree".to_string();
    if json.len() > MAX_TREE_BLOB {
        return Err(bad());
    }
    match decode_ext_resource_tree(json.as_bytes()) {
        Ok(frames) => Ok(frames),
        Err(_) if json.len() <= MAX_MESSAGE => {
            match ext_proto::decode_ext_reply(json.as_bytes(), 0) {
                Ok(ExtReply::Err { why }) => Err(why),
                _ => Err(bad()),
            }
        }
        Err(_) => Err(bad()),
    }
}

fn decode_ext_reply_msg(
    reply: &UserMessage,
    ext_key: &[u8; 32],
    max_bytes: usize,
    max_blob: usize,
) -> Result<(ExtReply, Option<Vec<u8>>), &'static str> {
    if reply.name().as_deref() != Some(ext_proto::USER_MSG_NAME) {
        return Err("unexpected extension reply name");
    }
    let Some(params) = reply.parameters() else {
        return Err("missing extension reply parameters");
    };
    let ty = params.type_();
    let ty_str = ty.as_str();
    let is_blob = match ty_str {
        "(ays)" => false,
        "(aysay)" if max_blob > 0 => true,
        "(aysay)" => return Err("unexpected extension blob"),
        _ => return Err("invalid extension reply signature"),
    };
    let key_var = params.child_value(0);
    let Ok(key_bytes) = key_var.fixed_array::<u8>() else {
        return Err("invalid extension reply key");
    };
    if !ext_proto::ct_eq_32(key_bytes, ext_key) {
        return Err("extension key mismatch");
    }
    let json_var = params.child_value(1);
    let Some(json_str) = json_var.str() else {
        return Err("invalid extension reply json");
    };
    let parsed = ext_proto::decode_ext_reply(json_str.as_bytes(), max_bytes)?;
    let blob = if is_blob {
        let data_var = params.child_value(2);
        let Ok(slice) = data_var.fixed_array::<u8>() else {
            return Err("invalid extension reply blob");
        };
        if slice.len() > max_blob {
            return Err("extension blob over cap");
        }
        Some(slice.to_vec())
    } else {
        None
    };
    Ok((parsed, blob))
}

fn route_ext_event(ws: &mut WorldState, ev: ExtEvent) -> (Option<EventWire>, bool) {
    let mut resend_web_message = false;
    let out_ev: Option<EventWire> = match ev {
        ExtEvent::WorldReset {} => {
            ws.reset();
            Some(EventWire::WorldReset)
        }
        ExtEvent::FrameAlive { frame, main, .. } => {
            let emit = if main {
                ws.main_frame_alive = true;
                if ws.web_message {
                    resend_web_message = true;
                }
                true
            } else if ws.live_subframes.contains(&frame) {
                false
            } else if ws.live_subframes.len() < MAX_FRAME_KEYS {
                ws.live_subframes.insert(frame);
                true
            } else {
                false
            };
            emit.then_some(EventWire::WorldFrame {
                frame: (!main).then_some(frame),
                alive: true,
            })
        }
        ExtEvent::FrameGone { frame } => {
            let removed = ws.live_subframes.remove(&frame);
            removed.then_some(EventWire::WorldFrame {
                frame: Some(frame),
                alive: false,
            })
        }
        ExtEvent::Msg {
            world: msg_world,
            frame,
            main,
            uri,
            payload,
        } => {
            if payload.len() > MAX_MESSAGE {
                None
            } else {
                match msg_world {
                    ExtWorld::Client => {
                        if ext_proto::is_hello_payload(&payload) {
                            None
                        } else {
                            let allowed =
                                ws.world_open && (main || ws.live_subframes.contains(&frame));
                            allowed.then(|| EventWire::WorldMessage {
                                frame: (!main).then_some(frame),
                                origin: ext_proto::origin_for_world_msg(&uri),
                                payload,
                            })
                        }
                    }
                    ExtWorld::Page => {
                        if !ws.web_message {
                            None
                        } else if main {
                            Some(EventWire::Message {
                                json: payload,
                                source: ext_proto::truncate_bytes(&uri, MAX_URL),
                            })
                        } else {
                            Some(EventWire::FrameMessage {
                                frame,
                                json: payload,
                                source: ext_proto::truncate_bytes(&uri, MAX_URL),
                            })
                        }
                    }
                }
            }
        }
    };
    (out_ev, resend_web_message)
}

fn handle_ext_event(
    webview: &WebView,
    view: u64,
    world: &Rc<RefCell<WorldState>>,
    ev: ExtEvent,
    conn: &Rc<RefCell<Conn>>,
    main_loop: &glib::MainLoop,
) {
    let (out_ev, resend_web_message) = {
        let mut ws = world.borrow_mut();
        route_ext_event(&mut ws, ev)
    };

    if resend_web_message {
        send_to_ext(webview, &HelperToExt::Config { web_message: true }, |_| {});
    }
    if let Some(ev) = out_ev {
        crate::send_packet(conn, main_loop, &FromHelper::Event { view, ev }, None);
    }
}

fn connect_user_messages(
    webview: &WebView,
    view: u64,
    world: &Rc<RefCell<WorldState>>,
    conn: &Rc<RefCell<Conn>>,
    main_loop: &glib::MainLoop,
) {
    let world_cb = world.clone();
    let conn_cb = conn.clone();
    let loop_cb = main_loop.clone();
    webview.connect_user_message_received(move |wv, msg| {
        if msg.name().as_deref() != Some(ext_proto::USER_MSG_NAME) {
            return false;
        }
        let Some(params) = msg.parameters() else {
            return true;
        };
        if params.type_().as_str() != "(ays)" {
            return true;
        }
        let key_var = params.child_value(0);
        let Ok(key_bytes) = key_var.fixed_array::<u8>() else {
            return true;
        };
        let Some(ext_key) = world_cb.borrow().ext_key else {
            return true;
        };
        if !ext_proto::ct_eq_32(key_bytes, &ext_key) {
            return true;
        }
        let json_var = params.child_value(1);
        let Some(json_str) = json_var.str() else {
            return true;
        };
        let Ok(ev) = ext_proto::decode_ext_event(json_str.as_bytes()) else {
            return true;
        };
        handle_ext_event(wv, view, &world_cb, ev, &conn_cb, &loop_cb);
        true
    });
}

fn open_world_op(
    view: u64,
    webview: &WebView,
    world: &Rc<RefCell<WorldState>>,
    token: u64,
    conn: &Rc<RefCell<Conn>>,
    main_loop: &glib::MainLoop,
) {
    let Some(ext_key) = world.borrow().ext_key else {
        if token != 0 {
            send_script_done(
                conn,
                main_loop,
                view,
                token,
                false,
                "web extension unavailable",
            );
        }
        return;
    };
    let conn_cb = conn.clone();
    let loop_cb = main_loop.clone();
    send_to_ext(webview, &HelperToExt::OpenWorld, move |res| {
        if token == 0 {
            return;
        }
        match res {
            Ok(msg) => match decode_ext_reply_msg(&msg, &ext_key, MAX_MESSAGE, 0) {
                Ok((ExtReply::Ok, None)) => {
                    send_script_done(&conn_cb, &loop_cb, view, token, true, "{}");
                }
                Ok((ExtReply::Err { why }, _)) => {
                    send_script_done(&conn_cb, &loop_cb, view, token, false, &why);
                }
                Ok(_) => {
                    send_script_done(
                        &conn_cb,
                        &loop_cb,
                        view,
                        token,
                        false,
                        "unexpected extension reply",
                    );
                }
                Err(why) => {
                    send_script_done(&conn_cb, &loop_cb, view, token, false, why);
                }
            },
            Err(e) => {
                send_script_done(&conn_cb, &loop_cb, view, token, false, &e.to_string());
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn install_world_script_op(
    view: u64,
    webview: &WebView,
    world: &Rc<RefCell<WorldState>>,
    target_world: WorldWire,
    source: PayloadWire,
    all_frames: bool,
    fd: Option<OwnedFd>,
    token: u64,
    conn: &Rc<RefCell<Conn>>,
    main_loop: &glib::MainLoop,
) {
    let src = match read_payload(source, fd, MAX_EVAL_SCRIPT) {
        Ok(s) => s,
        Err(why) => {
            if token != 0 {
                send_script_done(conn, main_loop, view, token, false, why);
            }
            return;
        }
    };
    let injected = if all_frames {
        UserContentInjectedFrames::AllFrames
    } else {
        UserContentInjectedFrames::TopFrame
    };
    let us = match target_world {
        WorldWire::Client => UserScript::for_world(
            &src,
            injected,
            UserScriptInjectionTime::Start,
            ext_proto::WORLD_NAME,
            &[],
            &[],
        ),
        WorldWire::Page => {
            UserScript::new(&src, injected, UserScriptInjectionTime::Start, &[], &[])
        }
    };
    let (id, ext_key_opt, world_open) = {
        let mut ws = world.borrow_mut();
        if ws.installed_scripts.len() >= MAX_SCRIPTS {
            if token != 0 {
                drop(ws);
                send_script_done(
                    conn,
                    main_loop,
                    view,
                    token,
                    false,
                    "too many installed scripts",
                );
            }
            return;
        }
        if ws.ext_key.is_none() && (ws.world_open || src == CANARY_JS) {
            if token != 0 {
                drop(ws);
                send_script_done(
                    conn,
                    main_loop,
                    view,
                    token,
                    false,
                    "web extension unavailable",
                );
            }
            return;
        }
        let seq = ws.next_script_seq;
        ws.next_script_seq = seq.saturating_add(1);
        let id = format!("ws-{seq}");
        ws.installed_scripts.insert(id.clone(), us.clone());
        (id, ws.ext_key, ws.world_open)
    };
    if let Some(ucm) = webview.user_content_manager() {
        ucm.add_script(&us);
    }

    if !(world_open || src == CANARY_JS) {
        if token != 0 {
            let ok_json = serde_json::json!({ "id": id }).to_string();
            send_script_done(conn, main_loop, view, token, true, &ok_json);
        }
        return;
    }

    let Some(ext_key) = ext_key_opt else {
        return;
    };

    let ext_w = match target_world {
        WorldWire::Client => ExtWorld::Client,
        WorldWire::Page => ExtWorld::Page,
    };
    let req = HelperToExt::Eval {
        world: ext_w,
        frame: None,
        script: src,
        await_promise: false,
        max_bytes: MAX_MESSAGE,
    };
    let wv_weak = webview.downgrade();
    let world_weak = Rc::downgrade(world);
    let conn_cb = conn.clone();
    let loop_cb = main_loop.clone();
    send_to_ext(webview, &req, move |res| {
        let eval_res: Result<(), String> = match res {
            Ok(msg) => match decode_ext_reply_msg(&msg, &ext_key, MAX_MESSAGE, 0) {
                Ok((ExtReply::EvalOk { .. }, None)) => Ok(()),
                Ok((ExtReply::Err { why }, _)) => Err(why),
                Ok(_) => Err("unexpected extension reply".to_string()),
                Err(why) => Err(why.to_string()),
            },
            Err(e) => Err(e.to_string()),
        };
        match eval_res {
            Ok(()) => {
                if token != 0 {
                    let ok_json = serde_json::json!({ "id": id }).to_string();
                    send_script_done(&conn_cb, &loop_cb, view, token, true, &ok_json);
                }
            }
            Err(why) => {
                let removed = world_weak
                    .upgrade()
                    .and_then(|w_rc| w_rc.borrow_mut().installed_scripts.remove(&id));
                if let Some(rm_us) = removed
                    && let Some(wv) = wv_weak.upgrade()
                    && let Some(ucm) = wv.user_content_manager()
                {
                    ucm.remove_script(&rm_us);
                }
                if token != 0 {
                    send_script_done(&conn_cb, &loop_cb, view, token, false, &why);
                }
            }
        }
    });
}

fn remove_world_script_op(webview: &WebView, world: &Rc<RefCell<WorldState>>, id: &str) {
    let removed = world.borrow_mut().installed_scripts.remove(id);
    if let Some(us) = removed
        && let Some(ucm) = webview.user_content_manager()
    {
        ucm.remove_script(&us);
    }
}

#[allow(clippy::too_many_arguments)]
fn eval_op(
    view: u64,
    webview: &WebView,
    world: &Rc<RefCell<WorldState>>,
    ext_world: ExtWorld,
    frame: Option<u64>,
    script: PayloadWire,
    fd: Option<OwnedFd>,
    await_promise: bool,
    token: u64,
    conn: &Rc<RefCell<Conn>>,
    main_loop: &glib::MainLoop,
) {
    let src = match read_payload(script, fd, MAX_EVAL_SCRIPT) {
        Ok(s) => s,
        Err(why) => {
            if token != 0 {
                send_script_done(conn, main_loop, view, token, false, why);
            }
            return;
        }
    };
    let ext_key_opt = {
        let ws = world.borrow();
        if let Some(fid) = frame
            && !ws.live_subframes.contains(&fid)
        {
            if token != 0 {
                drop(ws);
                send_script_done(conn, main_loop, view, token, false, "unknown frame");
            }
            return;
        }
        ws.ext_key
    };
    let Some(ext_key) = ext_key_opt else {
        if token != 0 {
            send_script_done(
                conn,
                main_loop,
                view,
                token,
                false,
                "web extension unavailable",
            );
        }
        return;
    };
    let req = HelperToExt::Eval {
        world: ext_world,
        frame,
        script: src,
        await_promise,
        max_bytes: MAX_MESSAGE,
    };
    let conn_cb = conn.clone();
    let loop_cb = main_loop.clone();
    send_to_ext(webview, &req, move |res| {
        if token == 0 {
            return;
        }
        match res {
            Ok(msg) => match decode_ext_reply_msg(&msg, &ext_key, MAX_MESSAGE, 0) {
                Ok((ExtReply::EvalOk { json }, None)) => {
                    send_script_done(&conn_cb, &loop_cb, view, token, true, &json);
                }
                Ok((ExtReply::Err { why }, _)) => {
                    send_script_done(&conn_cb, &loop_cb, view, token, false, &why);
                }
                Ok(_) => {
                    send_script_done(
                        &conn_cb,
                        &loop_cb,
                        view,
                        token,
                        false,
                        "unexpected extension reply",
                    );
                }
                Err(why) => {
                    send_script_done(&conn_cb, &loop_cb, view, token, false, why);
                }
            },
            Err(e) => {
                send_script_done(&conn_cb, &loop_cb, view, token, false, &e.to_string());
            }
        }
    });
}

/// How a resource tree goes to the app: in a packet, or whole in a blob.
enum TreeSend {
    Inline(FromHelper),
    Blob(Vec<u8>),
    TooLarge,
}

fn resource_tree_packet(view: u64, token: u64, frames: Vec<FrameResourcesWire>) -> TreeSend {
    // Past this the entries alone are over a packet, so the tree is not encoded twice.
    let entries: usize = frames.iter().map(|f| f.resources.len()).sum();
    if entries <= MAX_PACKET / 8 {
        let pkt = FromHelper::Event {
            view,
            ev: EventWire::ResourceTree {
                token,
                ok: true,
                frames: frames.clone(),
                err: None,
            },
        };
        if serde_json::to_vec(&pkt).is_ok_and(|b| b.len() <= MAX_PACKET) {
            return TreeSend::Inline(pkt);
        }
    }
    match serde_json::to_vec(&frames) {
        Ok(bytes) if bytes.len() <= MAX_TREE_BLOB => TreeSend::Blob(bytes),
        _ => TreeSend::TooLarge,
    }
}

fn resource_tree_op(
    view: u64,
    webview: &WebView,
    world: &Rc<RefCell<WorldState>>,
    token: u64,
    conn: &Rc<RefCell<Conn>>,
    main_loop: &glib::MainLoop,
) {
    let Some(ext_key) = world.borrow().ext_key else {
        crate::send_packet(
            conn,
            main_loop,
            &FromHelper::Event {
                view,
                ev: EventWire::ResourceTree {
                    token,
                    ok: false,
                    frames: Vec::new(),
                    err: Some("web extension unavailable".to_string()),
                },
            },
            None,
        );
        return;
    };
    let conn_cb = conn.clone();
    let loop_cb = main_loop.clone();
    send_to_ext(webview, &HelperToExt::Resources, move |res| {
        let send_err = |why: &str| {
            crate::send_packet(
                &conn_cb,
                &loop_cb,
                &FromHelper::Event {
                    view,
                    ev: EventWire::ResourceTree {
                        token,
                        ok: false,
                        frames: Vec::new(),
                        err: Some(ext_proto::truncate_bytes(why, MAX_WHY)),
                    },
                },
                None,
            );
        };
        let tree = match res {
            Ok(msg) => ext_reply_json(&msg, &ext_key, MAX_TREE_BLOB)
                .map_err(str::to_string)
                .and_then(|json| read_ext_tree(&json)),
            Err(e) => Err(e.to_string()),
        };
        let wire = match tree {
            Ok(wire) => wire,
            Err(why) => return send_err(&why),
        };
        match resource_tree_packet(view, token, wire) {
            TreeSend::Inline(pkt) => {
                crate::send_packet(&conn_cb, &loop_cb, &pkt, None);
            }
            TreeSend::Blob(bytes) => match sealed_blob("web-tree", &bytes) {
                Ok(mfd) => {
                    let blob = FromHelper::Blob {
                        view,
                        token,
                        len: bytes.len(),
                    };
                    crate::send_packet(&conn_cb, &loop_cb, &blob, Some(mfd.as_fd()));
                }
                Err(why) => send_err(why),
            },
            TreeSend::TooLarge => send_err("the resource tree is too large"),
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn read_frame_resource_op(
    view: u64,
    webview: &WebView,
    world: &Rc<RefCell<WorldState>>,
    frame: Option<u64>,
    url: String,
    cap: usize,
    token: u64,
    conn: &Rc<RefCell<Conn>>,
    main_loop: &glib::MainLoop,
) {
    if cap == 0 {
        send_blob_err(view, token, "resource size cap is zero", conn, main_loop);
        return;
    }
    let eff_cap = cap.min(MAX_BLOB);
    let ext_key_opt = {
        let ws = world.borrow();
        if let Some(fid) = frame
            && !ws.live_subframes.contains(&fid)
        {
            drop(ws);
            send_blob_err(view, token, "unknown frame", conn, main_loop);
            return;
        }
        ws.ext_key
    };
    let Some(ext_key) = ext_key_opt else {
        send_blob_err(view, token, "web extension unavailable", conn, main_loop);
        return;
    };

    if frame.is_none()
        && let Some(main_res) = webview.main_resource()
        && let Some(res_uri) = main_res.uri()
        && strip_fragment(res_uri.as_str()) == strip_fragment(&url)
    {
        let conn_cb = conn.clone();
        let loop_cb = main_loop.clone();
        WebResourceExt::data(&main_res, gio::Cancellable::NONE, move |res| match res {
            Ok(bytes) => {
                send_blob(
                    view,
                    token,
                    "web-resource",
                    &bytes,
                    eff_cap,
                    &conn_cb,
                    &loop_cb,
                );
            }
            Err(_) => {
                send_blob_err(view, token, "main resource read failed", &conn_cb, &loop_cb);
            }
        });
        return;
    }

    let req = HelperToExt::Fetch {
        frame,
        url,
        cap: eff_cap,
    };
    let conn_cb = conn.clone();
    let loop_cb = main_loop.clone();
    send_to_ext(webview, &req, move |res| match res {
        Ok(msg) => match decode_ext_reply_msg(&msg, &ext_key, MAX_MESSAGE, eff_cap) {
            Ok((ExtReply::FetchOk, Some(bytes))) => {
                send_blob(
                    view,
                    token,
                    "web-resource",
                    &bytes,
                    eff_cap,
                    &conn_cb,
                    &loop_cb,
                );
            }
            Ok((ExtReply::Err { why }, _)) => {
                send_blob_err(view, token, &why, &conn_cb, &loop_cb);
            }
            Ok(_) => {
                send_blob_err(view, token, "unexpected fetch reply", &conn_cb, &loop_cb);
            }
            Err(why) => {
                send_blob_err(view, token, why, &conn_cb, &loop_cb);
            }
        },
        Err(e) => {
            send_blob_err(view, token, &e.to_string(), &conn_cb, &loop_cb);
        }
    });
}

fn strip_fragment(url: &str) -> &str {
    url.split('#').next().unwrap_or(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn print_cleanup_removes_inflight_pdfs_and_owned_dir() {
        let base =
            std::env::temp_dir().join(format!("termurion-print-test-{}", std::process::id()));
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

    #[test]
    fn the_extension_stops_at_the_apps_tree_caps() {
        use termurion_web_ipc::msg as app;
        assert_eq!(ext_proto::MAX_TREE_RESOURCES, app::MAX_TREE_RESOURCES);
        assert_eq!(ext_proto::MAX_TREE_STRING_BYTES, app::MAX_TREE_STRING_BYTES);
        assert_eq!(ext_proto::MAX_TREE_BLOB, app::MAX_TREE_BLOB);
    }

    #[test]
    fn an_oversized_extension_reply_is_refused_before_it_is_copied() {
        let key = [7u8; 32];
        let reply = |json: &str| {
            let params = (key.to_vec(), json.to_string()).to_variant();
            UserMessage::new(ext_proto::USER_MSG_NAME, Some(&params))
        };
        let json = "[]".repeat(8);
        assert_eq!(ext_reply_json(&reply(&json), &key, json.len()).as_deref(), Ok(json.as_str()));
        assert_eq!(
            ext_reply_json(&reply(&json), &key, json.len() - 1),
            Err("the resource tree is too large")
        );
        assert_eq!(
            ext_reply_json(&reply(&json), &[0u8; 32], json.len()),
            Err("extension key mismatch")
        );
    }

    #[test]
    fn an_oversized_view_is_cut_to_the_largest_frame() {
        assert_eq!(frame_size(1920, 1080), (1920, 1080));
        let (w, h) = frame_size(6016, 3384);
        assert_eq!(w, 6016);
        assert!(fits_frame(w, h) && !fits_frame(w, h + 1));
        assert_eq!(
            frame_size(16384, 16384),
            (16384, (MAX_BLOB / (16384 * 4)) as u32)
        );
    }

    #[test]
    fn print_temp_pdf_refuses_a_symlink() {
        let dir = std::env::temp_dir().join(format!("termurion-pdf-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("secret");
        let link = dir.join("print-1-1-1.pdf");
        std::fs::write(&target, b"%PDF-1.4 secret\n").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();

        // The open itself refuses the link, so a swap after any earlier check gets nothing.
        assert!(open_print_output(&link).is_err());
        assert!(open_print_output(&target).is_ok());
        assert_eq!(
            read_regular_bounded(&link, 1024),
            Err("print output missing")
        );
        assert_eq!(
            read_regular_bounded(&target, 1024).unwrap(),
            b"%PDF-1.4 secret\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_resource_tree_over_one_packet_travels_whole_as_a_blob() {
        let tree = |count: usize| {
            vec![FrameResourcesWire {
                frame: None,
                url: "https://example.com/".to_string(),
                resources: (0..count)
                    .map(|i| {
                        (
                            format!("https://example.com/assets/{i}/item.js"),
                            "text/javascript".to_string(),
                        )
                    })
                    .collect(),
            }]
        };
        assert!(matches!(
            resource_tree_packet(1, 99, tree(3)),
            TreeSend::Inline(_)
        ));
        let TreeSend::Blob(bytes) = resource_tree_packet(1, 99, tree(100_000)) else {
            panic!("a large tree goes as a blob");
        };
        let back: Vec<FrameResourcesWire> = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(back, tree(100_000));
    }

    #[test]
    fn page_world_subframe_message_emits_frame_message() {
        let mut world = WorldState::new(true, None);
        let (ev, resend) = route_ext_event(
            &mut world,
            ExtEvent::Msg {
                world: ExtWorld::Page,
                frame: 7,
                main: false,
                uri: "https://sub.example/".to_string(),
                payload: "{\"a\":1}".to_string(),
            },
        );
        assert!(!resend);
        assert!(matches!(
            ev,
            Some(EventWire::FrameMessage { frame: 7, ref json, ref source })
                if json == "{\"a\":1}" && source == "https://sub.example/"
        ));
        let (ev_main, _) = route_ext_event(
            &mut world,
            ExtEvent::Msg {
                world: ExtWorld::Page,
                frame: 0,
                main: true,
                uri: "https://main.example/".to_string(),
                payload: "{\"b\":2}".to_string(),
            },
        );
        assert!(matches!(
            ev_main,
            Some(EventWire::Message { ref json, ref source })
                if json == "{\"b\":2}" && source == "https://main.example/"
        ));
        world.web_message = false;
        let (ev_disabled, _) = route_ext_event(
            &mut world,
            ExtEvent::Msg {
                world: ExtWorld::Page,
                frame: 7,
                main: false,
                uri: "https://sub.example/".to_string(),
                payload: "{\"c\":3}".to_string(),
            },
        );
        assert!(ev_disabled.is_none());
    }

    #[test]
    fn private_view_rejected_on_non_ephemeral_env() {
        let mut setup = ViewSetupWire::default();
        setup.in_private = true;
        assert!(validate_setup(false, &setup).is_err());
        assert!(validate_setup(true, &setup).is_ok());
        setup.in_private = false;
        assert!(validate_setup(false, &setup).is_ok());
    }
}
