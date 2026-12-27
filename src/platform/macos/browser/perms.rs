//! macOS browser permissions, notifications, geolocation, and audio muting via iTerm2 polyfills.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use block2::RcBlock;
use objc2::encode::{Encode, Encoding, RefEncode};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_foundation::{
    NSArray, NSData, NSDate, NSDictionary, NSError, NSJSONReadingOptions, NSJSONSerialization,
    NSNumber, NSString,
};
use objc2_web_kit::{
    WKContentWorld, WKFrameInfo, WKMediaCaptureType, WKPermissionDecision, WKScriptMessageHandlerWithReply,
    WKSecurityOrigin, WKUserContentController,
};
use serde_json::{Value, json};

use super::delegate::DelegateIvars;
use super::held::Held;
use super::world::{self, ScriptMessageHandler};
use super::{Inner, Poster};
use crate::browser_bridge_state::{audio_started, secret_matches, take_late_report, Bridge, BridgeState, MainAudio};
use crate::browser_js;
use crate::browser_perms;
use crate::platform::browser::NoteReport;
use crate::webhost::{self, Event, PermAnswer};

#[link(name = "CoreLocation", kind = "framework")]
unsafe extern "C" {
    static kCLLocationAccuracyBest: f64;
    static kCLLocationAccuracyKilometer: f64;
}

/// WebView2 `COREWEBVIEW2_PERMISSION_KIND` numbers shared across Termurion's permission table.
pub const COREWEBVIEW2_PERMISSION_KIND_MICROPHONE: i32 = 1;
pub const COREWEBVIEW2_PERMISSION_KIND_CAMERA: i32 = 2;
pub const COREWEBVIEW2_PERMISSION_KIND_GEOLOCATION: i32 = 3;
pub const COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS: i32 = 4;

pub const NOTIFICATION_HANDLER_NAME: &str = "iTermNotification";
pub const GEOLOCATION_HANDLER_NAME: &str = "iTermGeolocation";
pub const AUDIO_HANDLER_NAME: &str = "iTerm2AudioHandler";

const MEDIA_DENY_BEFORE_MACOS12_JS: &str = "(function(){'use strict';if(typeof navigator==='undefined'||!navigator.mediaDevices)return;var deny=function(){return Promise.reject(new DOMException('Permission denied','NotAllowedError'));};var proto=Object.getPrototypeOf(navigator.mediaDevices);['getUserMedia','getDisplayMedia'].forEach(function(n){try{if(typeof navigator.mediaDevices[n]==='function')Object.defineProperty(navigator.mediaDevices,n,{value:deny,writable:false,configurable:false});if(proto&&typeof proto[n]==='function')Object.defineProperty(proto,n,{value:deny,writable:false,configurable:false});}catch(_e){}});})();";

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct CLLocationCoordinate2D {
    latitude: f64,
    longitude: f64,
}

unsafe impl Encode for CLLocationCoordinate2D {
    const ENCODING: Encoding =
        Encoding::Struct("CLLocationCoordinate2D", &[f64::ENCODING, f64::ENCODING]);
}

unsafe impl RefEncode for CLLocationCoordinate2D {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Self::ENCODING);
}

/// Maps WebKit's `WKMediaCaptureType` to WebView2 permission kind numbers.
pub fn media_capture_kinds(capture_type: WKMediaCaptureType) -> &'static [i32] {
    match capture_type {
        WKMediaCaptureType::Camera => &[COREWEBVIEW2_PERMISSION_KIND_CAMERA],
        WKMediaCaptureType::Microphone => &[COREWEBVIEW2_PERMISSION_KIND_MICROPHONE],
        WKMediaCaptureType::CameraAndMicrophone => &[
            COREWEBVIEW2_PERMISSION_KIND_CAMERA,
            COREWEBVIEW2_PERMISSION_KIND_MICROPHONE,
        ],
        _ => &[],
    }
}

/// JS guard injected before macOS 12 where WebKit's media capture delegate does not exist.
pub fn pre_macos12_media_deny_script(macos_major: u32) -> Option<&'static str> {
    (macos_major < 12).then_some(MEDIA_DENY_BEFORE_MACOS12_JS)
}

#[derive(Clone)]
pub struct PermsScriptConfig {
    pub enabled: bool,
    pub note_secret: String,
    pub geo_secret: String,
    pub audio_secret: String,
    /// The secret the app hands a frame's `iTerm2AudioMuting` calls. It is not `audio_secret`, so
    /// a frame that defined the object itself learns nothing it can report audio or "installed" with.
    pub audio_call_secret: String,
    pub muted: bool,
    pub macos_major: u32,
}

#[derive(Clone, Copy, Debug)]
pub enum GeoAskKind {
    GetCurrentPosition,
    WatchPosition,
}

/// A request or watch as one run of the page script numbered it (iTerm2 2bc844723): every run
/// counts from 1, so its random token is part of the name.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct GeoId {
    pub token: String,
    pub id: i64,
}

/// The longest script token taken (the script sends 32 hex characters).
const MAX_SCRIPT_TOKEN: usize = 64;

impl GeoId {
    fn from_message(obj: &serde_json::Map<String, Value>, key: &str) -> Option<GeoId> {
        let token = obj.get("scriptToken").and_then(Value::as_str)?;
        if token.is_empty() || token.len() > MAX_SCRIPT_TOKEN {
            return None;
        }
        Some(GeoId { token: token.to_string(), id: obj.get(key).and_then(Value::as_i64)? })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct GeoOptions {
    pub enable_high_accuracy: bool,
    pub maximum_age: Duration,
}

impl GeoOptions {
    fn from_value(v: Option<&Value>) -> Self {
        let enable_high_accuracy = v
            .and_then(|o| o.get("enableHighAccuracy"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let max_ms = v
            .and_then(|o| o.get("maximumAge"))
            .and_then(Value::as_f64)
            .filter(|n| n.is_finite() && *n >= 0.0)
            .unwrap_or(0.0);
        Self {
            enable_high_accuracy,
            maximum_age: Duration::from_secs_f64((max_ms / 1000.0).min(3600.0)),
        }
    }
}

struct MediaJoinInner {
    remaining: u8,
    granted: bool,
    handler: Option<RcBlock<dyn Fn(WKPermissionDecision)>>,
}

impl MediaJoinInner {
    fn resolve(&mut self, allow: bool) {
        if self.remaining == 0 || self.handler.is_none() {
            return;
        }
        self.remaining -= 1;
        if !allow {
            self.granted = false;
            if let Some(h) = self.handler.take() {
                h.call((WKPermissionDecision::Deny,));
            }
            return;
        }
        if self.remaining == 0
            && let Some(h) = self.handler.take()
        {
            let decision = if self.granted {
                WKPermissionDecision::Grant
            } else {
                WKPermissionDecision::Deny
            };
            h.call((decision,));
        }
    }
}

impl Drop for MediaJoinInner {
    fn drop(&mut self) {
        if let Some(h) = self.handler.take() {
            h.call((WKPermissionDecision::Deny,));
        }
    }
}

pub enum PendingPerm {
    Media(Rc<RefCell<MediaJoinInner>>),
    Notification {
        request_id: i64,
        frame: Retained<WKFrameInfo>,
        commit_seq: u64,
    },
    Geolocation {
        kind: GeoAskKind,
        id: GeoId,
        options: GeoOptions,
        frame: Retained<WKFrameInfo>,
        commit_seq: u64,
        /// The page stopped or cancelled it while the permission was being asked.
        cancelled: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoteFrameKey {
    pub is_main: bool,
    pub origin: String,
}

impl NoteFrameKey {
    fn from_frame_info(frame_info: &WKFrameInfo, origin: String) -> Self {
        Self {
            is_main: unsafe { frame_info.isMainFrame() },
            origin,
        }
    }
}

pub struct HeldNote<F = Retained<WKFrameInfo>> {
    pub js_id: String,
    pub frame: F,
    pub frame_key: NoteFrameKey,
    pub commit_seq: u64,
    pub closed_posted: bool,
    /// The posting document's own number in Termurion's content world (`DOC_MARK`), once it
    /// answered; 0 while not known.
    pub doc: i64,
}

fn close_note_match<F>(
    notes: &mut Held<HeldNote<F>>,
    js_id: &str,
    commit_seq: u64,
    frame_key: &NoteFrameKey,
) -> Option<u64> {
    notes.find_mut(|h| {
        if h.js_id == js_id
            && h.commit_seq == commit_seq
            && !h.closed_posted
            && h.frame_key == *frame_key
        {
            h.closed_posted = true;
            true
        } else {
            false
        }
    })
}

#[derive(Clone, Debug)]
struct GeoCoords {
    latitude: f64,
    longitude: f64,
    altitude: Option<f64>,
    accuracy: f64,
    altitude_accuracy: Option<f64>,
    heading: Option<f64>,
    speed: Option<f64>,
    timestamp_ms: i64,
}

impl GeoCoords {
    fn to_json(&self) -> Value {
        json!({
            "latitude": self.latitude,
            "longitude": self.longitude,
            "altitude": self.altitude,
            "accuracy": self.accuracy,
            "altitudeAccuracy": self.altitude_accuracy,
            "heading": self.heading,
            "speed": self.speed,
        })
    }
}

struct GeoPendingOp {
    id: GeoId,
    options: GeoOptions,
    frame: Retained<WKFrameInfo>,
}

struct GeoWatch {
    id: GeoId,
    options: GeoOptions,
    frame: Retained<WKFrameInfo>,
}

struct GeoAuthorizedWait {
    kind: GeoAskKind,
    id: GeoId,
    options: GeoOptions,
    frame: Retained<WKFrameInfo>,
}

#[derive(Default)]
struct GeoState {
    manager: Option<Retained<AnyObject>>,
    delegate: Option<Retained<GeoDelegate>>,
    pending_auth: Vec<GeoAuthorizedWait>,
    pending_ops: HashMap<GeoId, GeoPendingOp>,
    active_watches: HashMap<GeoId, GeoWatch>,
    last_location: Option<(GeoCoords, Instant)>,
}

pub struct PermsState {
    pub enabled: bool,
    pub note_secret: String,
    pub geo_secret: String,
    pub audio_secret: String,
    pub audio_call_secret: String,
    /// The one-shot report secret of a mute script run late in the showing main frame: good for
    /// one `scriptLoaded` there, never for audio events. A late script may run after page code
    /// that replaced what it posts with, so it never holds `audio_secret`.
    pub late_audio_secret: Option<String>,
    /// The tab was muted at least once, so a page may still hold that state.
    pub ever_muted: bool,
    pub perm_limit: webhost::PermissionLimiter,
    pub note_limit: webhost::NotificationLimiter,
    pub held_perms: Held<PendingPerm>,
    pub held_notes: Held<HeldNote>,
    pub commit_seq: u64,
    /// Which bridge scripts reported that they installed in the main frame's current document.
    pub bridges: BridgeState,
    pub muted: bool,
    pub mirrored_states: HashMap<(i32, String), i32>,
    geo: GeoState,
}

impl PermsState {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            note_secret: browser_js::new_secret(),
            geo_secret: browser_js::new_secret(),
            audio_secret: browser_js::new_secret(),
            audio_call_secret: browser_js::new_secret(),
            late_audio_secret: None,
            ever_muted: false,
            perm_limit: webhost::PermissionLimiter::default(),
            note_limit: webhost::NotificationLimiter::default(),
            held_perms: Held::new(),
            held_notes: Held::new(),
            commit_seq: 0,
            bridges: BridgeState::default(),
            muted: false,
            mirrored_states: HashMap::new(),
            geo: GeoState::default(),
        }
    }

    pub fn script_config(&self) -> PermsScriptConfig {
        PermsScriptConfig {
            enabled: self.enabled,
            note_secret: self.note_secret.clone(),
            geo_secret: self.geo_secret.clone(),
            audio_secret: self.audio_secret.clone(),
            audio_call_secret: self.audio_call_secret.clone(),
            muted: self.muted,
            macos_major: super::store::macos_version().0,
        }
    }
}

fn json_to_ns_dict(val: &Value) -> Option<Retained<NSDictionary<NSString, AnyObject>>> {
    let bytes = serde_json::to_vec(val).ok()?;
    let data = NSData::with_bytes(&bytes);
    let obj = NSJSONSerialization::JSONObjectWithData_options_error(
        &data,
        NSJSONReadingOptions::empty(),
    )
    .ok()?;
    let dict = obj.downcast::<NSDictionary>().ok()?;
    Some(unsafe { Retained::cast_unchecked::<NSDictionary<NSString, AnyObject>>(dict) })
}

fn call_js_in_world(
    wv: &objc2_web_kit::WKWebView,
    mtm: MainThreadMarker,
    in_client_world: bool,
    frame: Option<&WKFrameInfo>,
    body: &str,
    args: Value,
    on_result: Option<Box<dyn Fn(bool)>>,
) {
    call_js_in_world_n(wv, mtm, in_client_world, frame, body, args, on_result.map(|f| Box::new(move |n: i64| f(n != 0)) as Box<dyn Fn(i64)>));
}

/// `call_js_in_world` whose script answers a number: `on_result` gets it (0 for no value).
fn call_js_in_world_n(
    wv: &objc2_web_kit::WKWebView,
    mtm: MainThreadMarker,
    in_client_world: bool,
    frame: Option<&WKFrameInfo>,
    body: &str,
    args: Value,
    on_result: Option<Box<dyn Fn(i64)>>,
) {
    let ns_body = NSString::from_str(body);
    let ns_args = json_to_ns_dict(&args);
    let world = if in_client_world {
        world::client_world(mtm)
    } else {
        unsafe { WKContentWorld::pageWorld(mtm) }
    };
    let block = RcBlock::new(move |val: *mut AnyObject, _err: *mut NSError| {
        if let Some(f) = &on_result {
            // A script error or a frame that is gone leaves no value: not taken.
            let n = unsafe { val.as_ref() }.and_then(|v| v.downcast_ref::<NSNumber>()).map_or(0, |n| n.integerValue() as i64);
            f(n);
        }
    });
    unsafe {
        wv.callAsyncJavaScript_arguments_inFrame_inContentWorld_completionHandler(
            &ns_body,
            ns_args.as_deref(),
            frame,
            &world,
            Some(&block),
        );
    }
}

/// Checks the frame's origin in Termurion's own content world, where a page's script cannot
/// replace `window.origin` (it is `[Replaceable]` only in the world that assigns it).
/// Its answer: 2 for the posting origin in an opaque document (about:blank, srcdoc), 1 for it in
/// a document at its own URL, 0 for another origin, or for another document than the poster
/// (`d`, its `DOC_MARK`; 0 when it was never read).
const FRAME_ORIGIN_CHECK: &str = "return (d===0||window.__termurionDoc===d)&&window.origin===o?(location.origin==='null'?2:1):0;";

/// Marks the frame's document in Termurion's content world and answers its number. Each document
/// has its own globals there, out of a page's reach, so a frame that loaded another document of
/// the same origin (a sub-frame the app's commit count does not follow) answers another number.
const DOC_MARK: &str = "if(!window.__termurionDoc){window.__termurionDoc=Math.floor(Math.random()*4503599627370495)+1;}return window.__termurionDoc;";

/// Guards the page-world delivery too: the client-world check and the delivery are two calls, so
/// a frame that moved to a document of another (not opaque) origin between them is refused here.
/// An opaque document passes only when the poster's own was opaque (`n`), so a frame moved in the
/// gap to about:blank, srcdoc or a data: URL by its parent is refused for an http poster.
const NOTE_PAGE_GUARD: &str = "if((location.origin===o||(n&&location.origin==='null'))&&window.iTermNotificationHandler)";

/// Calls the page's notification handler in `frame` (`call`, after `NOTE_PAGE_GUARD`) with `args`
/// only while the document there still has the posting origin `args.o`, as read from Termurion's
/// content world (a page's assignment to `window.origin` is not seen there), and while `still`
/// holds when that answer comes back (the note's document is still the one in the frame).
fn call_note_handler(wv: &objc2_web_kit::WKWebView, mtm: MainThreadMarker, frame: &WKFrameInfo, call: &'static str, args: Value, still: Box<dyn Fn() -> bool>) {
    use objc2::Message;
    let check = json!({ "o": args.get("o").cloned().unwrap_or(Value::Null), "d": args.get("d").cloned().unwrap_or(json!(0)) });
    let (view, held_frame) = (wv.retain(), frame.retain());
    let body = format!("{NOTE_PAGE_GUARD}{call}");
    let then: Box<dyn Fn(i64)> = Box::new(move |answer| {
        if let (true, true, Some(mtm)) = (answer != 0, still(), MainThreadMarker::new()) {
            let mut args = args.clone();
            if let Some(m) = args.as_object_mut() {
                m.insert("n".into(), Value::Bool(answer == 2));
            }
            call_page_js(&view, mtm, Some(&held_frame), &body, args);
        }
    });
    call_js_in_world_n(wv, mtm, true, Some(frame), FRAME_ORIGIN_CHECK, check, Some(then));
}

/// Whether the note's document (`commit_seq`, in the main frame or not) may still be called.
fn note_still_callable(inner: &Weak<RefCell<Inner>>, commit_seq: u64, is_main: bool) -> bool {
    inner.upgrade().is_some_and(|i| {
        let b = i.borrow();
        let p = &b.perms;
        commit_seq == p.commit_seq && (!is_main || p.bridges.may_call(Bridge::Notification))
    })
}

fn call_page_js(
    wv: &objc2_web_kit::WKWebView,
    mtm: MainThreadMarker,
    frame: Option<&WKFrameInfo>,
    body: &str,
    args: Value,
) {
    call_js_in_world(wv, mtm, false, frame, body, args, None);
}

pub fn install_handlers(
    ucc: &WKUserContentController,
    handler: &ScriptMessageHandler,
    permissions: bool,
    mtm: MainThreadMarker,
) {
    let proto: &ProtocolObject<dyn WKScriptMessageHandlerWithReply> =
        ProtocolObject::from_ref(handler);
    let page = unsafe { WKContentWorld::pageWorld(mtm) };
    // The audio handler is registered even with permissions off: mute-audio.js can be installed
    // then (a muted tab), and it reports through this handler, which the mute gate waits for.
    let names: &[&str] = if permissions {
        &[NOTIFICATION_HANDLER_NAME, GEOLOCATION_HANDLER_NAME, AUDIO_HANDLER_NAME]
    } else {
        &[AUDIO_HANDLER_NAME]
    };
    for &name in names {
        unsafe {
            ucc.addScriptMessageHandlerWithReply_contentWorld_name(
                proto,
                &page,
                &NSString::from_str(name),
            );
        }
    }
}

pub fn install_user_scripts(
    ucc: &WKUserContentController,
    cfg: &PermsScriptConfig,
    mtm: MainThreadMarker,
) {
    let page = unsafe { WKContentWorld::pageWorld(mtm) };

    if let Some(deny_js) = pre_macos12_media_deny_script(cfg.macos_major) {
        world::add_user_script(mtm, ucc, deny_js, true, &page);
    }

    let fill = |name: &str, secret: &str| -> String {
        let src = browser_js::resource(name).unwrap_or_default();
        let limit = browser_perms::MAX_PAGE_NOTES.to_string();
        browser_js::fill_template(src, &[("SECRET", secret), ("MAXIMUM_NOTIFICATIONS", &limit)])
    };

    if cfg.enabled {
        world::add_user_script(
            mtm,
            ucc,
            &fill("notification-bridge.js", &cfg.note_secret),
            true,
            &page,
        );
        world::add_user_script(
            mtm,
            ucc,
            &fill("geolocation-bridge.js", &cfg.geo_secret),
            true,
            &page,
        );
        world::add_user_script(
            mtm,
            ucc,
            &fill("monitor-play.js", &cfg.audio_secret),
            true,
            &page,
        );
    }

    if cfg.enabled || cfg.muted {
        // mute-audio.js must wrap AudioContext before monitor-audio-context.js freezes it.
        world::add_user_script(
            mtm,
            ucc,
            &mute_script(&cfg.audio_secret, &cfg.audio_call_secret),
            true,
            &page,
        );
        if cfg.muted {
            let init_mute = format!(
                "(function(){{if(window.iTerm2AudioMuting)window.iTerm2AudioMuting.mute({});}})();",
                browser_js::js_string(&cfg.audio_call_secret)
            );
            world::add_user_script(mtm, ucc, &init_mute, true, &page);
        }
    }

    if cfg.enabled {
        world::add_user_script(
            mtm,
            ucc,
            &fill("monitor-audio-context.js", &cfg.audio_secret),
            true,
            &page,
        );
    }
}

/// mute-audio.js with its two secrets: `secret` for its reports to the app, `call_secret` for the
/// app's mute and unmute calls.
fn mute_script(secret: &str, call_secret: &str) -> String {
    let src = browser_js::resource("mute-audio.js").unwrap_or_default();
    browser_js::fill_template(src, &[("SECRET", secret), ("CALL_SECRET", call_secret)])
}

pub fn is_perms_handler(name: &str) -> bool {
    matches!(
        name,
        NOTIFICATION_HANDLER_NAME | GEOLOCATION_HANDLER_NAME | AUDIO_HANDLER_NAME
    )
}

pub fn message_world_allowed(name: &str, msg_world_name: Option<&str>) -> bool {
    matches!(
        name,
        NOTIFICATION_HANDLER_NAME | GEOLOCATION_HANDLER_NAME | AUDIO_HANDLER_NAME
    ) && msg_world_name.is_none()
}

pub fn handle_script_message(
    inner: &Rc<RefCell<Inner>>,
    name: &str,
    body_json: &str,
    frame_info: Retained<WKFrameInfo>,
    origin: String,
) {
    let Ok(val) = serde_json::from_str::<Value>(body_json) else {
        return;
    };
    let Some(obj) = val.as_object() else {
        return;
    };
    let provided_secret = obj
        .get("sessionSecret")
        .and_then(Value::as_str)
        .unwrap_or("");
    match name {
        NOTIFICATION_HANDLER_NAME => {
            handle_notification_message(inner, obj, provided_secret, frame_info, origin);
        }
        GEOLOCATION_HANDLER_NAME => {
            handle_geolocation_message(inner, obj, provided_secret, frame_info, origin);
        }
        AUDIO_HANDLER_NAME => {
            handle_audio_message(inner, obj, provided_secret, &frame_info);
        }
        _ => {}
    }
}

/// A bridge script says whether it installed itself in its document. Only the main frame's report
/// counts, and only with the session secret, which the script holds in its own scope. When the
/// script installed, the permission the app already mirrors for this page is passed on now: the
/// commit that came first could not, because nothing had reported yet.
/// Forgets the caller's own request or watch, in every stage, and stops the location manager when
/// none is left.
fn forget_geo(inner: &Rc<RefCell<Inner>>, kind: GeoAskKind, id: &GeoId) {
    let watch = matches!(kind, GeoAskKind::WatchPosition);
    let stop_mgr = {
        let mut i = inner.borrow_mut();
        if watch {
            i.perms.geo.active_watches.remove(id);
        } else {
            i.perms.geo.pending_ops.remove(id);
        }
        i.perms.geo.pending_auth.retain(|w| !(matches!(w.kind, GeoAskKind::WatchPosition) == watch && w.id == *id));
        // One stopped while its permission is being asked never starts.
        i.perms.held_perms.find_mut(|p| match p {
            PendingPerm::Geolocation { kind: k, id: other, cancelled, .. }
                if matches!(k, GeoAskKind::WatchPosition) == watch && other == id && !*cancelled =>
            {
                *cancelled = true;
                true
            }
            _ => false,
        });
        let idle = i.perms.geo.active_watches.is_empty() && i.perms.geo.pending_ops.is_empty() && i.perms.geo.pending_auth.is_empty();
        if idle { i.perms.geo.manager.clone() } else { None }
    };
    if let Some(mgr) = stop_mgr {
        let _: () = unsafe { msg_send![&mgr, stopUpdatingLocation] };
    }
}

fn on_script_loaded(
    inner: &Rc<RefCell<Inner>>,
    bridge: Bridge,
    obj: &serde_json::Map<String, Value>,
    provided_secret: &str,
    frame_info: &WKFrameInfo,
) {
    if !unsafe { frame_info.isMainFrame() } {
        return;
    }
    let installed = obj.get("installed").and_then(Value::as_bool) == Some(true);
    let (kind, push) = {
        let mut i = inner.borrow_mut();
        let secret = match bridge {
            Bridge::Notification => &i.perms.note_secret,
            Bridge::Geolocation => &i.perms.geo_secret,
            Bridge::Audio => &i.perms.audio_secret,
        };
        // The audio report counts with permissions off too: the mute script is installed then.
        if (!i.perms.enabled && bridge != Bridge::Audio) || !secret_matches(secret, provided_secret) {
            return;
        }
        i.perms.bridges.on_report(bridge, installed);
        let kind = match bridge {
            Bridge::Notification => COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS,
            Bridge::Geolocation => COREWEBVIEW2_PERMISSION_KIND_GEOLOCATION,
            Bridge::Audio => -1,
        };
        (kind, installed.then(|| (i.web_view.clone(), i.perms.note_secret.clone(), i.perms.geo_secret.clone())))
    };
    let Some((Some(wv), note_secret, geo_secret)) = push else {
        return;
    };
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let wk: &objc2_web_kit::WKWebView = &wv;
    if bridge == Bridge::Audio {
        // The document takes the tab's state now that its script is known to be there.
        apply_main_audio(inner, wk, mtm);
        return;
    }
    let origin = unsafe { wk.URL() }
        .and_then(|u| u.absoluteString())
        .map(|s| s.to_string())
        .and_then(|u| browser_perms::normalize_origin(&u));
    let state = origin.and_then(|o| inner.borrow().perms.mirrored_states.get(&(kind, o)).copied());
    if let Some(state) = state {
        push_mirrored_state(wk, mtm, kind, state, &note_secret, &geo_secret);
    }
}

fn handle_audio_message(
    inner: &Rc<RefCell<Inner>>,
    obj: &serde_json::Map<String, Value>,
    provided_secret: &str,
    frame_info: &WKFrameInfo,
) {
    if obj.get("event").and_then(Value::as_str) == Some("scriptLoaded") {
        // A late copy's one-shot secret counts once, for the main frame's report only.
        // Asked before the borrow: no RefCell borrow is held across a WebKit call.
        let main = unsafe { frame_info.isMainFrame() };
        let late = {
            let mut i = inner.borrow_mut();
            take_late_report(&mut i.perms.late_audio_secret, main, provided_secret).then(|| i.perms.audio_secret.clone())
        };
        on_script_loaded(inner, Bridge::Audio, obj, late.as_deref().unwrap_or(provided_secret), frame_info);
        return;
    }
    let to_post = {
        let i = inner.borrow();
        let ev = obj.get("event").and_then(Value::as_str).unwrap_or("");
        audio_started(i.perms.enabled, &i.perms.audio_secret, provided_secret, ev)
            .then(|| (i.poster.clone(), Event::AudioPlaying { view: i.id, playing: true }))
    };
    if let Some((poster, ev)) = to_post {
        poster.post(ev);
    }
}

/// `frame_may_use_notifications` for the frame that posted, against the page in the view.
fn frame_may_notify(inner: &Rc<RefCell<Inner>>, frame_info: &WKFrameInfo, origin: &str) -> bool {
    let main = unsafe { frame_info.isMainFrame() };
    // Cloned out: no RefCell borrow is held across a WebKit call.
    let wv = {
        let i = inner.borrow();
        i.web_view.clone()
    };
    let page = wv
        .and_then(|wv| unsafe { wv.URL() }.and_then(|u| u.absoluteString()))
        .map(|s| s.to_string())
        .unwrap_or_default();
    browser_perms::frame_may_use_notifications(main, origin, &page)
}

fn handle_notification_message(
    inner: &Rc<RefCell<Inner>>,
    obj: &serde_json::Map<String, Value>,
    provided_secret: &str,
    frame_info: Retained<WKFrameInfo>,
    origin: String,
) {
    let Some(msg_type) = obj.get("type").and_then(Value::as_str) else {
        return;
    };
    match msg_type {
        "scriptLoaded" => on_script_loaded(inner, Bridge::Notification, obj, provided_secret, &frame_info),
        "requestPermission" => {
            let Some(request_id) = obj.get("requestId").and_then(Value::as_i64) else {
                return;
            };
            enum Action {
                Ignore,
                DenyNow(Retained<super::delegate::TermurionWebView>, String),
                Post(Poster, Event),
            }
            let frame_clone = frame_info.clone();
            // A cross-origin iframe is denied with no prompt.
            let refused = !frame_may_notify(inner, &frame_info, &origin);
            let action = {
                let mut i = inner.borrow_mut();
                let pending = i.perms.held_perms.len() + i.held_auths.len();
                if !secret_matches(&i.perms.note_secret, provided_secret) {
                    Action::Ignore
                } else if refused
                    || !i.perms.enabled
                    || !i.perms.perm_limit.allow(Instant::now(), pending)
                {
                    match i.web_view.clone() {
                        Some(wv) => Action::DenyNow(wv, i.perms.note_secret.clone()),
                        None => Action::Ignore,
                    }
                } else {
                    let commit_seq = i.perms.commit_seq;
                    let tok = i.perms.held_perms.insert(
                        PendingPerm::Notification {
                            request_id,
                            frame: frame_clone,
                            commit_seq,
                        },
                        |_| {},
                    );
                    let view = i.id;
                    let uri = webhost::cap_url(&origin).0;
                    Action::Post(
                        i.poster.clone(),
                        Event::Permission {
                            view,
                            token: tok,
                            kind: COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS,
                            uri,
                        },
                    )
                }
            };
            match action {
                Action::Ignore => {}
                Action::DenyNow(wv, secret) => {
                    if let Some(mtm) = MainThreadMarker::new() {
                        let wk: &objc2_web_kit::WKWebView = &wv;
                        call_page_js(
                            wk,
                            mtm,
                            Some(&frame_info),
                            "if(window.iTermNotificationHandler)window.iTermNotificationHandler.handlePermissionResponse(s,id,p);",
                            json!({ "s": secret, "id": request_id, "p": "denied" }),
                        );
                    }
                }
                Action::Post(poster, ev) => poster.post(ev),
            }
        }
        "show" => {
            let Some(js_id) = obj.get("id").and_then(Value::as_str).map(str::to_string) else {
                return;
            };
            let Some(title) = obj.get("title").and_then(Value::as_str).map(str::to_string) else {
                return;
            };
            let body = obj
                .get("body")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();

            enum ShowAction {
                Ignore,
                RejectLimit(Retained<super::delegate::TermurionWebView>, String),
                /// The note to post, and the view and token its document mark goes to.
                Post(Poster, Event, Option<(Retained<super::delegate::TermurionWebView>, u64)>),
            }
            let frame_clone = frame_info.clone();
            let refused = !frame_may_notify(inner, &frame_info, &origin);
            let action = {
                let mut i = inner.borrow_mut();
                let held = i.perms.held_notes.len();
                if refused || !i.perms.enabled || !secret_matches(&i.perms.note_secret, provided_secret) {
                    ShowAction::Ignore
                } else if !i.perms.note_limit.allow(Instant::now(), held)
                {
                    match i.web_view.clone() {
                        Some(wv) => ShowAction::RejectLimit(wv, i.perms.note_secret.clone()),
                        None => ShowAction::Ignore,
                    }
                } else {
                    let commit_seq = i.perms.commit_seq;
                    let frame_key = NoteFrameKey::from_frame_info(&frame_clone, origin.clone());
                    let tok = i.perms.held_notes.insert(
                        HeldNote {
                            js_id,
                            frame: frame_clone,
                            frame_key,
                            commit_seq,
                            closed_posted: false,
                            doc: 0,
                        },
                        |_| {},
                    );
                    let view = i.id;
                    ShowAction::Post(
                        i.poster.clone(),
                        Event::NotificationShown {
                            view,
                            token: tok,
                            origin: webhost::cap_url(&origin).0,
                            title: webhost::cap_note_title(&title),
                            body: webhost::cap_note_body(&body),
                        },
                        i.web_view.clone().map(|wv| (wv, tok)),
                    )
                }
            };
            match action {
                ShowAction::Ignore => {}
                ShowAction::RejectLimit(wv, secret) => {
                    if let Some(mtm) = MainThreadMarker::new() {
                        let wk: &objc2_web_kit::WKWebView = &wv;
                        call_page_js(
                            wk,
                            mtm,
                            Some(&frame_info),
                            "if(window.iTermNotificationHandler)window.iTermNotificationHandler.handleNotificationClose(s,id);",
                            json!({ "s": secret, "id": obj.get("id").and_then(Value::as_str).unwrap_or("") }),
                        );
                    }
                }
                ShowAction::Post(poster, ev, mark) => {
                    // The posting document's number, so a click or close reaches no later one.
                    // Asked after the borrow: no RefCell borrow is held across a WebKit call.
                    if let (Some((wv, tok)), Some(mtm)) = (mark, MainThreadMarker::new()) {
                        let weak = Rc::downgrade(inner);
                        let wk: &objc2_web_kit::WKWebView = &wv;
                        call_js_in_world_n(wk, mtm, true, Some(&frame_info), DOC_MARK, json!({}), Some(Box::new(move |n| {
                            if let Some(i) = weak.upgrade()
                                && let Some(h) = i.borrow_mut().perms.held_notes.get_mut(tok)
                            {
                                h.doc = n;
                            }
                        })));
                    }
                    poster.post(ev);
                }
            }
        }
        "close" => {
            let Some(js_id) = obj.get("id").and_then(Value::as_str) else {
                return;
            };
            let to_post = {
                let mut i = inner.borrow_mut();
                if !i.perms.enabled || !secret_matches(&i.perms.note_secret, provided_secret) {
                    None
                } else {
                    let commit_seq = i.perms.commit_seq;
                    let frame_key = NoteFrameKey::from_frame_info(&frame_info, origin);
                    let found_tok = close_note_match(
                        &mut i.perms.held_notes,
                        js_id,
                        commit_seq,
                        &frame_key,
                    );
                    found_tok.map(|token| {
                        (
                            i.poster.clone(),
                            Event::NotificationClosed { view: i.id, token },
                        )
                    })
                }
            };
            if let Some((poster, ev)) = to_post {
                poster.post(ev);
            }
        }
        _ => {}
    }
}

fn handle_geolocation_message(
    inner: &Rc<RefCell<Inner>>,
    obj: &serde_json::Map<String, Value>,
    provided_secret: &str,
    frame_info: Retained<WKFrameInfo>,
    origin: String,
) {
    let Some(msg_type) = obj.get("type").and_then(Value::as_str) else {
        return;
    };
    match msg_type {
        "scriptLoaded" => on_script_loaded(inner, Bridge::Geolocation, obj, provided_secret, &frame_info),
        "clearWatch" | "cancelOperation" => {
            let (kind, key) = if msg_type == "clearWatch" {
                (GeoAskKind::WatchPosition, "watchId")
            } else {
                (GeoAskKind::GetCurrentPosition, "operationId")
            };
            let Some(id) = GeoId::from_message(obj, key) else {
                return;
            };
            if !secret_matches(&inner.borrow().perms.geo_secret, provided_secret) {
                return;
            }
            forget_geo(inner, kind, &id);
        }
        "getCurrentPosition" | "watchPosition" => {
            let kind = if msg_type == "getCurrentPosition" {
                GeoAskKind::GetCurrentPosition
            } else {
                GeoAskKind::WatchPosition
            };
            let id_key = if matches!(kind, GeoAskKind::GetCurrentPosition) {
                "operationId"
            } else {
                "watchId"
            };
            let Some(req_id) = GeoId::from_message(obj, id_key) else {
                return;
            };
            let options = GeoOptions::from_value(obj.get("options"));
            enum GeoAskAction {
                Ignore,
                DenyNow(Retained<super::delegate::TermurionWebView>, String),
                Post(Poster, Event),
            }
            let frame_clone = frame_info.clone();
            let action = {
                let mut i = inner.borrow_mut();
                let pending = i.perms.held_perms.len() + i.held_auths.len();
                if !secret_matches(&i.perms.geo_secret, provided_secret) {
                    GeoAskAction::Ignore
                } else if !i.perms.enabled
                    || !i.perms.perm_limit.allow(Instant::now(), pending)
                {
                    match i.web_view.clone() {
                        Some(wv) => GeoAskAction::DenyNow(wv, i.perms.geo_secret.clone()),
                        None => GeoAskAction::Ignore,
                    }
                } else {
                    let commit_seq = i.perms.commit_seq;
                    let tok = i.perms.held_perms.insert(
                        PendingPerm::Geolocation {
                            kind,
                            id: req_id.clone(),
                            options,
                            frame: frame_clone,
                            commit_seq,
                            cancelled: false,
                        },
                        |_| {},
                    );
                    let view = i.id;
                    let uri = webhost::cap_url(&origin).0;
                    GeoAskAction::Post(
                        i.poster.clone(),
                        Event::Permission {
                            view,
                            token: tok,
                            kind: COREWEBVIEW2_PERMISSION_KIND_GEOLOCATION,
                            uri,
                        },
                    )
                }
            };
            match action {
                GeoAskAction::Ignore => {}
                GeoAskAction::DenyNow(wv, secret) => {
                    send_geo_denial(&wv, &frame_info, &secret, kind, &req_id);
                }
                GeoAskAction::Post(poster, ev) => poster.post(ev),
            }
        }
        _ => {}
    }
}

pub fn request_media_capture(
    inner: &Rc<RefCell<Inner>>,
    origin: &WKSecurityOrigin,
    capture_type: WKMediaCaptureType,
    decision_handler: &block2::DynBlock<dyn Fn(WKPermissionDecision)>,
) {
    let kinds = media_capture_kinds(capture_type);
    if kinds.is_empty() {
        decision_handler.call((WKPermissionDecision::Deny,));
        return;
    }

    let scheme = unsafe { origin.protocol() }.to_string();
    let host = unsafe { origin.host() }.to_string();
    let port = unsafe { origin.port() };
    let origin_str = world::format_origin(&scheme, &host, port);
    let uri = webhost::cap_url(&origin_str).0;

    enum MediaAction {
        Deny,
        Post(Poster, Vec<Event>),
    }

    let block = decision_handler.copy();
    let action = {
        let mut i = inner.borrow_mut();
        let pending = i.perms.held_perms.len() + i.held_auths.len();
        if !i.perms.enabled
            || pending + kinds.len() > webhost::MAX_PENDING_PERMISSIONS
            || !i.perms.perm_limit.allow(Instant::now(), pending)
        {
            MediaAction::Deny
        } else {
            let join = Rc::new(RefCell::new(MediaJoinInner {
                remaining: kinds.len() as u8,
                granted: true,
                handler: Some(block),
            }));
            let view = i.id;
            let mut events = Vec::with_capacity(kinds.len());
            for &kind in kinds {
                let join_ref = join.clone();
                let tok = i.perms.held_perms.insert(
                    PendingPerm::Media(join_ref),
                    |pending| {
                        if let PendingPerm::Media(j) = pending {
                            j.borrow_mut().resolve(false);
                        }
                    },
                );
                events.push(Event::Permission {
                    view,
                    token: tok,
                    kind,
                    uri: uri.clone(),
                });
            }
            MediaAction::Post(i.poster.clone(), events)
        }
    };

    match action {
        MediaAction::Deny => decision_handler.call((WKPermissionDecision::Deny,)),
        MediaAction::Post(poster, events) => {
            for ev in events {
                poster.post(ev);
            }
        }
    }
}

pub fn answer_permission(inner: &Rc<RefCell<Inner>>, token: u64, answer: PermAnswer) {
    let allow = matches!(
        answer,
        PermAnswer::State { state, .. } if state == browser_perms::STATE_ALLOW
    );

    let (pending, wv_opt, note_secret, geo_secret, now_seq) = {
        let mut i = inner.borrow_mut();
        let mut removed = None;
        i.perms.held_perms.answer(token, |p| removed = Some(p));
        (
            removed,
            i.web_view.clone(),
            i.perms.note_secret.clone(),
            i.perms.geo_secret.clone(),
            i.perms.commit_seq,
        )
    };
    let Some(pending) = pending else {
        return;
    };
    // An answer that comes after the main frame committed another document is for a page that is
    // gone; the stored frame may now be a document that left our scripts alone, so say nothing.
    if let PendingPerm::Notification { commit_seq, .. } | PendingPerm::Geolocation { commit_seq, .. } = &pending
        && *commit_seq != now_seq
    {
        return;
    }

    match pending {
        PendingPerm::Media(join) => {
            join.borrow_mut().resolve(allow);
        }
        PendingPerm::Notification { request_id, frame, .. } => {
            if let (Some(wv), Some(mtm)) = (wv_opt, MainThreadMarker::new()) {
                let wk: &objc2_web_kit::WKWebView = &wv;
                let perm = if allow { "granted" } else { "denied" };
                call_page_js(
                    wk,
                    mtm,
                    Some(&frame),
                    "if(window.iTermNotificationHandler)window.iTermNotificationHandler.handlePermissionResponse(s,id,p);",
                    json!({ "s": note_secret, "id": request_id, "p": perm }),
                );
            }
        }
        PendingPerm::Geolocation {
            kind,
            id,
            options,
            frame,
            cancelled,
            ..
        } => {
            if let Some(ref wv) = wv_opt
                && let Some(mtm) = MainThreadMarker::new()
            {
                let wk: &objc2_web_kit::WKWebView = wv;
                let perm = if allow { "granted" } else { "denied" };
                call_page_js(
                    wk,
                    mtm,
                    Some(&frame),
                    "if(window.iTermGeolocationHandler)window.iTermGeolocationHandler.setPermission(s,p);",
                    json!({ "s": geo_secret, "p": perm }),
                );
            }
            if cancelled {
                return;
            }
            if !allow {
                if let Some(ref wv) = wv_opt {
                    send_geo_denial(wv, &frame, &geo_secret, kind, &id);
                }
                return;
            }
            start_authorized_geolocation(inner, kind, id, options, frame);
        }
    }
}

pub fn notification_report(inner: &Rc<RefCell<Inner>>, token: u64, r: NoteReport) {
    if r == NoteReport::Shown {
        return;
    }
    if r == NoteReport::Clicked {
        return notification_clicked(inner, token);
    }
    let (held, wv_opt, secret, may_call) = {
        let mut i = inner.borrow_mut();
        let mut removed = None;
        i.perms.held_notes.answer(token, |h| removed = Some(h));
        // Only a note of the document that is still in the main frame, and for a main-frame note
        // only while its script is known to be installed: the same frame can hold a later document
        // that left our scripts alone, and it would be handed the secret.
        let may_call = removed.as_ref().is_some_and(|h| may_call_note(&i.perms, h));
        (removed, i.web_view.clone(), i.perms.note_secret.clone(), may_call)
    };
    let Some(held) = held else {
        return;
    };
    if r == NoteReport::Closed
        && may_call
        && !held.closed_posted
        && let (Some(wv), Some(mtm)) = (wv_opt, MainThreadMarker::new())
    {
        let wk: &objc2_web_kit::WKWebView = &wv;
        let (weak, seq, is_main) = (Rc::downgrade(inner), held.commit_seq, held.frame_key.is_main);
        call_note_handler(
            wk,
            mtm,
            &held.frame,
            "window.iTermNotificationHandler.handleNotificationClose(s,id);",
            json!({ "s": secret, "id": held.js_id, "o": held.frame_key.origin, "d": held.doc }),
            Box::new(move || note_still_callable(&weak, seq, is_main)),
        );
    }
}

/// Whether the app may still call the frame that posted `held`: its document is still in the main
/// frame, and for a main-frame note only while its script is known to be installed.
fn may_call_note(perms: &PermsState, held: &HeldNote) -> bool {
    held.commit_seq == perms.commit_seq && (!held.frame_key.is_main || perms.bridges.may_call(Bridge::Notification))
}

/// The person clicked the banner: the posting frame's page runs its click listeners and `onclick`.
/// The app releases the record right after.
fn notification_clicked(inner: &Rc<RefCell<Inner>>, token: u64) {
    let call = {
        let i = inner.borrow();
        i.perms
            .held_notes
            .get(token)
            .filter(|h| !h.closed_posted && may_call_note(&i.perms, h))
            .and_then(|h| Some((i.web_view.clone()?, i.perms.note_secret.clone(), h.frame.clone(), h.js_id.clone(), h.frame_key.origin.clone(), h.doc)))
    };
    let (Some((wv, secret, frame, js_id, origin, doc)), Some(mtm)) = (call, MainThreadMarker::new()) else {
        return;
    };
    let wk: &objc2_web_kit::WKWebView = &wv;
    let weak = Rc::downgrade(inner);
    call_note_handler(
        wk,
        mtm,
        &frame,
        "window.iTermNotificationHandler.handleNotificationClick(s,id);",
        json!({ "s": secret, "id": js_id, "o": origin, "d": doc }),
        Box::new(move || weak.upgrade().is_some_and(|i| {
            let i = i.borrow();
            i.perms.held_notes.get(token).is_some_and(|h| !h.closed_posted && may_call_note(&i.perms, h))
        })),
    );
}

pub fn set_muted(inner: &Rc<RefCell<Inner>>, on: bool) {
    let (
        wv_opt,
        call_secret,
        late_subframe,
        setup_web_message,
        setup_scripts,
        world_opened,
        world_scripts,
        perms_cfg,
        subframes,
    ) = {
        let mut i = inner.borrow_mut();
        i.perms.muted = on;
        i.perms.ever_muted |= on;
        let subframes: Vec<Retained<WKFrameInfo>> = i
            .page_frames
            .all_infos()
            .into_iter()
            .chain(i.frames.all_infos())
            .collect();
        // Subframes are muted unasked too, so one with no script gets a late copy first. Its report
        // secret is thrown away: a subframe's report never counts.
        let late_subframe = on.then(|| mute_script(&browser_js::new_secret(), &i.perms.audio_call_secret));
        (
            i.web_view.clone(),
            i.perms.audio_call_secret.clone(),
            late_subframe,
            i.setup.web_message,
            i.setup.scripts.clone(),
            i.world_opened,
            i.world_scripts.clone(),
            i.perms.script_config(),
            subframes,
        )
    };
    let (Some(wv), Some(mtm)) = (wv_opt, MainThreadMarker::new()) else {
        return;
    };
    world::rebuild_user_scripts(
        &wv,
        mtm,
        setup_web_message,
        &setup_scripts,
        world_opened,
        &world_scripts,
        &perms_cfg,
    );
    let wk: &objc2_web_kit::WKWebView = &wv;
    apply_main_audio(inner, &wv, mtm);
    let body = mute_call(on);
    let sub_body = late_subframe.map(|script| guarded(&script, body));
    for frame in subframes {
        call_page_js(wk, mtm, Some(&frame), sub_body.as_deref().unwrap_or(body), json!({ "s": call_secret }));
    }
}

fn mute_call(muted: bool) -> &'static str {
    if muted {
        "if(window.iTerm2AudioMuting)window.iTerm2AudioMuting.mute(s);"
    } else {
        "if(window.iTerm2AudioMuting)window.iTerm2AudioMuting.unmute(s);"
    }
}

/// A call that first runs a late copy of the mute script where the frame has no muting object.
fn guarded(script: &str, call: &str) -> String {
    format!("if(!window.iTerm2AudioMuting){{\n{script}\n}}\n{call}")
}

/// Gives the main frame the tab's current mute state: after a mute or unmute, and when a load ends
/// (a page back from the back-forward cache holds the state it was left with). A tab that was never
/// muted has nothing to undo.
pub fn apply_main_audio(inner: &Rc<RefCell<Inner>>, wv: &objc2_web_kit::WKWebView, mtm: MainThreadMarker) {
    let (body, late, call_secret) = {
        let mut i = inner.borrow_mut();
        if !i.perms.ever_muted {
            return;
        }
        let body = mute_call(i.perms.muted);
        let late = match i.perms.bridges.main_frame_audio() {
            MainAudio::Leave => return,
            MainAudio::Call => None,
            MainAudio::InstallThenCall => {
                // One secret waits at a time, so a second call cannot strand the first copy's report.
                let secret = i.perms.late_audio_secret.get_or_insert_with(browser_js::new_secret).clone();
                Some(mute_script(&secret, &i.perms.audio_call_secret))
            }
        };
        (body, late, i.perms.audio_call_secret.clone())
    };
    // Only the call secret goes with it: WebKit names no frame across messages, so a lookalike
    // frame may get the call, and that secret lets it report nothing.
    let late = late.map(|script| guarded(&script, body));
    call_page_js(wv, mtm, None, late.as_deref().unwrap_or(body), json!({ "s": call_secret }));
}

pub fn is_muted(inner: &Rc<RefCell<Inner>>) -> bool {
    inner.borrow().perms.muted
}

pub fn set_permission_state(
    inner: &Rc<RefCell<Inner>>,
    seq: u64,
    kind: i32,
    origin: &str,
    state: i32,
) {
    let norm = browser_perms::normalize_origin(origin);
    let (poster, view, wv_opt, note_secret, geo_secret, enabled, may_push) = {
        let mut i = inner.borrow_mut();
        if let Some(ref o) = norm {
            if state == browser_perms::STATE_DEFAULT {
                i.perms.mirrored_states.remove(&(kind, o.clone()));
            } else {
                i.perms.mirrored_states.insert((kind, o.clone()), state);
            }
        }
        (
            i.poster.clone(),
            i.id,
            i.web_view.clone(),
            i.perms.note_secret.clone(),
            i.perms.geo_secret.clone(),
            i.perms.enabled,
            // Unasked: only into a main frame whose script reported that it installed.
            match kind {
                COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS => i.perms.bridges.may_call(Bridge::Notification),
                COREWEBVIEW2_PERMISSION_KIND_GEOLOCATION => i.perms.bridges.may_call(Bridge::Geolocation),
                _ => false,
            },
        )
    };

    if enabled
        && may_push
        && let (Some(wv), Some(o), Some(mtm)) = (wv_opt, norm, MainThreadMarker::new())
    {
        let current = unsafe { wv.URL() }
            .and_then(|u| u.absoluteString())
            .map(|s| s.to_string())
            .and_then(|u| browser_perms::normalize_origin(&u));
        if current.as_deref() == Some(o.as_str()) {
            let wk: &objc2_web_kit::WKWebView = &wv;
            push_mirrored_state(wk, mtm, kind, state, &note_secret, &geo_secret);
        }
    }

    poster.post(Event::PermissionWritten {
        view,
        seq,
        ok: true,
    });
}

pub fn read_permission_states(inner: &Rc<RefCell<Inner>>) {
    let (poster, view) = {
        let i = inner.borrow();
        (i.poster.clone(), i.id)
    };
    poster.post(Event::PermissionStates {
        view,
        states: Vec::new(),
        complete: true,
        workers_cleared: true,
    });
}

fn push_mirrored_state(
    wv: &objc2_web_kit::WKWebView,
    mtm: MainThreadMarker,
    kind: i32,
    state: i32,
    note_secret: &str,
    geo_secret: &str,
) {
    match kind {
        COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS => {
            let perm = match state {
                browser_perms::STATE_ALLOW => "granted",
                browser_perms::STATE_DENY => "denied",
                _ => "default",
            };
            call_page_js(
                wv,
                mtm,
                None,
                "if(window.iTermNotificationHandler)window.iTermNotificationHandler.setPermission(s,p);",
                json!({ "s": note_secret, "p": perm }),
            );
        }
        COREWEBVIEW2_PERMISSION_KIND_GEOLOCATION => {
            let perm = match state {
                browser_perms::STATE_ALLOW => "granted",
                browser_perms::STATE_DENY => "denied",
                _ => "prompt",
            };
            call_page_js(
                wv,
                mtm,
                None,
                "if(window.iTermGeolocationHandler)window.iTermGeolocationHandler.setPermission(s,p);",
                json!({ "s": geo_secret, "p": perm }),
            );
        }
        _ => {}
    }
}

pub fn on_commit(inner: &Rc<RefCell<Inner>>, _current_url: Option<&str>) {
    let mgr_to_stop = {
        let mut i = inner.borrow_mut();
        i.perms.commit_seq = i.perms.commit_seq.wrapping_add(1);
        // The new document's scripts report after this, and the mirrored permission and the mute
        // are passed on then (on_script_loaded). Until a script reports that it installed, nothing
        // is called unasked: a page that left our scripts alone, or one shown again from the
        // back-forward cache, could define the handler object itself and be handed the secret.
        i.perms.bridges.on_main_frame_commit();
        i.perms.late_audio_secret = None;
        i.perms.geo.pending_auth.clear();
        i.perms.geo.pending_ops.clear();
        i.perms.geo.active_watches.clear();
        i.perms.geo.manager.clone()
    };
    if let Some(mgr) = mgr_to_stop {
        let _: () = unsafe { msg_send![&mgr, stopUpdatingLocation] };
    }
}

pub fn drain_shutdown(
    inner: &Rc<RefCell<Inner>>,
) -> (Vec<Box<dyn FnOnce()>>, Option<Retained<AnyObject>>) {
    let mut i = inner.borrow_mut();
    let mut refusals = i.perms.held_perms.drain_refusals();
    refusals.extend(i.perms.held_notes.drain_refusals());
    i.perms.geo.pending_auth.clear();
    i.perms.geo.pending_ops.clear();
    i.perms.geo.active_watches.clear();
    i.perms.geo.delegate.take();
    let mgr = i.perms.geo.manager.take();
    (refusals, mgr)
}

pub fn finish_shutdown(refusals: Vec<Box<dyn FnOnce()>>, mgr: Option<Retained<AnyObject>>) {
    for refuse in refusals {
        refuse();
    }
    if let Some(mgr) = mgr {
        let _: () = unsafe { msg_send![&mgr, stopUpdatingLocation] };
        let _: () = unsafe { msg_send![&mgr, setDelegate: std::ptr::null::<AnyObject>()] };
    }
}

// --- CoreLocation bridge ---

fn send_geo_denial(
    wv: &super::delegate::TermurionWebView,
    frame: &WKFrameInfo,
    secret: &str,
    kind: GeoAskKind,
    id: &GeoId,
) {
    send_geo_error(
        wv,
        frame,
        secret,
        kind,
        id,
        1,
        "User denied the request for Geolocation.",
    );
}

fn send_geo_error(
    wv: &super::delegate::TermurionWebView,
    frame: &WKFrameInfo,
    secret: &str,
    kind: GeoAskKind,
    id: &GeoId,
    code: i32,
    message: &str,
) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let wk: &objc2_web_kit::WKWebView = wv;
    let body = match kind {
        GeoAskKind::GetCurrentPosition => {
            "if(window.iTermGeolocationHandler)window.iTermGeolocationHandler.handlePositionError(s,t,id,code,msg);"
        }
        GeoAskKind::WatchPosition => {
            "if(window.iTermGeolocationHandler)window.iTermGeolocationHandler.handleWatchError(s,t,id,code,msg);"
        }
    };
    call_page_js(
        wk,
        mtm,
        Some(frame),
        body,
        json!({ "s": secret, "t": id.token, "id": id.id, "code": code, "msg": message }),
    );
}

fn send_geo_success(
    wv: &super::delegate::TermurionWebView,
    frame: &WKFrameInfo,
    secret: &str,
    kind: GeoAskKind,
    id: &GeoId,
    coords: &GeoCoords,
    on_result: Option<Box<dyn Fn(bool)>>,
) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let wk: &objc2_web_kit::WKWebView = wv;
    let body = match kind {
        GeoAskKind::GetCurrentPosition => {
            "return !!window.iTermGeolocationHandler && window.iTermGeolocationHandler.handlePositionSuccess(s,t,id,coords,ts);"
        }
        GeoAskKind::WatchPosition => {
            "return !!window.iTermGeolocationHandler && window.iTermGeolocationHandler.handleWatchPositionUpdate(s,t,id,coords,ts);"
        }
    };
    call_js_in_world(
        wk,
        mtm,
        false,
        Some(frame),
        body,
        json!({
            "s": secret,
            "t": id.token,
            "id": id.id,
            "coords": coords.to_json(),
            "ts": coords.timestamp_ms,
        }),
        on_result,
    );
}

/// Forgets a watch no script took (its frame moved on to another document).
fn drop_dead_watch(inner: &Rc<RefCell<Inner>>, id: &GeoId) -> Box<dyn Fn(bool)> {
    let (weak, id) = (Rc::downgrade(inner), id.clone());
    Box::new(move |taken| {
        if !taken
            && let Some(inner) = weak.upgrade()
        {
            forget_geo(&inner, GeoAskKind::WatchPosition, &id);
        }
    })
}

fn ensure_location_manager(
    inner: &Rc<RefCell<Inner>>,
    mtm: MainThreadMarker,
) -> Option<Retained<AnyObject>> {
    let existing = {
        let i = inner.borrow();
        i.perms.geo.manager.clone()
    };
    if existing.is_some() {
        return existing;
    }
    let cls = AnyClass::get(c"CLLocationManager")?;
    let mgr: Retained<AnyObject> = unsafe { msg_send![cls, new] };
    let delegate = GeoDelegate::new(mtm, Rc::downgrade(inner));
    let proto: &NSObject = delegate.as_ref();
    let _: () = unsafe { msg_send![&mgr, setDelegate: proto] };
    let stored = {
        let mut i = inner.borrow_mut();
        if i.perms.geo.manager.is_none() {
            i.perms.geo.manager = Some(mgr.clone());
            i.perms.geo.delegate = Some(delegate);
        }
        i.perms.geo.manager.clone()
    };
    stored
}

fn cl_authorization_status(mgr: &AnyObject) -> i32 {
    let responds: bool = unsafe { msg_send![mgr, respondsToSelector: objc2::sel!(authorizationStatus)] };
    if responds {
        unsafe { msg_send![mgr, authorizationStatus] }
    } else if let Some(cls) = AnyClass::get(c"CLLocationManager") {
        unsafe { msg_send![cls, authorizationStatus] }
    } else {
        0
    }
}

fn start_authorized_geolocation(
    inner: &Rc<RefCell<Inner>>,
    kind: GeoAskKind,
    id: GeoId,
    options: GeoOptions,
    frame: Retained<WKFrameInfo>,
) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let Some(mgr) = ensure_location_manager(inner, mtm) else {
        let (wv_opt, secret) = {
            let i = inner.borrow();
            (i.web_view.clone(), i.perms.geo_secret.clone())
        };
        if let Some(wv) = wv_opt {
            send_geo_error(
                &wv,
                &frame,
                &secret,
                kind,
                &id,
                2,
                "Location information is unavailable.",
            );
        }
        return;
    };

    let status = cl_authorization_status(&mgr);
    if status == 1 || status == 2 {
        let (wv_opt, secret) = {
            let i = inner.borrow();
            (i.web_view.clone(), i.perms.geo_secret.clone())
        };
        if let Some(wv) = wv_opt {
            send_geo_denial(&wv, &frame, &secret, kind, &id);
        }
        return;
    }

    if status == 0 {
        let should_request = {
            let mut i = inner.borrow_mut();
            i.perms.geo.pending_auth.push(GeoAuthorizedWait {
                kind,
                id,
                options,
                frame,
            });
            i.perms.geo.pending_auth.len() == 1
        };
        if should_request {
            let responds: bool = unsafe {
                msg_send![&mgr, respondsToSelector: objc2::sel!(requestWhenInUseAuthorization)]
            };
            if responds {
                let _: () = unsafe { msg_send![&mgr, requestWhenInUseAuthorization] };
            } else {
                let _: () = unsafe { msg_send![&mgr, startUpdatingLocation] };
            }
        }
        return;
    }

    run_authorized_geo_request(inner, &mgr, kind, id, options, frame);
}

fn run_authorized_geo_request(
    inner: &Rc<RefCell<Inner>>,
    mgr: &AnyObject,
    kind: GeoAskKind,
    id: GeoId,
    options: GeoOptions,
    frame: Retained<WKFrameInfo>,
) {
    let (cached, wv_opt, secret, accuracy) = {
        let mut i = inner.borrow_mut();
        let cached = i.perms.geo.last_location.as_ref().and_then(|(c, at)| {
            (at.elapsed() <= options.maximum_age && options.maximum_age > Duration::ZERO)
                .then(|| c.clone())
        });
        let wv = i.web_view.clone();
        let sec = i.perms.geo_secret.clone();
        let acc = unsafe {
            if options.enable_high_accuracy {
                kCLLocationAccuracyBest
            } else {
                kCLLocationAccuracyKilometer
            }
        };
        match kind {
            GeoAskKind::GetCurrentPosition => {
                if cached.is_none() {
                    i.perms.geo.pending_ops.insert(
                        id.clone(),
                        GeoPendingOp {
                            id: id.clone(),
                            options,
                            frame: frame.clone(),
                        },
                    );
                }
            }
            GeoAskKind::WatchPosition => {
                i.perms.geo.active_watches.insert(
                    id.clone(),
                    GeoWatch {
                        id: id.clone(),
                        options,
                        frame: frame.clone(),
                    },
                );
            }
        }
        (cached, wv, sec, acc)
    };

    if let (Some(coords), Some(wv)) = (&cached, &wv_opt) {
        let dead = matches!(kind, GeoAskKind::WatchPosition).then(|| drop_dead_watch(inner, &id));
        send_geo_success(wv, &frame, &secret, kind, &id, coords, dead);
        if matches!(kind, GeoAskKind::GetCurrentPosition) {
            return;
        }
    }

    let _: () = unsafe { msg_send![mgr, setDesiredAccuracy: accuracy] };
    let _: () = unsafe { msg_send![mgr, startUpdatingLocation] };
}

fn on_geo_auth_changed(weak: &Weak<RefCell<Inner>>) {
    let Some(inner) = weak.upgrade() else {
        return;
    };
    let (mgr_opt, waiting, wv_opt, secret) = {
        let mut i = inner.borrow_mut();
        let mgr = i.perms.geo.manager.clone();
        let waiting = std::mem::take(&mut i.perms.geo.pending_auth);
        (mgr, waiting, i.web_view.clone(), i.perms.geo_secret.clone())
    };
    let Some(mgr) = mgr_opt else {
        return;
    };
    let status = cl_authorization_status(&mgr);
    if status == 0 {
        let mut i = inner.borrow_mut();
        i.perms.geo.pending_auth.extend(waiting);
        return;
    }
    if status >= 3 {
        for req in waiting {
            run_authorized_geo_request(
                &inner,
                &mgr,
                req.kind,
                req.id,
                req.options,
                req.frame,
            );
        }
    } else if let Some(wv) = wv_opt {
        for req in waiting {
            send_geo_denial(&wv, &req.frame, &secret, req.kind, &req.id);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn coords_from_cl_values(
    latitude: f64,
    longitude: f64,
    altitude: f64,
    horizontal: f64,
    vertical: f64,
    course: f64,
    speed: f64,
    ts_ms: i64,
) -> Option<GeoCoords> {
    if !horizontal.is_finite() || horizontal < 0.0 {
        return None;
    }
    Some(GeoCoords {
        latitude,
        longitude,
        altitude: (vertical >= 0.0).then_some(altitude),
        accuracy: horizontal,
        altitude_accuracy: (vertical >= 0.0).then_some(vertical),
        heading: (course >= 0.0).then_some(course),
        speed: (speed >= 0.0).then_some(speed),
        timestamp_ms: ts_ms,
    })
}

fn extract_cl_location(loc: &AnyObject) -> Option<GeoCoords> {
    let coord: CLLocationCoordinate2D = unsafe { msg_send![loc, coordinate] };
    let altitude: f64 = unsafe { msg_send![loc, altitude] };
    let horizontal: f64 = unsafe { msg_send![loc, horizontalAccuracy] };
    let vertical: f64 = unsafe { msg_send![loc, verticalAccuracy] };
    let course: f64 = unsafe { msg_send![loc, course] };
    let speed: f64 = unsafe { msg_send![loc, speed] };
    let ts_obj: Option<Retained<NSDate>> = unsafe { msg_send![loc, timestamp] };
    let ts_ms = ts_obj
        .map(|d| (d.timeIntervalSince1970() * 1000.0) as i64)
        .unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0)
        });
    coords_from_cl_values(
        coord.latitude,
        coord.longitude,
        altitude,
        horizontal,
        vertical,
        course,
        speed,
        ts_ms,
    )
}

fn on_geo_locations(weak: &Weak<RefCell<Inner>>, locations: &NSArray<AnyObject>) {
    let Some(inner) = weak.upgrade() else {
        return;
    };
    let count = locations.count();
    if count == 0 {
        return;
    }
    let Some(coords) = (0..count)
        .rev()
        .find_map(|idx| extract_cl_location(&locations.objectAtIndex(idx)))
    else {
        return;
    };

    let (wv_opt, secret, ops, watches, stop_mgr) = {
        let mut i = inner.borrow_mut();
        i.perms.geo.last_location = Some((coords.clone(), Instant::now()));
        let ops: Vec<GeoPendingOp> = i.perms.geo.pending_ops.drain().map(|(_, v)| v).collect();
        let watches: Vec<(GeoId, Retained<WKFrameInfo>)> = i
            .perms
            .geo
            .active_watches
            .values()
            .map(|w| (w.id.clone(), w.frame.clone()))
            .collect();
        let stop_mgr = if watches.is_empty() {
            i.perms.geo.manager.clone()
        } else {
            None
        };
        (
            i.web_view.clone(),
            i.perms.geo_secret.clone(),
            ops,
            watches,
            stop_mgr,
        )
    };

    if let Some(wv) = wv_opt {
        for op in ops {
            let _ = op.options;
            send_geo_success(
                &wv,
                &op.frame,
                &secret,
                GeoAskKind::GetCurrentPosition,
                &op.id,
                &coords,
                None,
            );
        }
        for (watch_id, frame) in watches {
            send_geo_success(
                &wv,
                &frame,
                &secret,
                GeoAskKind::WatchPosition,
                &watch_id,
                &coords,
                Some(drop_dead_watch(&inner, &watch_id)),
            );
        }
    }
    if let Some(mgr) = stop_mgr {
        let _: () = unsafe { msg_send![&mgr, stopUpdatingLocation] };
    }
}

fn on_geo_error(weak: &Weak<RefCell<Inner>>, error: &NSError) {
    let Some(inner) = weak.upgrade() else {
        return;
    };
    // kCLErrorDenied = 1 in CoreLocation's CLError enum.
    let code = if error.code() == 1 { 1 } else { 2 };
    let msg = if code == 1 {
        "User denied the request for Geolocation.".to_string()
    } else {
        format!(
            "Location information is unavailable: {}",
            error.localizedDescription()
        )
    };
    let (wv_opt, secret, ops, watches, mgr_opt) = {
        let mut i = inner.borrow_mut();
        let ops: Vec<GeoPendingOp> = i.perms.geo.pending_ops.drain().map(|(_, v)| v).collect();
        let watches: Vec<GeoWatch> = i.perms.geo.active_watches.drain().map(|(_, v)| v).collect();
        (
            i.web_view.clone(),
            i.perms.geo_secret.clone(),
            ops,
            watches,
            i.perms.geo.manager.clone(),
        )
    };
    if let Some(wv) = wv_opt {
        for op in ops {
            send_geo_error(
                &wv,
                &op.frame,
                &secret,
                GeoAskKind::GetCurrentPosition,
                &op.id,
                code,
                &msg,
            );
        }
        for watch in watches {
            let _ = watch.options;
            send_geo_error(
                &wv,
                &watch.frame,
                &secret,
                GeoAskKind::WatchPosition,
                &watch.id,
                code,
                &msg,
            );
        }
    }
    if let Some(mgr) = mgr_opt {
        let _: () = unsafe { msg_send![&mgr, stopUpdatingLocation] };
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "TermurionGeoDelegate"]
    #[ivars = DelegateIvars]
    pub struct GeoDelegate;

    unsafe impl NSObjectProtocol for GeoDelegate {}

    impl GeoDelegate {
        #[unsafe(method(locationManagerDidChangeAuthorization:))]
        unsafe fn location_manager_did_change_authorization(&self, _manager: &AnyObject) {
            on_geo_auth_changed(&self.ivars().inner);
        }

        #[unsafe(method(locationManager:didChangeAuthorizationStatus:))]
        unsafe fn location_manager_did_change_status(&self, _manager: &AnyObject, _status: i32) {
            on_geo_auth_changed(&self.ivars().inner);
        }

        #[unsafe(method(locationManager:didUpdateLocations:))]
        unsafe fn location_manager_did_update_locations(
            &self,
            _manager: &AnyObject,
            locations: &NSArray<AnyObject>,
        ) {
            on_geo_locations(&self.ivars().inner, locations);
        }

        #[unsafe(method(locationManager:didFailWithError:))]
        unsafe fn location_manager_did_fail(&self, _manager: &AnyObject, error: &NSError) {
            on_geo_error(&self.ivars().inner, error);
        }
    }
);

impl GeoDelegate {
    pub fn new(mtm: MainThreadMarker, inner: Weak<RefCell<Inner>>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(DelegateIvars { inner });
        unsafe { msg_send![super(this), init] }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn pre_macos12_replaces_prompt_with_deny() {
        let js = pre_macos12_media_deny_script(11).expect("macOS 11 gets deny script");
        assert!(js.contains("NotAllowedError") && js.contains("getUserMedia"));
        assert!(pre_macos12_media_deny_script(12).is_none());
        assert!(pre_macos12_media_deny_script(15).is_none());
    }

    #[test]
    fn media_join_answers_exactly_once() {
        let calls: Rc<RefCell<Vec<WKPermissionDecision>>> = Rc::new(RefCell::new(Vec::new()));
        let make = |remaining: u8| {
            let out = calls.clone();
            let block = RcBlock::new(move |d: WKPermissionDecision| {
                out.borrow_mut().push(d);
            });
            Rc::new(RefCell::new(MediaJoinInner {
                remaining,
                granted: true,
                handler: Some(block),
            }))
        };

        let j1 = make(2);
        j1.borrow_mut().resolve(true);
        assert!(calls.borrow().is_empty(), "waits for second half");
        j1.borrow_mut().resolve(true);
        assert_eq!(*calls.borrow(), vec![WKPermissionDecision::Grant]);
        j1.borrow_mut().resolve(false);
        assert_eq!(calls.borrow().len(), 1, "extra resolve is a no-op");

        calls.borrow_mut().clear();
        let j2 = make(2);
        j2.borrow_mut().resolve(false);
        assert_eq!(*calls.borrow(), vec![WKPermissionDecision::Deny]);
        j2.borrow_mut().resolve(true);
        assert_eq!(calls.borrow().len(), 1, "still answered once");

        calls.borrow_mut().clear();
        {
            let _dropped = make(1);
        }
        assert_eq!(*calls.borrow(), vec![WKPermissionDecision::Deny]);

        assert!(secret_matches("abc123", "abc123"));
        assert!(!secret_matches("abc123", "abc124"));
        assert!(!secret_matches("", ""));
    }

    /// The document mark is asked once the show arm's borrow has ended: its completion borrows
    /// again, and WebKit may call it at once.
    #[test]
    fn the_doc_mark_is_asked_outside_the_borrow() {
        let src = include_str!("perms.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap_or(src);
        let show = &prod[prod.find("enum ShowAction").unwrap()..];
        let borrow = show.find("let mut i = inner.borrow_mut();").unwrap();
        let block_end = borrow + show[borrow..].find("match action {").unwrap();
        let mark = show.find("DOC_MARK").unwrap();
        assert!(mark > block_end, "DOC_MARK is asked inside the borrow_mut block");
    }

    #[test]
    fn notification_bridge_never_calls_user_notification_center() {
        let src = include_str!("perms.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap_or(src);
        let calls_center = prod.contains("UNUserNotificationCenter")
            || prod.contains("UNMutableNotificationContent")
            || prod.contains("UNNotificationRequest");
        assert!(!calls_center, "web notifications must go through Termurion, not Notification Center");
    }

    #[test]
    fn held_find_mut_updates_without_removing() {
        let mut h = Held::new();
        let dropped = Rc::new(Cell::new(0usize));
        let d1 = dropped.clone();
        let t1 = h.insert(10i32, move |_| d1.set(d1.get() + 1));
        assert_eq!(
            h.find_mut(|v| if *v == 10 { *v = 20; true } else { false }),
            Some(t1)
        );
        assert_eq!(dropped.get(), 0);
        let mut got = 0;
        assert!(h.answer(t1, |v| got = v));
        assert_eq!(got, 20);
    }

    #[test]
    fn note_close_requires_matching_frame_and_commit_seq() {
        let main_a = NoteFrameKey {
            is_main: true,
            origin: "https://a.example".to_string(),
        };
        let sub_b = NoteFrameKey {
            is_main: false,
            origin: "https://b.example".to_string(),
        };
        let mut notes: Held<HeldNote<u32>> = Held::new();
        let tok_a = notes.insert(
            HeldNote {
                js_id: "iterm_notification_1".to_string(),
                frame: 100,
                frame_key: main_a.clone(),
                commit_seq: 1,
                closed_posted: false,
                doc: 0,
            },
            |_| {},
        );
        let tok_b = notes.insert(
            HeldNote {
                js_id: "iterm_notification_1".to_string(),
                frame: 200,
                frame_key: sub_b.clone(),
                commit_seq: 1,
                closed_posted: false,
                doc: 0,
            },
            |_| {},
        );

        // Close from a later navigation commit_seq must not match either frame's earlier note.
        assert_eq!(
            close_note_match(&mut notes, "iterm_notification_1", 2, &main_a),
            None
        );
        // Close from sub_b matches only tok_b, leaving tok_a untouched.
        assert_eq!(
            close_note_match(&mut notes, "iterm_notification_1", 1, &sub_b),
            Some(tok_b)
        );
        assert_eq!(
            close_note_match(&mut notes, "iterm_notification_1", 1, &sub_b),
            None
        );
        // Close from main_a matches tok_a once.
        assert_eq!(
            close_note_match(&mut notes, "iterm_notification_1", 1, &main_a),
            Some(tok_a)
        );
    }

    #[test]
    fn audio_context_runs_in_page_world_only() {
        assert!(message_world_allowed(AUDIO_HANDLER_NAME, None));
        assert!(!message_world_allowed(
            AUDIO_HANDLER_NAME,
            Some(crate::browser_world::WORLD_NAME)
        ));
    }

    #[test]
    fn extract_cl_coords_preserves_negative_altitude_and_ignores_invalid_accuracy() {
        let valid = coords_from_cl_values(36.0, -121.0, -42.5, 10.0, 5.0, 90.0, 1.5, 1000)
            .expect("valid horizontal accuracy");
        assert_eq!(valid.altitude, Some(-42.5));
        assert_eq!(valid.altitude_accuracy, Some(5.0));

        let no_vert = coords_from_cl_values(36.0, -121.0, -42.5, 10.0, -1.0, 90.0, 1.5, 1000)
            .expect("valid horizontal accuracy without vertical accuracy");
        assert_eq!(no_vert.altitude, None);
        assert_eq!(no_vert.altitude_accuracy, None);

        assert!(coords_from_cl_values(36.0, -121.0, 10.0, -1.0, 5.0, 90.0, 1.5, 1000).is_none());
    }
}
