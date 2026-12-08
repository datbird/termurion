//! Online AI model catalog updates: strict HTTPS URL resolution, per-URL consent gating for
//! custom catalog URLs (including non-default paths on multi-tenant hosts), zero-phone-home
//! scheduling, and bounded non-blocking fetch over `ai_transport::Transport`.

use crate::ai_catalog::{Catalog, MAX_CATALOG_BYTES, UPDATE_INTERVAL_SECS};
use crate::ai_settings::{allowed, CATALOG_URL, LAST_CATALOG_UPDATE, MODEL_UPDATES};
use crate::ai_transport::{parse_url, Bounds, Call, HttpEvent, HttpRequest, Notify, Options, Transport};
use crate::globals::Globals;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The default catalog host and exact path (`crate::links::AI_MANIFEST`).
pub const DEFAULT_CATALOG_HOST: &str = "raw.githubusercontent.com";
pub const DEFAULT_CATALOG_PATH: &str = "/datbird/termurion/main/dist/downloads/ai/manifest.json";
/// Maximum accepted catalog URL length.
pub const MAX_URL_LEN: usize = 2048;
/// Maximum total and idle time for a catalog download.
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(30);

/// Resolves `configured` (falling back to `links::AI_MANIFEST` when `None` or blank) and
/// strictly validates that it is an HTTPS URL with no userinfo, control chars, or invalid port.
/// Returns `(canonical_url, normalized_host, is_custom)` where `is_custom` is `false` ONLY for
/// the exact canonical default manifest URL (`https://raw.githubusercontent.com/datbird/termurion/main/dist/downloads/ai/manifest.json`
/// on default port 443 with no query or fragment).
pub fn resolve_catalog_url(configured: Option<&str>) -> Result<(String, String, bool), String> {
    let raw = configured.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(crate::links::AI_MANIFEST);
    if raw.len() > MAX_URL_LEN {
        return Err(format!("Catalog URL exceeds {MAX_URL_LEN} characters."));
    }
    if raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("Catalog URL contains invalid characters.".to_string());
    }
    let Some((_, after_scheme)) = raw.split_once("://") else {
        return Err("Catalog URL must use https://.".to_string());
    };
    let authority_end = after_scheme.find(['/', '?', '#']).unwrap_or(after_scheme.len());
    if after_scheme[..authority_end].contains('@') {
        return Err("Catalog URL must not contain credentials.".to_string());
    }
    let parts = crate::ai_policy::url_parts(raw).ok_or_else(|| "Catalog URL is not a valid https:// URL.".to_string())?;
    if !parts.scheme.eq_ignore_ascii_case("https") {
        return Err("Catalog URL must use https://.".to_string());
    }
    let target = parse_url(raw).map_err(|_| "Catalog URL is not a valid https:// URL.".to_string())?;
    if !target.secure {
        return Err("Catalog URL must use https://.".to_string());
    }
    let canonical = crate::ai_gate::canonical_catalog_url(raw).ok_or_else(|| "Catalog URL is not a valid https:// URL.".to_string())?;
    let is_exact_default = target.host == DEFAULT_CATALOG_HOST
        && target.port == 443
        && target.path == DEFAULT_CATALOG_PATH
        && parts.rest == DEFAULT_CATALOG_PATH;
    Ok((canonical, target.host, !is_exact_default))
}

/// Result of checking whether a manual "Update Now" click may start immediately or must ask
/// one-time consent for a custom catalog URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ManualTarget {
    Fetch { url: String, host: String, is_custom: bool },
    NeedsConsent { url: String, host: String },
}

/// Validates settings and consent before a user-initiated "Update Now" check.
pub fn manual_check(g: &Globals) -> Result<ManualTarget, String> {
    if !allowed(g) {
        return Err("Turn on AI features in Settings before checking for updates.".to_string());
    }
    let configured = g.values().get(CATALOG_URL).and_then(|v| v.as_str());
    let (url, host, is_custom) = resolve_catalog_url(configured)?;
    if is_custom && !crate::ai_gate::catalog_consented(g, &url) {
        return Ok(ManualTarget::NeedsConsent { url, host });
    }
    Ok(ManualTarget::Fetch { url, host, is_custom })
}

/// Returns `Some((url, host, is_custom))` when an automatic 24-hour background update check is
/// allowed and due; returns `None` when disabled, recently updated, invalid, or targeting an
/// unconsented custom URL.
pub fn periodic_due(g: &Globals, now_secs: u64) -> Option<(String, String, bool)> {
    if !allowed(g) || !g.bool(MODEL_UPDATES) {
        return None;
    }
    if let Some(last) = g.values().get(LAST_CATALOG_UPDATE).and_then(|v| v.as_integer()).filter(|&t| t >= 0) {
        let last = last as u64;
        if now_secs >= last && now_secs - last < UPDATE_INTERVAL_SECS {
            return None;
        }
    }
    let configured = g.values().get(CATALOG_URL).and_then(|v| v.as_str());
    let Ok((url, host, is_custom)) = resolve_catalog_url(configured) else {
        return None;
    };
    if is_custom && !crate::ai_gate::catalog_consented(g, &url) {
        return None;
    }
    Some((url, host, is_custom))
}

/// Strips control/formatting characters and bounds error text before showing it in Settings.
pub fn sanitize_error(raw: &str) -> String {
    let spaced: String = raw.chars().map(|c| if c.is_control() || c.is_whitespace() { ' ' } else { c }).collect();
    let cleaned = crate::inert_files::display_text(&spaced, 200, false);
    let collapsed: String = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        "Catalog update failed.".to_string()
    } else {
        collapsed
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateSuccess {
    pub version: i64,
    pub prev_version: i64,
    pub model_count: usize,
    pub updated_at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateOutcome {
    pub manual: bool,
    pub result: Result<UpdateSuccess, String>,
}

struct InFlight {
    call: Box<dyn Call>,
    manual: bool,
    prev_version: i64,
    url: String,
    is_custom: bool,
}

#[derive(Clone, PartialEq, Eq)]
struct PeriodicGate {
    allowed: bool,
    updates_on: bool,
    last_ts: Option<i64>,
    consent_count: usize,
    url: String,
}

/// App-wide coordinator for non-blocking HTTPS catalog updates.
#[derive(Default)]
pub struct Updater {
    in_flight: Option<InFlight>,
    next_periodic_at: Option<Instant>,
    cached_gate: Option<PeriodicGate>,
    cached_blocked: bool,
}

impl Updater {
    pub fn is_busy(&self) -> bool {
        self.in_flight.is_some()
    }

    pub fn next_due(&self) -> Option<Instant> {
        self.next_periodic_at
    }

    pub fn in_flight_manual(&self) -> Option<bool> {
        self.in_flight.as_ref().map(|f| f.manual)
    }

    pub fn in_flight_custom_url(&self) -> Option<&str> {
        self.in_flight.as_ref().filter(|f| f.is_custom).map(|f| f.url.as_str())
    }

    /// Cancels and drops any in-flight request immediately.
    pub fn cancel(&mut self) {
        if let Some(mut flight) = self.in_flight.take() {
            flight.call.cancel();
        }
    }

    /// Resets cached periodic check state so the next pass re-evaluates settings and consent.
    pub fn reset_periodic(&mut self) {
        self.next_periodic_at = None;
        self.cached_gate = None;
        self.cached_blocked = false;
    }

    /// Starts a bounded HTTPS GET for `url` on `transport`.
    pub fn start_fetch(&mut self, transport: &dyn Transport, mut options: Options, notify: Notify, url: &str, manual: bool) -> Result<(), String> {
        if self.in_flight.is_some() {
            return if manual {
                Err("An AI model catalog update is already in progress.".to_string())
            } else {
                Ok(())
            };
        }
        let (resolved, _, is_custom) = resolve_catalog_url(Some(url))?;
        if options.idle.is_zero() || options.idle > FETCH_TIMEOUT {
            options.idle = FETCH_TIMEOUT;
        }
        let req = HttpRequest { method: "GET", url: resolved.clone(), headers: Vec::new(), body: Vec::new(), stream: false };
        let bounds = Bounds { limit: MAX_CATALOG_BYTES, total: Some(FETCH_TIMEOUT) };
        let call = transport.start_bounded(req, options, bounds, notify);
        let prev_version = crate::ai_catalog::catalog().version;
        self.in_flight = Some(InFlight { call, manual, prev_version, url: resolved, is_custom });
        Ok(())
    }

    /// Zero-allocation fast-path periodic scheduler: triggers at most once every 24 hours when
    /// enabled, due, and consented, and sets an exact `next_due()` wakeup when < 24h remain.
    pub fn maybe_start_periodic(
        &mut self,
        g: &Globals,
        transport: &dyn Transport,
        make_options: impl FnOnce() -> Options,
        make_notify: impl FnOnce() -> Notify,
        now_unix: u64,
        now_mono: Instant,
    ) -> bool {
        if self.in_flight.is_some() {
            return false;
        }
        let is_allowed = allowed(g);
        let updates_on = g.bool(MODEL_UPDATES);
        if !is_allowed || !updates_on {
            self.next_periodic_at = None;
            return false;
        }
        let url_str = g.values().get(CATALOG_URL).and_then(|v| v.as_str()).unwrap_or("");
        let last_ts = g.values().get(LAST_CATALOG_UPDATE).and_then(|v| v.as_integer());
        let consent_count = crate::ai_gate::catalog_consent_count(g);
        let unchanged = self.cached_gate.as_ref().is_some_and(|gate| {
            gate.allowed == is_allowed
                && gate.updates_on == updates_on
                && gate.last_ts == last_ts
                && gate.consent_count == consent_count
                && gate.url == url_str
        });
        if unchanged {
            if self.cached_blocked {
                return false;
            }
            if self.next_periodic_at.is_some_and(|t| now_mono < t) {
                return false;
            }
        } else {
            self.cached_gate = Some(PeriodicGate {
                allowed: is_allowed,
                updates_on,
                last_ts,
                consent_count,
                url: url_str.to_string(),
            });
            self.cached_blocked = false;
            self.next_periodic_at = None;
        }
        if let Some(ts) = last_ts.filter(|&t| t >= 0) {
            let ts = ts as u64;
            if now_unix >= ts {
                let elapsed = now_unix - ts;
                if elapsed < UPDATE_INTERVAL_SECS {
                    self.next_periodic_at = Some(now_mono + Duration::from_secs(UPDATE_INTERVAL_SECS - elapsed));
                    return false;
                }
            }
        }
        let Ok((resolved, _, is_custom)) = resolve_catalog_url(Some(url_str)) else {
            self.cached_blocked = true;
            self.next_periodic_at = None;
            return false;
        };
        if is_custom && !crate::ai_gate::catalog_consented(g, &resolved) {
            self.cached_blocked = true;
            self.next_periodic_at = None;
            return false;
        }
        self.cached_blocked = false;
        self.next_periodic_at = Some(now_mono + Duration::from_secs(UPDATE_INTERVAL_SECS));
        self.start_fetch(transport, make_options(), make_notify(), &resolved, false).is_ok()
    }

    /// Polls any in-flight fetch and resolves `data_dir` only when `HttpEvent::Done` arrives.
    pub fn poll_ready(&mut self, now_unix: u64, data_dir: impl FnOnce() -> std::path::PathBuf) -> Option<UpdateOutcome> {
        self.poll_with(now_unix, |body| {
            let dir = data_dir();
            crate::ai_catalog::install_update(&dir, body)
        })
    }

    /// Polls any in-flight fetch and installs a validated update into `data_dir`.
    pub fn poll(&mut self, data_dir: &Path, now_unix: u64) -> Option<UpdateOutcome> {
        self.poll_with(now_unix, |body| crate::ai_catalog::install_update(data_dir, body))
    }

    fn poll_with(&mut self, now_unix: u64, install: impl FnOnce(&str) -> Result<Arc<Catalog>, String>) -> Option<UpdateOutcome> {
        let flight = self.in_flight.as_mut()?;
        loop {
            match flight.call.try_event()? {
                HttpEvent::Chunk(_) => continue,
                HttpEvent::Done { body, error } => {
                    let flight = self.in_flight.take().expect("in_flight was Some");
                    if let Some(err) = error {
                        return Some(UpdateOutcome { manual: flight.manual, result: Err(sanitize_error(&err)) });
                    }
                    let result = match install(&body) {
                        Ok(cat) => Ok(UpdateSuccess { version: cat.version, prev_version: flight.prev_version, model_count: cat.models.len(), updated_at: now_unix }),
                        Err(err) => Err(sanitize_error(&err)),
                    };
                    return Some(UpdateOutcome { manual: flight.manual, result });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai_settings::{ADMIN, ENABLE_AI};
    use crate::ai_transport::{Proxy, Recorded, Reply, TOO_LARGE};
    use serde_json::json;
    use std::sync::{Arc, RwLock};
    use toml::Value;

    fn enabled_globals() -> Globals {
        let mut g = Globals::empty(Path::new("ai-catalog-update-test.toml"));
        g.set(ADMIN, Value::Boolean(true));
        g.set(ENABLE_AI, Value::Boolean(true));
        g
    }

    fn test_options() -> Options {
        Options { idle: Duration::from_secs(30), proxy: Proxy::Off }
    }

    #[test]
    fn resolve_url_enforces_https_and_rejects_userinfo_and_bad_schemes() {
        let (url, host, custom) = resolve_catalog_url(None).unwrap();
        assert_eq!(url, crate::links::AI_MANIFEST);
        assert_eq!(host, DEFAULT_CATALOG_HOST);
        assert!(!custom);

        let (url2, host2, custom2) = resolve_catalog_url(Some("   ")).unwrap();
        assert_eq!(url2, crate::links::AI_MANIFEST);
        assert_eq!(host2, DEFAULT_CATALOG_HOST);
        assert!(!custom2);

        let (_, host3, custom3) = resolve_catalog_url(Some("https://RAW.GITHUBUSERCONTENT.COM./datbird/termurion/main/dist/downloads/ai/manifest.json")).unwrap();
        assert_eq!(host3, DEFAULT_CATALOG_HOST);
        assert!(!custom3);

        // Multi-tenant raw.githubusercontent.com paths, query, fragment, or non-443 port MUST require custom consent.
        for custom_default_host in [
            "https://raw.githubusercontent.com/attacker/repo/main/manifest.json",
            "https://raw.githubusercontent.com/datbird/termurion/main/dist/downloads/ai/manifest.json?v=1",
            "https://raw.githubusercontent.com/datbird/termurion/main/dist/downloads/ai/manifest.json#frag",
            "https://raw.githubusercontent.com:8443/datbird/termurion/main/dist/downloads/ai/manifest.json",
        ] {
            let (_, h, is_custom) = resolve_catalog_url(Some(custom_default_host)).unwrap();
            assert_eq!(h, DEFAULT_CATALOG_HOST);
            assert!(is_custom, "{custom_default_host} must be custom");
        }

        let (c_url, c_host, c_flag) = resolve_catalog_url(Some(" https://Models.Example.com/ai.json ")).unwrap();
        assert_eq!(c_url, "https://models.example.com/ai.json");
        assert_eq!(c_host, "models.example.com");
        assert!(c_flag);

        for bad in [
            "http://raw.githubusercontent.com/manifest.json",
            "http://localhost:8080/manifest.json",
            "file:///tmp/manifest.json",
            "ftp://example.com/manifest.json",
            "https://user:pass@example.com/manifest.json",
            "https://user@example.com/manifest.json",
            "https://example.com/man\nifest.json",
            "https://example.com:99999/manifest.json",
            "https://example.com:0/manifest.json",
            "https://./manifest.json",
            "https://.../manifest.json",
            "not-a-url",
            &format!("https://example.com/{}", "a".repeat(MAX_URL_LEN)),
        ] {
            assert!(resolve_catalog_url(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn zero_phone_home_and_custom_host_consent_rules() {
        let mut g = enabled_globals();
        let now = 2_000_000;

        // Default AIModelUpdatesEnabled is false -> never phones home.
        assert!(!g.bool(MODEL_UPDATES));
        assert_eq!(periodic_due(&g, now), None);

        // Enabled with default host -> due when never updated or >= 24h old.
        g.set(MODEL_UPDATES, Value::Boolean(true));
        let due = periodic_due(&g, now).expect("due on default host");
        assert_eq!(due.1, DEFAULT_CATALOG_HOST);
        assert!(!due.2);

        // Recently updated (< 24h) -> not due.
        g.set(LAST_CATALOG_UPDATE, Value::Integer((now - 100) as i64));
        assert_eq!(periodic_due(&g, now), None);

        // >= 24h ago -> due again.
        g.set(LAST_CATALOG_UPDATE, Value::Integer((now - UPDATE_INTERVAL_SECS) as i64));
        assert!(periodic_due(&g, now).is_some());

        // Another repo on raw.githubusercontent.com MUST require consent and never authorize sibling repos.
        let attacker = "https://raw.githubusercontent.com/attacker/repo/main/manifest.json";
        g.set(CATALOG_URL, Value::String(attacker.into()));
        assert_eq!(periodic_due(&g, now), None);
        assert_eq!(
            manual_check(&g),
            Ok(ManualTarget::NeedsConsent { url: attacker.into(), host: DEFAULT_CATALOG_HOST.into() })
        );
        crate::ai_gate::grant_catalog(&mut g, attacker);
        assert!(periodic_due(&g, now).is_some());
        let sibling = "https://raw.githubusercontent.com/other/repo/main/manifest.json";
        g.set(CATALOG_URL, Value::String(sibling.into()));
        assert_eq!(periodic_due(&g, now), None, "consent for one path on raw.githubusercontent.com must not authorize another");
        assert_eq!(
            manual_check(&g),
            Ok(ManualTarget::NeedsConsent { url: sibling.into(), host: DEFAULT_CATALOG_HOST.into() })
        );

        // Custom host without consent -> periodic MUST skip silently, manual MUST ask consent.
        g.set(CATALOG_URL, Value::String("https://custom.example.org/manifest.json".into()));
        assert_eq!(periodic_due(&g, now), None);
        assert_eq!(
            manual_check(&g),
            Ok(ManualTarget::NeedsConsent { url: "https://custom.example.org/manifest.json".into(), host: "custom.example.org".into() })
        );

        // After explicit consent -> both manual and periodic allow fetch.
        crate::ai_gate::grant_catalog(&mut g, "https://custom.example.org/manifest.json");
        assert!(periodic_due(&g, now).is_some());
        assert_eq!(
            manual_check(&g),
            Ok(ManualTarget::Fetch { url: "https://custom.example.org/manifest.json".into(), host: "custom.example.org".into(), is_custom: true })
        );

        // AI disabled -> neither periodic nor manual fetches.
        g.set(ENABLE_AI, Value::Boolean(false));
        assert_eq!(periodic_due(&g, now), None);
        assert!(manual_check(&g).is_err());
    }

    #[test]
    fn updater_fetches_validates_bounds_and_handles_errors() {
        let v8 = json!({
            "version": 8,
            "models": [{
                "name": "gpt-test-8",
                "vendor": "openAI",
                "api": "responses",
                "url": "https://api.openai.com/v1/responses",
                "contextWindowTokens": 128000,
                "maxResponseTokens": 16384,
                "features": ["streaming"],
                "recommended": true
            }]
        })
        .to_string();

        let rec = Recorded::new(vec![
            Reply::ok(&[v8.as_bytes()]),
            Reply::ok(&[b"{not valid json"]),
            Reply::ok(&[vec![b'x'; MAX_CATALOG_BYTES + 10].as_slice()]),
            Reply::status(404, b"not found"),
            Reply::ok(&[v8.as_bytes()]),
        ]);
        let notify: Notify = Arc::new(|| {});
        let mut updater = Updater::default();

        // 1. Valid v8 fetch succeeds and checks bounds.
        updater.start_fetch(&rec, test_options(), notify.clone(), crate::links::AI_MANIFEST, true).unwrap();
        let store = RwLock::new(Arc::new(crate::ai_catalog::bundled().clone()));
        let out = updater.poll_with(1_700_000_000, |body| {
            let parsed = crate::ai_catalog::validate(body)?;
            let arc = Arc::new(parsed);
            *store.write().unwrap() = arc.clone();
            Ok(arc)
        }).expect("done");
        assert!(out.manual);
        let ok = out.result.expect("v8 update ok");
        assert_eq!(ok.version, 8);
        assert_eq!(ok.model_count, 1);
        assert_eq!(store.read().unwrap().version, 8);
        assert_eq!(rec.bounds(), vec![Bounds { limit: MAX_CATALOG_BYTES, total: Some(FETCH_TIMEOUT) }]);

        // 2. Invalid JSON leaves store untouched and reports sanitized error.
        updater.start_fetch(&rec, test_options(), notify.clone(), crate::links::AI_MANIFEST, true).unwrap();
        let out = updater.poll_with(1_700_000_001, |body| {
            let parsed = crate::ai_catalog::validate(body)?;
            Ok(Arc::new(parsed))
        }).expect("done");
        assert!(out.result.is_err());
        assert_eq!(store.read().unwrap().version, 8);

        // 3. Oversized body (> 1 MiB) is rejected by transport bounds.
        updater.start_fetch(&rec, test_options(), notify.clone(), crate::links::AI_MANIFEST, true).unwrap();
        let out = updater.poll_with(1_700_000_002, |_| unreachable!()).expect("done");
        let err = out.result.unwrap_err();
        assert!(err.contains(TOO_LARGE), "{err}");

        // 4. HTTP 404 is rejected cleanly.
        updater.start_fetch(&rec, test_options(), notify.clone(), crate::links::AI_MANIFEST, true).unwrap();
        let out = updater.poll_with(1_700_000_003, |_| unreachable!()).expect("done");
        assert!(out.result.unwrap_err().contains("404"));

        // 5. Cancel stops an in-flight call immediately and clears busy state.
        updater.start_fetch(&rec, test_options(), notify.clone(), crate::links::AI_MANIFEST, false).unwrap();
        assert!(updater.is_busy());
        assert_eq!(updater.in_flight_manual(), Some(false));
        updater.cancel();
        assert!(!updater.is_busy());
        assert_eq!(rec.cancels(), 1);

        // 6. Periodic check refuses to start when AIModelUpdatesEnabled is false, and schedules exact remaining 24h wake when < 24h elapsed.
        let mut g = enabled_globals();
        let t0 = Instant::now();
        assert!(!updater.maybe_start_periodic(&g, &rec, test_options, || notify.clone(), 1_700_000_010, t0));
        assert_eq!(updater.next_due(), None);

        g.set(MODEL_UPDATES, Value::Boolean(true));
        g.set(LAST_CATALOG_UPDATE, Value::Integer(1_700_000_000));
        assert!(!updater.maybe_start_periodic(&g, &rec, test_options, || notify.clone(), 1_700_000_100, t0));
        assert_eq!(updater.next_due(), Some(t0 + Duration::from_secs(UPDATE_INTERVAL_SECS - 100)));
    }

    #[test]
    fn sanitize_error_strips_control_chars_and_caps_length() {
        assert_eq!(sanitize_error("bad\n\r\tline\x00!"), "bad line !");
        assert_eq!(sanitize_error("   \n  "), "Catalog update failed.");
        let long = "a".repeat(300);
        assert_eq!(sanitize_error(&long).len(), 200);
    }
}
