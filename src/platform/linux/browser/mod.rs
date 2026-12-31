//! Embedded browser on Linux via the isolated `termurion-web-gtk` helper process.

mod frames;
mod helper;
mod input;
mod popover;
mod raster;

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use termurion_web_ipc::msg::MAX_DIMENSION;
use termurion_web_ipc::{
    AnswerWire, MenuEntryWire, NoteReportWire, Op, StoreWire, ViewSetupWire, WorldWire,
};

use super::super::Unsupported;
use crate::layout::Rect;
use crate::platform::browser::{NoteReport, ViewSetup};
use crate::scene::ImageQuad;
use crate::webhost::{
    Answer, EngineCaps, EnvOptions, Event, ExtensionSupport, FrameId, KeyEvent, KeyGate,
    MenuEntry, MouseEvent, PageEval, PageFrameId, PermAnswer, Posted, Sink, Store, ViewGate,
    ViewId, WebEngine,
};

pub use popover::WebPopover;
pub use raster::Rasterizer;

pub const LINUX_WEBKIT_HINT: &str = "Browser panes need WebKitGTK 2.40 or later. Install libwebkit2gtk-4.1-0 (Debian, Ubuntu), webkit2gtk4.1 (Fedora) or webkit2gtk-4.1 (Arch), then open the pane again.";

static NEXT_ENV_ID: AtomicU32 = AtomicU32::new(1);
static FOREGROUND_WIN: AtomicIsize = AtomicIsize::new(0);
static MAX_SCALE: AtomicU32 = AtomicU32::new(1);

pub fn available_at(dir: &Path) -> Result<(), Unsupported> {
    let bin = dir.join("termurion-web-gtk");
    let present = crate::localfs::LocalPath::judge(&bin)
        .is_some_and(|j| crate::localfs::is_file(&j));
    if present {
        Ok(())
    } else {
        Err(Unsupported { feature: "Browser", plural: false })
    }
}

fn helper_bin_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    available_at(dir).ok()?;
    Some(dir.join("termurion-web-gtk"))
}

/// The helper sends no focus event. A page that was just shown drops a key sent before it has
/// drawn, so the signal is its first frame after the show (`frames_drawn`).
pub const REPORTS_PAGE_FOCUS: bool = false;

pub fn page_key_dispatch() -> Result<(), Unsupported> {
    // A passed-on key goes the way a typed one does (`dispatch_key`).
    Ok(())
}

pub fn available() -> Result<(), Unsupported> {
    let Some(exe) = std::env::current_exe().ok() else {
        return Err(Unsupported { feature: "Browser", plural: false });
    };
    let Some(dir) = exe.parent() else {
        return Err(Unsupported { feature: "Browser", plural: false });
    };
    available_at(dir)
}

pub fn missing_runtime_text() -> &'static str {
    LINUX_WEBKIT_HINT
}

pub fn runtime_version(_fixed: Option<&Path>) -> Result<String, i32> {
    helper::probe_runtime_version(helper_bin_path())
}

pub fn fixed_runtime_check(_hint: &str) -> Result<PathBuf, String> {
    Err("WebKitGTK is loaded from the system.".to_string())
}

pub fn local_appdata() -> Option<PathBuf> {
    Some(crate::platform::unix::paths::data_base())
}

pub fn prepare_folder(path: &Path) -> Result<(), String> {
    let judged = crate::localfs::LocalPath::judge(path)
        .ok_or_else(|| "browser data folder refused".to_string())?;
    crate::localfs::create_dir_all(&judged).map_err(|e| e.to_string())
}

pub fn cleanup_files() {}

pub fn close_all() -> usize {
    helper::close_all_helpers();
    0
}

/// A web view's window takes the keyboard from the terminal's.
pub const CHILD_TAKES_FOCUS: bool = true;

pub fn foreground_root() -> Option<isize> {
    let h = FOREGROUND_WIN.load(Ordering::Relaxed);
    (h != 0).then_some(h)
}

pub fn note_foreground_window(handle: Option<isize>) {
    match handle {
        Some(h) if h != 0 => FOREGROUND_WIN.store(h, Ordering::Relaxed),
        _ => FOREGROUND_WIN.store(0, Ordering::Relaxed),
    }
}

pub fn note_monitor_scale(scale: f64) {
    if scale.is_finite() && scale > 0.0 {
        let s = scale.ceil().clamp(1.0, 16.0) as u32;
        MAX_SCALE.fetch_max(s, Ordering::Relaxed);
    }
}

fn current_scale() -> u32 {
    MAX_SCALE.load(Ordering::Relaxed).clamp(1, 16)
}

pub fn focus_window(_parent: isize) {}

pub(crate) fn linux_file_url_local(url: &str) -> bool {
    if crate::webhost::scheme_of(url) != "file" {
        return false;
    }
    let Some(path) = crate::semantic::file_url_path(url) else {
        return false;
    };
    if path.chars().any(|c| c.is_control()) || !path.starts_with('/') {
        return false;
    }
    crate::localfs::LocalPath::judge(Path::new(&path)).is_some()
}

pub fn default_browser_name() -> Option<String> {
    None
}

pub fn https_handler_name() -> Option<String> {
    None
}

pub fn default_view_in_private() -> bool {
    ViewSetup::default().in_private
}

pub fn handles_winit_input() -> bool {
    true
}

pub fn web_tick() {
    helper::web_tick_helpers();
}

pub fn take_frame_dirty(view: u64) -> bool {
    helper::take_any_frame_dirty(view)
}

/// How many frames view `view` has drawn so far.
pub fn frames_drawn(view: u64) -> u64 {
    helper::any_frames_drawn(view)
}

pub fn frame_quad(view: u64, rect: Rect) -> Option<ImageQuad> {
    helper::any_frame_quad(view, rect)
}

pub fn forward_winit_key(
    view: &WebView,
    physical: winit::keyboard::PhysicalKey,
    logical: winit::keyboard::Key,
    text: Option<&str>,
    pressed: bool,
    mods: crate::mouse::Mods,
) -> bool {
    view.forward_winit_key(physical, logical, text, pressed, mods)
}

pub fn forward_winit_text(view: &WebView, text: &str) {
    view.forward_winit_text(text);
}

pub fn forward_winit_mouse_button(
    view: &WebView,
    button: winit::event::MouseButton,
    pressed: bool,
    x_phys: f64,
    y_phys: f64,
    mods: crate::mouse::Mods,
) {
    view.forward_winit_mouse_button(button, pressed, x_phys, y_phys, mods);
}

pub fn forward_winit_mouse_move(
    view: &WebView,
    x_phys: f64,
    y_phys: f64,
    mods: crate::mouse::Mods,
) {
    view.forward_winit_mouse_move(x_phys, y_phys, mods);
}

pub fn forward_winit_wheel(
    view: &WebView,
    dx: f64,
    dy: f64,
    x_phys: f64,
    y_phys: f64,
    mods: crate::mouse::Mods,
) {
    view.forward_winit_wheel(dx, dy, x_phys, y_phys, mods);
}

pub fn forward_winit_focus(view: &WebView, gained: bool) {
    view.forward_winit_focus(gained);
}

pub struct Env {
    helper: Arc<helper::Helper>,
    env_id: u32,
}

pub(crate) fn validate_data_dir(
    ephemeral: bool,
    folder: &Path,
) -> Result<Option<crate::localfs::LocalPath>, String> {
    if ephemeral {
        return Ok(None);
    }
    let Some(judged) = crate::localfs::LocalPath::judge(folder) else {
        return Err("browser data folder refused".to_string());
    };
    if judged.path().to_str().is_none() {
        return Err("browser data folder is not valid UTF-8".to_string());
    }
    Ok(Some(judged))
}

impl Env {
    pub fn create(
        store: Store,
        folder: &Path,
        _fixed: Option<&Path>,
        opts: &EnvOptions,
        done: Box<dyn FnOnce(Result<Env, String>)>,
    ) {
        let Some(bin) = helper_bin_path() else {
            done(Err(LINUX_WEBKIT_HINT.to_string()));
            return;
        };
        let store_wire = match store {
            Store::Default => StoreWire::Default,
            Store::Browser => StoreWire::Browser,
            Store::BrowserDevNull => StoreWire::BrowserDevNull,
        };
        let ephemeral = store == Store::BrowserDevNull;
        let data_dir = match validate_data_dir(ephemeral, folder) {
            Ok(d) => d,
            Err(why) => {
                done(Err(why));
                return;
            }
        };
        let proxy = if store == Store::Default {
            None
        } else {
            helper::parse_proxy_args(&opts.args)
        };
        let env_id = NEXT_ENV_ID.fetch_add(1, Ordering::Relaxed);
        let scale = current_scale();
        match helper::Helper::spawn(
            &bin,
            env_id,
            store_wire,
            data_dir.as_ref(),
            ephemeral,
            proxy,
            scale,
        ) {
            Ok(helper) => done(Ok(Env { helper, env_id })),
            Err(_) => done(Err(LINUX_WEBKIT_HINT.to_string())),
        }
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        self.helper.on_env_drop();
    }
}

pub struct WebView {
    helper: Arc<helper::Helper>,
    id: ViewId,
    scale: f64,
    muted: AtomicBool,
    taken_vks: Mutex<HashSet<u32>>,
    gate: RefCell<KeyGate>,
    sink: Sink,
    view_gate: Arc<ViewGate>,
}

impl WebView {
    pub fn create(
        env: &Env,
        _hwnd: isize,
        id: ViewId,
        bounds: (i32, i32, i32, i32),
        setup: ViewSetup,
        sink: impl Into<Sink>,
    ) -> WebView {
        let scale_u32 = current_scale();
        let scale = f64::from(scale_u32).max(1.0);
        let sink = sink.into();
        let view_gate = ViewGate::new();
        env.helper.register_view(
            id,
            sink.clone(),
            Arc::clone(&view_gate),
            scale,
            None,
            setup.clone(),
        );

        let (css_w, css_h) = css_size(bounds.2, bounds.3, scale);
        let has_schemes = setup.resource_filters.iter().any(|f| {
            let s = crate::webhost::scheme_of(f);
            matches!(s.as_str(), "iterm2-about" | "iterm2-file" | "iterm2-ssh")
                || ["iterm2-about", "iterm2-file", "iterm2-ssh"]
                    .iter()
                    .any(|name| f.eq_ignore_ascii_case(name))
        });
        let wire_setup = ViewSetupWire {
            user_agent: setup.user_agent,
            scripts: setup.scripts,
            devtools: setup.devtools,
            new_windows: setup.new_windows,
            resource_filters: setup.resource_filters,
            transparent: setup.transparent,
            scale: setup.scale,
            in_private: setup.in_private,
            web_message: setup.web_message,
            favicon: setup.favicon,
            context_menu: setup.context_menu,
            permissions: setup.permissions,
            fail_cert_errors: setup.fail_cert_errors,
            basic_auth: setup.basic_auth,
            downloads: setup.downloads,
            adblock: setup.adblock,
            suppress_interruptions: setup.suppress_interruptions.is_some(),
            register_schemes: has_schemes,
        };
        env.helper.create_view(env.env_id, id, wire_setup, css_w, css_h);

        WebView {
            helper: Arc::clone(&env.helper),
            id,
            scale,
            muted: AtomicBool::new(false),
            taken_vks: Mutex::new(HashSet::new()),
            gate: RefCell::new(KeyGate::default()),
            sink,
            view_gate,
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(helper: Arc<helper::Helper>, id: ViewId, sink: impl Into<Sink>) -> Self {
        Self::for_test_with_setup(
            helper,
            id,
            sink,
            KeyGate::default(),
            ViewSetup {
                permissions: true,
                basic_auth: true,
                ..Default::default()
            },
        )
    }

    #[cfg(test)]
    pub(crate) fn for_test_with_gate(
        helper: Arc<helper::Helper>,
        id: ViewId,
        sink: impl Into<Sink>,
        gate: KeyGate,
    ) -> Self {
        Self::for_test_with_setup(
            helper,
            id,
            sink,
            gate,
            ViewSetup {
                permissions: true,
                basic_auth: true,
                ..Default::default()
            },
        )
    }

    #[cfg(test)]
    pub(crate) fn for_test_with_setup(
        helper: Arc<helper::Helper>,
        id: ViewId,
        sink: impl Into<Sink>,
        gate: KeyGate,
        setup: ViewSetup,
    ) -> Self {
        let sink = sink.into();
        let view_gate = ViewGate::new();
        helper.register_view(id, sink.clone(), Arc::clone(&view_gate), 1.0, None, setup);
        Self {
            helper,
            id,
            scale: 1.0,
            muted: AtomicBool::new(false),
            taken_vks: Mutex::new(HashSet::new()),
            gate: RefCell::new(gate),
            sink,
            view_gate,
        }
    }

    pub fn id(&self) -> ViewId {
        self.id
    }

    pub fn execute_script(&self, js: &str, token: u64) {
        <Self as WebEngine>::eval_in_page(self, None, js, PageEval::default(), token);
    }

    pub fn close(self) {}

    pub fn navigate(&self, url: &str) {
        <Self as WebEngine>::navigate(self, url);
    }

    pub fn navigate_model(&self, url: &str) {
        <Self as WebEngine>::navigate_model(self, url);
    }

    pub fn navigate_termurion(&self, url: &str) {
        <Self as WebEngine>::navigate_termurion(self, url);
    }

    pub fn set_bounds(&self, b: (i32, i32, i32, i32)) {
        <Self as WebEngine>::set_bounds(self, b);
    }

    pub fn set_visible(&self, on: bool) {
        <Self as WebEngine>::set_visible(self, on);
    }

    pub fn set_parent(&self, hwnd: isize) {
        <Self as WebEngine>::set_parent(self, hwnd);
    }

    pub fn set_key_gate(&self, gate: KeyGate) {
        <Self as WebEngine>::set_key_gate(self, gate);
    }

    pub fn engine_autofill(&self) -> Option<(bool, bool)> {
        <Self as WebEngine>::engine_autofill(self)
    }

    pub fn focus(&self) {
        <Self as WebEngine>::focus(self);
    }

    pub fn post_json(&self, json: &str) {
        <Self as WebEngine>::post_json(self, json);
    }

    pub fn go_back(&self) {
        <Self as WebEngine>::go_back(self);
    }

    pub fn go_forward(&self) {
        <Self as WebEngine>::go_forward(self);
    }

    pub fn reload(&self) {
        <Self as WebEngine>::reload(self);
    }

    pub fn stop(&self) {
        <Self as WebEngine>::stop(self);
    }

    pub fn set_zoom(&self, factor: f64) {
        <Self as WebEngine>::set_zoom(self, factor);
    }

    pub fn delete_all_cookies(&self) {
        <Self as WebEngine>::delete_all_cookies(self);
    }

    pub fn clear_browsing_data(&self) {
        <Self as WebEngine>::clear_browsing_data(self);
    }

    pub fn set_local_root(&self, root: Option<crate::browser_pages::PageRoot>) {
        <Self as WebEngine>::set_local_root(self, root);
    }

    pub fn local_root(&self) -> Option<crate::browser_pages::PageRoot> {
        <Self as WebEngine>::local_root(self)
    }

    pub fn add_extension(&self, folder: &Path) {
        <Self as WebEngine>::add_extension(self, folder);
    }

    pub fn list_extensions(&self) {
        <Self as WebEngine>::list_extensions(self);
    }

    pub fn set_extension_enabled(&self, ext_id: &str, on: bool) {
        <Self as WebEngine>::set_extension_enabled(self, ext_id, on);
    }

    pub fn remove_extension(&self, ext_id: &str) {
        <Self as WebEngine>::remove_extension(self, ext_id);
    }

    pub fn capture_png(&self, token: u64) {
        <Self as WebEngine>::capture_png(self, token);
    }

    pub fn capture(&self, token: u64, jpeg: bool) {
        <Self as WebEngine>::capture(self, token, jpeg);
    }

    pub fn answer_request(&self, token: u64, answer: Answer) {
        <Self as WebEngine>::answer_request(self, token, answer);
    }

    pub fn print_ui(&self) {
        <Self as WebEngine>::print_ui(self);
    }

    pub fn answer_context_menu(&self, token: u64, entries: Vec<MenuEntry>) {
        <Self as WebEngine>::answer_context_menu(self, token, entries);
    }

    pub fn answer_permission(&self, token: u64, answer: PermAnswer) {
        <Self as WebEngine>::answer_permission(self, token, answer);
    }

    pub fn answer_basic_auth(&self, token: u64, answer: Option<(String, crate::pwm::Secret)>) {
        <Self as WebEngine>::answer_basic_auth(self, token, answer);
    }

    pub fn answer_download(&self, token: u64, id: u64, path: Option<&Path>) {
        <Self as WebEngine>::answer_download(self, token, id, path);
    }

    pub fn cancel_download(&self, id: u64) {
        <Self as WebEngine>::cancel_download(self, id);
    }

    pub fn allow_script_dialogs(&self) {
        <Self as WebEngine>::allow_script_dialogs(self);
    }

    pub fn notification_report(&self, token: u64, r: NoteReport) {
        <Self as WebEngine>::notification_report(self, token, r);
    }

    pub fn set_muted(&self, on: bool) {
        <Self as WebEngine>::set_muted(self, on);
    }

    pub fn is_muted(&self) -> bool {
        <Self as WebEngine>::is_muted(self)
    }

    pub fn set_permission_state(&self, seq: u64, kind: i32, origin: &str, state: i32) {
        <Self as WebEngine>::set_permission_state(self, seq, kind, origin, state);
    }

    pub fn read_permission_states(&self) {
        <Self as WebEngine>::read_permission_states(self);
    }

    pub fn workers_cleared(&self) -> bool {
        <Self as WebEngine>::workers_cleared(self)
    }

    pub fn watch_frames(&self) {
        <Self as WebEngine>::watch_frames(self);
    }

    pub fn caps(&self) -> EngineCaps {
        <Self as WebEngine>::caps(self)
    }

    pub fn open_world(&self, token: u64) {
        <Self as WebEngine>::open_world(self, token);
    }

    pub fn install_world_script(
        &self,
        world: crate::browser_js::World,
        source: &str,
        all_frames: bool,
        token: u64,
    ) {
        <Self as WebEngine>::install_world_script(self, world, source, all_frames, token);
    }

    pub fn remove_world_script(&self, id: &str) {
        <Self as WebEngine>::remove_world_script(self, id);
    }

    pub fn set_world_open(&self, open: bool) {
        <Self as WebEngine>::set_world_open(self, open);
    }

    pub fn eval_in_world(&self, frame: Option<FrameId>, script: &str, token: u64) {
        <Self as WebEngine>::eval_in_world(self, frame, script, token);
    }

    pub fn eval_in_world_secret(&self, frame: Option<FrameId>, script: &crate::pwm::Secret, token: u64) {
        <Self as WebEngine>::eval_in_world_secret(self, frame, script, token);
    }

    pub fn eval_in_page(&self, frame: Option<PageFrameId>, script: &str, how: PageEval, token: u64) {
        <Self as WebEngine>::eval_in_page(self, frame, script, how, token);
    }

    pub fn list_frames(&self) -> Vec<FrameId> {
        <Self as WebEngine>::list_frames(self)
    }

    pub fn resource_tree(&self, token: u64) {
        <Self as WebEngine>::resource_tree(self, token);
    }

    pub fn read_frame_resource(&self, frame: Option<FrameId>, url: &str, cap: usize, token: u64) {
        <Self as WebEngine>::read_frame_resource(self, frame, url, cap, token);
    }

    pub fn insert_text(&self, text: &str, token: u64) {
        <Self as WebEngine>::insert_text(self, text, token);
    }

    pub fn dispatch_key(&self, e: &KeyEvent, token: u64) {
        <Self as WebEngine>::dispatch_key(self, e, token);
    }

    pub fn dispatch_mouse(&self, e: &MouseEvent, token: u64) {
        <Self as WebEngine>::dispatch_mouse(self, e, token);
    }

    pub fn reset_navigation_history(&self) {
        <Self as WebEngine>::reset_navigation_history(self);
    }

    pub fn set_adblock_rules(&self, json: Option<&str>) {
        <Self as WebEngine>::set_adblock_rules(self, json);
    }

    pub fn frame_quad(&self, rect: Rect) -> Option<ImageQuad> {
        self.helper.frame_quad(self.id, rect)
    }

    pub(crate) fn latest_rgba(&self) -> Option<(u32, u32, Arc<Vec<u8>>)> {
        self.helper.latest_rgba(self.id)
    }

    pub(crate) fn send_input(&self, ev: termurion_web_ipc::InputWire) {
        self.helper.send_input(self.id, ev);
    }

    pub(crate) fn asks_gate(&self, vk: u32, mods: u8) -> bool {
        self.gate.borrow().takes(vk, mods)
    }

    pub(crate) fn note_taken_vk(&self, vk: u32, add: bool) -> bool {
        let Ok(mut set) = self.taken_vks.lock() else { return false };
        if add {
            set.insert(vk);
            true
        } else {
            set.remove(&vk)
        }
    }

    pub(crate) fn clear_taken_vks(&self) {
        if let Ok(mut set) = self.taken_vks.lock() {
            set.clear();
        }
    }

    pub(crate) fn post_local_event(&self, ev: Event) {
        if let Ok(c) = self.view_gate.admit(&ev) {
            let _ = self.sink.send(Posted::event(ev, Some(c)));
        }
    }

    pub(crate) fn forward_winit_key(
        &self,
        physical: winit::keyboard::PhysicalKey,
        logical: winit::keyboard::Key,
        text: Option<&str>,
        pressed: bool,
        mods: crate::mouse::Mods,
    ) -> bool {
        input::forward_key(self, physical, logical, text, pressed, mods)
    }

    pub(crate) fn forward_winit_text(&self, text: &str) {
        input::forward_text(self, text);
    }

    pub(crate) fn forward_winit_mouse_button(
        &self,
        button: winit::event::MouseButton,
        pressed: bool,
        x_phys: f64,
        y_phys: f64,
        mods: crate::mouse::Mods,
    ) {
        let s = self.scale.max(1.0);
        input::forward_mouse_button(self, button, pressed, x_phys / s, y_phys / s, 1, mods);
    }

    pub(crate) fn forward_winit_mouse_move(&self, x_phys: f64, y_phys: f64, mods: crate::mouse::Mods) {
        let s = self.scale.max(1.0);
        input::forward_mouse_move(self, x_phys / s, y_phys / s, mods);
    }

    pub(crate) fn forward_winit_wheel(&self, dx: f64, dy: f64, x_phys: f64, y_phys: f64, mods: crate::mouse::Mods) {
        let s = self.scale.max(1.0);
        input::forward_wheel(self, dx, dy, x_phys / s, y_phys / s, mods);
    }

    pub(crate) fn forward_winit_focus(&self, gained: bool) {
        input::forward_focus(self, gained);
    }

    pub fn set_suppress_interruptions(&self, suppress: bool) {
        self.send_call_op(0, Op::SetSuppressInterruptions { suppress }, None, false);
    }

    fn send_call_op(
        &self,
        token: u64,
        op: Op,
        fd: Option<std::os::fd::OwnedFd>,
        expects_reply: bool,
    ) {
        self.helper.send_call(
            self.id,
            token,
            op,
            fd,
            expects_reply,
            Some((&self.sink, &self.view_gate)),
        );
    }
}

impl Drop for WebView {
    fn drop(&mut self) {
        self.helper.unregister_view(self.id);
    }
}

fn css_size(w_phys: i32, h_phys: i32, scale: f64) -> (u32, u32) {
    let w = (f64::from(w_phys.max(1)) / scale.max(1.0))
        .round()
        .clamp(1.0, f64::from(MAX_DIMENSION)) as u32;
    let h = (f64::from(h_phys.max(1)) / scale.max(1.0))
        .round()
        .clamp(1.0, f64::from(MAX_DIMENSION)) as u32;
    (w, h)
}

impl WebEngine for WebView {
    fn navigate(&self, url: &str) {
        self.send_call_op(0, Op::Navigate { url: url.to_string() }, None, false);
    }

    fn navigate_model(&self, url: &str) {
        self.helper.note_model_load(self.id);
        self.send_call_op(0, Op::NavigateModel { url: url.to_string() }, None, false);
    }

    fn navigate_termurion(&self, url: &str) {
        self.helper.note_termurion_uri(self.id, url);
        self.send_call_op(0, Op::NavigateTermurion { url: url.to_string() }, None, false);
    }

    fn set_bounds(&self, b: (i32, i32, i32, i32)) {
        let (w, h) = css_size(b.2, b.3, self.scale);
        self.send_call_op(0, Op::Resize { w, h }, None, false);
    }

    fn set_visible(&self, on: bool) {
        self.send_call_op(0, Op::SetVisible { on }, None, false);
    }

    fn set_parent(&self, _hwnd: isize) {}

    fn set_key_gate(&self, gate: KeyGate) {
        *self.gate.borrow_mut() = gate;
    }

    fn engine_autofill(&self) -> Option<(bool, bool)> {
        None
    }

    fn focus(&self) {
        self.send_call_op(0, Op::Focus, None, false);
    }

    fn post_json(&self, json: &str) {
        self.send_call_op(0, Op::PostJson { json: json.to_string() }, None, false);
    }

    fn go_back(&self) {
        self.send_call_op(0, Op::GoBack, None, false);
    }

    fn go_forward(&self) {
        self.send_call_op(0, Op::GoForward, None, false);
    }

    fn reload(&self) {
        self.send_call_op(0, Op::Reload, None, false);
    }

    fn stop(&self) {
        self.send_call_op(0, Op::Stop, None, false);
    }

    fn set_zoom(&self, factor: f64) {
        self.send_call_op(0, Op::SetZoom { factor }, None, false);
    }

    fn delete_all_cookies(&self) {
        self.send_call_op(0, Op::DeleteAllCookies, None, false);
    }

    fn clear_browsing_data(&self) {
        self.send_call_op(0, Op::ClearBrowsingData, None, false);
    }

    fn set_local_root(&self, root: Option<crate::browser_pages::PageRoot>) {
        self.view_gate.set_local_root(root.clone());
        if let Ok(mut st) = self.helper.state.lock() {
            if let Some(entry) = st.views.get_mut(&self.id) {
                entry.local_root = root;
            }
        }
    }

    fn local_root(&self) -> Option<crate::browser_pages::PageRoot> {
        self.view_gate.local_root()
    }

    fn add_extension(&self, folder: &Path) {
        let token = self.helper.next_internal_token();
        self.send_call_op(
            token,
            Op::AddExtension { folder: folder.to_string_lossy().into_owned() },
            None,
            true,
        );
    }

    fn list_extensions(&self) {
        self.send_call_op(0, Op::ListExtensions, None, false);
    }

    fn set_extension_enabled(&self, ext_id: &str, on: bool) {
        self.send_call_op(
            0,
            Op::SetExtensionEnabled { id: ext_id.to_string(), on },
            None,
            false,
        );
    }

    fn remove_extension(&self, ext_id: &str) {
        self.send_call_op(
            0,
            Op::RemoveExtension { id: ext_id.to_string() },
            None,
            false,
        );
    }

    fn capture_png(&self, token: u64) {
        self.capture(token, false);
    }

    fn capture(&self, token: u64, jpeg: bool) {
        self.send_call_op(token, Op::Capture { jpeg }, None, true);
    }

    fn answer_request(&self, token: u64, answer: Answer) {
        let (wire, fd) = match answer {
            Answer::Continue => (AnswerWire::RequestContinue, None),
            Answer::Block => (AnswerWire::RequestBlock, None),
            Answer::Respond { status, mime, body, headers } => match helper::pack_bytes(&body) {
                Ok((wire_body, mfd)) => (
                    AnswerWire::RequestRespond { status, mime, body: wire_body, headers },
                    mfd,
                ),
                Err(_) => (AnswerWire::RequestBlock, None),
            },
        };
        self.helper.send_answer(self.id, token, wire, fd);
    }

    fn print_ui(&self) {
        let token = self.helper.next_internal_token();
        self.send_call_op(token, Op::PrintPdf, None, true);
    }

    fn answer_context_menu(&self, token: u64, entries: Vec<MenuEntry>) {
        let wire_entries = entries
            .into_iter()
            .map(|e| match e {
                MenuEntry::Custom { id, label, enabled, icon_png } => {
                    MenuEntryWire::Custom { id, label, enabled, icon_png }
                }
                MenuEntry::Separator => MenuEntryWire::Separator,
                MenuEntry::Native => MenuEntryWire::Native,
            })
            .collect();
        self.helper.send_answer(
            self.id,
            token,
            AnswerWire::ContextMenu { entries: wire_entries },
            None,
        );
    }

    fn answer_permission(&self, token: u64, answer: PermAnswer) {
        let allow = matches!(
            answer,
            PermAnswer::State { state, .. } if state == crate::browser_perms::STATE_ALLOW
        );
        self.helper
            .send_answer(self.id, token, AnswerWire::Permission { allow }, None);
    }

    fn answer_basic_auth(&self, token: u64, answer: Option<(String, crate::pwm::Secret)>) {
        let credentials = answer.map(|(u, p)| (u, p.expose().to_string()));
        self.helper
            .send_answer(self.id, token, AnswerWire::BasicAuth { credentials }, None);
    }

    fn answer_download(&self, token: u64, id: u64, path: Option<&Path>) {
        let valid_path = path.and_then(|p| {
            if !p.is_absolute() {
                return None;
            }
            let s = p.to_str()?;
            if s.contains('\0') {
                return None;
            }
            crate::localfs::LocalPath::judge(p)?;
            Some((p.to_path_buf(), s.to_string()))
        });
        self.helper.answer_download(self.id, token, id, valid_path);
    }

    fn cancel_download(&self, id: u64) {
        self.send_call_op(0, Op::CancelDownload { id }, None, false);
    }

    fn allow_script_dialogs(&self) {
        self.send_call_op(0, Op::AllowScriptDialogs, None, false);
    }

    fn notification_report(&self, token: u64, r: NoteReport) {
        let report = match r {
            NoteReport::Shown => NoteReportWire::Shown,
            NoteReport::Closed => NoteReportWire::Closed,
            NoteReport::Release => NoteReportWire::Release,
            NoteReport::Clicked => NoteReportWire::Clicked,
        };
        self.send_call_op(
            0,
            Op::NotificationReport { report_token: token, report },
            None,
            false,
        );
    }

    fn set_muted(&self, on: bool) {
        self.muted.store(on, Ordering::Relaxed);
        if let Ok(mut st) = self.helper.state.lock() {
            if let Some(entry) = st.views.get_mut(&self.id) {
                entry.muted = on;
            }
        }
        self.send_call_op(0, Op::SetMuted { on }, None, false);
    }

    fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    fn set_permission_state(&self, seq: u64, kind: i32, origin: &str, state: i32) {
        // Linux has `native_permission_store: false`: Termurion's own SQLite store is the
        // authority, so mirror macOS (`perms::set_permission_state`) and complete the write
        // immediately so `perm_queue` advances. The helper hands the answer to WebKitGTK, so a
        // page reads a saved grant from `Notification.permission` after a reload.
        self.send_call_op(0, Op::SetPermissionState { seq, kind, origin: origin.to_string(), state }, None, false);
        let _ = self.sink.send(Posted::event(
            Event::PermissionWritten { view: self.id, seq, ok: true },
            None,
        ));
    }

    fn read_permission_states(&self) {
        // Linux has `native_permission_store: false`: complete the initial permission sync
        // immediately (matching macOS `perms::read_permission_states`) so `page_may_load`
        // releases waiting navigations.
        let _ = self.sink.send(Posted::event(
            Event::PermissionStates {
                view: self.id,
                states: Vec::new(),
                complete: true,
                workers_cleared: true,
            },
            None,
        ));
    }

    fn workers_cleared(&self) -> bool {
        true
    }

    fn watch_frames(&self) {
        self.send_call_op(0, Op::WatchFrames, None, false);
    }

    fn caps(&self) -> EngineCaps {
        EngineCaps {
            engine: "WebKitGTK",
            check_reload: false,
            native_mute: true,
            native_permission_store: false,
            extensions: ExtensionSupport::Unsupported(
                "Browser extensions are not available on Linux yet",
            ),
        }
    }

    fn open_world(&self, token: u64) {
        self.send_call_op(token, Op::OpenWorld, None, true);
    }

    fn install_world_script(
        &self,
        world: crate::browser_js::World,
        source: &str,
        all_frames: bool,
        token: u64,
    ) {
        let wire_world = match world {
            crate::browser_js::World::Page => WorldWire::Page,
            crate::browser_js::World::Client => WorldWire::Client,
        };
        match helper::pack_payload(source) {
            Ok((wire_src, fd)) => self.send_call_op(
                token,
                Op::InstallWorldScript { world: wire_world, source: wire_src, all_frames },
                fd,
                token != 0,
            ),
            Err(why) => {
                if token != 0 {
                    self.post_local_event(Event::ScriptDone {
                        view: self.id,
                        token,
                        json: Err(why.to_string()),
                    });
                }
            }
        }
    }

    fn remove_world_script(&self, id: &str) {
        self.send_call_op(0, Op::RemoveWorldScript { id: id.to_string() }, None, false);
    }

    fn set_world_open(&self, open: bool) {
        self.send_call_op(0, Op::SetWorldOpen { open }, None, false);
    }

    fn eval_in_world(&self, frame: Option<FrameId>, script: &str, token: u64) {
        match helper::pack_payload(script) {
            Ok((wire_script, fd)) => self.send_call_op(
                token,
                Op::EvalInWorld { frame: frame.map(|f| f.0), script: wire_script },
                fd,
                true,
            ),
            Err(why) => self.post_local_event(Event::ScriptDone {
                view: self.id,
                token,
                json: Err(why.to_string()),
            }),
        }
    }

    fn eval_in_world_secret(&self, frame: Option<FrameId>, script: &crate::pwm::Secret, token: u64) {
        self.eval_in_world(frame, script.expose(), token);
    }

    fn eval_in_page(&self, frame: Option<PageFrameId>, script: &str, how: PageEval, token: u64) {
        if let Some(why) = self.helper.fast_busy() {
            self.post_local_event(Event::ScriptDone {
                view: self.id,
                token,
                json: Err(why.to_string()),
            });
            return;
        }
        match helper::pack_payload(script) {
            Ok((wire_script, fd)) => self.send_call_op(
                token,
                Op::EvalInPage {
                    frame: frame.map(|f| f.0),
                    script: wire_script,
                    await_promise: how.await_promise,
                    allow_unsafe_eval: how.allow_unsafe_eval,
                },
                fd,
                true,
            ),
            Err(why) => self.post_local_event(Event::ScriptDone {
                view: self.id,
                token,
                json: Err(why.to_string()),
            }),
        }
    }

    fn list_frames(&self) -> Vec<FrameId> {
        let Ok(st) = self.helper.state.lock() else { return Vec::new() };
        st.views.get(&self.id).map_or_else(Vec::new, |v| {
            v.frame_ids.iter().copied().map(FrameId).collect()
        })
    }

    fn resource_tree(&self, token: u64) {
        self.send_call_op(token, Op::ResourceTree, None, true);
    }

    fn read_frame_resource(&self, frame: Option<FrameId>, url: &str, cap: usize, token: u64) {
        self.send_call_op(
            token,
            Op::ReadFrameResource {
                frame: frame.map(|f| f.0),
                url: url.to_string(),
                cap,
            },
            None,
            true,
        );
    }

    fn insert_text(&self, text: &str, token: u64) {
        self.send_call_op(
            token,
            Op::InsertText { text: text.to_string() },
            None,
            token != 0,
        );
    }

    fn dispatch_key(&self, e: &KeyEvent, token: u64) {
        // The helper has no DispatchKey: the key goes in as a typed key does, past the gate
        // (Termurion already chose to pass it on), and the call is answered here.
        self.send_input(input::key_event_to_input(e));
        if token != 0 {
            self.post_local_event(Event::ScriptDone { view: self.id, token, json: Ok("true".into()) });
        }
    }

    fn dispatch_mouse(&self, e: &MouseEvent, token: u64) {
        self.send_call_op(
            token,
            Op::DispatchMouse { event: input::mouse_event_to_wire(e) },
            None,
            token != 0,
        );
    }

    fn reset_navigation_history(&self) {
        self.send_call_op(0, Op::ResetNavigationHistory, None, false);
    }

    fn set_adblock_rules(&self, json: Option<&str>) {
        match json {
            None => self.send_call_op(0, Op::SetAdblockRules { json: None }, None, false),
            Some(s) => {
                if let Ok((wire, fd)) = helper::pack_payload(s) {
                    self.send_call_op(0, Op::SetAdblockRules { json: Some(wire) }, fd, false);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::os::fd::{AsFd, AsRawFd};
    use std::path::Path;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use crate::mouse::Mods;
    use crate::test_tmp::TempDir;
    use crate::webhost::{self, Event, KeyGate, KeyTable, Posted, Runtime};

    /// A key the tab switcher passes on reaches the page as a typed key, with its modifiers
    /// moved to the wire's bits, and its call is answered so nothing waits for it.
    #[test]
    fn a_passed_on_key_reaches_the_page_and_its_call_is_answered() {
        use termurion_web_ipc::{InputWire, KeyKindWire};
        assert!(page_key_dispatch().is_ok());
        let e = KeyEvent { kind: webhost::KeyKind::Down, key: "A".into(), code: "KeyA".into(), vk: 0x41, text: Some("A".into()), mods: crate::browser_keys::SHIFT | crate::browser_keys::CTRL };
        let InputWire::Key { kind, keyval, mods, .. } = input::key_event_to_input(&e) else { panic!("a key") };
        assert_eq!((kind, keyval, mods), (KeyKindWire::Down, 0x41, 8 | 2));
        let enter = KeyEvent { kind: webhost::KeyKind::Up, key: "Enter".into(), code: "Enter".into(), vk: 0x0D, text: None, mods: crate::browser_keys::ALT | crate::browser_keys::WIN };
        let InputWire::Key { kind, keyval, mods, .. } = input::key_event_to_input(&enter) else { panic!("a key") };
        assert_eq!((kind, keyval, mods), (KeyKindWire::Up, 0xFF0D, 1 | 4));
        let (parent_fd, _peer_fd) = termurion_web_ipc::pair().expect("pair");
        let (tx, rx) = mpsc::channel::<Posted>();
        let view = WebView::for_test_with_gate(helper::Helper::for_test(parent_fd, 999_998), 1, tx, KeyGate::default());
        <WebView as WebEngine>::dispatch_key(&view, &e, 7);
        let answered = std::iter::from_fn(|| rx.try_recv().ok()).any(|p| matches!(p.event, Some(Event::ScriptDone { token: 7, json: Ok(_), .. })));
        assert!(answered, "the call is answered");
    }

    #[test]
    fn missing_webkit_shows_the_install_hint() {
        let td = TempDir::new("webkit-hint");
        std::fs::write(td.path().join("termurion-web-gtk"), b"").unwrap();
        assert!(available_at(td.path()).is_ok());
        assert_eq!(webhost::runtime_outcome(Err(-1)), Runtime::Missing);
        let text = crate::app::browser_app::missing_runtime_banner_text(
            available_at(td.path()),
            missing_runtime_text(),
        );
        assert_eq!(text, LINUX_WEBKIT_HINT);
    }

    #[test]
    fn available_needs_only_the_helper_file() {
        let td = TempDir::new("avail-helper");
        assert!(available_at(td.path()).is_err());
        std::fs::write(td.path().join("termurion-web-gtk"), b"").unwrap();
        assert!(available_at(td.path()).is_ok());
    }

    #[test]
    fn linux_browser_available_with_helper() {
        let td = TempDir::new("linux-avail");
        let err = available_at(td.path()).unwrap_err().to_string();
        assert!(err.contains("Browser is not available"));
        std::fs::write(td.path().join("termurion-web-gtk"), b"").unwrap();
        assert!(available_at(td.path()).is_ok());
        assert_eq!(default_browser_name(), None);
        assert!(!default_view_in_private());
        assert!(fixed_runtime_check("x").is_err());
        assert!(prepare_folder(td.path()).is_ok());
    }

    #[test]
    fn send_never_blocks_when_helper_stalls() {
        let (parent_fd, peer_fd) = termurion_web_ipc::pair().expect("pair");
        let (tx, rx) = mpsc::channel::<Posted>();
        let (done_tx, done) = mpsc::channel();
        std::thread::spawn(move || {
            let helper = helper::Helper::for_test(parent_fd, 999_999);
            let view = WebView::for_test(helper, 1, tx);
            for tok in 1..=10_000u64 {
                view.eval_in_page(None, "1+1", webhost::PageEval::default(), tok);
            }
            let _ = done_tx.send(());
        });
        // The peer never reads, so a send that blocks never finishes: the 60 s is only the
        // failure exit, however loaded the machine is.
        done.recv_timeout(Duration::from_secs(60)).expect("a send blocked on the stalled helper");
        let mut busy = Vec::new();
        while let Ok(p) = rx.try_recv() {
            if let Some(Event::ScriptDone { token, json: Err(why), .. }) = p.event
                && why == "browser helper is busy"
            {
                busy.push(token);
            }
        }
        let first = *busy.first().expect("busy once the socket fills");
        assert!(first < 5_000, "the socket took {first} calls before it was full");
        // From the first full send on, every call is refused at once: none waits for room.
        assert_eq!(busy, (first..=10_000).collect::<Vec<_>>());
        // And the peer holds exactly the calls that were not refused.
        let mut buf = vec![0u8; 64 * 1024];
        let mut held = 0u64;
        // SAFETY: a read into our own buffer that never blocks.
        while unsafe { libc::recv(peer_fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), libc::MSG_DONTWAIT) } > 0 {
            held += 1;
        }
        assert_eq!(held, first - 1);
    }

    #[test]
    fn helper_hang_fails_views_within_budget() {
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .expect("spawn sleep");
        let child_pid = child.id();
        let (parent_fd, _peer_fd) = termurion_web_ipc::pair().expect("pair");
        let (tx, rx) = mpsc::channel::<Posted>();
        let helper = helper::Helper::for_test_with_external_pid(parent_fd, child_pid);
        let v1 = WebView::for_test(helper.clone(), 1, tx.clone());
        let v2 = WebView::for_test(helper.clone(), 2, tx);
        v1.eval_in_page(None, "1", webhost::PageEval::default(), 77);
        let t0 = Instant::now();
        helper::check_timeouts_at(
            &[helper.clone()],
            t0 + helper::HELPER_REPLY_BUDGET - Duration::from_millis(10),
        );
        assert!(rx.try_recv().is_err(), "must not fail before HELPER_REPLY_BUDGET");
        helper::check_timeouts_at(
            &[helper],
            t0 + helper::HELPER_REPLY_BUDGET + Duration::from_millis(10),
        );
        let mut failed_views = Vec::new();
        while let Ok(p) = rx.try_recv() {
            if let Some(Event::ProcessFailed { view, kind }) = p.event {
                assert_eq!(kind, webhost::PROCESS_BROWSER_EXITED);
                failed_views.push(view);
            }
        }
        failed_views.sort();
        assert_eq!(failed_views, vec![1, 2]);
        let status = child.wait().expect("wait child");
        assert!(!status.success(), "child pid {child_pid} should be killed");
        drop((v1, v2));
    }

    #[test]
    fn frame_larger_than_its_buffer_is_dropped() {
        let _g = crate::dlog::global_guard();
        let _ = crate::dlog::stop();
        crate::dlog::start_logging("test\n".to_string(), false);
        let mfd = termurion_web_ipc::memfd("small-frame", 4096).expect("memfd");
        let mut frames = frames::ViewFrames::default();
        let applied = frames.apply_frame(1, 0, 100, 100, 400, [0, 0, 100, 100], Some(mfd.as_fd()));
        assert!(!applied);
        assert!(frames.current().is_none(), "no texture update");
        let (_, body, _) = crate::dlog::stop().expect("dlog body");
        assert_eq!(body.lines().count(), 1, "expected one log line, got: {body}");
    }

    #[test]
    fn forwarded_key_asks_the_gate_first() {
        let (parent_fd, peer_fd) = termurion_web_ipc::pair().expect("pair");
        let (tx, rx) = mpsc::channel::<Posted>();
        let helper = helper::Helper::for_test(parent_fd, 999_999);
        let gate = KeyGate::default();
        gate.0.replace(KeyTable {
            take: Box::new(|vk, mods| {
                vk == u32::from(b'T')
                    && (mods & crate::browser_keys::CTRL != 0)
                    && (mods & crate::browser_keys::SHIFT != 0)
            }),
        });
        let view = WebView::for_test_with_gate(helper, 1, tx, gate);
        let ctrl_shift = Mods { shift: true, ctrl: true, alt: false, cmd: false };
        let taken = input::forward_key(
            &view,
            winit::keyboard::PhysicalKey::Code(winit::keyboard::KeyCode::KeyT),
            winit::keyboard::Key::Character("T".into()),
            None,
            true,
            ctrl_shift,
        );
        assert!(taken);
        let mut buf = [0u8; termurion_web_ipc::MAX_PACKET];
        assert!(matches!(termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf), Ok(None)));
        assert!(matches!(
            rx.try_recv().ok().and_then(|p| p.event),
            Some(Event::Key { view: 1, vk: 0x54, taken: true, .. })
        ));

        let plain = Mods::default();
        let taken_a = input::forward_key(
            &view,
            winit::keyboard::PhysicalKey::Code(winit::keyboard::KeyCode::KeyA),
            winit::keyboard::Key::Character("a".into()),
            Some("a"),
            true,
            plain,
        );
        assert!(!taken_a);
        let got = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf)
            .expect("recv")
            .expect("packet sent");
        let msg = termurion_web_ipc::decode_to_helper(&buf[..got.0]).expect("decode");
        assert!(matches!(
            msg,
            termurion_web_ipc::ToHelper::Input {
                view: 1,
                ev: termurion_web_ipc::InputWire::Key { vk: 0x41, .. }
            }
        ));
    }

    /// The helper's environment (`HELPER_ENV`): pinned here, so a variable added or removed is a
    /// reviewed change. Every one is needed on X11, Wayland or a desktop without systemd; nothing
    /// that loads code or may hold a secret passes.
    #[test]
    fn helper_env_is_scrubbed() {
        assert_eq!(
            termurion_web_ipc::HELPER_ENV,
            &[
                "DISPLAY", "WAYLAND_DISPLAY", "XAUTHORITY", "XAUTHLOCALHOSTNAME", "XDG_RUNTIME_DIR",
                "DBUS_SESSION_BUS_ADDRESS", "PULSE_SERVER", "HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME",
                "XDG_CACHE_HOME", "XDG_CONFIG_DIRS", "XDG_DATA_DIRS", "XDG_CURRENT_DESKTOP",
                "XDG_SESSION_DESKTOP", "XDG_SESSION_TYPE", "GTK_THEME", "LANG", "LANGUAGE", "LC_ALL", "LC_CTYPE",
                "LC_NUMERIC", "LC_TIME", "LC_COLLATE", "LC_MONETARY", "LC_MESSAGES", "LC_PAPER", "LC_NAME", "LC_ADDRESS",
                "LC_TELEPHONE", "LC_MEASUREMENT", "LC_IDENTIFICATION", "TZ",
                "WEBKIT_DISABLE_DMABUF_RENDERER", "WEBKIT_DISABLE_COMPOSITING_MODE", "LIBGL_ALWAYS_SOFTWARE",
            ],
            "the helper's allow-list changed: review what the new variable can carry"
        );
        let refused = [
            "LD_PRELOAD", "LD_LIBRARY_PATH", "LD_AUDIT", "GTK_MODULES", "GTK3_MODULES", "GTK_PATH", "GIO_EXTRA_MODULES",
            "GIO_MODULE_DIR", "GST_PLUGIN_PATH", "GST_PLUGIN_SYSTEM_PATH", "GST_PLUGIN_SCANNER", "GDK_PIXBUF_MODULE_FILE",
            "WEBKIT_INSPECTOR_SERVER", "WEBKIT_INSPECTOR_HTTP_SERVER", "WEBKIT_EXEC_PATH", "WEBKIT_INJECTED_BUNDLE_PATH",
            "http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "no_proxy", "SSH_AUTH_SOCK",
            "GNOME_KEYRING_CONTROL", "AWS_SECRET_ACCESS_KEY", "GITHUB_TOKEN", "PATH", "SHELL", "GDK_BACKEND", "GDK_SCALE",
            "PULSE_COOKIE", "TERMURION_APPIMAGE", "LC_TERMINAL", "LC_TERMINAL_VERSION", "LC_SECRET_TOKEN",
        ];
        let mut vars: Vec<(OsString, OsString)> = termurion_web_ipc::HELPER_ENV.iter().map(|k| ((*k).into(), "v".into())).collect();
        vars.extend(refused.iter().map(|k| ((*k).into(), "evil".into())));
        let keys = |session| -> Vec<(String, String)> {
            let cmd = helper::build_helper_command(Path::new("/usr/bin/termurion-web-gtk"), 2, &vars, session);
            cmd.get_envs().filter_map(|(k, v)| v.map(|v| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned()))).collect()
        };
        use crate::platform::unix::global_keys::SessionKind;
        let none = keys(SessionKind::None);
        for k in refused {
            let set_by_app = matches!(k, "GDK_SCALE");
            assert!(set_by_app || !none.iter().any(|(n, _)| n == k), "{k} reached the helper");
        }
        for k in termurion_web_ipc::HELPER_ENV {
            assert!(none.iter().any(|(n, _)| n == k), "{k} did not reach the helper");
        }
        assert!(none.contains(&("GDK_SCALE".into(), "2".into())));
        assert!(!none.iter().any(|(n, _)| n == "GDK_BACKEND"), "before a window GTK chooses");
        // The helper uses the app's window system: an app on X11 gets an X11 helper with no
        // Wayland socket to reach for, one on Wayland a Wayland helper.
        let x11 = keys(SessionKind::X11);
        assert!(x11.contains(&("GDK_BACKEND".into(), "x11".into())));
        assert!(!x11.iter().any(|(n, _)| n == "WAYLAND_DISPLAY"));
        assert!(x11.iter().any(|(n, _)| n == "DISPLAY") && x11.iter().any(|(n, _)| n == "XAUTHORITY"));
        let wl = keys(SessionKind::Wayland);
        assert!(wl.contains(&("GDK_BACKEND".into(), "wayland".into())));
        assert!(wl.iter().any(|(n, _)| n == "WAYLAND_DISPLAY"));
        // Review 1, M2: the helper gets nothing but the list and the two variables the app sets,
        // whatever the window system.
        for got in [&none, &x11, &wl] {
            for (k, _) in got {
                assert!(termurion_web_ipc::helper_keeps_env(k) || k == "GDK_SCALE" || k == "GDK_BACKEND", "{k} is not on the list");
            }
        }
        // Every start of the helper builds its command this way, with the app's window system,
        // and the no-display log reads the same command.
        let src = include_str!("helper.rs");
        assert_eq!(src.matches("build_helper_command(bin, ").count(), 2);
        assert_eq!(src.matches("&current_env_pairs(), app_session())").count(), 3);
    }

    #[test]
    fn the_no_display_cause_names_variables_not_values() {
        use crate::platform::unix::global_keys::SessionKind;
        let vars: Vec<(OsString, OsString)> = vec![
            ("DISPLAY".into(), ":0".into()),
            ("WAYLAND_DISPLAY".into(), "wayland-0".into()),
            ("XAUTHORITY".into(), "/run/user/1000/cookie".into()),
        ];
        let words = |session| helper::display_env_words(&helper::build_helper_command(Path::new("h"), 1, &vars, session));
        // Review 1, M3: the helper's own variables, not the app's: an X11 app's helper has no
        // Wayland socket, and the backend it was given is named.
        assert_eq!(words(SessionKind::X11), ["set", "unset", "set", "x11"]);
        assert_eq!(words(SessionKind::Wayland), ["set", "set", "set", "wayland"]);
        assert_eq!(words(SessionKind::None), ["set", "set", "set", "unset"]);
        let empty = helper::build_helper_command(Path::new("h"), 1, &[], SessionKind::None);
        assert_eq!(helper::display_env_words(&empty), ["unset", "unset", "unset", "unset"]);
        assert!(include_str!("helper.rs").contains("let [d, w, x, b] = display_env_words(&cmd);"), "the log reads the helper's command");
    }

    #[test]
    fn ui_side_never_blocks() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/platform/linux/browser");
        let banned = [".recv()", "read_exact", "thread::sleep", ".wait()"];
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "rs") {
                let name = path.file_name().unwrap().to_string_lossy();
                let src = std::fs::read_to_string(&path).unwrap();
                let prod = src.split("#[cfg(test)]").next().unwrap_or(&src);
                let checked = if name == "helper.rs" {
                    prod.split("// --- reader_thread ---").next().unwrap_or(prod)
                } else {
                    prod
                };
                for pat in banned {
                    assert!(!checked.contains(pat), "{name} contains blocking pattern {pat}");
                }
            }
        }
    }

    #[test]
    fn helper_key_event_is_dropped() {
        let (parent_fd, _peer_fd) = termurion_web_ipc::pair().expect("pair");
        let (tx, rx) = mpsc::channel::<Posted>();
        let helper = helper::Helper::for_test(parent_fd, 999_999);
        let _view = WebView::for_test(helper.clone(), 1, tx);
        let mut hello_ok = true;
        let ok = helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            termurion_web_ipc::FromHelper::Event {
                view: 1,
                ev: termurion_web_ipc::EventWire::Key { vk: 0x41, mods: 0, taken: true },
            },
            Vec::new(),
        );
        assert!(ok);
        assert!(rx.try_recv().is_err(), "helper EventWire::Key must never reach Sink");
    }

    #[test]
    fn unsolicited_and_overcap_blob_are_rejected() {
        let (parent_fd, peer_fd) = termurion_web_ipc::pair().expect("pair");
        let (tx, rx) = mpsc::channel::<Posted>();
        let helper = helper::Helper::for_test(parent_fd, 999_999);
        let view = WebView::for_test(helper.clone(), 1, tx);
        let mut hello_ok = true;

        // 1. Unsolicited Blob (no pending ReadFrameResource for token 999).
        let fd_unsolicited = termurion_web_ipc::memfd_unsealed("unsolicited", 4).expect("memfd");
        termurion_web_ipc::seal_ro(fd_unsolicited.as_fd()).expect("seal_ro");
        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            termurion_web_ipc::FromHelper::Blob { view: 1, token: 999, len: 4 },
            vec![fd_unsolicited],
        ));
        assert!(rx.try_recv().is_err(), "unsolicited Blob must not post Event::ResourceRead");

        // 2. Over-cap Blob (solicited cap = 4, helper claims len = 100).
        view.read_frame_resource(None, "https://example.test/a", 4, 42);
        let mut buf = [0u8; termurion_web_ipc::MAX_PACKET];
        let _ = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf).expect("recv");
        let fd_over = termurion_web_ipc::memfd_unsealed("overcap", 100).expect("memfd");
        termurion_web_ipc::seal_ro(fd_over.as_fd()).expect("seal_ro");
        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            termurion_web_ipc::FromHelper::Blob { view: 1, token: 42, len: 100 },
            vec![fd_over],
        ));
        assert_eq!(
            rx.try_recv().ok().and_then(|p| p.event),
            Some(Event::ResourceRead {
                view: 1,
                token: 42,
                result: Err("response too large".to_string()),
            })
        );

        // 3. Valid solicited Blob within cap succeeds.
        view.read_frame_resource(None, "https://example.test/b", 16, 43);
        let _ = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf).expect("recv");
        let fd_ok = termurion_web_ipc::memfd_unsealed("okblob", 4).expect("memfd");
        let payload = [1u8, 2, 3, 4];
        unsafe {
            libc::write(std::os::fd::AsRawFd::as_raw_fd(&fd_ok), payload.as_ptr().cast(), 4);
        }
        termurion_web_ipc::seal_ro(fd_ok.as_fd()).expect("seal_ro");
        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            termurion_web_ipc::FromHelper::Blob { view: 1, token: 43, len: 4 },
            vec![fd_ok],
        ));
        assert_eq!(
            rx.try_recv().ok().and_then(|p| p.event),
            Some(Event::ResourceRead { view: 1, token: 43, result: Ok(payload.to_vec()) })
        );
    }

    #[test]
    fn unexpected_fd_on_event_fails_helper() {
        let (parent_fd, _peer_fd) = termurion_web_ipc::pair().expect("pair");
        let (tx, rx) = mpsc::channel::<Posted>();
        let helper = helper::Helper::for_test(parent_fd, 999_999);
        let _view = WebView::for_test(helper.clone(), 1, tx);
        let mut hello_ok = true;
        let stray_fd = termurion_web_ipc::memfd("stray", 16).expect("memfd");
        let ok = helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            termurion_web_ipc::FromHelper::Event {
                view: 1,
                ev: termurion_web_ipc::EventWire::Title { title: "x".into() },
            },
            vec![stray_fd],
        );
        assert!(!ok, "unexpected fd on Event must fail helper");
        assert!(helper.is_dead());
        assert_eq!(
            rx.try_recv().ok().and_then(|p| p.event),
            Some(Event::ProcessFailed { view: 1, kind: webhost::PROCESS_BROWSER_EXITED })
        );
    }

    #[test]
    fn unsolicited_resource_tree_and_script_done_are_dropped() {
        let (parent_fd, _peer_fd) = termurion_web_ipc::pair().expect("pair");
        let (tx, rx) = mpsc::channel::<Posted>();
        let helper = helper::Helper::for_test(parent_fd, 999_999);
        let _view = WebView::for_test(helper.clone(), 1, tx);
        let mut hello_ok = true;
        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            termurion_web_ipc::FromHelper::Event {
                view: 1,
                ev: termurion_web_ipc::EventWire::ResourceTree {
                    token: 555,
                    ok: true,
                    frames: Vec::new(),
                    err: None,
                },
            },
            Vec::new(),
        ));
        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            termurion_web_ipc::FromHelper::Event {
                view: 1,
                ev: termurion_web_ipc::EventWire::ScriptDone {
                    token: 556,
                    ok: true,
                    text: "1".into(),
                },
            },
            Vec::new(),
        ));
        assert!(rx.try_recv().is_err(), "unsolicited non-droppable replies must be dropped");
    }

    #[test]
    fn cross_type_unsolicited_reply_keeps_pending_watchdog() {
        let (parent_fd, _peer_fd) = termurion_web_ipc::pair().expect("pair");
        let (tx, rx) = mpsc::channel::<Posted>();
        let helper = helper::Helper::for_test(parent_fd, 999_999);
        let view = WebView::for_test(helper.clone(), 1, tx);
        view.read_frame_resource(None, "https://example.test/app.js", 1024, 42);
        assert!(helper.has_pending_call(1, 42), "outstanding call must be tracked");
        let mut hello_ok = true;
        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            termurion_web_ipc::FromHelper::Event {
                view: 1,
                ev: termurion_web_ipc::EventWire::ScriptDone {
                    token: 42,
                    ok: true,
                    text: "1".into(),
                },
            },
            Vec::new(),
        ));
        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            termurion_web_ipc::FromHelper::Event {
                view: 1,
                ev: termurion_web_ipc::EventWire::ResourceTree {
                    token: 42,
                    ok: true,
                    frames: Vec::new(),
                    err: None,
                },
            },
            Vec::new(),
        ));
        assert!(rx.try_recv().is_err(), "cross-type unsolicited replies must be dropped");
        assert!(
            helper.has_pending_call(1, 42),
            "cross-type unsolicited reply must not clear matching ResourceRead watchdog"
        );
    }

    #[test]
    fn permission_and_notification_limiters_cap_flood() {
        let (parent_fd, peer_fd) = termurion_web_ipc::pair().expect("pair");
        let (tx, rx) = mpsc::channel::<Posted>();
        let helper = helper::Helper::for_test(parent_fd, 999_999);
        let _view = WebView::for_test(helper.clone(), 1, tx.clone());
        let mut hello_ok = true;

        // First Permission(token=1) succeeds; duplicate token=1 is rejected immediately without
        // consuming window quota so remaining distinct tokens up to PERMISSIONS_PER_SECOND succeed.
        for tok in [1u64, 1u64] {
            assert!(helper::process_helper_packet(
                &helper,
                &mut hello_ok,
                termurion_web_ipc::FromHelper::Event {
                    view: 1,
                    ev: termurion_web_ipc::EventWire::Permission {
                        token: tok,
                        kind: 1,
                        uri: "https://example.test/".into(),
                    },
                },
                Vec::new(),
            ));
        }
        let mut buf = [0u8; termurion_web_ipc::MAX_PACKET];
        let dup_got = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf)
            .expect("recv dup")
            .expect("auto-deny duplicate permission");
        assert!(matches!(
            termurion_web_ipc::decode_to_helper(&buf[..dup_got.0]).expect("decode"),
            termurion_web_ipc::ToHelper::Answer {
                view: 1,
                token: 1,
                answer: termurion_web_ipc::AnswerWire::Permission { allow: false },
            }
        ));

        for tok in 2..=(webhost::PERMISSIONS_PER_SECOND as u64 + 1) {
            assert!(helper::process_helper_packet(
                &helper,
                &mut hello_ok,
                termurion_web_ipc::FromHelper::Event {
                    view: 1,
                    ev: termurion_web_ipc::EventWire::Permission {
                        token: tok,
                        kind: 1,
                        uri: "https://example.test/".into(),
                    },
                },
                Vec::new(),
            ));
        }
        let mut queued_perms = 0usize;
        while let Ok(p) = rx.try_recv() {
            if matches!(p.event, Some(Event::Permission { .. })) {
                queued_perms += 1;
            }
        }
        assert_eq!(queued_perms, webhost::PERMISSIONS_PER_SECOND);
        let got = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf)
            .expect("recv")
            .expect("auto-deny answer");
        assert!(matches!(
            termurion_web_ipc::decode_to_helper(&buf[..got.0]).expect("decode"),
            termurion_web_ipc::ToHelper::Answer {
                view: 1,
                answer: termurion_web_ipc::AnswerWire::Permission { allow: false },
                ..
            }
        ));

        // Second view tests Permission/BasicAuth namespace isolation, duplicate BasicAuth,
        // BasicAuth cap flooding, and NotificationShown duplicate + MAX_HELD_NOTES flooding.
        let _view2 = WebView::for_test(helper.clone(), 2, tx);
        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            termurion_web_ipc::FromHelper::Event {
                view: 2,
                ev: termurion_web_ipc::EventWire::Permission {
                    token: 7,
                    kind: 1,
                    uri: "https://example.test/".into(),
                },
            },
            Vec::new(),
        ));
        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            termurion_web_ipc::FromHelper::Event {
                view: 2,
                ev: termurion_web_ipc::EventWire::BasicAuth {
                    token: 7,
                    uri: "https://example.test/".into(),
                    challenge: "realm".into(),
                },
            },
            Vec::new(),
        ));
        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            termurion_web_ipc::FromHelper::Event {
                view: 2,
                ev: termurion_web_ipc::EventWire::BasicAuth {
                    token: 7,
                    uri: "https://example.test/".into(),
                    challenge: "realm".into(),
                },
            },
            Vec::new(),
        ));
        let dup_auth = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf)
            .expect("recv dup auth")
            .expect("auto-deny duplicate basic auth");
        assert!(matches!(
            termurion_web_ipc::decode_to_helper(&buf[..dup_auth.0]).expect("decode"),
            termurion_web_ipc::ToHelper::Answer {
                view: 2,
                token: 7,
                answer: termurion_web_ipc::AnswerWire::BasicAuth { credentials: None },
            }
        ));
        for tok in 8..=(webhost::PERMISSIONS_PER_SECOND as u64 + 8) {
            assert!(helper::process_helper_packet(
                &helper,
                &mut hello_ok,
                termurion_web_ipc::FromHelper::Event {
                    view: 2,
                    ev: termurion_web_ipc::EventWire::BasicAuth {
                        token: tok,
                        uri: "https://example.test/".into(),
                        challenge: "realm".into(),
                    },
                },
                Vec::new(),
            ));
        }
        let mut queued_v2_perm = 0usize;
        let mut queued_v2_auth = 0usize;
        while let Ok(p) = rx.try_recv() {
            match p.event {
                Some(Event::Permission { .. }) => queued_v2_perm += 1,
                Some(Event::BasicAuth { .. }) => queued_v2_auth += 1,
                _ => {}
            }
        }
        assert_eq!(queued_v2_perm, 1);
        assert_eq!(queued_v2_auth, webhost::PERMISSIONS_PER_SECOND - 1);
        let mut drained = 0;
        while let Some((n, _)) = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf).expect("drain") {
            drained += 1;
            let msg = termurion_web_ipc::decode_to_helper(&buf[..n]).expect("decode");
            assert!(matches!(
                msg,
                termurion_web_ipc::ToHelper::Answer {
                    view: 2,
                    answer: termurion_web_ipc::AnswerWire::BasicAuth { credentials: None },
                    ..
                }
            ));
        }

        assert!(drained >= 3, "over-cap basic auth is denied, not dropped: {drained}");

        // NotificationShown: duplicate token=1 auto-released without taking cap, then the
        // cap a burst meets (the per-minute limit comes before MAX_HELD_NOTES).
        let cap = webhost::MAX_HELD_NOTES.min(webhost::NOTES_PER_MINUTE);
        for tok in [1u64, 1u64] {
            assert!(helper::process_helper_packet(
                &helper,
                &mut hello_ok,
                termurion_web_ipc::FromHelper::Event {
                    view: 2,
                    ev: termurion_web_ipc::EventWire::NotificationShown {
                        token: tok,
                        origin: "https://example.test/".into(),
                        title: "hi".into(),
                        body: "msg".into(),
                    },
                },
                Vec::new(),
            ));
        }
        let dup_note = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf)
            .expect("recv dup note")
            .expect("auto-release duplicate note");
        assert!(matches!(
            termurion_web_ipc::decode_to_helper(&buf[..dup_note.0]).expect("decode"),
            termurion_web_ipc::ToHelper::Call {
                view: 2,
                op: termurion_web_ipc::Op::NotificationReport {
                    report_token: 1,
                    report: termurion_web_ipc::NoteReportWire::Release,
                },
                ..
            }
        ));
        for tok in 2..=(cap as u64 + 1) {
            assert!(helper::process_helper_packet(
                &helper,
                &mut hello_ok,
                termurion_web_ipc::FromHelper::Event {
                    view: 2,
                    ev: termurion_web_ipc::EventWire::NotificationShown {
                        token: tok,
                        origin: "https://example.test/".into(),
                        title: "hi".into(),
                        body: "msg".into(),
                    },
                },
                Vec::new(),
            ));
        }
        let mut queued_notes = 0usize;
        while let Ok(p) = rx.try_recv() {
            if matches!(p.event, Some(Event::NotificationShown { .. })) {
                queued_notes += 1;
            }
        }
        assert_eq!(queued_notes, cap);
        let note_over = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf)
            .expect("recv over note")
            .expect("auto-release over-cap note");
        assert!(matches!(
            termurion_web_ipc::decode_to_helper(&buf[..note_over.0]).expect("decode"),
            termurion_web_ipc::ToHelper::Call {
                view: 2,
                op: termurion_web_ipc::Op::NotificationReport {
                    report: termurion_web_ipc::NoteReportWire::Release,
                    ..
                },
                ..
            }
        ));
    }

    #[test]
    fn pending_acks_are_deduplicated() {
        let (parent_fd, _peer_fd) = termurion_web_ipc::pair().expect("pair");
        let helper = helper::Helper::for_test(parent_fd, 999_999);
        helper.record_pending_ack(1, 0);
        helper.record_pending_ack(1, 0);
        helper.record_pending_ack(1, 1);
        helper.record_pending_ack(1, 0);
        let all = helper.pending_acks_snapshot();
        assert_eq!(all, vec![(1, 0), (1, 1)]);
    }

    #[test]
    fn non_utf8_and_refused_data_dir_fail_explicitly() {
        use std::os::unix::ffi::OsStrExt;
        let bad_utf8 = Path::new(std::ffi::OsStr::from_bytes(b"/tmp/bad\xffdir"));
        assert!(validate_data_dir(false, bad_utf8).is_err());
        assert!(validate_data_dir(true, bad_utf8).is_ok());
        // Valid UTF-8 that the path judge refuses (a network path) is refused too.
        assert!(validate_data_dir(false, Path::new("//server/share/dir")).is_err());
    }

    #[test]
    fn policy_verdict_gates_local_schemes_nav_gate_and_file_redirect() {
        use std::sync::atomic::AtomicBool;
        use termurion_web_ipc::{
            AnswerWire, EventWire, FromHelper, MAX_PACKET, NavInfoWire, PolicyActWire, ToHelper,
        };

        let (parent_fd, peer_fd) = termurion_web_ipc::pair().expect("pair");
        let (tx, rx) = mpsc::channel::<Posted>();
        let helper = helper::Helper::for_test(parent_fd, 999_999);
        let nav_gate = Arc::new(AtomicBool::new(true));
        let setup = ViewSetup {
            guard_local_schemes: true,
            redirect_file_urls: true,
            nav_gate: Some(Arc::clone(&nav_gate)),
            ..Default::default()
        };
        let view = WebView::for_test_with_setup(helper.clone(), 7, tx, KeyGate::default(), setup);
        let mut hello_ok = true;
        let mut buf = [0u8; MAX_PACKET];

        // 1. Web page trying to navigate to file:// must be ignored and emit Event::Refused.
        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            FromHelper::Event {
                view: 7,
                ev: EventWire::Policy {
                    token: 1,
                    info: NavInfoWire {
                        target: "file:///etc/passwd".into(),
                        source: Some("https://example.test/".into()),
                        user: true,
                        redirect: false,
                        new_window: false,
                        nav: 10,
                        is_history: false,
                        is_main_frame: true,
                    },
                },
            },
            Vec::new(),
        ));
        let (n, _) = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf)
            .expect("recv")
            .expect("policy ignore");
        assert!(matches!(
            termurion_web_ipc::decode_to_helper(&buf[..n]).expect("decode"),
            ToHelper::Answer {
                view: 7,
                token: 1,
                answer: AnswerWire::Policy { act: PolicyActWire::Ignore },
            }
        ));
        assert!(matches!(
            rx.try_recv().expect("refused event").event,
            Some(Event::Refused { view: 7, user: true, .. })
        ));

        // 2. Closed nav_gate (false) parks non-termurion http navigation and emits Event::Parked.
        nav_gate.store(false, Ordering::SeqCst);
        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            FromHelper::Event {
                view: 7,
                ev: EventWire::Policy {
                    token: 2,
                    info: NavInfoWire {
                        target: "https://example.test/park".into(),
                        source: None,
                        user: true,
                        redirect: false,
                        new_window: false,
                        nav: 11,
                        is_history: false,
                        is_main_frame: true,
                    },
                },
            },
            Vec::new(),
        ));
        let (n, _) = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf)
            .expect("recv")
            .expect("policy park");
        assert!(matches!(
            termurion_web_ipc::decode_to_helper(&buf[..n]).expect("decode"),
            ToHelper::Answer {
                view: 7,
                token: 2,
                answer: AnswerWire::Policy { act: PolicyActWire::Park },
            }
        ));
        assert!(matches!(
            rx.try_recv().expect("parked event").event,
            Some(Event::Parked { view: 7, user: true, by_termurion: false, .. })
        ));

        // 3. Open nav_gate (true) + redirect_file_urls on an allowed file:// link emits FileRedirect + Ignore.
        nav_gate.store(true, Ordering::SeqCst);
        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            FromHelper::Event {
                view: 7,
                ev: EventWire::Policy {
                    token: 3,
                    info: NavInfoWire {
                        target: "file:///tmp/readme.txt".into(),
                        source: Some("iterm2-about:home".into()),
                        user: true,
                        redirect: false,
                        new_window: false,
                        nav: 12,
                        is_history: false,
                        is_main_frame: true,
                    },
                },
            },
            Vec::new(),
        ));
        let (n, _) = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf)
            .expect("recv")
            .expect("policy redirect");
        assert!(matches!(
            termurion_web_ipc::decode_to_helper(&buf[..n]).expect("decode"),
            ToHelper::Answer {
                view: 7,
                token: 3,
                answer: AnswerWire::Policy { act: PolicyActWire::Ignore },
            }
        ));
        assert!(matches!(
            rx.try_recv().expect("redirect event").event,
            Some(Event::FileRedirect { view: 7, .. })
        ));

        // 4. Normal https navigation under open nav_gate answers Use without emitting premature
        //    Loading(true) or Starting (LoadEvent::Started emits those for main-frame loads only).
        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            FromHelper::Event {
                view: 7,
                ev: EventWire::Policy {
                    token: 4,
                    info: NavInfoWire {
                        target: "https://example.test/ok".into(),
                        source: None,
                        user: false,
                        redirect: false,
                        new_window: false,
                        nav: 13,
                        is_history: false,
                        is_main_frame: true,
                    },
                },
            },
            Vec::new(),
        ));
        let (n, _) = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf)
            .expect("recv")
            .expect("policy use");
        assert!(matches!(
            termurion_web_ipc::decode_to_helper(&buf[..n]).expect("decode"),
            ToHelper::Answer {
                view: 7,
                token: 4,
                answer: AnswerWire::Policy { act: PolicyActWire::Use },
            }
        ));
        assert!(rx.try_recv().is_err(), "decide_policy Use must not emit Event::Loading(true)");

        // Helper's LoadEvent::Started / Finished forward Starting and Loading(true/false).
        for ev in [
            EventWire::Starting {
                url: "https://example.test/ok".into(),
                kind: 0,
                user: false,
                redirect: false,
                nav: 13,
            },
            EventWire::Loading { loading: true },
            EventWire::Loading { loading: false },
        ] {
            assert!(helper::process_helper_packet(
                &helper,
                &mut hello_ok,
                FromHelper::Event { view: 7, ev },
                Vec::new(),
            ));
        }
        assert!(matches!(
            rx.try_recv().expect("starting event").event,
            Some(Event::Starting { view: 7, nav: 13, .. })
        ));
        assert!(matches!(
            rx.try_recv().expect("loading true event").event,
            Some(Event::Loading(7, true))
        ));
        assert!(matches!(
            rx.try_recv().expect("loading false event").event,
            Some(Event::Loading(7, false))
        ));
        drop(view);
    }

    #[test]
    fn policy_new_window_dedups_and_scheme_over_48k_sends_memfd() {
        use termurion_web_ipc::{
            AnswerWire, BytesWire, EventWire, FromHelper, MAX_PACKET, NavInfoWire, PolicyActWire,
            ToHelper,
        };

        let (parent_fd, peer_fd) = termurion_web_ipc::pair().expect("pair");
        let (tx, rx) = mpsc::channel::<Posted>();
        let helper = helper::Helper::for_test(parent_fd, 999_999);
        let view = WebView::for_test_with_setup(
            helper.clone(),
            8,
            tx,
            KeyGate::default(),
            ViewSetup { new_windows: true, ..Default::default() },
        );
        let mut hello_ok = true;
        let mut buf = [0u8; MAX_PACKET];

        for tok in [10u64, 11u64] {
            assert!(helper::process_helper_packet(
                &helper,
                &mut hello_ok,
                FromHelper::Event {
                    view: 8,
                    ev: EventWire::Policy {
                        token: tok,
                        info: NavInfoWire {
                            target: "https://example.test/pop".into(),
                            source: Some("https://example.test/".into()),
                            user: true,
                            redirect: false,
                            new_window: true,
                            nav: 0,
                            is_history: false,
                            is_main_frame: true,
                        },
                    },
                },
                Vec::new(),
            ));
            let (n, _) = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf)
                .expect("recv")
                .expect("new_window policy ignore");
            assert!(matches!(
                termurion_web_ipc::decode_to_helper(&buf[..n]).expect("decode"),
                ToHelper::Answer {
                    view: 8,
                    token: t,
                    answer: AnswerWire::Policy { act: PolicyActWire::Ignore },
                } if t == tok
            ));
        }
        assert!(matches!(
            rx.try_recv().expect("first NewWindow").event,
            Some(Event::NewWindow { view: 8, .. })
        ));
        assert!(rx.try_recv().is_err(), "duplicate NewWindow within 250ms must be dropped");

        // > 48 KiB scheme body uses a sealed memfd (BytesWire::Blob).
        let body = vec![0x5Au8; 65536];
        view.answer_request(
            99,
            Answer::Respond {
                status: 200,
                mime: "text/plain".into(),
                body: body.clone(),
                headers: Vec::new(),
            },
        );
        let (n, fds) = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf)
            .expect("recv")
            .expect("scheme respond");
        assert_eq!(fds.len(), 1, "expected sealed memfd attachment");
        match termurion_web_ipc::decode_to_helper(&buf[..n]).expect("decode") {
            ToHelper::Answer {
                view: 8,
                token: 99,
                answer: AnswerWire::RequestRespond { status: 200, body: BytesWire::Blob { len }, .. },
            } => {
                assert_eq!(len as usize, body.len());
                let mapped = termurion_web_ipc::map_ro(fds[0].as_fd(), len as usize).expect("map_ro");
                assert_eq!(mapped.as_slice(), body.as_slice());
            }
            other => panic!("unexpected scheme answer: {other:?}"),
        }
    }

    #[test]
    fn capture_blob_posts_base64_script_done() {
        let (parent_fd, peer_fd) = termurion_web_ipc::pair().expect("pair");
        let (tx, rx) = mpsc::channel::<Posted>();
        let helper = helper::Helper::for_test(parent_fd, 999_999);
        let view = WebView::for_test(helper.clone(), 11, tx);
        let mut hello_ok = true;
        let mut buf = [0u8; termurion_web_ipc::MAX_PACKET];

        view.capture_png(55);
        let _ = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf).expect("recv");

        let png = b"\x89PNG\r\n\x1a\nfake";
        let mfd = termurion_web_ipc::memfd_unsealed("cap", png.len()).expect("memfd");
        unsafe {
            libc::write(std::os::fd::AsRawFd::as_raw_fd(&mfd), png.as_ptr().cast(), png.len());
        }
        termurion_web_ipc::seal_ro(mfd.as_fd()).expect("seal_ro");

        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            termurion_web_ipc::FromHelper::Blob { view: 11, token: 55, len: png.len() },
            vec![mfd],
        ));
        use base64::Engine as _;
        let want = base64::engine::general_purpose::STANDARD.encode(png);
        assert_eq!(
            rx.try_recv().ok().and_then(|p| p.event),
            Some(Event::ScriptDone { view: 11, token: 55, json: Ok(want) })
        );
    }

    #[test]
    fn download_done_applies_quarantine_to_parent_tracked_path() {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("linux-browser-dl-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(format!("dl-{}.bin", std::process::id()));
        std::fs::write(&file, b"hello").unwrap();

        let (parent_fd, peer_fd) = termurion_web_ipc::pair().expect("pair");
        let (tx, rx) = mpsc::channel::<Posted>();
        let helper = helper::Helper::for_test(parent_fd, 999_999);
        let view = WebView::for_test_with_setup(
            helper.clone(),
            12,
            tx,
            KeyGate::default(),
            ViewSetup { downloads: true, ..Default::default() },
        );
        let mut hello_ok = true;
        let mut buf = [0u8; termurion_web_ipc::MAX_PACKET];

        // Unsolicited DownloadDone must be dropped.
        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            termurion_web_ipc::FromHelper::Event {
                view: 12,
                ev: termurion_web_ipc::EventWire::DownloadDone { id: 99, ok: true, why: None },
            },
            Vec::new(),
        ));
        assert!(rx.try_recv().is_err());

        // DownloadStarting -> answer_download -> DownloadDone applies origin xattr.
        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            termurion_web_ipc::FromHelper::Event {
                view: 12,
                ev: termurion_web_ipc::EventWire::DownloadStarting {
                    token: 3,
                    url: "https://dl.example.test/app.bin".into(),
                    total: Some(5),
                },
            },
            Vec::new(),
        ));
        assert!(matches!(
            rx.try_recv().ok().and_then(|p| p.event),
            Some(Event::DownloadStarting { view: 12, token: 3, .. })
        ));

        view.answer_download(3, 8, Some(&file));
        let _ = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf).expect("recv");

        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            termurion_web_ipc::FromHelper::Event {
                view: 12,
                ev: termurion_web_ipc::EventWire::DownloadDone { id: 8, ok: true, why: None },
            },
            Vec::new(),
        ));
        assert_eq!(
            rx.try_recv().ok().and_then(|p| p.event),
            Some(Event::DownloadDone { view: 12, id: 8, result: Ok(()) })
        );

        let c_path = std::ffi::CString::new(file.as_os_str().as_encoded_bytes()).unwrap();
        let c_attr = std::ffi::CString::new("user.xdg.origin.url").unwrap();
        let mut xbuf = [0u8; 256];
        let xlen = unsafe {
            libc::getxattr(c_path.as_ptr(), c_attr.as_ptr(), xbuf.as_mut_ptr().cast(), xbuf.len())
        };
        let _ = std::fs::remove_file(&file);
        if xlen >= 0 {
            assert_eq!(
                std::str::from_utf8(&xbuf[..xlen as usize]).unwrap(),
                "https://dl.example.test/app.bin"
            );
        }
    }

    /// A helper with one view (id 1) that may download, and the peer end of its socket.
    fn helper_with_one_view() -> (Arc<helper::Helper>, WebView, mpsc::Receiver<Posted>, std::os::fd::OwnedFd) {
        let (parent_fd, peer_fd) = termurion_web_ipc::pair().expect("pair");
        let (tx, rx) = mpsc::channel::<Posted>();
        let helper = helper::Helper::for_test(parent_fd, 999_999);
        let setup = ViewSetup { downloads: true, ..Default::default() };
        let view = WebView::for_test_with_setup(helper.clone(), 1, tx, KeyGate::default(), setup);
        (helper, view, rx, peer_fd)
    }

    fn event(helper: &Arc<helper::Helper>, ev: termurion_web_ipc::EventWire) {
        let mut hello_ok = true;
        assert!(helper::process_helper_packet(
            helper,
            &mut hello_ok,
            termurion_web_ipc::FromHelper::Event { view: 1, ev },
            Vec::new(),
        ));
    }

    fn drain(peer: &std::os::fd::OwnedFd) -> Vec<termurion_web_ipc::ToHelper> {
        let mut buf = [0u8; termurion_web_ipc::MAX_PACKET];
        let mut out = Vec::new();
        while let Ok(Some((n, _))) = termurion_web_ipc::recv(peer.as_fd(), &mut buf) {
            out.push(termurion_web_ipc::decode_to_helper(&buf[..n]).expect("decode"));
        }
        out
    }

    fn failed_views(rx: &mpsc::Receiver<Posted>) -> usize {
        rx.try_iter().filter(|p| matches!(p.event, Some(Event::ProcessFailed { .. }))).count()
    }

    fn late() -> Instant {
        Instant::now() + helper::HELPER_REPLY_BUDGET + Duration::from_secs(1)
    }

    /// iTerm2 waits for `removeData` however long it takes.
    #[test]
    fn a_slow_clear_of_browsing_data_does_not_fail_the_views() {
        let (helper, view, rx, _peer) = helper_with_one_view();
        view.clear_browsing_data();
        helper::check_timeouts_at(&[helper.clone()], late());
        assert_eq!(failed_views(&rx), 0);
        event(&helper, termurion_web_ipc::EventWire::DataCleared { ok: true });
        assert!(rx.try_iter().any(|p| p.event == Some(Event::DataCleared { view: 1, ok: true })));
    }

    #[test]
    fn an_extension_call_is_watched_until_it_is_answered() {
        let (helper, view, rx, _peer) = helper_with_one_view();
        view.list_extensions();
        event(&helper, termurion_web_ipc::EventWire::Extensions { list: Vec::new() });
        helper::check_timeouts_at(&[helper.clone()], late());
        assert_eq!(failed_views(&rx), 0, "an answered call leaves no deadline");
        view.list_extensions();
        helper::check_timeouts_at(&[helper.clone()], late());
        assert_eq!(failed_views(&rx), 1);
    }

    #[test]
    fn an_answer_that_meets_a_full_socket_goes_out_on_a_later_tick() {
        let (helper, view, _rx, peer) = helper_with_one_view();
        for token in 1..=10_000u64 {
            view.eval_in_page(None, "1+1", webhost::PageEval::default(), token);
        }
        helper.answer_download(1, 5, 0, None);
        let is_answer = |m: &termurion_web_ipc::ToHelper| matches!(m, termurion_web_ipc::ToHelper::Answer { token: 5, .. });
        assert!(!drain(&peer).iter().any(is_answer), "the socket was full");
        helper.tick_send();
        assert!(drain(&peer).iter().any(is_answer));
    }

    #[test]
    fn a_download_nobody_asked_about_starts_nothing() {
        let (helper, _view, _rx, peer) = helper_with_one_view();
        helper.answer_download(1, 99, 7, Some((PathBuf::from("/tmp/x"), "/tmp/x".into())));
        let sent = drain(&peer);
        assert!(
            matches!(sent.as_slice(), [termurion_web_ipc::ToHelper::Answer { token: 99, answer: termurion_web_ipc::AnswerWire::Download { path: None, .. }, .. }]),
            "{sent:?}"
        );
        assert!(helper.state.lock().expect("state").views[&1].active_downloads.is_empty());
    }

    /// A view over the frame cap gets a frame with fewer rows: it is drawn at its own height, so a
    /// pointer lands where the page draws.
    #[test]
    fn a_view_cut_to_fit_is_drawn_unstretched_and_pointers_land() {
        let (parent_fd, peer) = termurion_web_ipc::pair().expect("pair");
        let (tx, _rx) = mpsc::channel::<Posted>();
        let helper = helper::Helper::for_test(parent_fd, 999_999);
        let mut view = WebView::for_test(helper.clone(), 1, tx);
        view.scale = 2.0;
        let pane = Rect { x: 10.0, y: 20.0, w: 12032.0, h: 6768.0 };
        let (w, asked) = (6016u32, 3384u32);
        let mut hello_ok = true;
        let mut frame = |h: u32| {
            let fd = termurion_web_ipc::memfd("cut-view", (w * 4 * h) as usize).expect("memfd");
            assert!(helper::process_helper_packet(
                &helper,
                &mut hello_ok,
                termurion_web_ipc::FromHelper::Frame { view: 1, buf: 0, w, h, stride: w * 4, damage: [0, 0, w, h] },
                vec![fd],
            ));
            helper.frame_quad(1, pane).expect("quad")
        };

        // A frame left from before a resize still fills the pane.
        assert_eq!(frame(100).rect, pane);

        let rows = (termurion_web_ipc::MAX_BLOB / (w as usize * 4)) as u32;
        assert!(rows < asked);
        let quad = frame(rows);
        assert_eq!((quad.rect.x, quad.rect.y, quad.rect.w), (pane.x, pane.y, pane.w));
        assert_eq!(quad.rect.h, (rows * 2) as f32);

        let _ = drain(&peer);
        let (css_x, css_y) = (100.0f32, 2000.0f32);
        let drawn_x = css_x * quad.rect.w / w as f32;
        let drawn_y = css_y * quad.rect.h / rows as f32;
        view.forward_winit_mouse_move(f64::from(drawn_x), f64::from(drawn_y), crate::mouse::Mods::default());
        let sent = drain(&peer);
        let got = sent.iter().find_map(|m| match m {
            termurion_web_ipc::ToHelper::Input { ev: termurion_web_ipc::InputWire::Mouse { x, y, .. }, .. } => Some((*x, *y)),
            _ => None,
        });
        assert_eq!(got, Some((100.0, 2000.0)), "{sent:?}");
    }

    #[test]
    fn a_large_resource_tree_arrives_whole_as_a_blob() {
        let (helper, view, rx, peer) = helper_with_one_view();
        view.resource_tree(5);
        let _ = drain(&peer);
        let resources = (0..5000).map(|i| (format!("https://a.invalid/{i}"), "a/b".to_string())).collect();
        let tree = vec![termurion_web_ipc::FrameResourcesWire { frame: None, url: "https://a.invalid/".into(), resources }];
        let bytes = serde_json::to_vec(&tree).expect("json");
        let fd = termurion_web_ipc::memfd_unsealed("tree", bytes.len()).expect("memfd");
        assert_eq!(unsafe { libc::write(std::os::fd::AsRawFd::as_raw_fd(&fd), bytes.as_ptr().cast(), bytes.len()) }, bytes.len() as isize);
        termurion_web_ipc::seal_ro(fd.as_fd()).expect("seal");
        let mut hello_ok = true;
        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            termurion_web_ipc::FromHelper::Blob { view: 1, token: 5, len: bytes.len() },
            vec![fd],
        ));
        let got = rx.try_iter().find_map(|p| match p.event {
            Some(Event::ResourceTree { token: 5, result, .. }) => Some(result),
            _ => None,
        });
        assert_eq!(got.expect("tree").expect("ok")[0].resources.len(), 5000);
    }

    /// The settings page waits for the clear: a helper that dies answers it as failed.
    #[test]
    fn a_helper_that_dies_with_a_clear_pending_reports_the_clear_failed() {
        let (helper, view, rx, _peer) = helper_with_one_view();
        view.clear_browsing_data();
        helper.fail_all_views("gone");
        let events: Vec<Event> = rx.try_iter().filter_map(|p| p.event).collect();
        assert!(
            matches!(events.as_slice(), [Event::DataCleared { view: 1, ok: false }, Event::ProcessFailed { view: 1, .. }]),
            "{events:?}"
        );
    }

    #[test]
    fn clear_data_and_extensions_round_trip() {
        let (parent_fd, peer_fd) = termurion_web_ipc::pair().expect("pair");
        let (tx, rx) = mpsc::channel::<Posted>();
        let helper = helper::Helper::for_test(parent_fd, 999_999);
        let view = WebView::for_test(helper.clone(), 13, tx);
        let mut hello_ok = true;
        let mut buf = [0u8; termurion_web_ipc::MAX_PACKET];

        // Unsolicited DataCleared / Extensions / ExtensionAdded are dropped.
        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            termurion_web_ipc::FromHelper::Event {
                view: 13,
                ev: termurion_web_ipc::EventWire::DataCleared { ok: true },
            },
            Vec::new(),
        ));
        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            termurion_web_ipc::FromHelper::Event {
                view: 13,
                ev: termurion_web_ipc::EventWire::Extensions { list: Vec::new() },
            },
            Vec::new(),
        ));
        assert!(rx.try_recv().is_err());

        view.clear_browsing_data();
        let _ = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf).expect("recv clear");
        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            termurion_web_ipc::FromHelper::Event {
                view: 13,
                ev: termurion_web_ipc::EventWire::DataCleared { ok: true },
            },
            Vec::new(),
        ));
        assert_eq!(
            rx.try_recv().ok().and_then(|p| p.event),
            Some(Event::DataCleared { view: 13, ok: true })
        );

        view.add_extension(Path::new("/tmp/ext"));
        let (n, _) = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf)
            .expect("recv add_ext")
            .expect("add_ext packet");
        let tok = match termurion_web_ipc::decode_to_helper(&buf[..n]).expect("decode") {
            termurion_web_ipc::ToHelper::Call { token, .. } => token,
            other => panic!("unexpected call: {other:?}"),
        };
        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            termurion_web_ipc::FromHelper::Event {
                view: 13,
                ev: termurion_web_ipc::EventWire::ExtensionAdded {
                    token: tok,
                    ok: false,
                    id: String::new(),
                    name: String::new(),
                    why: "Browser extensions are not available on Linux yet".into(),
                },
            },
            Vec::new(),
        ));
        assert_eq!(
            rx.try_recv().ok().and_then(|p| p.event),
            Some(Event::ExtensionAdded {
                view: 13,
                folder: PathBuf::from("/tmp/ext"),
                result: Err("Browser extensions are not available on Linux yet".into()),
            })
        );

        view.list_extensions();
        let _ = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf).expect("recv list");
        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            termurion_web_ipc::FromHelper::Event {
                view: 13,
                ev: termurion_web_ipc::EventWire::Extensions { list: Vec::new() },
            },
            Vec::new(),
        ));
        assert_eq!(
            rx.try_recv().ok().and_then(|p| p.event),
            Some(Event::Extensions { view: 13, list: Vec::new() })
        );
    }

    #[test]
    fn print_thread_slot_cap_and_raii_release() {
        let mut slots = Vec::new();
        for _ in 0..helper::MAX_PRINT_THREADS {
            slots.push(helper::try_acquire_print_slot().expect("slot within cap"));
        }
        assert!(helper::try_acquire_print_slot().is_none(), "must cap at MAX_PRINT_THREADS");
        slots.pop();
        let reacquired = helper::try_acquire_print_slot().expect("slot released on drop");
        slots.push(reacquired);
        assert!(helper::try_acquire_print_slot().is_none(), "cap enforced again");

        // Verify panic inside worker still releases the slot via RAII Drop.
        slots.pop();
        let slot_for_panic = helper::try_acquire_print_slot().expect("slot for panic test");
        let handle = std::thread::spawn(move || {
            let _guard = slot_for_panic;
            panic!("simulated print worker panic");
        });
        assert!(handle.join().is_err());
        let after_panic = helper::try_acquire_print_slot().expect("slot released after panic");
        drop(after_panic);
        drop(slots);
    }

    #[test]
    fn subframe_page_world_message_maps_to_frame_message() {
        let (parent_fd, _peer_fd) = termurion_web_ipc::pair().expect("pair");
        let (tx, rx) = mpsc::channel::<Posted>();
        let helper = helper::Helper::for_test(parent_fd, 999_999);
        let _view = WebView::for_test(helper.clone(), 21, tx);
        let mut hello_ok = true;

        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            termurion_web_ipc::FromHelper::Event {
                view: 21,
                ev: termurion_web_ipc::EventWire::FrameMessage {
                    frame: 7,
                    json: "{\"x\":1}".into(),
                    source: "https://sub.example/".into(),
                },
            },
            Vec::new(),
        ));
        assert_eq!(
            rx.try_recv().ok().and_then(|p| p.event),
            Some(Event::FrameMessage {
                view: 21,
                frame: webhost::PageFrameId(7),
                json: "{\"x\":1}".into(),
                source: "https://sub.example/".into(),
            })
        );
    }

    #[test]
    fn policy_enforces_history_refused_and_subframe_nav_cancelled() {
        use std::sync::atomic::AtomicBool;
        use termurion_web_ipc::{
            AnswerWire, EventWire, FromHelper, MAX_PACKET, NavInfoWire, PolicyActWire, ToHelper,
        };

        let (parent_fd, peer_fd) = termurion_web_ipc::pair().expect("pair");
        let (tx, rx) = mpsc::channel::<Posted>();
        let helper = helper::Helper::for_test(parent_fd, 999_999);
        let nav_gate = Arc::new(AtomicBool::new(false));
        let setup = ViewSetup {
            guard_local_schemes: true,
            redirect_file_urls: true,
            nav_gate: Some(Arc::clone(&nav_gate)),
            ..Default::default()
        };
        let _view = WebView::for_test_with_setup(helper.clone(), 22, tx, KeyGate::default(), setup);
        let mut hello_ok = true;
        let mut buf = [0u8; MAX_PACKET];

        // 1. Back/forward history step targeting power page must be ignored.
        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            FromHelper::Event {
                view: 22,
                ev: EventWire::Policy {
                    token: 1,
                    info: NavInfoWire {
                        target: "iterm2-about:settings".into(),
                        source: Some("iterm2-about:home".into()),
                        user: true,
                        redirect: false,
                        new_window: false,
                        nav: 1,
                        is_history: true,
                        is_main_frame: true,
                    },
                },
            },
            Vec::new(),
        ));
        let (n, _) = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf).expect("recv").expect("pkt");
        assert!(matches!(
            termurion_web_ipc::decode_to_helper(&buf[..n]).expect("decode"),
            ToHelper::Answer { view: 22, token: 1, answer: AnswerWire::Policy { act: PolicyActWire::Ignore } }
        ));
        assert!(matches!(
            rx.try_recv().ok().and_then(|p| p.event),
            Some(Event::Refused { view: 22, .. })
        ));

        // 2. Back/forward history step targeting https under closed nav_gate propagates history=true.
        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            FromHelper::Event {
                view: 22,
                ev: EventWire::Policy {
                    token: 2,
                    info: NavInfoWire {
                        target: "https://example.test/back".into(),
                        source: None,
                        user: true,
                        redirect: false,
                        new_window: false,
                        nav: 2,
                        is_history: true,
                        is_main_frame: true,
                    },
                },
            },
            Vec::new(),
        ));
        let (n, _) = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf).expect("recv").expect("pkt");
        assert!(matches!(
            termurion_web_ipc::decode_to_helper(&buf[..n]).expect("decode"),
            ToHelper::Answer { view: 22, token: 2, answer: AnswerWire::Policy { act: PolicyActWire::Park } }
        ));
        assert!(matches!(
            rx.try_recv().ok().and_then(|p| p.event),
            Some(Event::Parked { view: 22, history: true, .. })
        ));

        // 3. Subframe navigations to local/internal schemes must be ignored and never emit Parked.
        for (i, target) in [
            "iterm2-about:history",
            "iterm2-file:///etc/passwd",
            "iterm2-ssh://h/p",
            "file:///etc/passwd",
        ]
        .iter()
        .enumerate()
        {
            let tok = 10 + i as u64;
            assert!(helper::process_helper_packet(
                &helper,
                &mut hello_ok,
                FromHelper::Event {
                    view: 22,
                    ev: EventWire::Policy {
                        token: tok,
                        info: NavInfoWire {
                            target: (*target).into(),
                            source: Some("https://example.test/".into()),
                            user: true,
                            redirect: false,
                            new_window: false,
                            nav: tok,
                            is_history: false,
                            is_main_frame: false,
                        },
                    },
                },
                Vec::new(),
            ));
            let (n, _) = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf).expect("recv").expect("pkt");
            assert!(
                matches!(
                    termurion_web_ipc::decode_to_helper(&buf[..n]).expect("decode"),
                    ToHelper::Answer { view: 22, token: t, answer: AnswerWire::Policy { act: PolicyActWire::Ignore } } if t == tok
                ),
                "expected Ignore for subframe target {target}"
            );
        }
        assert!(rx.try_recv().is_err(), "subframe policy must not emit Parked/Refused/FileRedirect");
    }

    #[test]
    fn helper_caps_and_rate_limits_non_droppable_events() {
        use termurion_web_ipc::{
            AnswerWire, EventWire, FromHelper, MAX_PACKET, MenuTargetWire, ToHelper,
        };

        let (parent_fd, peer_fd) = termurion_web_ipc::pair().expect("pair");
        let (tx, rx) = mpsc::channel::<Posted>();
        let helper = helper::Helper::for_test(parent_fd, 999_999);
        let setup = ViewSetup {
            context_menu: true,
            permissions: true,
            downloads: true,
            ..Default::default()
        };
        let view = WebView::for_test_with_setup(helper.clone(), 23, tx, KeyGate::default(), setup);
        let mut hello_ok = true;
        let mut buf = [0u8; MAX_PACKET];

        // 1. Unsolicited Created / NotificationClosed / ContextMenuPicked must be dropped.
        for ev in [
            EventWire::Created,
            EventWire::NotificationClosed { token: 99 },
            EventWire::ContextMenuPicked { token: 88, id: 1 },
        ] {
            assert!(helper::process_helper_packet(
                &helper,
                &mut hello_ok,
                FromHelper::Event { view: 23, ev },
                Vec::new(),
            ));
        }
        assert!(rx.try_recv().is_err(), "unsolicited Created/NotificationClosed/ContextMenuPicked must drop");

        // 2. ContextMenu cap at MAX_PENDING_MENUS (4); duplicate or excess tokens auto-dismiss.
        for tok in 1..=(webhost::MAX_PENDING_MENUS as u64 + 3) {
            assert!(helper::process_helper_packet(
                &helper,
                &mut hello_ok,
                FromHelper::Event {
                    view: 23,
                    ev: EventWire::ContextMenu { token: tok, target: MenuTargetWire::default() },
                },
                Vec::new(),
            ));
        }
        // Duplicate of still-pending token 1 also auto-dismisses.
        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            FromHelper::Event {
                view: 23,
                ev: EventWire::ContextMenu { token: 1, target: MenuTargetWire::default() },
            },
            Vec::new(),
        ));
        let mut menu_events = 0usize;
        while let Ok(p) = rx.try_recv() {
            if matches!(p.event, Some(Event::ContextMenu { .. })) {
                menu_events += 1;
            }
        }
        assert_eq!(menu_events, webhost::MAX_PENDING_MENUS);
        let mut auto_dismissed = Vec::new();
        while let Ok(Some((n, _))) = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf) {
            if let Ok(ToHelper::Answer {
                view: 23,
                token,
                answer: AnswerWire::ContextMenu { entries },
            }) = termurion_web_ipc::decode_to_helper(&buf[..n])
            {
                assert!(entries.is_empty());
                auto_dismissed.push(token);
            }
        }
        assert_eq!(auto_dismissed, vec![5, 6, 7, 1]);

        // Answering token 1 frees a slot and lets ContextMenuPicked work once.
        view.answer_context_menu(1, vec![webhost::MenuEntry::Native]);
        let _ = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf);
        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            FromHelper::Event { view: 23, ev: EventWire::ContextMenuPicked { token: 1, id: 2 } },
            Vec::new(),
        ));
        assert!(matches!(
            rx.try_recv().ok().and_then(|p| p.event),
            Some(Event::ContextMenuPicked { view: 23, token: 1, id: 2 })
        ));
        // Replay of token 1 is dropped.
        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            FromHelper::Event { view: 23, ev: EventWire::ContextMenuPicked { token: 1, id: 2 } },
            Vec::new(),
        ));
        assert!(rx.try_recv().is_err());

        // 3. Request cap at 256: excess tokens auto-block.
        for tok in 1..=260u64 {
            assert!(helper::process_helper_packet(
                &helper,
                &mut hello_ok,
                FromHelper::Event {
                    view: 23,
                    ev: EventWire::Request {
                        token: tok,
                        url: "iterm2-about:home".into(),
                        context: 1,
                        top_url: "iterm2-about:home".into(),
                    },
                },
                Vec::new(),
            ));
        }
        let mut req_events = 0usize;
        while let Ok(p) = rx.try_recv() {
            if matches!(p.event, Some(Event::Request { .. })) {
                req_events += 1;
            }
        }
        assert_eq!(req_events, 256);
        let mut auto_blocked = Vec::new();
        while let Ok(Some((n, _))) = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf) {
            if let Ok(ToHelper::Answer {
                view: 23,
                token,
                answer: AnswerWire::RequestBlock,
            }) = termurion_web_ipc::decode_to_helper(&buf[..n])
            {
                auto_blocked.push(token);
            }
        }
        assert_eq!(auto_blocked, vec![257, 258, 259, 260]);

        // 4. WorldFrame / WorldReset burst stays strictly bounded and dedups alive/gone.
        for i in 1..=200u64 {
            let _ = helper::process_helper_packet(
                &helper,
                &mut hello_ok,
                FromHelper::Event {
                    view: 23,
                    ev: EventWire::WorldFrame { frame: Some(i), alive: true },
                },
                Vec::new(),
            );
            let _ = helper::process_helper_packet(
                &helper,
                &mut hello_ok,
                FromHelper::Event {
                    view: 23,
                    ev: EventWire::WorldFrame { frame: Some(i), alive: true },
                },
                Vec::new(),
            );
            let _ = helper::process_helper_packet(
                &helper,
                &mut hello_ok,
                FromHelper::Event {
                    view: 23,
                    ev: EventWire::WorldFrame { frame: Some(i), alive: false },
                },
                Vec::new(),
            );
            let _ = helper::process_helper_packet(
                &helper,
                &mut hello_ok,
                FromHelper::Event {
                    view: 23,
                    ev: EventWire::WorldFrame { frame: Some(i), alive: false },
                },
                Vec::new(),
            );
            let _ = helper::process_helper_packet(
                &helper,
                &mut hello_ok,
                FromHelper::Event { view: 23, ev: EventWire::WorldReset },
                Vec::new(),
            );
        }
        let mut world_events = 0usize;
        while rx.try_recv().is_ok() {
            world_events += 1;
        }
        assert!(world_events > 0 && world_events <= 300, "world burst not bounded: {world_events}");

        // Distinct live frames with no reset between them stop at the frame cap. A view of its
        // own, since the burst above used up view 23's event rate.
        let (tx24, _rx24) = mpsc::channel::<Posted>();
        let _view24 = WebView::for_test(helper.clone(), 24, tx24);
        for i in 1..=260u64 {
            let _ = helper::process_helper_packet(
                &helper,
                &mut hello_ok,
                FromHelper::Event { view: 24, ev: EventWire::WorldFrame { frame: Some(i), alive: true } },
                Vec::new(),
            );
        }
        let held = helper.state.lock().expect("state").views[&24].frame_ids.len();
        assert_eq!(held, crate::devtools::MAX_FRAMES);

        // 5. Starting / Navigated flood is rate-limited, and hard abuse fails the helper.
        let mut keep_going = true;
        let mut nav_accepted = 0usize;
        for i in 1..=3000u64 {
            keep_going = helper::process_helper_packet(
                &helper,
                &mut hello_ok,
                FromHelper::Event {
                    view: 23,
                    ev: EventWire::Starting {
                        url: "https://flood.test/".into(),
                        kind: 0,
                        user: false,
                        redirect: false,
                        nav: i,
                    },
                },
                Vec::new(),
            );
            while let Ok(p) = rx.try_recv() {
                if matches!(p.event, Some(Event::Starting { .. })) {
                    nav_accepted += 1;
                }
            }
            if !keep_going {
                break;
            }
        }
        assert!(nav_accepted <= 256, "Starting flood not bounded: {nav_accepted}");
        assert!(!keep_going && helper.is_dead(), "hard abuse threshold must fail helper");
    }

    #[test]
    fn subframe_policy_enforces_nav_gate_and_local_page_isolation() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use termurion_web_ipc::{
            AnswerWire, EventWire, FromHelper, MAX_PACKET, NavInfoWire, PolicyActWire, ToHelper,
        };

        let (parent_fd, peer_fd) = termurion_web_ipc::pair().expect("pair");
        let (tx, rx) = mpsc::channel::<Posted>();
        let helper = helper::Helper::for_test(parent_fd, 999_999);
        let nav_gate = Arc::new(AtomicBool::new(false));
        let setup = ViewSetup {
            guard_local_schemes: true,
            nav_gate: Some(Arc::clone(&nav_gate)),
            ..Default::default()
        };
        let _view = WebView::for_test_with_setup(helper.clone(), 24, tx, KeyGate::default(), setup);
        let mut hello_ok = true;
        let mut buf = [0u8; MAX_PACKET];

        // 1. Even if is_main_frame == false, closed nav_gate (false) must Ignore and emit no Parked.
        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            FromHelper::Event {
                view: 24,
                ev: EventWire::Policy {
                    token: 1,
                    info: NavInfoWire {
                        target: "https://evil.test/steal".into(),
                        source: Some("https://example.test/".into()),
                        user: true,
                        redirect: false,
                        new_window: false,
                        nav: 0,
                        is_history: false,
                        is_main_frame: false,
                    },
                },
            },
            Vec::new(),
        ));
        let (n, _) = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf).expect("recv").expect("pkt");
        assert!(matches!(
            termurion_web_ipc::decode_to_helper(&buf[..n]).expect("decode"),
            ToHelper::Answer { view: 24, token: 1, answer: AnswerWire::Policy { act: PolicyActWire::Ignore } }
        ));
        assert!(rx.try_recv().is_err());

        // 2. Open nav_gate; local page (iterm2-file:/iterm2-ssh:) cannot leave to https even if !is_main_frame.
        nav_gate.store(true, Ordering::SeqCst);
        for (i, src) in ["iterm2-file:///tmp/secret.html", "iterm2-ssh://box/secret.html"].iter().enumerate() {
            let tok = 10 + i as u64;
            assert!(helper::process_helper_packet(
                &helper,
                &mut hello_ok,
                FromHelper::Event {
                    view: 24,
                    ev: EventWire::Policy {
                        token: tok,
                        info: NavInfoWire {
                            target: "https://evil.test/exfil".into(),
                            source: Some((*src).into()),
                            user: true,
                            redirect: false,
                            new_window: false,
                            nav: 0,
                            is_history: false,
                            is_main_frame: false,
                        },
                    },
                },
                Vec::new(),
            ));
            let (n, _) = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf).expect("recv").expect("pkt");
            assert!(matches!(
                termurion_web_ipc::decode_to_helper(&buf[..n]).expect("decode"),
                ToHelper::Answer { view: 24, token: t, answer: AnswerWire::Policy { act: PolicyActWire::Ignore } } if t == tok
            ));
        }

        // 3. Same bare URL reload on iterm2-file: is still blocked in a subframe (frame_nav_cancelled),
        // while a main-frame reload remains allowed.
        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            FromHelper::Event {
                view: 24,
                ev: EventWire::Policy {
                    token: 20,
                    info: NavInfoWire {
                        target: "iterm2-file:///tmp/secret.html#top".into(),
                        source: Some("iterm2-file:///tmp/secret.html".into()),
                        user: false,
                        redirect: false,
                        new_window: false,
                        nav: 0,
                        is_history: false,
                        is_main_frame: false,
                    },
                },
            },
            Vec::new(),
        ));
        let (n, _) = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf).expect("recv").expect("pkt");
        assert!(matches!(
            termurion_web_ipc::decode_to_helper(&buf[..n]).expect("decode"),
            ToHelper::Answer { view: 24, token: 20, answer: AnswerWire::Policy { act: PolicyActWire::Ignore } }
        ));

        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            FromHelper::Event {
                view: 24,
                ev: EventWire::Policy {
                    token: 21,
                    info: NavInfoWire {
                        target: "iterm2-file:///tmp/secret.html#top".into(),
                        source: Some("iterm2-file:///tmp/secret.html".into()),
                        user: false,
                        redirect: false,
                        new_window: false,
                        nav: 3,
                        is_history: false,
                        is_main_frame: true,
                    },
                },
            },
            Vec::new(),
        ));
        let (n, _) = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf).expect("recv").expect("pkt");
        assert!(matches!(
            termurion_web_ipc::decode_to_helper(&buf[..n]).expect("decode"),
            ToHelper::Answer { view: 24, token: 21, answer: AnswerWire::Policy { act: PolicyActWire::Use } }
        ));
    }

    #[test]
    fn navigate_termurion_canonicalizes_spaces_and_host_case() {
        use termurion_web_ipc::{
            AnswerWire, EventWire, FromHelper, MAX_PACKET, NavInfoWire, PolicyActWire, ToHelper,
        };

        let (parent_fd, peer_fd) = termurion_web_ipc::pair().expect("pair");
        let (tx, _rx) = mpsc::channel::<Posted>();
        let helper = helper::Helper::for_test(parent_fd, 999_999);
        let setup = ViewSetup {
            guard_local_schemes: true,
            redirect_file_urls: false,
            ..Default::default()
        };
        let view = WebView::for_test_with_setup(helper.clone(), 25, tx, KeyGate::default(), setup);
        let mut hello_ok = true;
        let mut buf = [0u8; MAX_PACKET];

        // 1. file:///tmp/my file.txt -> WebKit reports file:///tmp/my%20file.txt even with is_main_frame=false.
        view.navigate_termurion("file:///tmp/my file.txt");
        let _ = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf).expect("recv nav");
        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            FromHelper::Event {
                view: 25,
                ev: EventWire::Policy {
                    token: 1,
                    info: NavInfoWire {
                        target: "file:///tmp/my%20file.txt".into(),
                        source: Some("https://example.com/".into()),
                        user: false,
                        redirect: false,
                        new_window: false,
                        nav: 1,
                        is_history: false,
                        is_main_frame: false,
                    },
                },
            },
            Vec::new(),
        ));
        let (n, _) = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf).expect("recv").expect("pkt");
        assert!(matches!(
            termurion_web_ipc::decode_to_helper(&buf[..n]).expect("decode"),
            ToHelper::Answer { view: 25, token: 1, answer: AnswerWire::Policy { act: PolicyActWire::Use } }
        ));

        // 2. iterm2-ssh://MyHost/path -> WebKit reports iterm2-ssh://myhost/path even with is_main_frame=false.
        view.navigate_termurion("iterm2-ssh://MyHost/path");
        let _ = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf).expect("recv nav");
        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            FromHelper::Event {
                view: 25,
                ev: EventWire::Policy {
                    token: 2,
                    info: NavInfoWire {
                        target: "iterm2-ssh://myhost/path".into(),
                        source: Some("https://example.com/".into()),
                        user: false,
                        redirect: false,
                        new_window: false,
                        nav: 2,
                        is_history: false,
                        is_main_frame: false,
                    },
                },
            },
            Vec::new(),
        ));
        let (n, _) = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf).expect("recv").expect("pkt");
        assert!(matches!(
            termurion_web_ipc::decode_to_helper(&buf[..n]).expect("decode"),
            ToHelper::Answer { view: 25, token: 2, answer: AnswerWire::Policy { act: PolicyActWire::Use } }
        ));
    }

    #[test]
    fn web_page_cannot_navigate_to_iterm2_about() {
        use termurion_web_ipc::{
            AnswerWire, EventWire, FromHelper, MAX_PACKET, NavInfoWire, PolicyActWire, ToHelper,
        };

        let (parent_fd, peer_fd) = termurion_web_ipc::pair().expect("pair");
        let (tx, _rx) = mpsc::channel::<Posted>();
        let helper = helper::Helper::for_test(parent_fd, 999_999);
        let setup = ViewSetup {
            guard_local_schemes: true,
            ..Default::default()
        };
        let view = WebView::for_test_with_setup(helper.clone(), 26, tx, KeyGate::default(), setup);
        let mut hello_ok = true;
        let mut buf = [0u8; MAX_PACKET];

        // 1. Web page clicking iterm2-about:view-source or iterm2-about:history, or any redirect
        //    landing on iterm2-about: (even with source=None or source=iterm2-about:home), must be refused.
        for (i, (target, src, redir)) in [
            ("iterm2-about:view-source", Some("https://example.com/"), false),
            ("iterm2-about:history", Some("https://example.com/"), false),
            ("iterm2-about:view-source", None, true),
            ("iterm2-about:history", Some("iterm2-about:home"), true),
        ]
        .iter()
        .enumerate()
        {
            let tok = 1 + i as u64;
            assert!(helper::process_helper_packet(
                &helper,
                &mut hello_ok,
                FromHelper::Event {
                    view: 26,
                    ev: EventWire::Policy {
                        token: tok,
                        info: NavInfoWire {
                            target: (*target).into(),
                            source: src.map(str::to_string),
                            user: true,
                            redirect: *redir,
                            new_window: false,
                            nav: tok,
                            is_history: false,
                            is_main_frame: true,
                        },
                    },
                },
                Vec::new(),
            ));
            let (n, _) = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf).expect("recv").expect("pkt");
            assert!(matches!(
                termurion_web_ipc::decode_to_helper(&buf[..n]).expect("decode"),
                ToHelper::Answer { view: 26, token: t, answer: AnswerWire::Policy { act: PolicyActWire::Ignore } } if t == tok
            ));
        }

        // 2. source == None, source == iterm2-about:, or by_termurion == true remain allowed.
        for (i, (src, by_t)) in [
            (None, false),
            (Some("iterm2-about:home"), false),
            (Some("https://example.com/"), true),
        ]
        .iter()
        .enumerate()
        {
            let tok = 10 + i as u64;
            if *by_t {
                view.navigate_termurion("iterm2-about:view-source");
                let _ = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf).expect("recv nav");
            }
            assert!(helper::process_helper_packet(
                &helper,
                &mut hello_ok,
                FromHelper::Event {
                    view: 26,
                    ev: EventWire::Policy {
                        token: tok,
                        info: NavInfoWire {
                            target: "iterm2-about:view-source".into(),
                            source: src.map(str::to_string),
                            user: true,
                            redirect: false,
                            new_window: false,
                            nav: tok,
                            is_history: false,
                            is_main_frame: true,
                        },
                    },
                },
                Vec::new(),
            ));
            let (n, _) = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf).expect("recv").expect("pkt");
            assert!(matches!(
                termurion_web_ipc::decode_to_helper(&buf[..n]).expect("decode"),
                ToHelper::Answer { view: 26, token: t, answer: AnswerWire::Policy { act: PolicyActWire::Use } } if t == tok
            ));
        }
    }

    #[test]
    fn overcap_capture_blob_posts_error_script_done() {
        let (parent_fd, peer_fd) = termurion_web_ipc::pair().expect("pair");
        let (tx, rx) = mpsc::channel::<Posted>();
        let helper = helper::Helper::for_test(parent_fd, 999_999);
        let view = WebView::for_test(helper.clone(), 1, tx);
        let mut hello_ok = true;

        view.capture_png(77);
        let mut buf = [0u8; termurion_web_ipc::MAX_PACKET];
        let _ = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf).expect("recv");

        assert!(helper::process_helper_packet(
            &helper,
            &mut hello_ok,
            termurion_web_ipc::FromHelper::Blob {
                view: 1,
                token: 77,
                len: termurion_web_ipc::MAX_BLOB + 1,
            },
            Vec::new(),
        ));
        assert_eq!(
            rx.try_recv().ok().and_then(|p| p.event),
            Some(Event::ScriptDone {
                view: 1,
                token: 77,
                json: Err("response too large".to_string()),
            })
        );
    }

    #[test]
    fn taken_vks_cleared_on_untaken_press_and_focus_loss() {
        let (parent_fd, _peer_fd) = termurion_web_ipc::pair().expect("pair");
        let (tx, _rx) = mpsc::channel::<Posted>();
        let helper = helper::Helper::for_test(parent_fd, 999_999);
        let gate = KeyGate::default();
        gate.0.replace(KeyTable { take: Box::new(|vk, _| vk == u32::from(b'A')) });
        let view = WebView::for_test_with_gate(helper, 1, tx, gate.clone());

        let phys = winit::keyboard::PhysicalKey::Code(winit::keyboard::KeyCode::KeyA);
        let logical = winit::keyboard::Key::Character("a".into());
        assert!(input::forward_key(&view, phys, logical.clone(), Some("a"), true, Mods::default()));
        // Gate stops taking 'A' before the next press; a subsequent untaken press must clear taken_vks
        // so its release is NOT swallowed.
        gate.0.replace(KeyTable { take: Box::new(|_, _| false) });
        assert!(!input::forward_key(&view, phys, logical.clone(), Some("a"), true, Mods::default()));
        assert!(!input::forward_key(&view, phys, logical.clone(), None, false, Mods::default()));

        // Re-take 'A', then lose focus: release after focus loss must NOT be swallowed.
        gate.0.replace(KeyTable { take: Box::new(|vk, _| vk == u32::from(b'A')) });
        assert!(input::forward_key(&view, phys, logical.clone(), Some("a"), true, Mods::default()));
        input::forward_focus(&view, false);
        assert!(!input::forward_key(&view, phys, logical, None, false, Mods::default()));
    }

    /// R-D7a: a saved answer also reaches the helper, which hands it to WebKitGTK, so
    /// `Notification.permission` reads it after a reload.
    #[test]
    fn a_saved_answer_reaches_the_helper() {
        let (parent_fd, peer_fd) = termurion_web_ipc::pair().expect("pair");
        let (tx, rx) = mpsc::channel::<Posted>();
        let helper = helper::Helper::for_test(parent_fd, 999_999);
        let view = WebView::for_test(helper, 42, tx);
        view.set_permission_state(7, 4, "https://example.com", 1);
        let mut buf = [0u8; termurion_web_ipc::MAX_PACKET];
        let got = termurion_web_ipc::recv(peer_fd.as_fd(), &mut buf).expect("recv").expect("the op went out");
        assert!(matches!(
            termurion_web_ipc::decode_to_helper(&buf[..got.0]).expect("decode"),
            termurion_web_ipc::ToHelper::Call { view: 42, op: termurion_web_ipc::Op::SetPermissionState { seq: 7, kind: 4, ref origin, state: 1 }, .. } if origin == "https://example.com"
        ));
        assert_eq!(rx.try_recv().ok().and_then(|p| p.event), Some(Event::PermissionWritten { view: 42, seq: 7, ok: true }));
    }

    #[test]
    fn permission_sync_and_write_complete_without_native_store() {
        let (parent_fd, _peer_fd) = termurion_web_ipc::pair().expect("pair");
        let (tx, rx) = mpsc::channel::<Posted>();
        let helper = helper::Helper::for_test(parent_fd, 999_999);
        let view = WebView::for_test(helper, 42, tx);

        view.read_permission_states();
        assert_eq!(
            rx.try_recv().ok().and_then(|p| p.event),
            Some(Event::PermissionStates {
                view: 42,
                states: Vec::new(),
                complete: true,
                workers_cleared: true,
            })
        );

        view.set_permission_state(7, 1, "https://example.com", 2);
        assert_eq!(
            rx.try_recv().ok().and_then(|p| p.event),
            Some(Event::PermissionWritten { view: 42, seq: 7, ok: true })
        );
    }
}
