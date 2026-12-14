//! The App's side of ad blocking and the browser proxy (milestone 13x, Task 8). While
//! `WebKitAdblockEnabled` is on and a browser view exists: the saved list loads once, a download
//! runs when `adblock::needs_update` says so (checked hourly, as iTerm2's timer does, `ABM:73-85`),
//! and each request a browser view offers is judged by the in-memory matcher without waiting for
//! anything. Off: no filter on the views, no CSS, no download. The proxy is the three globals
//! turned into the one environment argument; a change rebuilds the browser views.
//! App-wide state only (never in `swap_live`).

use std::io::Write;
use std::sync::mpsc::{Receiver, Sender, channel};

use super::*;
use crate::adblock::{self, Rules};
use crate::ai_transport::{Bounds, Call, HttpEvent, HttpRequest, Options, Proxy};
use crate::localfs::{self, LocalPath};
use crate::webhost::{Answer, Store};
use crate::platform::browser as browser_host;

/// iTerm2's name for the saved list (`ABM:39`).
const FILE: &str = "adblock-compiled.json";
/// How often the schedule is looked at (iTerm2's timer, `ABM:73`).
const CHECK_EVERY: Duration = Duration::from_secs(3600);
/// How long a browser environment that failed after a proxy change is tried again: the old
/// browser process may still hold the folder for a moment.
/// The longest one download may take in all.
/// What the settings page is told when the download itself fails (no reason text from the server).
const UPDATE_FAILED: &str = "The filter list could not be downloaded";
const LIST_DEADLINE: Duration = Duration::from_secs(300);
/// The requests judged in one tick; the rest of a burst goes on unjudged.
const MAX_JUDGED_PER_TICK: usize = 64;
const REBUILD_WINDOW: Duration = Duration::from_secs(20);
const REBUILD_RETRY: Duration = Duration::from_millis(400);

/// What a worker thread hands back.
enum Done {
    /// The saved list (None: there is none, or it is not usable).
    Disk(Option<(Rules, String)>),
    /// A downloaded list, compiled and saved, or why not.
    Fetched(Result<(Rules, String), String>),
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Disk {
    #[default]
    Untried,
    Loading,
    Settled,
}

#[derive(Default)]
pub(super) struct Adblock {
    rules: Option<Arc<Rules>>,
    json: Option<Arc<String>>,
    call: Option<Box<dyn Call>>,
    chan: Option<(Sender<Done>, Receiver<Done>)>,
    disk: Disk,
    /// A downloaded list is being compiled and saved.
    working: bool,
    next_check: Option<Instant>,
    /// The list address last looked at (None until the first look: not a change).
    url_seen: Option<String>,
    force: bool,
    /// The settings page asked for this update and wants to be told how it ended.
    report: bool,
    /// The settings page's rule count for a list that is not loaded: read on a worker (13q), one at a time.
    stats: Option<(Sender<usize>, Receiver<usize>)>,
    stats_busy: bool,
    /// Requests judged in this tick (reset by `web_tick`).
    pub(super) judged: std::cell::Cell<usize>,
}

fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// The folder the saved list lives in: `<LOCALAPPDATA>\Termurion`, judged (a cache, so machine-local
/// like the browser database, P10).
fn data_dir() -> std::io::Result<LocalPath> {
    let base = browser_host::local_appdata().ok_or_else(localfs::refused)?;
    let dir = localfs::judge_io(crate::suite::app_dir(&base))?;
    localfs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Saves the list owner-only through a temporary file renamed over the old one (P14).
fn save_list(dir: &LocalPath, json: &str) -> std::io::Result<()> {
    let (tmp, file) = (dir.unfollowed(format!("{FILE}.tmp")), dir.unfollowed(FILE));
    let (Some(tmp), Some(file)) = (tmp, file) else { return Err(localfs::refused()) };
    let _ = localfs::remove_unfollowed(&tmp);
    let mut f = localfs::create_owner_only(&tmp)?;
    f.write_all(json.as_bytes())?;
    f.sync_all()?;
    drop(f);
    localfs::rename_unfollowed(&tmp, &file)
}

/// The saved list's text: a plain file no larger than the cap (it is bounded again when read).
fn load_list(dir: &LocalPath) -> Option<String> {
    let p = dir.child(FILE)?;
    let st = localfs::lstat(&p).ok()?;
    (st.is_file && !st.is_reparse && st.len <= adblock::MAX_LIST_BYTES as u64).then(|| localfs::read_to_string(&p).ok()).flatten()
}

/// The one composition of the proxy argument, from the three globals (also the launch seed).
pub(super) fn proxy_args_of(g: &crate::globals::Globals) -> String {
    crate::adblock::proxy_args(g.bool("BrowserProxyEnabled"), &g.string("BrowserProxyHost"), g.int("BrowserProxyPort"))
}

impl App {
    pub(super) fn adblock_on(&self) -> bool {
        self.globals.bool("WebKitAdblockEnabled")
    }

    /// The one place the proxy argument is made: only from the three globals, only through
    /// `adblock::proxy_args` (P15).
    pub(super) fn browser_proxy_args(&self) -> String {
        proxy_args_of(&self.globals)
    }

    /// `host:port` while the proxy is on (the toolbar indicator and its notice).
    pub(super) fn browser_proxy_label(&self) -> Option<String> {
        let args = self.browser_proxy_args();
        args.strip_prefix("--proxy-server=http://").map(str::to_string)
    }

    /// The toolbar's parts, with the proxy indicator while the proxy is on.
    pub(super) fn browser_geom(&self, pane: crate::layout::PaneId, bar: crate::layout::Rect, dev_null: bool) -> crate::browser::Geometry {
        crate::browser::geometry_status(bar, self.scale(), dev_null, self.browser_proxy_label().is_some(), self.browser_indicators(pane).len())
    }

    /// The answer for one request of a browser page: blocked when the list says so, else on its way.
    /// In memory and bounded (`adblock::blocks` stops after 2 ms), so the UI thread never waits.
    pub(super) fn adblock_answer(&self, url: &str, context: i32, top_url: &str) -> Answer {
        let judged = self.adblock.judged.get();
        if judged >= MAX_JUDGED_PER_TICK {
            return Answer::Continue;
        }
        match &self.adblock.rules {
            Some(r) if self.adblock_on() => {
                self.adblock.judged.set(judged + 1);
                if adblock::blocks(r, url, adblock::resource_of(context), top_url) { Answer::Block } else { Answer::Continue }
            }
            _ => Answer::Continue,
        }
    }

    /// A finished page: the list's element hiding CSS goes in (iTerm2's `adblock-css-injection.js`).
    pub(super) fn adblock_inject(&mut self, pane: PaneId) {
        let Some(rules) = self.adblock.rules.clone().filter(|_| self.adblock_on()) else { return };
        let Some(top) = self.panes.get(&pane).and_then(|p| p.browser_io()).map(|io| io.url.clone()) else { return };
        let css = adblock::hiding_css(&rules, &top);
        if css.is_empty() {
            return;
        }
        if let Some(v) = self.browser_views.get(&pane).and_then(|b| b.view.as_ref()) {
            v.execute_script(&adblock::injection_script(&css), 0);
        }
    }

    /// The schedule, the worker results and the rebuild retry. Returns the next time to look.
    pub(super) fn adblock_tick(&mut self) -> Option<Instant> {
        let now = Instant::now();
        let mut due = None;
        if let Some(t) = self.web_envs.retry_at {
            if now >= t {
                self.web_envs.retry_at = None;
                self.redraw();
            } else {
                due = Some(t);
            }
        }
        self.adblock_stats_poll();
        if !self.adblock_on() {
            if self.adblock.rules.is_some() || self.adblock.json.is_some() || self.adblock.call.is_some() || self.adblock.chan.is_some() || self.adblock.disk != Disk::Untried {
                let (stats, busy) = (self.adblock.stats.take(), self.adblock.stats_busy);
                self.adblock = Adblock::default();
                (self.adblock.stats, self.adblock.stats_busy) = (stats, busy);
                self.banners.clear("adblock");
                self.adblock_push_engine(None);
            }
            return due;
        }
        self.adblock_poll();
        // Nothing is downloaded without a browser view (the list serves views).
        if self.browser_views.is_empty() {
            return due;
        }
        let url = self.globals.string("AdblockListURL");
        match &self.adblock.url_seen {
            None => self.adblock.url_seen = Some(url.clone()),
            Some(old) if *old != url => {
                self.adblock.url_seen = Some(url.clone());
                self.adblock.force = true;
                self.adblock.next_check = Some(now);
            }
            _ => {}
        }
        if self.adblock.disk == Disk::Untried {
            self.adblock.disk = Disk::Loading;
            let tx = self.adblock_sender();
            let notify = self.notify.clone();
            std::thread::spawn(move || {
                let rules = data_dir().ok().and_then(|d| load_list(&d)).and_then(|json| adblock::compile(&json).ok().map(|r| (r, json)));
                let _ = tx.send(Done::Disk(rules));
                notify();
            });
            return due;
        }
        if self.adblock.disk != Disk::Settled || self.adblock.call.is_some() || self.adblock.working {
            return due;
        }
        let next = *self.adblock.next_check.get_or_insert(now);
        if now >= next {
            self.adblock.next_check = Some(now + CHECK_EVERY);
            let last = self.globals.raw(adblock::LAST_UPDATE_KEY).and_then(|v| v.as_integer());
            if std::mem::take(&mut self.adblock.force) || adblock::needs_update(last, unix_now(), self.adblock.rules.is_some()) {
                self.adblock_download(&url);
            }
        }
        let next = self.adblock.next_check.unwrap_or(now + CHECK_EVERY);
        Some(due.map_or(next, |d| d.min(next)))
    }

    fn adblock_sender(&mut self) -> Sender<Done> {
        self.adblock.chan.get_or_insert_with(channel).0.clone()
    }

    fn adblock_download(&mut self, url: &str) {
        if !adblock::list_url_ok(url) {
            self.adblock_report(Err(crate::browser_settings_page::INVALID_FILTER_URL.to_string()));
            crate::rlog!("adblock: the list address was refused");
            self.banners.set_clearing("adblock", adblock::invalid_url_text(&crate::inert_files::display_text(url, 120, false)));
            return;
        }
        crate::rlog!("adblock: downloading the list");
        let req = HttpRequest { method: "GET", url: url.to_string(), headers: Vec::new(), body: Vec::new(), stream: false };
        // The system proxy, not the browser's (Decision): the list is Termurion's own request.
        let options = Options { idle: Duration::from_secs(30), proxy: Proxy::System };
        // The 8 MiB cap is the transport's while the body streams in, and a total time bounds a
        // server that drips (P14); a stuck update ends and a later check starts another.
        let bounds = Bounds { limit: adblock::MAX_LIST_BYTES, total: Some(LIST_DEADLINE) };
        self.adblock.call = Some(self.ai_transport.start_bounded(req, options, bounds, self.notify.clone()));
    }

    fn adblock_poll(&mut self) {
        if let Some(call) = self.adblock.call.as_mut() {
            match call.try_event() {
                Some(HttpEvent::Done { body, error }) => {
                    self.adblock.call = None;
                    if error.is_some() || body.len() > adblock::MAX_LIST_BYTES {
                        self.adblock_report(Err(UPDATE_FAILED.to_string()));
                        self.adblock_failed();
                    } else {
                        self.adblock.working = true;
                        let tx = self.adblock_sender();
                        let notify = self.notify.clone();
                        std::thread::spawn(move || {
                            let result = adblock::compile(&body).and_then(|rules| match data_dir().and_then(|d| save_list(&d, &body)) {
                                Ok(()) => Ok((rules, body)),
                                Err(_) => Err("The adblock list could not be saved".to_string()),
                            });
                            let _ = tx.send(Done::Fetched(result));
                            notify();
                        });
                    }
                }
                Some(HttpEvent::Chunk(_)) | None => {}
            }
        }
        let results: Vec<Done> = self.adblock.chan.as_ref().map(|(_, rx)| rx.try_iter().collect()).unwrap_or_default();
        for done in results {
            match done {
                Done::Disk(rules) => {
                    self.adblock.disk = Disk::Settled;
                    if let Some((r, json)) = rules {
                        crate::rlog!("adblock: saved rules loaded {}", r.len());
                        self.adblock.rules = Some(Arc::new(r));
                        let json = Arc::new(json);
                        self.adblock.json = Some(json.clone());
                        if self.adblock_on() {
                            self.adblock_push_engine(Some(&json));
                        }
                    }
                }
                Done::Fetched(Ok((r, json))) => {
                    self.adblock.working = false;
                    crate::rlog!("adblock: rules updated {}", r.len());
                    self.adblock.rules = Some(Arc::new(r));
                    let json = Arc::new(json);
                    self.adblock.json = Some(json.clone());
                    if self.adblock_on() {
                        self.adblock_push_engine(Some(&json));
                    }
                    self.globals.set(adblock::LAST_UPDATE_KEY, toml::Value::Integer(unix_now()));
                    let _ = self.globals.save();
                    self.banners.clear("adblock");
                    self.adblock_report(Ok(()));
                }
                Done::Fetched(Err(e)) => {
                    self.adblock.working = false;
                    self.adblock_report(Err(e));
                    self.adblock_failed();
                }
            }
        }
    }

    /// The compiled rules' count while a list is loaded.
    pub(super) fn adblock_loaded_rules(&self) -> Option<usize> {
        self.adblock.rules.as_ref().map(|r| r.len())
    }

    /// The settings page asked for the rule statistics. A loaded list answers from memory; otherwise the
    /// saved list is read and counted on a worker (never on the UI thread, the 13q ruling) and the page
    /// is answered when it is done (`adblock_stats_poll`, from the tick). One read at a time.
    pub(super) fn adblock_stats_request(&mut self) {
        if let Some(n) = self.adblock_loaded_rules() {
            return self.adblock_stats_reply(n);
        }
        if std::mem::replace(&mut self.adblock.stats_busy, true) {
            return;
        }
        let tx = self.adblock.stats.get_or_insert_with(channel).0.clone();
        let notify = self.notify.clone();
        std::thread::spawn(move || {
            let n = data_dir().ok().and_then(|d| load_list(&d)).map_or(0, |json| adblock::saved_rule_count(&json));
            let _ = tx.send(n);
            notify();
        });
    }

    fn adblock_stats_poll(&mut self) {
        let got: Vec<usize> = self.adblock.stats.as_ref().map(|(_, rx)| rx.try_iter().collect()).unwrap_or_default();
        if got.is_empty() {
            return;
        }
        self.adblock.stats_busy = false;
        if let Some(n) = got.last().copied() {
            self.adblock_stats_reply(n);
        }
    }

    fn adblock_stats_reply(&mut self, rules: usize) {
        let last = self.globals.raw(adblock::LAST_UPDATE_KEY).and_then(|v| v.as_integer()).unwrap_or(0).max(0);
        self.browser_settings_stats(rules, last as f64);
    }

    /// "Update Now" on the settings page (`SH:254-257`): an update starts at the next look even when
    /// 24 hours have not passed, and the page is told how it ended. An update already running is
    /// the one reported. Returns false when ad blocking is off (nothing starts).
    pub(super) fn adblock_refresh_now(&mut self) -> bool {
        if !self.adblock_on() {
            return false;
        }
        self.adblock.report = true;
        if self.adblock.call.is_none() && !self.adblock.working {
            self.adblock.force = true;
            self.adblock.next_check = Some(Instant::now());
            self.redraw();
        }
        true
    }

    /// An update the settings page asked for ended (once): every settings page is told.
    fn adblock_report(&mut self, result: Result<(), String>) {
        if std::mem::take(&mut self.adblock.report) {
            self.browser_settings_adblock_result(result);
        }
    }

    /// An update failed: logged (no address, no reason text), and the stale banner after 7 days.
    fn adblock_failed(&mut self) {
        crate::rlog!("adblock: the update failed");
        let Some(last) = self.globals.raw(adblock::LAST_UPDATE_KEY).and_then(|v| v.as_integer()) else { return };
        if let Some(text) = adblock::stale_text((unix_now() - last).max(0) / 86_400) {
            self.banners.set_clearing("adblock", text);
        }
    }

    /// The proxy or ad blocking changed (`web_settings_changed`). WebView2 cannot change a proxy on
    /// a live environment nor add a request filter to a live view, so every browser view closes and
    /// comes back at its URL (the proxy also drops the browser environments).
    pub(super) fn browser_settings_changed(&mut self) {
        let proxy = self.browser_proxy_args();
        let ad = self.adblock_on();
        let proxy_changed = self.web_envs.proxy_seen.as_ref().is_some_and(|old| *old != proxy);
        let ad_changed = self.web_envs.adblock_seen.is_some_and(|old| old != ad);
        self.web_envs.proxy_seen = Some(proxy);
        self.web_envs.adblock_seen = Some(ad);
        if ad && ad_changed {
            self.adblock.next_check = Some(Instant::now());
        }
        if proxy_changed {
            // One notice per change, naming the address (P15): an import or a script can set it too.
            match self.browser_proxy_label() {
                Some(label) => self.banners.set_clearing("browser-proxy", format!("Browser proxy is on: {label}")),
                None => self.banners.clear("browser-proxy"),
            }
        }
        if proxy_changed || ad_changed {
            self.browser_views_reset(proxy_changed);
        }
    }

    /// Closes every browser view; each is made again at its page's URL. With `drop_envs` the browser
    /// environments go too and are made again with the new arguments.
    fn browser_views_reset(&mut self, drop_envs: bool) {
        let panes: Vec<PaneId> = self.browser_views.keys().copied().collect();
        for pane in panes {
            let url = self.panes.get(&pane).and_then(|p| p.browser_io()).map(|io| io.url.clone());
            if let Some(bv) = self.browser_views.get_mut(&pane) {
                let (had, id, parent) = (bv.view.take().is_some(), bv.id, bv.parent);
                self.browser_reset_world(pane);
                if had {
                    // Final review I7: a view that had the keyboard hands it back to its window.
                    self.web_view_dropped(id, parent);
                }
            }
            if let Some(bv) = self.browser_views.get_mut(&pane) {
                bv.pending_url = url;
                bv.restarts = crate::webhost::Restarts::default();
                bv.stopped = false;
                bv.settled = false;
            }
        }
        if drop_envs {
            self.web_envs.drop_browser_stores();
            self.perm_store_lost(false);
            self.perm_store_lost(true);
            self.web_envs.rebuild_until = Some(Instant::now() + REBUILD_WINDOW);
        }
        self.redraw();
    }

    /// A store's environment failed to start: right after a proxy change that is the old browser
    /// process still holding the folder, so it is tried again shortly.
    pub(super) fn web_env_failed(&mut self, store: Store) {
        if matches!(store, Store::Browser | Store::BrowserDevNull) && self.web_envs.rebuild_until.is_some_and(|t| Instant::now() < t) {
            self.web_envs.retry_at = Some(Instant::now() + REBUILD_RETRY);
        }
    }

    /// Hands the validated content-blocker JSON to a non-WebView2 engine (WebKit compiles its own
    /// native `WKContentRuleList`, while WebView2 stays on its per-request `adblock_answer` path).
    pub(super) fn adblock_push_to_view(&self, view: &dyn crate::webhost::WebEngine) {
        let json = if self.adblock_on() {
            self.adblock.json.as_deref().map(String::as_str)
        } else {
            None
        };
        push_adblock_rules_to_engine(view, json);
    }

    fn adblock_push_engine(&self, json: Option<&str>) {
        for bv in self.browser_views.values() {
            if let Some(v) = &bv.view {
                push_adblock_rules_to_engine(v, json);
            }
        }
    }
}

fn push_adblock_rules_to_engine(view: &dyn crate::webhost::WebEngine, json: Option<&str>) {
    if view.caps().engine == "WebView2" {
        return;
    }
    view.set_adblock_rules(json);
}

#[cfg(test)]
mod tests {
    use crate::test_tmp::TempDir;
    use super::*;

    fn dir(name: &str) -> (TempDir, LocalPath) {
        let td = TempDir::new(&format!("adblock-{name}"));
        let p = localfs::judge(&td).expect("the temp folder is local");
        (td, p)
    }

    #[test]
    fn the_saved_list_is_atomic_owner_only_and_bounded() {
        let (_td, d) = dir("save");
        assert!(load_list(&d).is_none());
        save_list(&d, "[1]").unwrap();
        assert_eq!(load_list(&d).as_deref(), Some("[1]"));
        save_list(&d, "[2]").unwrap();
        assert_eq!(load_list(&d).as_deref(), Some("[2]"), "replaced");
        assert!(d.unfollowed(format!("{FILE}.tmp")).map(|t| !t.path().exists()).unwrap(), "no temporary file is left");
        // The access list is a Windows fact.
        #[cfg(windows)] // test: the DACL
        {
            let sddl = localfs::dacl_sddl(&d.unfollowed(FILE).unwrap()).unwrap();
            assert_eq!(sddl.matches("(A;").count(), 1, "{sddl}");
        }
        // Over the cap is not read.
        std::fs::write(d.path().join(FILE), vec![b' '; adblock::MAX_LIST_BYTES + 1]).unwrap();
        assert!(load_list(&d).is_none());
        let _ = std::fs::remove_dir_all(d.path());
    }

    /// What the browser is made with is what changes are measured against: a proxy or ad blocking
    /// turned on for the first time after launch is a change (the views and environments were made
    /// from the launch settings), so it resets the views and shows the notice.
    #[test]
    fn the_first_change_after_launch_counts() {
        let (envs, _) = webhost_app::Envs::seeded("--proxy-server=http://a:1".to_string(), true, std::sync::Arc::new(|| {}));
        assert_eq!(envs.proxy_seen.as_deref(), Some("--proxy-server=http://a:1"));
        assert_eq!(envs.adblock_seen, Some(true));
        let (off, _) = webhost_app::Envs::seeded(String::new(), false, std::sync::Arc::new(|| {}));
        assert_eq!((off.proxy_seen.as_deref(), off.adblock_seen), (Some(""), Some(false)), "off at launch is a value too");
        let m = include_str!("mod.rs");
        assert!(m.contains("webhost_app::Envs::seeded(adblock_app::proxy_args_of(&globals), globals.bool(\"WebKitAdblockEnabled\"), notify.clone())"));
    }

    /// Off means off: the tick clears everything and starts nothing; the download needs a browser
    /// view; the proxy argument is made in one place from the three globals.
    /// Review follow-up: the settings page's rule statistics never read the disk on the UI thread.
    #[test]
    fn the_rule_statistics_are_counted_on_a_worker() {
        let live = include_str!("adblock_app.rs");
        let live = &live[..live.find("#[cfg(test)]").unwrap()];
        let req = &live[live.find("pub(super) fn adblock_stats_request").unwrap()..live.find("fn adblock_stats_poll").unwrap()];
        assert!(req.contains("std::thread::spawn") && req.find("std::thread::spawn").unwrap() < req.find("load_list(&d)").unwrap(), "the read is inside the worker");
        assert!(req.contains("self.adblock_loaded_rules()") && req.contains("stats_busy"));
        let page = include_str!("browser_pages_app.rs");
        assert!(page.contains("sp::Msg::GetAdblockStats => self.adblock_stats_request(),") && !page.contains("adblock_saved_rules"));
        assert!(live.contains("self.adblock_stats_poll();
        if !self.adblock_on() {"), "polled even with blocking off");
    }

    /// Review follow-up: a Clear All Data question that cannot open is a Cancel and releases the page's
    /// pending state.
    #[test]
    fn a_clear_question_that_cannot_open_releases_the_button() {
        let alerts = include_str!("scripts_alerts.rs");
        let dropped = &alerts[alerts.find("fn scripts_dropped").unwrap()..];
        assert!(dropped.contains("Then::BrowserClearData { pane } => self.browser_clear_data_answered(pane, 1),"));
        let page = include_str!("browser_pages_app.rs");
        let a = &page[page.find("pub(super) fn browser_clear_data_answered").unwrap()..];
        assert!(a.find("settings.confirming = false").unwrap() < a.find("if index != 0").unwrap());
    }

    #[test]
    fn ad_blocking_off_starts_nothing() {
        let src = include_str!("adblock_app.rs");
        let live = src.split("#[cfg(test)]\nmod tests").next().unwrap();
        let tick = &live[live.find("pub(super) fn adblock_tick").unwrap()..live.find("fn adblock_sender").unwrap()];
        assert!(tick.find("if !self.adblock_on()").unwrap() < tick.find("self.adblock_poll()").unwrap());
        assert!(tick.find("self.browser_views.is_empty()").unwrap() < tick.find("self.adblock_download(").unwrap());
        assert!(tick.find("self.browser_views.is_empty()").unwrap() < tick.find("Disk::Loading").unwrap(), "no read without a view");
        assert_eq!(live.matches("crate::adblock::proxy_args(").count(), 1);
        // The answer to a request needs no wait: it reads memory only.
        let answer = &live[live.find("pub(super) fn adblock_answer").unwrap()..live.find("pub(super) fn adblock_inject").unwrap()];
        assert!(!answer.contains("thread") && !answer.contains("recv") && !answer.contains("localfs"));
        // The list address is judged (https only) before any request.
        let dl = &live[live.find("fn adblock_download").unwrap()..live.find("fn adblock_poll").unwrap()];
        assert!(dl.find("list_url_ok").unwrap() < dl.find("self.ai_transport.start_bounded(").unwrap());
        // The transport enforces the 8 MiB cap while streaming and a total time bounds a slow drip.
        assert!(dl.contains("limit: adblock::MAX_LIST_BYTES") && dl.contains("total: Some(LIST_DEADLINE)"), "{dl}");
    }

    /// The requests judged in one tick are capped; the rest go on unjudged (an ad slips through, a
    /// page load never waits), and the count resets every tick.
    #[test]
    fn requests_judged_per_tick_are_capped() {
        let src = include_str!("adblock_app.rs");
        let live = src.split("#[cfg(test)]\nmod tests").next().unwrap();
        let answer = &live[live.find("pub(super) fn adblock_answer").unwrap()..live.find("pub(super) fn adblock_inject").unwrap()];
        assert!(answer.contains("MAX_JUDGED_PER_TICK") && answer.contains("judged"), "{answer}");
        let web = include_str!("webhost_app.rs");
        let tick = &web[web.find("pub(super) fn web_tick").unwrap()..web.find("fn web_focus_recheck").unwrap()];
        assert!(tick.contains("self.adblock.judged.set(0)"));
    }

    /// A request for Termurion's own scheme keeps its answer first; everything else is the blocker's.
    #[test]
    fn local_pages_keep_their_answer() {
        let src = include_str!("browser_db_app.rs");
        let live = src.split("#[cfg(test)]\nmod tests").next().unwrap();
        let f = &live[live.find("fn browser_local_request").unwrap()..];
        assert!(f.contains("scheme == \"iterm2-about\" { browser_pages::answer(url, context, top_url) } else { self.adblock_answer(url, context, top_url) }"));
    }

    #[test]
    fn engine_switch_keeps_webview2_on_request_path() {
        use std::cell::RefCell;
        use crate::webhost::{Answer, EngineCaps, ExtensionSupport, FrameId, KeyEvent, KeyGate, MenuEntry, MouseEvent, PageEval, PageFrameId, PermAnswer, WebEngine};

        struct MockEngine {
            engine: &'static str,
            pushed: RefCell<Vec<Option<String>>>,
        }

        impl WebEngine for MockEngine {
            fn navigate(&self, _: &str) {}
            fn navigate_model(&self, _: &str) {}
            fn navigate_termurion(&self, _: &str) {}
            fn set_bounds(&self, _: (i32, i32, i32, i32)) {}
            fn set_visible(&self, _: bool) {}
            fn set_parent(&self, _: isize) {}
            fn set_key_gate(&self, _: KeyGate) {}
            fn engine_autofill(&self) -> Option<(bool, bool)> { None }
            fn focus(&self) {}
            fn post_json(&self, _: &str) {}
            fn go_back(&self) {}
            fn go_forward(&self) {}
            fn reload(&self) {}
            fn stop(&self) {}
            fn set_zoom(&self, _: f64) {}
            fn delete_all_cookies(&self) {}
            fn clear_browsing_data(&self) {}
            fn set_local_root(&self, _: Option<crate::browser_pages::PageRoot>) {}
            fn local_root(&self) -> Option<crate::browser_pages::PageRoot> { None }
            fn add_extension(&self, _: &std::path::Path) {}
            fn list_extensions(&self) {}
            fn set_extension_enabled(&self, _: &str, _: bool) {}
            fn remove_extension(&self, _: &str) {}
            fn capture_png(&self, _: u64) {}
            fn capture(&self, _: u64, _: bool) {}
            fn answer_request(&self, _: u64, _: Answer) {}
            fn print_ui(&self) {}
            fn answer_context_menu(&self, _: u64, _: Vec<MenuEntry>) {}
            fn answer_permission(&self, _: u64, _: PermAnswer) {}
            fn answer_basic_auth(&self, _: u64, _: Option<(String, crate::pwm::Secret)>) {}
            fn answer_download(&self, _: u64, _: u64, _: Option<&std::path::Path>) {}
            fn cancel_download(&self, _: u64) {}
            fn allow_script_dialogs(&self) {}
            fn notification_report(&self, _: u64, _: crate::platform::browser::NoteReport) {}
            fn set_muted(&self, _: bool) {}
            fn is_muted(&self) -> bool { false }
            fn set_permission_state(&self, _: u64, _: i32, _: &str, _: i32) {}
            fn read_permission_states(&self) {}
            fn workers_cleared(&self) -> bool { true }
            fn watch_frames(&self) {}
            fn caps(&self) -> EngineCaps {
                EngineCaps {
                    engine: self.engine,
                    check_reload: false,
                    native_mute: false,
                    native_permission_store: false,
                    extensions: ExtensionSupport::Unsupported("no"),
                }
            }
            fn open_world(&self, _: u64) {}
            fn install_world_script(&self, _: crate::browser_js::World, _: &str, _: bool, _: u64) {}
            fn remove_world_script(&self, _: &str) {}
            fn set_world_open(&self, _: bool) {}
            fn eval_in_world(&self, _: Option<FrameId>, _: &str, _: u64) {}
            fn eval_in_world_secret(&self, _: Option<FrameId>, _: &crate::pwm::Secret, _: u64) {}
            fn eval_in_page(&self, _: Option<PageFrameId>, _: &str, _: PageEval, _: u64) {}
            fn list_frames(&self) -> Vec<FrameId> { Vec::new() }
            fn resource_tree(&self, _: u64) {}
            fn read_frame_resource(&self, _: Option<FrameId>, _: &str, _: usize, _: u64) {}
            fn insert_text(&self, _: &str, _: u64) {}
            fn dispatch_key(&self, _: &KeyEvent, _: u64) {}
            fn dispatch_mouse(&self, _: &MouseEvent, _: u64) {}
            fn reset_navigation_history(&self) {}
            fn set_adblock_rules(&self, json: Option<&str>) {
                self.pushed.borrow_mut().push(json.map(str::to_string));
            }
        }

        let wv2 = MockEngine { engine: "WebView2", pushed: RefCell::new(Vec::new()) };
        push_adblock_rules_to_engine(&wv2, Some("[]"));
        push_adblock_rules_to_engine(&wv2, None);
        assert!(wv2.pushed.borrow().is_empty(), "WebView2 must stay on its request path");

        let wk = MockEngine { engine: "WebKit", pushed: RefCell::new(Vec::new()) };
        push_adblock_rules_to_engine(&wk, Some("[1]"));
        push_adblock_rules_to_engine(&wk, None);
        assert_eq!(*wk.pushed.borrow(), vec![Some("[1]".to_string()), None]);
    }
}
