//! Shared Unix HTTP/HTTPS client over `ureq` with `rustls` and `rustls-platform-verifier`.

use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::ai_policy::{header_name_valid, header_value_valid};
use crate::ai_transport::{
    invalid_url_events, parse_url, transport_error, Bounds, Call, Delivery, HttpEvent,
    HttpRequest, Notify, Options, Proxy, Target, Transport, EVENT_QUEUE, MAX_BODY, TOO_LARGE,
};
use crate::remote_prefs::CURL_TIMED_OUT;

/// Read buffer size per chunk.
const READ_SIZE: usize = 64 * 1024;
/// Maximum redirects followed per request (matches WinHTTP and URLSession).
const MAX_REDIRECTS: usize = 10;
/// Sleep interval when waiting on a full event queue.
const POST_WAIT: Duration = Duration::from_millis(5);
/// Timeout error text matching NSURLErrorTimedOut and `windows/http.rs`.
const TIMEOUT_TEXT: &str = "The request timed out.";

/// NSURLError's text for too many redirects.
pub const TOO_MANY_REDIRECTS: &str = "too many HTTP redirects";

/// A redirect the transport refuses to follow: cross-host or https-to-http downgrade.
pub fn redirect_refused(to: &str) -> String {
    format!("A redirect to {to} was not followed.")
}

/// The Unix HTTP/HTTPS transport.
pub struct UnixHttp;

struct Shared {
    cancelled: AtomicBool,
    agent: Mutex<Option<ureq::Agent>>,
}

impl Shared {
    fn new() -> Self {
        Self { cancelled: AtomicBool::new(false), agent: Mutex::new(None) }
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// Records the active `Agent` for cancellation, or shuts it down at once if already cancelled.
    fn set_agent(&self, agent: ureq::Agent) -> bool {
        let mut guard = self.agent.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_cancelled() {
            drop(guard);
            agent.shutdown();
            return false;
        }
        *guard = Some(agent);
        true
    }

    fn clear_agent(&self) {
        *self.agent.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Marks the call cancelled and shuts down any live socket so blocked I/O wakes at once.
    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        let agent = self.agent.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(agent) = agent {
            agent.shutdown();
        }
    }
}

struct UnixCall {
    events: Receiver<HttpEvent>,
    shared: Arc<Shared>,
    #[cfg_attr(not(test), allow(dead_code))]
    thread: Option<JoinHandle<()>>,
}

impl Call for UnixCall {
    fn try_event(&mut self) -> Option<HttpEvent> {
        if self.shared.is_cancelled() {
            return None;
        }
        self.events.try_recv().ok()
    }

    fn cancel(&mut self) {
        self.shared.cancel();
        while self.events.try_recv().is_ok() {}
    }

    #[cfg(test)]
    fn finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|h| h.is_finished())
    }
}

impl Drop for UnixCall {
    fn drop(&mut self) {
        self.shared.cancel();
    }
}

impl Transport for UnixHttp {
    fn start_bounded(
        &self,
        request: HttpRequest,
        options: Options,
        bounds: Bounds,
        notify: Notify,
    ) -> Box<dyn Call> {
        let shared = Arc::new(Shared::new());
        let (tx, rx) = sync_channel(EVENT_QUEUE);
        let thread = match parse_url(&request.url) {
            Err(_) => {
                for event in invalid_url_events() {
                    let _ = tx.send(event);
                }
                notify();
                None
            }
            Ok(target) => {
                let (failed, notify_failed) = (tx.clone(), notify.clone());
                let worker = Worker {
                    shared: shared.clone(),
                    tx,
                    notify,
                    idle: options.idle,
                    proxy: options.proxy,
                    limit: bounds.limit,
                    deadline: bounds.total.map(|t| Instant::now() + t),
                };
                match std::thread::Builder::new()
                    .name("ai-http".into())
                    .spawn(move || worker.run(&request, &target))
                {
                    Ok(thread) => Some(thread),
                    Err(e) => {
                        let _ = failed.send(HttpEvent::Done {
                            body: String::new(),
                            error: Some(transport_error(&e.to_string())),
                        });
                        notify_failed();
                        None
                    }
                }
            }
        };
        Box::new(UnixCall { events: rx, shared, thread })
    }
}

/// The shared Unix transport instance.
pub fn system() -> Arc<dyn Transport> {
    Arc::new(UnixHttp)
}

/// Loads `url` as text for remote preferences: returns the body on 2xx, `CURL_TIMED_OUT` (28)
/// on timeout, or `(status_or_-1, error)` on HTTP/transport failure.
pub fn fetch_text(url: &str, timeout: Option<f64>) -> super::super::http::Fetched {
    fetch_text_limited(url, timeout, MAX_BODY)
}

fn fetch_text_limited(url: &str, timeout: Option<f64>, limit: usize) -> super::super::http::Fetched {
    let mut target = parse_url(url).map_err(|msg| (-1, msg))?;
    let total = timeout.and_then(|secs| {
        (secs > 0.0 && secs.is_finite())
            .then(|| Duration::try_from_secs_f64(secs).ok())
            .flatten()
    });
    let deadline = total.map(|d| Instant::now() + d);
    let mut redirects = 0;

    loop {
        let remaining = match deadline {
            Some(d) => {
                let left = d.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err((CURL_TIMED_OUT, TIMEOUT_TEXT.to_string()));
                }
                Some(left)
            }
            None => None,
        };
        let idle = remaining.unwrap_or(Duration::ZERO);
        let agent = build_agent(&Proxy::System, target.secure, idle, remaining).map_err(|m| (-1, m))?;
        let mut response = run_request(&agent, "GET", &target_url(&target), &[], &[])
            .map_err(|f| match f {
                Ok(e) => fetch_ureq_error(&e),
                Err(msg) => (-1, msg),
            })?;
        let status = u32::from(response.status().as_u16());
        if matches!(status, 301 | 302 | 303 | 307 | 308)
            && let Some(loc_val) = response.headers().get(ureq::http::header::LOCATION)
        {
            if redirects == MAX_REDIRECTS {
                return Err((-1, TOO_MANY_REDIRECTS.to_string()));
            }
            redirects += 1;
            let loc = loc_val
                .to_str()
                .map(str::trim)
                .map_err(|_| (-1, redirect_refused("an address Termurion cannot read")))?;
            target = resolve_redirect(&target, loc, true).map_err(|m| (-1, m))?;
            continue;
        }
        // Check status before draining the body so slow or oversized 4xx/5xx responses do not
        // mask HTTP status failures as timeouts or TOO_LARGE.
        if !(200..=299).contains(&status) {
            return Err((status as i32, format!("status {status}")));
        }
        let mut reader = response
            .body_mut()
            .with_config()
            .limit(limit as u64)
            .reader();
        let mut bytes = Vec::new();
        if let Err(e) = reader.read_to_end(&mut bytes) {
            return Err(fetch_ureq_error(&ureq::Error::from(e)));
        }
        return Ok(String::from_utf8_lossy(&bytes).into_owned());
    }
}

struct DownloadCancelGuard<'a, 'scope> {
    done: &'a AtomicBool,
    handle: Option<std::thread::ScopedJoinHandle<'scope, ()>>,
}

impl Drop for DownloadCancelGuard<'_, '_> {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            h.thread().unpark();
            let _ = h.join();
        }
    }
}

/// Streams an HTTPS URL directly to a `localfs`-judged file with a `max_bytes` cap,
/// following HTTPS-to-HTTPS redirects up to `MAX_REDIRECTS` (never forwarding auth headers or
/// downgrading to plain HTTP), waking blocked I/O promptly via `agent.shutdown()` when `cancel`
/// is set, and removing any partial file on error or cancel.
pub fn download_https_to_file(
    url: &str,
    to: &std::path::Path,
    cancel: Option<&AtomicBool>,
    timeout: Duration,
    max_bytes: u64,
) -> Result<(), String> {
    use std::io::Write;
    let canceled = || cancel.is_some_and(|c| c.load(Ordering::Acquire));
    if canceled() {
        return Err("Canceled".to_string());
    }
    let mut target = parse_url(url)?;
    if !target.secure {
        return Err("Only https URLs are allowed.".to_string());
    }
    let parent = to.parent().ok_or_else(|| format!("Invalid destination path: {}", to.display()))?;
    let file_name = to.file_name().ok_or_else(|| format!("Invalid destination path: {}", to.display()))?;
    let judged_parent = crate::localfs::judge_io(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    crate::localfs::create_dir_all(&judged_parent).map_err(|e| format!("Could not create {}: {e}", parent.display()))?;
    let dest = judged_parent.unfollowed(file_name).ok_or_else(|| crate::localfs::refused().to_string())?;
    if let Some(judged_to) = crate::localfs::LocalPath::judge(to)
        && crate::localfs::lstat(&judged_to).is_ok_and(|s| s.is_dir && !s.is_reparse)
    {
        return Err(format!("{} is a directory.", to.display()));
    }
    let _ = crate::localfs::remove_unfollowed(&dest);
    let mut out = crate::localfs::open_unfollowed(&dest, |o| {
        o.write(true).create_new(true);
    })
    .map_err(|e| format!("Could not create {}: {e}", to.display()))?;

    let done = AtomicBool::new(false);
    let shared = Arc::new(Shared::new());
    let res = std::thread::scope(|s| {
        let _watcher = cancel.map(|flag| {
            let watcher_shared = shared.clone();
            let done_ref = &done;
            let h = s.spawn(move || {
                while !done_ref.load(Ordering::Acquire) {
                    if flag.load(Ordering::Acquire) {
                        watcher_shared.cancel();
                        break;
                    }
                    std::thread::park_timeout(Duration::from_millis(25));
                }
            });
            DownloadCancelGuard { done: &done, handle: Some(h) }
        });

        let deadline = Instant::now().checked_add(timeout);
        let mut redirects = 0;
        loop {
            if canceled() {
                return Err("Canceled".to_string());
            }
            let remaining = match deadline {
                Some(d) => {
                    let left = d.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Err(TIMEOUT_TEXT.to_string());
                    }
                    Some(left)
                }
                None => None,
            };
            let agent = build_agent(&Proxy::System, true, remaining.unwrap_or(Duration::ZERO), remaining)?;
            if !shared.set_agent(agent.clone()) {
                return Err("Canceled".to_string());
            }
            let req_res = run_request(&agent, "GET", &target_url(&target), &[], &[]);
            let mut response = match req_res {
                Ok(r) => r,
                Err(f) => {
                    shared.clear_agent();
                    if canceled() {
                        return Err("Canceled".to_string());
                    }
                    return Err(match f {
                        Ok(e) => ureq_error_text(&e),
                        Err(msg) => msg,
                    });
                }
            };
            let status = u32::from(response.status().as_u16());
            if matches!(status, 301 | 302 | 303 | 307 | 308)
                && let Some(loc_val) = response.headers().get(ureq::http::header::LOCATION)
            {
                shared.clear_agent();
                if redirects == MAX_REDIRECTS {
                    return Err(TOO_MANY_REDIRECTS.to_string());
                }
                redirects += 1;
                let loc = loc_val
                    .to_str()
                    .map(str::trim)
                    .map_err(|_| redirect_refused("an address Termurion cannot read"))?;
                target = resolve_redirect(&target, loc, true)?;
                if !target.secure {
                    return Err(redirect_refused("plain http"));
                }
                continue;
            }
            if !(200..=299).contains(&status) {
                shared.clear_agent();
                return Err(format!("Download failed with HTTP status {status}."));
            }
            if let Some(len) = response
                .headers()
                .get(ureq::http::header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.trim().parse::<u64>().ok())
                && len > max_bytes
            {
                shared.clear_agent();
                return Err(TOO_LARGE.to_string());
            }
            let mut reader = response.body_mut().as_reader();
            let mut buf = vec![0u8; READ_SIZE];
            let mut written: u64 = 0;
            loop {
                if canceled() {
                    shared.clear_agent();
                    return Err("Canceled".to_string());
                }
                if deadline.is_some_and(|d| Instant::now() >= d) {
                    shared.clear_agent();
                    return Err(TIMEOUT_TEXT.to_string());
                }
                let n = match reader.read(&mut buf) {
                    Ok(0) => {
                        shared.clear_agent();
                        out.flush().map_err(|e| format!("Could not write {}: {e}", to.display()))?;
                        return Ok(());
                    }
                    Ok(n) => n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        shared.clear_agent();
                        if canceled() {
                            return Err("Canceled".to_string());
                        }
                        return Err(ureq_error_text(&ureq::Error::from(e)));
                    }
                };
                written = written
                    .checked_add(n as u64)
                    .filter(|&w| w <= max_bytes)
                    .ok_or_else(|| {
                        shared.clear_agent();
                        TOO_LARGE.to_string()
                    })?;
                out.write_all(&buf[..n]).map_err(|e| format!("Could not write {}: {e}", to.display()))?;
            }
        }
    });

    drop(out);
    if res.is_err() {
        let _ = crate::localfs::remove_unfollowed(&dest);
    }
    res
}

enum Fail {
    Text(String),
    Stopped,
}

enum HopEnd {
    Done,
    Redirect(u32, String),
}

struct Worker {
    shared: Arc<Shared>,
    tx: SyncSender<HttpEvent>,
    notify: Notify,
    idle: Duration,
    proxy: Proxy,
    limit: usize,
    deadline: Option<Instant>,
}

impl Worker {
    fn post(&self, mut event: HttpEvent) {
        loop {
            if self.shared.is_cancelled() {
                return;
            }
            match self.tx.try_send(event) {
                Ok(()) => {
                    (self.notify)();
                    return;
                }
                Err(TrySendError::Full(back)) => {
                    event = back;
                    std::thread::sleep(POST_WAIT);
                }
                Err(TrySendError::Disconnected(_)) => return,
            }
        }
    }

    fn remaining_total(&self) -> Option<Duration> {
        self.deadline.map(|d| d.saturating_duration_since(Instant::now()))
    }

    fn run(self, request: &HttpRequest, target: &Target) {
        let mut delivery = Delivery::limited(0, request.stream, self.limit);
        let result = self.exchange(request, target, &mut delivery);
        if self.shared.is_cancelled() {
            return;
        }
        let error = match result {
            Ok(()) => None,
            Err(Fail::Text(text)) => Some(text),
            Err(Fail::Stopped) => return,
        };
        for event in delivery.done(error.as_deref()) {
            self.post(event);
        }
    }

    fn exchange(
        &self,
        request: &HttpRequest,
        target: &Target,
        delivery: &mut Delivery,
    ) -> Result<(), Fail> {
        let mut target = target.clone();
        let mut method = request.method;
        let mut body = request.body.clone();
        let mut headers = request.headers.clone();
        let mut redirects = 0;

        loop {
            if self.shared.is_cancelled() {
                return Err(Fail::Stopped);
            }
            let remaining = match self.remaining_total() {
                Some(d) if d.is_zero() => return Err(Fail::Text(TIMEOUT_TEXT.to_string())),
                other => other,
            };
            let agent = build_agent(&self.proxy, target.secure, self.idle, remaining)
                .map_err(Fail::Text)?;
            if !self.shared.set_agent(agent.clone()) {
                return Err(Fail::Stopped);
            }
            let hop_result = self.hop(&agent, method, &target, &headers, &body, request.stream, delivery);
            self.shared.clear_agent();
            let (status, location) = match hop_result? {
                HopEnd::Done => return Ok(()),
                HopEnd::Redirect(status, location) => (status, location),
            };
            if redirects == MAX_REDIRECTS {
                return Err(Fail::Text(TOO_MANY_REDIRECTS.to_string()));
            }
            redirects += 1;
            target = follow(&target, &location).map_err(Fail::Text)?;
            if status == 303 || (matches!(status, 301 | 302) && method == "POST") {
                method = "GET";
                body.clear();
                headers.retain(|(n, _)| {
                    ![
                        "Content-Type",
                        "Content-Encoding",
                        "Content-Language",
                        "Content-Location",
                        "Content-Length",
                    ]
                    .iter()
                    .any(|b| n.eq_ignore_ascii_case(b))
                });
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn hop(
        &self,
        agent: &ureq::Agent,
        method: &str,
        target: &Target,
        headers: &[(String, String)],
        body: &[u8],
        stream: bool,
        delivery: &mut Delivery,
    ) -> Result<HopEnd, Fail> {
        let url = target_url(target);
        let mut response = run_request(agent, method, &url, headers, body).map_err(|f| {
            if self.shared.is_cancelled() {
                Fail::Stopped
            } else {
                match f {
                    Ok(e) => Fail::Text(ureq_error_text(&e)),
                    Err(msg) => Fail::Text(msg),
                }
            }
        })?;
        if self.shared.is_cancelled() {
            return Err(Fail::Stopped);
        }
        let status = u32::from(response.status().as_u16());
        if matches!(status, 301 | 302 | 303 | 307 | 308)
            && let Some(loc_val) = response.headers().get(ureq::http::header::LOCATION)
        {
            let location = loc_val
                .to_str()
                .map(|s| s.trim().to_string())
                .map_err(|_| Fail::Text(redirect_refused("an address Termurion cannot read")))?;
            return Ok(HopEnd::Redirect(status, location));
        }
        *delivery = Delivery::limited(status, stream, self.limit);
        let mut reader = response.body_mut().as_reader();
        let mut buf = vec![0u8; READ_SIZE];
        loop {
            if self.shared.is_cancelled() {
                return Err(Fail::Stopped);
            }
            if self.deadline.is_some_and(|d| Instant::now() >= d) {
                return Err(Fail::Text(TIMEOUT_TEXT.to_string()));
            }
            let n = match reader.read(&mut buf) {
                Ok(0) => return Ok(HopEnd::Done),
                Ok(n) => n,
                Err(e) => {
                    if self.shared.is_cancelled() {
                        return Err(Fail::Stopped);
                    }
                    return Err(Fail::Text(ureq_error_text(&ureq::Error::from(e))));
                }
            };
            if self.shared.is_cancelled() {
                return Err(Fail::Stopped);
            }
            if let Some(event) = delivery.read(&buf[..n]).map_err(Fail::Text)? {
                self.post(event);
            }
        }
    }
}

fn valid_proxy_host(host: &str) -> bool {
    !host.is_empty()
        && !host
            .chars()
            .any(|c| matches!(c, '/' | '?' | '#' | '@' | '\\') || c.is_whitespace() || c.is_control())
}

fn build_agent(
    proxy: &Proxy,
    target_secure: bool,
    idle: Duration,
    remaining_total: Option<Duration>,
) -> Result<ureq::Agent, String> {
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::Rustls)
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();
    let ureq_proxy = match proxy {
        Proxy::Off => None,
        Proxy::System => ureq::Proxy::try_from_env(),
        Proxy::HttpsOnly { host, port } => {
            if target_secure {
                if !valid_proxy_host(host) {
                    return Err("Invalid proxy host.".to_string());
                }
                let h = if host.contains(':') { format!("[{host}]") } else { host.clone() };
                Some(ureq::Proxy::new(&format!("http://{h}:{port}")).map_err(|e| ureq_error_text(&e))?)
            } else {
                None
            }
        }
    };
    let per_op = (!idle.is_zero()).then_some(idle);
    let config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .user_agent("Termurion")
        .tls_config(tls)
        .proxy(ureq_proxy)
        .timeout_resolve(per_op)
        .timeout_connect(per_op)
        .timeout_per_read(per_op)
        .timeout_per_write(per_op)
        .timeout_global(remaining_total)
        .build();
    Ok(ureq::Agent::new_with_config(config))
}

fn run_request(
    agent: &ureq::Agent,
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> Result<ureq::http::Response<ureq::Body>, Result<ureq::Error, String>> {
    let method_val = ureq::http::Method::from_bytes(method.as_bytes()).map_err(|e| Err(e.to_string()))?;
    let uri: ureq::http::Uri = url.parse().map_err(|e: ureq::http::uri::InvalidUri| Err(e.to_string()))?;
    let mut header_map = ureq::http::HeaderMap::new();
    for (name, value) in headers {
        if !header_name_valid(name) || !header_value_valid(value) {
            continue;
        }
        let Ok(k) = ureq::http::header::HeaderName::from_bytes(name.as_bytes()) else {
            continue;
        };
        let Ok(v) = ureq::http::header::HeaderValue::from_bytes(value.as_bytes()) else {
            continue;
        };
        header_map.insert(k, v);
    }
    let mut req = ureq::http::Request::new(());
    *req.method_mut() = method_val;
    *req.uri_mut() = uri;
    *req.headers_mut() = header_map;
    if body.is_empty() && !matches!(method, "POST" | "PUT" | "PATCH") {
        agent.run(req).map_err(Ok)
    } else {
        agent.run(req.map(|()| body)).map_err(Ok)
    }
}

fn target_url(target: &Target) -> String {
    let scheme = if target.secure { "https" } else { "http" };
    let host = if target.host.contains(':') { format!("[{}]", target.host) } else { target.host.clone() };
    let default_port = if target.secure { 443 } else { 80 };
    if target.port == default_port {
        format!("{scheme}://{host}{}", target.path)
    } else {
        format!("{scheme}://{host}:{}{}", target.port, target.path)
    }
}

fn is_timeout_error(err: &ureq::Error) -> bool {
    matches!(err, ureq::Error::Timeout(_))
        || matches!(err, ureq::Error::Io(e) if e.kind() == std::io::ErrorKind::TimedOut)
}

fn fetch_ureq_error(err: &ureq::Error) -> (i32, String) {
    if is_timeout_error(err) {
        (CURL_TIMED_OUT, TIMEOUT_TEXT.to_string())
    } else if matches!(err, ureq::Error::BodyExceedsLimit(_)) {
        (-1, TOO_LARGE.to_string())
    } else {
        (-1, ureq_error_text(err))
    }
}

fn ureq_error_text(err: &ureq::Error) -> String {
    match err {
        ureq::Error::Timeout(_) => TIMEOUT_TEXT.to_string(),
        ureq::Error::HostNotFound => "A server with the specified hostname could not be found.".to_string(),
        ureq::Error::Tls(_) | ureq::Error::Pem(_) | ureq::Error::Rustls(_) => {
            "An SSL error has occurred and a secure connection to the server cannot be made.".to_string()
        }
        ureq::Error::Io(e) => match e.kind() {
            std::io::ErrorKind::TimedOut => TIMEOUT_TEXT.to_string(),
            std::io::ErrorKind::ConnectionRefused
            | std::io::ErrorKind::HostUnreachable
            | std::io::ErrorKind::NetworkUnreachable
            | std::io::ErrorKind::NetworkDown => "Could not connect to the server.".to_string(),
            std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::UnexpectedEof
            | std::io::ErrorKind::BrokenPipe => "The network connection was lost.".to_string(),
            _ => {
                let msg = e.to_string();
                if msg.contains("failed to lookup address information") {
                    "A server with the specified hostname could not be found.".to_string()
                } else {
                    msg
                }
            }
        },
        ureq::Error::BodyExceedsLimit(_) => TOO_LARGE.to_string(),
        other => other.to_string(),
    }
}

/// Resolves a redirect target per RFC 3986, refusing cross-host redirects (`allow_cross_host = false`)
/// and HTTPS->HTTP downgrades.
fn resolve_redirect(current: &Target, location: &str, allow_cross_host: bool) -> Result<Target, String> {
    let location = location.split('#').next().unwrap_or_default();
    let scheme = if current.secure { "https" } else { "http" };
    let host = if current.host.contains(':') { format!("[{}]", current.host) } else { current.host.clone() };
    let origin = format!("{scheme}://{host}:{}", current.port);
    let absolute = location
        .split_once("://")
        .is_some_and(|(s, _)| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b)));
    let path = current.path.split('?').next().unwrap_or("/");
    let url = if absolute {
        location.to_string()
    } else if location.starts_with("//") {
        format!("{scheme}:{location}")
    } else if location.is_empty() {
        format!("{origin}{}", current.path)
    } else if location.starts_with('/') {
        format!("{origin}{location}")
    } else if location.starts_with('?') {
        format!("{origin}{path}{location}")
    } else {
        let dir = &path[..path.rfind('/').map_or(0, |i| i + 1)];
        format!("{origin}{dir}{location}")
    };
    let mut next = parse_url(&url).map_err(|_| redirect_refused("an address Termurion cannot read"))?;
    if !allow_cross_host && next.host != current.host {
        return Err(redirect_refused(&format!("another host ({})", next.host)));
    }
    if current.secure && !next.secure {
        return Err(redirect_refused("plain http"));
    }
    next.path = without_dot_segments(&next.path);
    Ok(next)
}

fn follow(current: &Target, location: &str) -> Result<Target, String> {
    resolve_redirect(current, location, false)
}

/// RFC 3986 `remove_dot_segments` on the path, keeping any query intact.
fn without_dot_segments(path_and_query: &str) -> String {
    let (path, query) = path_and_query.split_once('?').map_or((path_and_query, None), |(p, q)| (p, Some(q)));
    let segments: Vec<&str> = path.split('/').skip(1).collect();
    let mut out: Vec<&str> = Vec::new();
    for (i, segment) in segments.iter().enumerate() {
        let last = i + 1 == segments.len();
        match *segment {
            "." => {}
            ".." => {
                out.pop();
            }
            other => {
                out.push(other);
                continue;
            }
        }
        if last {
            out.push("");
        }
    }
    let path = format!("/{}", out.join("/"));
    match query {
        Some(q) => format!("{path}?{q}"),
        None => path,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai_transport::INVALID_URL;
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;

    fn off(idle: Duration) -> Options {
        Options { idle, proxy: Proxy::Off }
    }

    fn no_notify() -> Notify {
        Arc::new(|| {})
    }

    fn serve(script: impl FnOnce(TcpStream) + Send + 'static) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        std::thread::spawn(move || {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(10) {
                match listener.accept() {
                    Ok((s, _)) => {
                        s.set_nonblocking(false).unwrap();
                        script(s);
                        return;
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(2)),
                }
            }
        });
        format!("http://127.0.0.1:{port}")
    }

    fn read_request(s: &mut TcpStream) -> (String, Vec<u8>) {
        let mut data = Vec::new();
        let mut byte = [0u8; 1];
        while !data.ends_with(b"\r\n\r\n") {
            if s.read(&mut byte).unwrap_or(0) == 0 {
                break;
            }
            data.push(byte[0]);
        }
        let head = String::from_utf8_lossy(&data).into_owned();
        let len = head
            .lines()
            .find_map(|l| {
                l.split_once(':')
                    .filter(|(n, _)| n.eq_ignore_ascii_case("content-length"))
                    .map(|(_, v)| v.trim().parse::<usize>().unwrap())
            })
            .unwrap_or(0);
        let mut body = vec![0u8; len];
        s.read_exact(&mut body).unwrap();
        (head, body)
    }

    const STREAM_HEAD: &[u8] =
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n";

    fn send_chunk(s: &mut TcpStream, data: &str) -> std::io::Result<()> {
        s.write_all(format!("{:x}\r\n{data}\r\n", data.len()).as_bytes())?;
        s.flush()
    }

    fn end_chunks(s: &mut TcpStream) {
        let _ = s.write_all(b"0\r\n\r\n");
        let _ = s.flush();
    }

    fn post(url: String, stream: bool) -> HttpRequest {
        HttpRequest { method: "POST", url, headers: vec![], body: b"{}".to_vec(), stream }
    }

    fn collect(call: &mut Box<dyn Call>, limit: Duration) -> Vec<HttpEvent> {
        let start = Instant::now();
        let mut out = Vec::new();
        while start.elapsed() < limit {
            match call.try_event() {
                Some(e) => {
                    let done = matches!(e, HttpEvent::Done { .. });
                    out.push(e);
                    if done {
                        break;
                    }
                }
                None => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        out
    }

    fn next_event(call: &mut Box<dyn Call>, limit: Duration) -> Option<HttpEvent> {
        let start = Instant::now();
        while start.elapsed() < limit {
            if let Some(e) = call.try_event() {
                return Some(e);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        None
    }

    fn chunk(s: &str) -> HttpEvent {
        HttpEvent::Chunk(s.to_string())
    }

    #[test]
    fn unix_http_streams_chunks_and_done() {
        let (seen_tx, seen_rx) = mpsc::channel();
        let base = serve(move |mut s| {
            seen_tx.send(read_request(&mut s)).unwrap();
            s.write_all(STREAM_HEAD).unwrap();
            for i in 1..=3 {
                std::thread::sleep(Duration::from_millis(100));
                send_chunk(&mut s, &format!("data: {i}\n\n")).unwrap();
            }
            end_chunks(&mut s);
        });
        let request = HttpRequest {
            method: "POST",
            url: format!("{base}/v1/x?y=1"),
            headers: vec![("X-Test".into(), "a".into()), ("Content-Type".into(), "application/json".into())],
            body: br#"{"q":1}"#.to_vec(),
            stream: true,
        };
        let notified = Arc::new(AtomicUsize::new(0));
        let n = notified.clone();
        let mut call = system().start(
            request,
            off(Duration::from_secs(10)),
            Arc::new(move || {
                n.fetch_add(1, Ordering::SeqCst);
            }),
        );
        let events = collect(&mut call, Duration::from_secs(10));
        assert_eq!(
            events,
            [
                chunk("data: 1\n\n"),
                chunk("data: 2\n\n"),
                chunk("data: 3\n\n"),
                HttpEvent::Done { body: "data: 1\n\ndata: 2\n\ndata: 3\n\n".into(), error: None }
            ]
        );
        assert_eq!(notified.load(Ordering::SeqCst), 4, "one wake per event");
        let (head, body) = seen_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(head.starts_with("POST /v1/x?y=1 HTTP/1.1\r\n"), "{head}");
        let lower = head.to_ascii_lowercase();
        assert!(lower.contains("\r\nx-test: a\r\n"), "{head}");
        assert!(lower.contains("\r\ncontent-type: application/json\r\n"), "{head}");
        assert!(lower.contains("\r\ncontent-length: 7\r\n"), "{head}");
        assert!(lower.contains("\r\nuser-agent: termurion\r\n"), "{head}");
        assert_eq!(body, br#"{"q":1}"#);
        std::thread::sleep(Duration::from_millis(100));
        assert!(call.finished());
    }

    #[test]
    fn unix_http_reports_status_error_and_body() {
        const ERR: &str = r#"{"error":{"message":"bad key"}}"#;
        let base = serve(|mut s| {
            read_request(&mut s);
            let _ = s.write_all(
                format!(
                    "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ERR}",
                    ERR.len()
                )
                .as_bytes(),
            );
        });
        let mut call = system().start(post(format!("{base}/v1/x"), true), off(Duration::from_secs(10)), no_notify());
        assert_eq!(
            collect(&mut call, Duration::from_secs(10)),
            [HttpEvent::Done { body: ERR.into(), error: Some("HTTP request failed with status 401.".into()) }]
        );

        let base_close = serve(|mut s| {
            read_request(&mut s);
        });
        let mut call = system().start(post(format!("{base_close}/v1/x"), true), off(Duration::from_secs(10)), no_notify());
        let events = collect(&mut call, Duration::from_secs(10));
        match events.as_slice() {
            [HttpEvent::Done { body, error: Some(e) }] if body.is_empty() && e.starts_with("HTTP request failed: ") => {}
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn unix_http_enforces_idle_timeout_and_total_deadline() {
        // Active stream under idle limit succeeds.
        let base = serve(|mut s| {
            read_request(&mut s);
            s.write_all(STREAM_HEAD).unwrap();
            for _ in 0..4 {
                std::thread::sleep(Duration::from_millis(300));
                send_chunk(&mut s, "data: x\n\n").unwrap();
            }
            end_chunks(&mut s);
        });
        let mut call = system().start(post(format!("{base}/x"), true), off(Duration::from_secs(1)), no_notify());
        let events = collect(&mut call, Duration::from_secs(10));
        assert_eq!(events.last(), Some(&HttpEvent::Done { body: "data: x\n\n".repeat(4), error: None }));

        // Idle gap exceeds idle timeout.
        let base = serve(|mut s| {
            read_request(&mut s);
            s.write_all(STREAM_HEAD).unwrap();
            send_chunk(&mut s, "data: 1\n\n").unwrap();
            std::thread::sleep(Duration::from_secs(3));
        });
        let start = Instant::now();
        let mut call = system().start(post(format!("{base}/x"), true), off(Duration::from_millis(600)), no_notify());
        let events = collect(&mut call, Duration::from_secs(10));
        assert!(start.elapsed() < Duration::from_millis(2500), "{:?} {events:?}", start.elapsed());
        assert_eq!(
            events,
            [
                chunk("data: 1\n\n"),
                HttpEvent::Done { body: "data: 1\n\n".into(), error: Some("HTTP request failed: The request timed out.".into()) }
            ]
        );

        // Total deadline ends a slow drip that resets idle timeout.
        let base = serve(|mut s| {
            read_request(&mut s);
            s.write_all(STREAM_HEAD).unwrap();
            for _ in 0..40 {
                if send_chunk(&mut s, "data: x\n\n").is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        });
        let start = Instant::now();
        let bounds = Bounds { limit: 1 << 20, total: Some(Duration::from_millis(900)) };
        let mut call = system().start_bounded(post(format!("{base}/x"), true), off(Duration::from_secs(5)), bounds, no_notify());
        let events = collect(&mut call, Duration::from_secs(15));
        assert!(start.elapsed() < Duration::from_millis(3000), "{:?}", start.elapsed());
        let Some(HttpEvent::Done { error, .. }) = events.last() else { panic!("{events:?}") };
        assert_eq!(error.as_deref(), Some("HTTP request failed: The request timed out."));
    }

    #[test]
    fn unix_http_enforces_body_limit_and_cancel() {
        // Bounds::limit stops reading and emits TOO_LARGE.
        let base = serve(|mut s| {
            read_request(&mut s);
            s.write_all(STREAM_HEAD).unwrap();
            for _ in 0..20 {
                if send_chunk(&mut s, &"a".repeat(1024)).is_err() {
                    return;
                }
            }
            end_chunks(&mut s);
        });
        let bounds = Bounds { limit: 4096, total: None };
        let mut call = system().start_bounded(post(format!("{base}/x"), true), off(Duration::from_secs(5)), bounds, no_notify());
        let events = collect(&mut call, Duration::from_secs(10));
        let streamed: usize = events.iter().map(|e| if let HttpEvent::Chunk(c) = e { c.len() } else { 0 }).sum();
        let Some(HttpEvent::Done { body, error }) = events.last() else { panic!("no Done in {events:?}") };
        assert_eq!(error.as_deref(), Some(transport_error(TOO_LARGE).as_str()));
        assert!(body.len() <= 4096, "{}", body.len());
        assert_eq!(streamed, body.len());

        // Cancel stops a streaming call promptly and try_event returns None afterwards.
        let (closed_tx, closed) = mpsc::channel();
        let base = serve(move |mut s| {
            read_request(&mut s);
            s.write_all(STREAM_HEAD).unwrap();
            for _ in 0..50 {
                if send_chunk(&mut s, "data: t\n\n").is_err() {
                    let _ = closed_tx.send(());
                    return;
                }
                std::thread::sleep(Duration::from_millis(150));
            }
        });
        let mut call = system().start(post(format!("{base}/x"), true), off(Duration::from_secs(10)), no_notify());
        assert_eq!(next_event(&mut call, Duration::from_secs(5)), Some(chunk("data: t\n\n")));
        call.cancel();
        let start = Instant::now();
        while !call.finished() && start.elapsed() < Duration::from_secs(5) {
            assert_eq!(call.try_event(), None);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(call.finished(), "worker ended after cancel");
        assert_eq!(call.try_event(), None, "nothing after cancel");
        assert!(closed.recv_timeout(Duration::from_secs(2)).is_ok(), "server saw disconnect");

        // Cancel also stops a worker blocked on a full event queue.
        let (qclosed_tx, qclosed) = mpsc::channel();
        let base = serve(move |mut s| {
            read_request(&mut s);
            s.write_all(STREAM_HEAD).unwrap();
            let block = "b".repeat(8 << 10);
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(10) {
                if send_chunk(&mut s, &block).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            let _ = qclosed_tx.send(());
        });
        let mut call = system().start(post(format!("{base}/x"), true), off(Duration::from_secs(10)), no_notify());
        std::thread::sleep(Duration::from_millis(400));
        call.cancel();
        let start = Instant::now();
        while !call.finished() && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(call.finished(), "worker ended when cancelled on full queue");
        assert_eq!(call.try_event(), None);
        assert!(qclosed.recv_timeout(Duration::from_secs(3)).is_ok());
    }

    #[test]
    fn unix_http_refuses_cross_host_and_downgrade_redirects() {
        let t = |url: &str| parse_url(url).unwrap();
        let here = t("https://api.test:8443/v1/chat?x=1");
        assert_eq!(follow(&here, "https://API.test/v2"), Ok(t("https://api.test/v2")));
        assert_eq!(follow(&here, "/v3?y=1"), Ok(t("https://api.test:8443/v3?y=1")));
        assert_eq!(follow(&here, "other"), Ok(t("https://api.test:8443/v1/other")));
        assert_eq!(follow(&here, "//api.test/z"), Ok(t("https://api.test/z")));
        assert_eq!(follow(&t("http://[::1]:8080/a/b"), "c"), Ok(t("http://[::1]:8080/a/c")));
        assert_eq!(follow(&here, "https://evil.test/v1"), Err(redirect_refused("another host (evil.test)")));
        assert_eq!(follow(&here, "//evil.test/"), Err(redirect_refused("another host (evil.test)")));
        assert_eq!(follow(&here, "http://api.test/v1"), Err(redirect_refused("plain http")));
        assert_eq!(follow(&here, "https://evil.test\\@api.test/"), Err(redirect_refused("an address Termurion cannot read")));
        assert_eq!(follow(&here, "ftp://api.test/"), Err(redirect_refused("an address Termurion cannot read")));
        assert_eq!(follow(&here, "../v2/./m?q=a/../b").map(|t| t.path), Ok("/v2/m?q=a/../b".to_string()));
        assert_eq!(follow(&here, "#top"), Ok(t("https://api.test:8443/v1/chat?x=1")));

        // Cross-host redirect over loopback is refused and the other host sees no connection.
        let other = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = other.local_addr().unwrap().port();
        other.set_nonblocking(true).unwrap();
        let first = serve(move |mut s| {
            read_request(&mut s);
            let _ = s.write_all(
                format!("HTTP/1.1 302 Found\r\nLocation: http://localhost:{port}/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .as_bytes(),
            );
        });
        let mut call = system().start(post(format!("{first}/x"), false), off(Duration::from_secs(10)), no_notify());
        assert_eq!(
            collect(&mut call, Duration::from_secs(10)),
            [HttpEvent::Done { body: String::new(), error: Some(transport_error(&redirect_refused("another host (localhost)"))) }]
        );
        std::thread::sleep(Duration::from_millis(200));
        assert!(other.accept().is_err(), "cross-host target saw no connection");
    }

    #[test]
    fn unix_http_follows_same_host_redirect_and_303_to_get() {
        // 307 preserves method, headers, and body on same host (different port).
        let (seen_tx, seen_rx) = mpsc::channel();
        let second = serve(move |mut s| {
            seen_tx.send(read_request(&mut s)).unwrap();
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        });
        let to = format!("{second}/y");
        let first = serve(move |mut s| {
            read_request(&mut s);
            let _ = s.write_all(
                format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes(),
            );
        });
        let request = HttpRequest {
            method: "POST",
            url: format!("{first}/x"),
            headers: vec![("X-Key".into(), "k".into())],
            body: br#"{"q":1}"#.to_vec(),
            stream: false,
        };
        let mut call = system().start(request, off(Duration::from_secs(10)), no_notify());
        assert_eq!(collect(&mut call, Duration::from_secs(10)), [HttpEvent::Done { body: "ok".into(), error: None }]);
        let (head, body) = seen_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(head.starts_with("POST /y HTTP/1.1\r\n"), "{head}");
        assert!(head.to_ascii_lowercase().contains("\r\nx-key: k\r\n"), "{head}");
        assert_eq!(body, br#"{"q":1}"#);

        // 303 converts POST to GET and drops body + Content-{Type,Encoding,Language,Location}.
        let (seen_tx, seen_rx) = mpsc::channel();
        let second = serve(move |mut s| {
            seen_tx.send(read_request(&mut s)).unwrap();
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        });
        let to = format!("{second}/a/../y?z=1#frag");
        let first = serve(move |mut s| {
            read_request(&mut s);
            let _ = s.write_all(
                format!("HTTP/1.1 303 See Other\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes(),
            );
        });
        let headers = vec![
            ("Content-Type".into(), "application/json".into()),
            ("Content-Encoding".into(), "identity".into()),
            ("Content-Language".into(), "en".into()),
            ("Content-Location".into(), "/x".into()),
            ("X-Key".into(), "k".into()),
        ];
        let request = HttpRequest { method: "POST", url: format!("{first}/x"), headers, body: br#"{"q":1}"#.to_vec(), stream: false };
        let mut call = system().start(request, off(Duration::from_secs(10)), no_notify());
        assert_eq!(collect(&mut call, Duration::from_secs(10)), [HttpEvent::Done { body: "ok".into(), error: None }]);
        let (head, body) = seen_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(head.starts_with("GET /y?z=1 HTTP/1.1\r\n"), "{head}");
        let lower = head.to_ascii_lowercase();
        assert!(lower.contains("\r\nx-key: k\r\n"), "{head}");
        for dropped in ["content-type:", "content-encoding:", "content-language:", "content-location:"] {
            assert!(!lower.contains(dropped), "{dropped} should be dropped: {head}");
        }
        assert!(body.is_empty());

        // 302 after POST also converts to GET and drops body + Content-* headers.
        let (seen_tx, seen_rx) = mpsc::channel();
        let second = serve(move |mut s| {
            seen_tx.send(read_request(&mut s)).unwrap();
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        });
        let to = format!("{second}/final");
        let first = serve(move |mut s| {
            read_request(&mut s);
            let _ = s.write_all(
                format!("HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes(),
            );
        });
        let headers = vec![
            ("Content-Type".into(), "application/json".into()),
            ("Content-Encoding".into(), "gzip".into()),
            ("Content-Language".into(), "en".into()),
            ("Content-Location".into(), "/x".into()),
            ("X-Key".into(), "k".into()),
        ];
        let request = HttpRequest { method: "POST", url: format!("{first}/x"), headers, body: br#"{"q":1}"#.to_vec(), stream: false };
        let mut call = system().start(request, off(Duration::from_secs(10)), no_notify());
        assert_eq!(collect(&mut call, Duration::from_secs(10)), [HttpEvent::Done { body: "ok".into(), error: None }]);
        let (head, body) = seen_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(head.starts_with("GET /final HTTP/1.1\r\n"), "{head}");
        let lower = head.to_ascii_lowercase();
        assert!(lower.contains("\r\nx-key: k\r\n"), "{head}");
        for dropped in ["content-type:", "content-encoding:", "content-language:", "content-location:"] {
            assert!(!lower.contains(dropped), "{dropped} should be dropped: {head}");
        }
        assert!(body.is_empty());

        // More than MAX_REDIRECTS (10) fails with TOO_MANY_REDIRECTS.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for i in 0..12 {
                if let Ok((mut s, _)) = listener.accept() {
                    read_request(&mut s);
                    let _ = s.write_all(
                        format!("HTTP/1.1 302 Found\r\nLocation: /hop/{i}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes(),
                    );
                }
            }
        });
        let mut call = system().start(post(format!("http://127.0.0.1:{port}/start"), false), off(Duration::from_secs(10)), no_notify());
        assert_eq!(
            collect(&mut call, Duration::from_secs(10)),
            [HttpEvent::Done { body: String::new(), error: Some(transport_error(TOO_MANY_REDIRECTS)) }]
        );
    }

    #[test]
    fn unix_http_rejects_invalid_url_and_bad_headers() {
        let mut call = system().start(post("about:empty".into(), true), off(Duration::from_secs(1)), no_notify());
        assert!(call.finished());
        assert_eq!(call.try_event(), Some(HttpEvent::Done { body: String::new(), error: Some(INVALID_URL.into()) }));

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        for url in [
            format!("http://evil.example\\@127.0.0.1:{port}/"),
            format!("http://evil%40@127.0.0.1:{port}/"),
            format!("http://127.0.0.1 :{port}/"),
        ] {
            let mut call = system().start(post(url.clone(), true), off(Duration::from_secs(1)), no_notify());
            assert!(call.finished(), "{url}: no thread");
            assert_eq!(call.try_event(), Some(HttpEvent::Done { body: String::new(), error: Some(INVALID_URL.into()) }), "{url}");
        }
        std::thread::sleep(Duration::from_millis(200));
        assert!(listener.accept().is_err(), "nothing connected");

        // Bad header names and values are stripped before sending.
        let (seen_tx, seen_rx) = mpsc::channel();
        let base = serve(move |mut s| {
            seen_tx.send(read_request(&mut s)).unwrap();
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        });
        let request = HttpRequest {
            method: "GET",
            url: format!("{base}/v1/x"),
            headers: vec![
                ("Bad Name".into(), "x".into()),
                ("".into(), "empty".into()),
                ("X-Cr".into(), "a\rb".into()),
                ("X-Lf".into(), "a\nb".into()),
                ("X-Nul".into(), "a\0b".into()),
                ("X-Good".into(), "ok".into()),
            ],
            body: Vec::new(),
            stream: false,
        };
        let mut call = system().start(request, off(Duration::from_secs(10)), no_notify());
        assert_eq!(collect(&mut call, Duration::from_secs(10)), [HttpEvent::Done { body: "ok".into(), error: None }]);
        let (head, _) = seen_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let lower = head.to_ascii_lowercase();
        assert!(lower.contains("\r\nx-good: ok\r\n"), "{head}");
        for bad in ["bad name", "x-cr", "x-lf", "x-nul"] {
            assert!(!lower.contains(bad), "{bad} leaked: {head}");
        }
    }

    #[test]
    fn unix_fetch_text_returns_body_and_timeout_code_28() {
        let base = serve(|mut s| {
            read_request(&mut s);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\nhello world");
        });
        assert_eq!(fetch_text(&format!("{base}/prefs.toml"), Some(5.0)), Ok("hello world".to_string()));

        // Non-2xx returns status before reading a slow or oversized body.
        let base_err = serve(|mut s| {
            read_request(&mut s);
            let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 1048576\r\nConnection: close\r\n\r\nnope");
            std::thread::sleep(Duration::from_secs(3));
        });
        let start = Instant::now();
        let (code, msg) = fetch_text(&format!("{base_err}/missing"), Some(0.5)).unwrap_err();
        assert!(start.elapsed() < Duration::from_secs(1), "status checked before body read");
        assert_eq!(code, 404);
        assert_eq!(msg, "status 404");

        // fetch_text follows 302 redirects and refuses HTTPS->HTTP downgrades.
        let second = serve(|mut s| {
            read_request(&mut s);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nredirected");
        });
        let to = format!("{second}/prefs.toml");
        let first = serve(move |mut s| {
            read_request(&mut s);
            let _ = s.write_all(
                format!("HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes(),
            );
        });
        assert_eq!(fetch_text(&format!("{first}/start"), Some(5.0)), Ok("redirected".to_string()));
        let https_here = parse_url("https://api.test/a").unwrap();
        assert_eq!(
            resolve_redirect(&https_here, "http://other.test/b", true),
            Err(redirect_refused("plain http"))
        );
        assert_eq!(
            resolve_redirect(&https_here, "https://other.test/b", true),
            Ok(parse_url("https://other.test/b").unwrap())
        );

        let base_slow = serve(|mut s| {
            read_request(&mut s);
            std::thread::sleep(Duration::from_secs(3));
        });
        let (code, msg) = fetch_text(&format!("{base_slow}/slow"), Some(0.5)).unwrap_err();
        assert_eq!(code, CURL_TIMED_OUT);
        assert!(!msg.is_empty());

        let (code, _) = fetch_text("about:empty", Some(1.0)).unwrap_err();
        assert_ne!(code, CURL_TIMED_OUT);
        assert_eq!(MAX_BODY, 64 << 20);
    }

    fn gzip_bytes(data: &[u8]) -> Vec<u8> {
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        enc.write_all(data).unwrap();
        enc.finish().unwrap()
    }

    #[test]
    fn unix_http_decompresses_gzip_and_stops_gzip_bomb() {
        let plain = b"hello gzip world";
        let gz = gzip_bytes(plain);
        let gz_len = gz.len();
        let gz_copy = gz.clone();
        let base = serve(move |mut s| {
            read_request(&mut s);
            let _ = s.write_all(
                format!("HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {gz_len}\r\nConnection: close\r\n\r\n").as_bytes(),
            );
            let _ = s.write_all(&gz_copy);
        });
        let mut call = system().start(post(format!("{base}/gz"), true), off(Duration::from_secs(5)), no_notify());
        assert_eq!(
            collect(&mut call, Duration::from_secs(5)),
            [chunk("hello gzip world"), HttpEvent::Done { body: "hello gzip world".into(), error: None }]
        );

        let gz_copy = gz.clone();
        let base_fetch = serve(move |mut s| {
            read_request(&mut s);
            let _ = s.write_all(
                format!("HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {gz_len}\r\nConnection: close\r\n\r\n").as_bytes(),
            );
            let _ = s.write_all(&gz_copy);
        });
        assert_eq!(fetch_text(&format!("{base_fetch}/gz"), Some(5.0)), Ok("hello gzip world".to_string()));

        // Gzip bomb: < 1 KiB compressed expands to 256 KiB; both UnixHttp and fetch_text stop at limit.
        let bomb = gzip_bytes(&vec![b'a'; 256 * 1024]);
        assert!(bomb.len() < 1024, "compressed bomb size {}", bomb.len());
        let bomb_len = bomb.len();
        let bomb_copy = bomb.clone();
        let base_bomb = serve(move |mut s| {
            read_request(&mut s);
            let _ = s.write_all(
                format!("HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {bomb_len}\r\nConnection: close\r\n\r\n").as_bytes(),
            );
            let _ = s.write_all(&bomb_copy);
        });
        let bounds = Bounds { limit: 4096, total: None };
        let mut call = system().start_bounded(post(format!("{base_bomb}/bomb"), true), off(Duration::from_secs(5)), bounds, no_notify());
        let events = collect(&mut call, Duration::from_secs(10));
        let Some(HttpEvent::Done { body, error }) = events.last() else { panic!("{events:?}") };
        assert_eq!(error.as_deref(), Some(transport_error(TOO_LARGE).as_str()));
        assert!(body.len() <= 4096, "{}", body.len());

        let bomb_copy = bomb;
        let base_fetch_bomb = serve(move |mut s| {
            read_request(&mut s);
            let _ = s.write_all(
                format!("HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {bomb_len}\r\nConnection: close\r\n\r\n").as_bytes(),
            );
            let _ = s.write_all(&bomb_copy);
        });
        let (code, msg) = fetch_text_limited(&format!("{base_fetch_bomb}/bomb"), Some(5.0), 4096).unwrap_err();
        assert_ne!(code, CURL_TIMED_OUT);
        assert_eq!(msg, TOO_LARGE);

        // Proxy::HttpsOnly rejects unsafe host strings for https targets.
        for bad in ["", "evil.com/path", "user@proxy", "bad host", "proxy?x=1", "proxy#frag", "proxy\\x"] {
            let p = Proxy::HttpsOnly { host: bad.into(), port: 8080 };
            assert!(build_agent(&p, true, Duration::from_secs(1), None).is_err(), "{bad:?}");
        }
        let ok_p = Proxy::HttpsOnly { host: "proxy.test".into(), port: 8080 };
        assert!(build_agent(&ok_p, true, Duration::from_secs(1), None).is_ok());
        assert!(build_agent(&Proxy::HttpsOnly { host: "::1".into(), port: 8080 }, true, Duration::from_secs(1), None).is_ok());
    }

    #[test]
    fn download_https_enforces_scheme_redirects_and_localfs() {
        let td = crate::test_tmp::TempDir::new("unix-http-dl");
        let dest = td.join("out.bin");

        // Refuses plain http://, file://, and network destination paths.
        assert!(download_https_to_file("http://127.0.0.1/uv.tar.gz", &dest, None, Duration::from_secs(5), 1024).is_err());
        assert!(download_https_to_file("file:///etc/passwd", &dest, None, Duration::from_secs(5), 1024).is_err());
        assert!(!dest.exists());

        let canceled = AtomicBool::new(true);
        assert_eq!(
            download_https_to_file("https://github.com/astral-sh/uv/releases/download/0.12.19/uv.tar.gz", &dest, Some(&canceled), Duration::from_secs(5), 1024).unwrap_err(),
            "Canceled"
        );
        assert!(!dest.exists());

        assert!(download_https_to_file("https://github.com/a", std::path::Path::new("//attacker/share/out.bin"), None, Duration::from_secs(5), 1024).is_err());

        // Redirect helper allows HTTPS-to-HTTPS cross-host (GitHub Releases -> CDN) and refuses HTTP downgrade.
        let gh = parse_url("https://github.com/astral-sh/uv/releases/download/0.12.19/uv.tar.gz").unwrap();
        let cdn = resolve_redirect(&gh, "https://objects.githubusercontent.com/github-production-release-asset/uv.tar.gz", true).unwrap();
        assert!(cdn.secure && cdn.host == "objects.githubusercontent.com");
        assert!(resolve_redirect(&gh, "http://objects.githubusercontent.com/uv.tar.gz", true).is_err());
        assert!(resolve_redirect(&gh, "file:///etc/passwd", true).is_err());

        // Cancel interrupts a stalled TLS handshake promptly without waiting for timeout.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let srv = std::thread::spawn(move || {
            if let Ok((sock, _)) = listener.accept() {
                std::thread::sleep(Duration::from_secs(5));
                drop(sock);
            }
        });
        let flag = Arc::new(AtomicBool::new(false));
        let flag2 = flag.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            flag2.store(true, Ordering::Release);
        });
        let started = Instant::now();
        let stalled_dest = td.join("stalled.bin");
        let err = download_https_to_file(&format!("https://127.0.0.1:{port}/uv.tar.gz"), &stalled_dest, Some(&flag), Duration::from_secs(10), 1024).unwrap_err();
        assert_eq!(err, "Canceled");
        assert!(started.elapsed() < Duration::from_secs(2), "cancel took {:?}", started.elapsed());
        assert!(!stalled_dest.exists());
        let _ = srv.join();
    }
}
