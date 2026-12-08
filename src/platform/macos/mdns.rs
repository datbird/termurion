//! Bonjour service discovery on macOS using `dns_sd.h` in `libSystem.B.dylib`.
//! One `"bonjour"` worker thread drives `DNSServiceBrowse`, `DNSServiceResolve`, and
//! `DNSServiceGetAddrInfo` via `poll()` plus a non-blocking wake pipe so `Drop` wakes and
//! deallocates every `DNSServiceRef` immediately without polling or leaking.

use crate::bonjour::{Event, Found, Lost, Outbox, SERVICES};
use crate::platform::pty::Notify;
use crate::platform::unix::mdns::{
    MAX_KNOWN, MAX_TXT, RESOLVE_TIMEOUT, RETRY, UI_QUEUE, parse_txt_entry, split_service,
};
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

const MAX_RESOLVING: usize = 32;

type DNSServiceRef = *mut c_void;
type DNSServiceFlags = u32;
type DNSServiceErrorType = i32;
type DNSServiceProtocol = u32;

const K_DNS_SERVICE_ERR_NO_ERROR: DNSServiceErrorType = 0;
const K_DNS_SERVICE_FLAGS_MORE_COMING: DNSServiceFlags = 0x1;
const K_DNS_SERVICE_FLAGS_ADD: DNSServiceFlags = 0x2;
const K_DNS_SERVICE_PROTOCOL_IPV4: DNSServiceProtocol = 0x1;
const K_DNS_SERVICE_PROTOCOL_IPV6: DNSServiceProtocol = 0x2;

type DNSServiceBrowseReply = unsafe extern "C" fn(
    sd_ref: DNSServiceRef,
    flags: DNSServiceFlags,
    interface_index: u32,
    error_code: DNSServiceErrorType,
    service_name: *const c_char,
    regtype: *const c_char,
    reply_domain: *const c_char,
    context: *mut c_void,
);

type DNSServiceResolveReply = unsafe extern "C" fn(
    sd_ref: DNSServiceRef,
    flags: DNSServiceFlags,
    interface_index: u32,
    error_code: DNSServiceErrorType,
    fullname: *const c_char,
    hosttarget: *const c_char,
    port: u16,
    txt_len: u16,
    txt_record: *const u8,
    context: *mut c_void,
);

type DNSServiceGetAddrInfoReply = unsafe extern "C" fn(
    sd_ref: DNSServiceRef,
    flags: DNSServiceFlags,
    interface_index: u32,
    error_code: DNSServiceErrorType,
    hostname: *const c_char,
    address: *const libc::sockaddr,
    ttl: u32,
    context: *mut c_void,
);

#[link(name = "System")]
unsafe extern "C" {
    fn DNSServiceBrowse(
        sd_ref: *mut DNSServiceRef,
        flags: DNSServiceFlags,
        interface_index: u32,
        regtype: *const c_char,
        domain: *const c_char,
        call_back: DNSServiceBrowseReply,
        context: *mut c_void,
    ) -> DNSServiceErrorType;

    fn DNSServiceResolve(
        sd_ref: *mut DNSServiceRef,
        flags: DNSServiceFlags,
        interface_index: u32,
        name: *const c_char,
        regtype: *const c_char,
        domain: *const c_char,
        call_back: DNSServiceResolveReply,
        context: *mut c_void,
    ) -> DNSServiceErrorType;

    fn DNSServiceGetAddrInfo(
        sd_ref: *mut DNSServiceRef,
        flags: DNSServiceFlags,
        interface_index: u32,
        protocol: DNSServiceProtocol,
        hostname: *const c_char,
        call_back: DNSServiceGetAddrInfoReply,
        context: *mut c_void,
    ) -> DNSServiceErrorType;

    fn DNSServiceRefSockFD(sd_ref: DNSServiceRef) -> c_int;
    fn DNSServiceProcessResult(sd_ref: DNSServiceRef) -> DNSServiceErrorType;
    fn DNSServiceRefDeallocate(sd_ref: DNSServiceRef);
}

static NEXT_OP_ID: AtomicU64 = AtomicU64::new(1);

enum CbEvent {
    Browsed {
        browse_id: u64,
        interface_index: u32,
        added: bool,
        name: String,
        regtype: String,
        domain: String,
    },
    BrowseError {
        browse_id: u64,
    },
    Resolved {
        op_id: u64,
        interface_index: u32,
        hosttarget: String,
        port: u16,
        txt: Vec<(String, String)>,
    },
    ResolveFailed {
        op_id: u64,
    },
    AddrInfo {
        op_id: u64,
        more_coming: bool,
        ip: Option<IpAddr>,
    },
    AddrInfoFailed {
        op_id: u64,
    },
}

struct OpContext {
    id: u64,
    queue: Arc<Mutex<Vec<CbEvent>>>,
}

impl OpContext {
    fn push(&self, ev: CbEvent) {
        if let Ok(mut q) = self.queue.lock() {
            q.push(ev);
        }
    }
}

struct ServiceRef {
    id: u64,
    sd_ref: DNSServiceRef,
    fd: RawFd,
    ctx: *mut OpContext,
}

// SAFETY: Only the single `"bonjour"` worker thread processes or deallocates a `ServiceRef`
// after `Browser::start` hands the initial browse refs to it. `ctx` is owned exclusively by
// this `ServiceRef` until `Drop` deallocates `sd_ref` and then frees `ctx`.
unsafe impl Send for ServiceRef {}

impl Drop for ServiceRef {
    fn drop(&mut self) {
        if !self.sd_ref.is_null() {
            // SAFETY: `sd_ref` came from a successful `DNSService*` call and is not inside
            // `DNSServiceProcessResult`. Deallocating before freeing `ctx` ensures no callback
            // runs after `ctx` is freed.
            unsafe { DNSServiceRefDeallocate(self.sd_ref) };
            self.sd_ref = std::ptr::null_mut();
        }
        if !self.ctx.is_null() {
            // SAFETY: `ctx` came from `Box::into_raw` and `sd_ref` was already deallocated above.
            unsafe { drop(Box::from_raw(self.ctx)) };
            self.ctx = std::ptr::null_mut();
        }
    }
}

/// Parses DNS-SD wire-format TXT bytes (`u8` length-prefixed `key=value` records), capped at
/// `MAX_TXT`.
pub(crate) fn parse_txt_wire(bytes: &[u8]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < bytes.len() && out.len() < MAX_TXT {
        let len = bytes[pos] as usize;
        pos += 1;
        if pos + len > bytes.len() {
            break;
        }
        if len > 0
            && let Some(pair) = parse_txt_entry(&bytes[pos..pos + len])
        {
            out.push(pair);
        }
        pos += len;
    }
    out
}

unsafe fn read_cstr(p: *const c_char) -> Option<String> {
    if p.is_null() {
        return None;
    }
    // SAFETY: `dns_sd` callbacks provide NUL-terminated C strings when non-null.
    let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
    (!s.is_empty()).then_some(s)
}

unsafe fn parse_sockaddr(addr: *const libc::sockaddr) -> Option<IpAddr> {
    if addr.is_null() {
        return None;
    }
    // SAFETY: `addr` points to a valid `sockaddr` header; `addr_of!` + `read_unaligned` avoids
    // forming aligned references or reading past a short `sa_len`.
    let sa_len = unsafe { std::ptr::addr_of!((*addr).sa_len).read_unaligned() } as usize;
    let family = unsafe { std::ptr::addr_of!((*addr).sa_family).read_unaligned() } as libc::c_int;
    match family {
        libc::AF_INET => {
            if sa_len < std::mem::size_of::<libc::sockaddr_in>() {
                return None;
            }
            // SAFETY: `sa_len >= size_of::<sockaddr_in>()` ensures all bytes are readable.
            let sin = unsafe { std::ptr::read_unaligned(addr.cast::<libc::sockaddr_in>()) };
            let ip = IpAddr::V4(Ipv4Addr::from(sin.sin_addr.s_addr.to_ne_bytes()));
            (!ip.is_unspecified() && !ip.is_multicast()).then_some(ip)
        }
        libc::AF_INET6 => {
            if sa_len < std::mem::size_of::<libc::sockaddr_in6>() {
                return None;
            }
            // SAFETY: `sa_len >= size_of::<sockaddr_in6>()` ensures all bytes are readable.
            let sin6 = unsafe { std::ptr::read_unaligned(addr.cast::<libc::sockaddr_in6>()) };
            let ip = IpAddr::V6(Ipv6Addr::from(sin6.sin6_addr.s6_addr));
            (!ip.is_unspecified() && !ip.is_multicast()).then_some(ip)
        }
        _ => None,
    }
}

unsafe extern "C" fn on_browse(
    _sd_ref: DNSServiceRef,
    flags: DNSServiceFlags,
    interface_index: u32,
    error_code: DNSServiceErrorType,
    service_name: *const c_char,
    regtype: *const c_char,
    reply_domain: *const c_char,
    context: *mut c_void,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if context.is_null() {
            return;
        }
        // SAFETY: `context` is the `OpContext` boxed inside the owning `ServiceRef`.
        let ctx = unsafe { &*(context as *const OpContext) };
        if error_code != K_DNS_SERVICE_ERR_NO_ERROR {
            ctx.push(CbEvent::BrowseError { browse_id: ctx.id });
            return;
        }
        let Some(name) = (unsafe { read_cstr(service_name) }) else { return };
        let Some(regtype) = (unsafe { read_cstr(regtype) }) else { return };
        let Some(domain) = (unsafe { read_cstr(reply_domain) }) else { return };
        ctx.push(CbEvent::Browsed {
            browse_id: ctx.id,
            interface_index,
            added: (flags & K_DNS_SERVICE_FLAGS_ADD) != 0,
            name,
            regtype,
            domain,
        });
    }));
}

unsafe extern "C" fn on_resolve(
    _sd_ref: DNSServiceRef,
    _flags: DNSServiceFlags,
    interface_index: u32,
    error_code: DNSServiceErrorType,
    _fullname: *const c_char,
    hosttarget: *const c_char,
    port: u16,
    txt_len: u16,
    txt_record: *const u8,
    context: *mut c_void,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if context.is_null() {
            return;
        }
        // SAFETY: `context` is the `OpContext` boxed inside the owning `ServiceRef`.
        let ctx = unsafe { &*(context as *const OpContext) };
        if error_code != K_DNS_SERVICE_ERR_NO_ERROR {
            ctx.push(CbEvent::ResolveFailed { op_id: ctx.id });
            return;
        }
        let Some(hosttarget) = (unsafe { read_cstr(hosttarget) }) else {
            ctx.push(CbEvent::ResolveFailed { op_id: ctx.id });
            return;
        };
        let txt = if !txt_record.is_null() && txt_len > 0 {
            // SAFETY: `txt_record` is valid for `txt_len` bytes during the callback.
            let slice = unsafe { std::slice::from_raw_parts(txt_record, txt_len as usize) };
            parse_txt_wire(slice)
        } else {
            Vec::new()
        };
        ctx.push(CbEvent::Resolved {
            op_id: ctx.id,
            interface_index,
            hosttarget,
            port: u16::from_be(port),
            txt,
        });
    }));
}

unsafe extern "C" fn on_addrinfo(
    _sd_ref: DNSServiceRef,
    flags: DNSServiceFlags,
    _interface_index: u32,
    error_code: DNSServiceErrorType,
    _hostname: *const c_char,
    address: *const libc::sockaddr,
    _ttl: u32,
    context: *mut c_void,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if context.is_null() {
            return;
        }
        // SAFETY: `context` is the `OpContext` boxed inside the owning `ServiceRef`.
        let ctx = unsafe { &*(context as *const OpContext) };
        if error_code != K_DNS_SERVICE_ERR_NO_ERROR {
            ctx.push(CbEvent::AddrInfoFailed { op_id: ctx.id });
            return;
        }
        let more_coming = (flags & K_DNS_SERVICE_FLAGS_MORE_COMING) != 0;
        let ip = if (flags & K_DNS_SERVICE_FLAGS_ADD) != 0 {
            unsafe { parse_sockaddr(address) }
        } else {
            None
        };
        ctx.push(CbEvent::AddrInfo { op_id: ctx.id, more_coming, ip });
    }));
}

fn wrap_ref(id: u64, sd_ref: DNSServiceRef, ctx: *mut OpContext) -> Result<ServiceRef, String> {
    if sd_ref.is_null() {
        // SAFETY: `ctx` was allocated via `Box::into_raw` and `sd_ref` was not created.
        unsafe { drop(Box::from_raw(ctx)) };
        return Err("DNSServiceRef was null".into());
    }
    // SAFETY: `sd_ref` is non-null and initialized by a successful `DNSService*` call.
    let fd = unsafe { DNSServiceRefSockFD(sd_ref) };
    if fd < 0 {
        // SAFETY: `sd_ref` is valid and has no live wrapper yet; free `sd_ref` before `ctx`.
        unsafe {
            DNSServiceRefDeallocate(sd_ref);
            drop(Box::from_raw(ctx));
        }
        return Err("DNSServiceRefSockFD returned an invalid descriptor".into());
    }
    Ok(ServiceRef { id, sd_ref, fd: fd as RawFd, ctx })
}

fn start_browse(service: &str, queue: Arc<Mutex<Vec<CbEvent>>>) -> Result<ServiceRef, String> {
    let (regtype, domain) = split_service(service);
    let c_regtype = CString::new(regtype).map_err(|e| format!("invalid service type {regtype}: {e}"))?;
    let c_domain = CString::new(format!("{domain}.")).map_err(|e| format!("invalid domain {domain}: {e}"))?;
    let id = NEXT_OP_ID.fetch_add(1, Ordering::Relaxed);
    let ctx = Box::into_raw(Box::new(OpContext { id, queue }));
    let mut sd_ref: DNSServiceRef = std::ptr::null_mut();
    // SAFETY: All CStrings live for the call; `ctx` has stable heap provenance until `ServiceRef::drop` (or error cleanup below).
    let err = unsafe {
        DNSServiceBrowse(
            &mut sd_ref,
            0,
            0,
            c_regtype.as_ptr(),
            c_domain.as_ptr(),
            on_browse,
            ctx.cast::<c_void>(),
        )
    };
    if err != K_DNS_SERVICE_ERR_NO_ERROR {
        // SAFETY: clean up any ref before freeing `ctx`.
        unsafe {
            if !sd_ref.is_null() {
                DNSServiceRefDeallocate(sd_ref);
            }
            drop(Box::from_raw(ctx));
        }
        return Err(format!("DNSServiceBrowse({service}) failed: {err}"));
    }
    wrap_ref(id, sd_ref, ctx)
}

fn start_resolve(
    interface_index: u32,
    name: &str,
    regtype: &str,
    domain: &str,
    queue: Arc<Mutex<Vec<CbEvent>>>,
) -> Option<ServiceRef> {
    let c_name = CString::new(name).ok()?;
    let c_regtype = CString::new(regtype).ok()?;
    let c_domain = CString::new(domain).ok()?;
    let id = NEXT_OP_ID.fetch_add(1, Ordering::Relaxed);
    let ctx = Box::into_raw(Box::new(OpContext { id, queue }));
    let mut sd_ref: DNSServiceRef = std::ptr::null_mut();
    // SAFETY: All CStrings live for the call; `ctx` has stable heap provenance until `ServiceRef::drop` (or error cleanup below).
    let err = unsafe {
        DNSServiceResolve(
            &mut sd_ref,
            0,
            interface_index,
            c_name.as_ptr(),
            c_regtype.as_ptr(),
            c_domain.as_ptr(),
            on_resolve,
            ctx.cast::<c_void>(),
        )
    };
    if err != K_DNS_SERVICE_ERR_NO_ERROR {
        unsafe {
            if !sd_ref.is_null() {
                DNSServiceRefDeallocate(sd_ref);
            }
            drop(Box::from_raw(ctx));
        }
        return None;
    }
    wrap_ref(id, sd_ref, ctx).ok()
}

fn start_addrinfo(
    interface_index: u32,
    hostname: &str,
    queue: Arc<Mutex<Vec<CbEvent>>>,
) -> Option<ServiceRef> {
    let c_host = CString::new(hostname).ok()?;
    let id = NEXT_OP_ID.fetch_add(1, Ordering::Relaxed);
    let ctx = Box::into_raw(Box::new(OpContext { id, queue }));
    let mut sd_ref: DNSServiceRef = std::ptr::null_mut();
    // SAFETY: `c_host` lives for the call; `ctx` has stable heap provenance until `ServiceRef::drop` (or error cleanup below).
    let err = unsafe {
        DNSServiceGetAddrInfo(
            &mut sd_ref,
            0,
            interface_index,
            K_DNS_SERVICE_PROTOCOL_IPV4 | K_DNS_SERVICE_PROTOCOL_IPV6,
            c_host.as_ptr(),
            on_addrinfo,
            ctx.cast::<c_void>(),
        )
    };
    if err != K_DNS_SERVICE_ERR_NO_ERROR {
        unsafe {
            if !sd_ref.is_null() {
                DNSServiceRefDeallocate(sd_ref);
            }
            drop(Box::from_raw(ctx));
        }
        return None;
    }
    wrap_ref(id, sd_ref, ctx).ok()
}

fn make_wake_pipe() -> Result<(OwnedFd, OwnedFd), String> {
    crate::platform::unix::pty::spawn_gated(|| {
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: `fds` is a valid 2-element array for `pipe`.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } < 0 {
            return Err(format!("wake pipe: {}", std::io::Error::last_os_error()));
        }
        // SAFETY: `pipe` succeeded and produced two valid open file descriptors.
        let (rx, tx) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        for fd in [&rx, &tx] {
            // SAFETY: `fd` is a valid open pipe descriptor.
            unsafe {
                if libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) < 0 {
                    return Err(format!("fcntl(FD_CLOEXEC): {}", std::io::Error::last_os_error()));
                }
                let flags = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
                if flags < 0 || libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
                    return Err(format!("fcntl(O_NONBLOCK): {}", std::io::Error::last_os_error()));
                }
            }
        }
        Ok((rx, tx))
    })
}

fn poke_pipe(fd: &OwnedFd) {
    let byte = [1u8];
    loop {
        // SAFETY: `fd` is open and `byte` is 1 readable byte.
        let r = unsafe { libc::write(fd.as_raw_fd(), byte.as_ptr().cast(), 1) };
        if r < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        break;
    }
}

fn drain_pipe(fd: &OwnedFd) {
    let mut buf = [0u8; 64];
    loop {
        // SAFETY: `fd` is open and `O_NONBLOCK`; `buf` is writable.
        let r = unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
        if r > 0 {
            continue;
        }
        if r < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        break;
    }
}

fn is_link_local_v6(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) == 0xfe80,
        IpAddr::V4(_) => false,
    }
}

fn pick_better_ip(current: Option<IpAddr>, candidate: Option<IpAddr>) -> Option<IpAddr> {
    let Some(cand) = candidate else { return current };
    match current {
        None => Some(cand),
        Some(IpAddr::V4(_)) => current,
        Some(IpAddr::V6(_)) if cand.is_ipv4() => Some(cand),
        Some(cur) if is_link_local_v6(cur) && !is_link_local_v6(cand) => Some(cand),
        Some(_) => current,
    }
}

fn instance_key(name: &str, regtype: &str, domain: &str) -> String {
    format!(
        "{}.{}.{}",
        name,
        regtype.trim_end_matches('.'),
        domain.trim_end_matches('.')
    )
    .to_ascii_lowercase()
}

pub struct Browser {
    events: Receiver<Event>,
    stop: Arc<AtomicBool>,
    wake_tx: OwnedFd,
    worker: Option<JoinHandle<()>>,
}

impl Browser {
    pub fn start(notify: Notify) -> Result<Browser, String> {
        let (wake_rx, wake_tx) = make_wake_pipe()?;
        let queue = Arc::new(Mutex::new(Vec::new()));
        let mut browses = Vec::with_capacity(SERVICES.len());
        for (service_idx, service) in SERVICES.iter().enumerate() {
            let sr = start_browse(service, queue.clone())?;
            browses.push((sr, service_idx));
        }
        let (ui_tx, ui_rx) = mpsc::sync_channel::<Event>(UI_QUEUE);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_worker = stop.clone();
        let worker = std::thread::Builder::new()
            .name("bonjour".into())
            .spawn(move || {
                let _ = catch_unwind(AssertUnwindSafe(|| {
                    run(browses, wake_rx, queue, stop_worker, ui_tx, notify)
                }));
            })
            .map_err(|e| format!("Bonjour thread: {e}"))?;
        Ok(Browser { events: ui_rx, stop, wake_tx, worker: Some(worker) })
    }

    pub fn try_event(&self) -> Option<Event> {
        self.events.try_recv().ok()
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        poke_pipe(&self.wake_tx);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

struct ResolveOp {
    sr: ServiceRef,
    deadline: Instant,
    key: String,
    service_idx: usize,
    name: String,
}

struct AddrInfoOp {
    sr: ServiceRef,
    deadline: Instant,
    key: String,
    service_idx: usize,
    name: String,
    port: u16,
    user: Option<String>,
    best_ip: Option<IpAddr>,
}

struct KnownEntry {
    interfaces: HashSet<u32>,
    lost: Option<Lost>,
}

#[derive(Clone, Copy)]
enum RefKind {
    Browse,
    Resolve,
    AddrInfo,
}

fn emit_found(
    key: &str,
    service_idx: usize,
    name: String,
    ip: IpAddr,
    port: u16,
    user: Option<String>,
    known: &mut HashMap<String, KnownEntry>,
    outbox: &mut Outbox,
    send: &mut dyn FnMut(Event) -> bool,
) {
    let Some(service) = crate::bonjour::service_type(SERVICES[service_idx]) else { return };
    let address = ip.to_string();
    let lost = Lost { name: name.clone(), service: service.clone(), address: address.clone() };
    if let Some(entry) = known.get_mut(key) {
        entry.lost = Some(lost);
    }
    if !outbox.emit(Event::Found(Found { name, service, address, port, user }), send) {
        known.remove(key);
    }
}

fn run(
    initial_browses: Vec<(ServiceRef, usize)>,
    wake_rx: OwnedFd,
    queue: Arc<Mutex<Vec<CbEvent>>>,
    stop: Arc<AtomicBool>,
    ui: SyncSender<Event>,
    notify: Notify,
) {
    let mut browses: HashMap<u64, (ServiceRef, usize)> = initial_browses
        .into_iter()
        .map(|(sr, idx)| (sr.id, (sr, idx)))
        .collect();
    let mut resolving: HashMap<u64, ResolveOp> = HashMap::new();
    let mut addrinfos: HashMap<u64, AddrInfoOp> = HashMap::new();
    let mut known: HashMap<String, KnownEntry> = HashMap::new();
    let mut outbox = Outbox::default();
    let mut send = |e: Event| {
        let sent = ui.try_send(e).is_ok();
        if sent {
            notify();
        }
        sent
    };

    while !stop.load(Ordering::Acquire) {
        outbox.flush(&mut send);

        let now = Instant::now();
        let expired_resolves: Vec<u64> = resolving
            .iter()
            .filter(|(_, r)| r.deadline <= now)
            .map(|(id, _)| *id)
            .collect();
        for id in expired_resolves {
            if let Some(r) = resolving.remove(&id) {
                known.remove(&r.key);
            }
        }

        let expired_addrs: Vec<u64> = addrinfos
            .iter()
            .filter(|(_, a)| a.deadline <= now)
            .map(|(id, _)| *id)
            .collect();
        for id in expired_addrs {
            if let Some(ai) = addrinfos.remove(&id) {
                if let Some(ip) = ai.best_ip {
                    emit_found(&ai.key, ai.service_idx, ai.name, ip, ai.port, ai.user, &mut known, &mut outbox, &mut send);
                } else {
                    known.remove(&ai.key);
                }
            }
        }

        let retry = outbox.waiting().then(|| Instant::now() + RETRY);
        let next_deadline = resolving
            .values()
            .map(|r| r.deadline)
            .chain(addrinfos.values().map(|a| a.deadline))
            .chain(retry)
            .min();
        let timeout_ms: i32 = match next_deadline {
            Some(d) => d.saturating_duration_since(Instant::now()).as_millis().min(i32::MAX as u128) as i32,
            None => -1,
        };

        let mut pfds = Vec::with_capacity(1 + browses.len() + resolving.len() + addrinfos.len());
        let mut meta = Vec::with_capacity(pfds.capacity());
        pfds.push(libc::pollfd { fd: wake_rx.as_raw_fd(), events: libc::POLLIN, revents: 0 });
        for (id, (sr, _)) in &browses {
            pfds.push(libc::pollfd { fd: sr.fd, events: libc::POLLIN, revents: 0 });
            meta.push((RefKind::Browse, *id));
        }
        for (id, r) in &resolving {
            pfds.push(libc::pollfd { fd: r.sr.fd, events: libc::POLLIN, revents: 0 });
            meta.push((RefKind::Resolve, *id));
        }
        for (id, a) in &addrinfos {
            pfds.push(libc::pollfd { fd: a.sr.fd, events: libc::POLLIN, revents: 0 });
            meta.push((RefKind::AddrInfo, *id));
        }

        // SAFETY: `pfds` contains valid open fds for the wake pipe and live `DNSServiceRef`s.
        let ready = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, timeout_ms) };
        if ready < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if ready == 0 {
            continue;
        }

        if pfds[0].revents != 0 {
            if (pfds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
                break;
            }
            drain_pipe(&wake_rx);
            if stop.load(Ordering::Acquire) {
                break;
            }
        }

        for (i, (kind, id)) in meta.into_iter().enumerate() {
            let revents = pfds[i + 1].revents;
            if revents == 0 {
                continue;
            }
            let mut dead = (revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0;
            if (revents & libc::POLLIN) != 0 {
                let sd_ref = match kind {
                    RefKind::Browse => browses.get(&id).map(|(sr, _)| sr.sd_ref),
                    RefKind::Resolve => resolving.get(&id).map(|r| r.sr.sd_ref),
                    RefKind::AddrInfo => addrinfos.get(&id).map(|a| a.sr.sd_ref),
                };
                if let Some(sd_ref) = sd_ref {
                    // SAFETY: `sd_ref` is live and only accessed on this worker thread.
                    let err = unsafe { DNSServiceProcessResult(sd_ref) };
                    if err != K_DNS_SERVICE_ERR_NO_ERROR {
                        dead = true;
                    }
                }
            }
            if dead {
                match kind {
                    RefKind::Browse => {
                        browses.remove(&id);
                    }
                    RefKind::Resolve => {
                        if let Some(r) = resolving.remove(&id) {
                            known.remove(&r.key);
                        }
                    }
                    RefKind::AddrInfo => {
                        if let Some(a) = addrinfos.remove(&id) {
                            known.remove(&a.key);
                        }
                    }
                }
            }
        }

        let events = std::mem::take(&mut *queue.lock().unwrap_or_else(|p| p.into_inner()));
        for ev in events {
            match ev {
                CbEvent::BrowseError { browse_id } => {
                    browses.remove(&browse_id);
                }
                CbEvent::Browsed {
                    browse_id,
                    interface_index,
                    added,
                    name,
                    regtype,
                    domain,
                } => {
                    let Some(&(_, service_idx)) = browses.get(&browse_id) else { continue };
                    let key = instance_key(&name, &regtype, &domain);
                    if !added {
                        let remove_entry = match known.get_mut(&key) {
                            Some(entry) => {
                                if interface_index == 0 {
                                    true
                                } else {
                                    entry.interfaces.remove(&interface_index);
                                    entry.interfaces.is_empty()
                                }
                            }
                            None => false,
                        };
                        if remove_entry {
                            resolving.retain(|_, r| r.key != key);
                            addrinfos.retain(|_, a| a.key != key);
                            if let Some(entry) = known.remove(&key)
                                && let Some(lost) = entry.lost
                                && !known.values().any(|k| k.lost.as_ref() == Some(&lost))
                            {
                                outbox.emit(Event::Lost(lost), &mut send);
                            }
                        }
                        continue;
                    }
                    if let Some(entry) = known.get_mut(&key) {
                        entry.interfaces.insert(interface_index);
                        continue;
                    }
                    if known.len() >= MAX_KNOWN || resolving.len() + addrinfos.len() >= MAX_RESOLVING {
                        continue;
                    }
                    if let Some(sr) = start_resolve(interface_index, &name, &regtype, &domain, queue.clone()) {
                        let op_id = sr.id;
                        known.insert(
                            key.clone(),
                            KnownEntry { interfaces: HashSet::from([interface_index]), lost: None },
                        );
                        resolving.insert(
                            op_id,
                            ResolveOp {
                                sr,
                                deadline: Instant::now() + RESOLVE_TIMEOUT,
                                key,
                                service_idx,
                                name,
                            },
                        );
                    }
                }
                CbEvent::ResolveFailed { op_id } => {
                    if let Some(r) = resolving.remove(&op_id) {
                        known.remove(&r.key);
                    }
                }
                CbEvent::Resolved {
                    op_id,
                    interface_index,
                    hosttarget,
                    port,
                    txt,
                } => {
                    let Some(r) = resolving.remove(&op_id) else { continue };
                    if !known.contains_key(&r.key) {
                        continue;
                    }
                    if let Some(sr) = start_addrinfo(interface_index, &hosttarget, queue.clone()) {
                        let addr_id = sr.id;
                        addrinfos.insert(
                            addr_id,
                            AddrInfoOp {
                                sr,
                                deadline: Instant::now() + RESOLVE_TIMEOUT,
                                key: r.key,
                                service_idx: r.service_idx,
                                name: r.name,
                                port,
                                user: crate::bonjour::user_from_txt(&txt),
                                best_ip: None,
                            },
                        );
                    } else {
                        known.remove(&r.key);
                    }
                }
                CbEvent::AddrInfoFailed { op_id } => {
                    if let Some(ai) = addrinfos.remove(&op_id) {
                        if let Some(ip) = ai.best_ip {
                            emit_found(&ai.key, ai.service_idx, ai.name, ip, ai.port, ai.user, &mut known, &mut outbox, &mut send);
                        } else {
                            known.remove(&ai.key);
                        }
                    }
                }
                CbEvent::AddrInfo { op_id, more_coming, ip } => {
                    let finish_with = {
                        let Some(ai) = addrinfos.get_mut(&op_id) else { continue };
                        ai.best_ip = pick_better_ip(ai.best_ip, ip);
                        match ai.best_ip {
                            Some(ip @ IpAddr::V4(_)) => Some(ip),
                            Some(ip) if !more_coming && !is_link_local_v6(ip) => Some(ip),
                            _ => None,
                        }
                    };
                    if let Some(ip) = finish_with
                        && let Some(ai) = addrinfos.remove(&op_id)
                    {
                        emit_found(&ai.key, ai.service_idx, ai.name, ip, ai.port, ai.user, &mut known, &mut outbox, &mut send);
                    }
                }
            }
        }
    }

    // Explicitly drop all active DNSServiceRefs before worker exits.
    addrinfos.clear();
    resolving.clear();
    browses.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_txt_wire_handles_valid_truncated_empty_and_capped_records() {
        let mut buf = Vec::new();
        for entry in [b"u=alice".as_slice(), b"", b"novalue", b"=emptykey", b"k=a=b", b"username=bob\xff"] {
            buf.push(entry.len() as u8);
            buf.extend_from_slice(entry);
        }
        assert_eq!(
            parse_txt_wire(&buf),
            vec![
                ("u".into(), "alice".into()),
                ("k".into(), "a=b".into()),
                ("username".into(), "bob\u{FFFD}".into()),
            ]
        );

        // Truncated length byte does not panic and preserves earlier valid entries.
        let truncated = [3, b'u', b'=', b'a', 10, b'x', b'=', b'1'];
        assert_eq!(parse_txt_wire(&truncated), vec![("u".into(), "a".into())]);
        assert!(parse_txt_wire(&[5, b'a']).is_empty());
        assert!(parse_txt_wire(&[]).is_empty());

        // Capped at MAX_TXT = 32.
        let mut many = Vec::new();
        for i in 0..50 {
            let s = format!("k{i}=v{i}");
            many.push(s.len() as u8);
            many.extend_from_slice(s.as_bytes());
        }
        let parsed = parse_txt_wire(&many);
        assert_eq!(parsed.len(), MAX_TXT);
        assert_eq!(parsed[0], ("k0".into(), "v0".into()));
        assert_eq!(parsed[MAX_TXT - 1], ("k31".into(), "v31".into()));
    }

    #[test]
    fn port_network_byte_order_converts_to_host() {
        assert_eq!(u16::from_be(22u16.to_be()), 22);
        assert_eq!(u16::from_be(2222u16.to_be()), 2222);
        assert_eq!(u16::from_be(0x1600), 22);
    }

    #[test]
    fn pick_better_ip_prefers_ipv4_and_non_link_local_ipv6() {
        let ll: IpAddr = "fe80::1".parse().unwrap();
        let ula: IpAddr = "fd00::1".parse().unwrap();
        let v4: IpAddr = "10.0.0.5".parse().unwrap();
        assert_eq!(pick_better_ip(None, Some(ll)), Some(ll));
        assert_eq!(pick_better_ip(Some(ll), Some(ula)), Some(ula));
        assert_eq!(pick_better_ip(Some(ula), Some(ll)), Some(ula));
        assert_eq!(pick_better_ip(Some(ula), Some(v4)), Some(v4));
        assert_eq!(pick_better_ip(Some(v4), Some(ula)), Some(v4));
    }

    #[test]
    fn parse_sockaddr_handles_unaligned_buffers_and_short_sa_len() {
        // Place sockaddr_in at an odd byte offset so it is guaranteed unaligned.
        let mut v4_buf = vec![0u8; 1 + std::mem::size_of::<libc::sockaddr_in>()];
        let mut sin: libc::sockaddr_in = unsafe { std::mem::zeroed() };
        sin.sin_len = std::mem::size_of::<libc::sockaddr_in>() as u8;
        sin.sin_family = libc::AF_INET as libc::sa_family_t;
        sin.sin_addr = libc::in_addr { s_addr: u32::from_ne_bytes([10, 0, 0, 5]) };
        unsafe {
            std::ptr::copy_nonoverlapping(
                (&raw const sin).cast::<u8>(),
                v4_buf.as_mut_ptr().add(1),
                std::mem::size_of::<libc::sockaddr_in>(),
            );
            let p = v4_buf.as_ptr().add(1).cast::<libc::sockaddr>();
            assert_eq!(parse_sockaddr(p), Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5))));
        }

        // Short sa_len on a truncated buffer must return None without reading past `sa_len`.
        let short_v4 = [
            (std::mem::size_of::<libc::sockaddr_in>() - 1) as u8,
            libc::AF_INET as u8,
        ];
        unsafe {
            assert_eq!(parse_sockaddr(short_v4.as_ptr().cast::<libc::sockaddr>()), None);
        }

        // Unaligned sockaddr_in6 and short sa_len check.
        let mut v6_buf = vec![0u8; 1 + std::mem::size_of::<libc::sockaddr_in6>()];
        let mut sin6: libc::sockaddr_in6 = unsafe { std::mem::zeroed() };
        sin6.sin6_len = std::mem::size_of::<libc::sockaddr_in6>() as u8;
        sin6.sin6_family = libc::AF_INET6 as libc::sa_family_t;
        let expected_v6 = Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 42);
        sin6.sin6_addr = libc::in6_addr { s6_addr: expected_v6.octets() };
        unsafe {
            std::ptr::copy_nonoverlapping(
                (&raw const sin6).cast::<u8>(),
                v6_buf.as_mut_ptr().add(1),
                std::mem::size_of::<libc::sockaddr_in6>(),
            );
            let p = v6_buf.as_ptr().add(1).cast::<libc::sockaddr>();
            assert_eq!(parse_sockaddr(p), Some(IpAddr::V6(expected_v6)));
        }

        let short_v6 = [
            (std::mem::size_of::<libc::sockaddr_in6>() - 1) as u8,
            libc::AF_INET6 as u8,
        ];
        unsafe {
            assert_eq!(parse_sockaddr(short_v6.as_ptr().cast::<libc::sockaddr>()), None);
            assert_eq!(parse_sockaddr(std::ptr::null()), None);
        }
    }

    #[test]
    fn browser_starts_and_drops_cleanly_on_macos() {
        let start = Instant::now();
        let notify: Notify = Arc::new(|| {});
        let browser = Browser::start(notify).expect("mDNSResponder is available on macOS");
        let _ = browser.try_event();
        drop(browser);
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
    }
}
