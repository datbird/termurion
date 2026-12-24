//! Asking for a site's permission (milestone 13x6, Task 4). The prompt is a Termurion window, not
//! part of the page (`scripts_alerts`, guarded: no default button, input ignored for a moment).
//!
//! The decisions are pure (`Asks`): requests drained in one tick are grouped, planned
//! (`browser_perms::plan`) and become `Act`s; the `App` methods only gather facts (the saved row,
//! the system switches, the pane's navigation epoch) and carry the acts out. Default deny is
//! total: every request is answered, none is left holding its deferral, and a refusal never
//! reaches the database.

use std::collections::HashMap;

use super::scripts_alerts::{self, Then};
use super::App;
use crate::browser_perms::{self as bp, Decision, PermissionType, Plan, System};
use crate::layout::PaneId;
use crate::perm_queue::{Out, ProfileQueue};
use crate::webhost::{PermAnswer, ViewId};
use crate::platform::browser::NoteReport;

/// Requests that wait behind another open question of the same pane (one prompt at a time per
/// pane); the rest are denied at once.
const LATER_PER_PANE: usize = 4;
const LATER_TOTAL: usize = 32;
/// Requests one open question may hold; the rest are denied at once.
const WAITING_PER_ASK: usize = 16;
/// After a prompt is closed unanswered, the same origin and kind in the same pane is denied
/// without a window for this long (B2): a page cannot re-raise the window by looping.
/// Longest origin a permission question names (two of them and the question fit its 300).
const PROMPT_ORIGIN_CHARS: usize = 120;
/// A granted origin may show one notification this often; a flood from one site is dropped.
const WEB_NOTE_EVERY: std::time::Duration = std::time::Duration::from_secs(2);

/// Milliseconds on a monotonic clock (the cooldown's).
fn now_ms() -> u64 {
    crate::cooldown::mono_ms()
}

/// Per-pane state for the audio and mute work; it lives on the pane, not the view (a remade view
/// keeps it).
#[derive(Default)]
pub(super) struct PaneState {
    pub(super) audio: bp::AudioState,
}

/// One request as the page raised it, with the page's navigation epoch at that moment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Req {
    pub pane: PaneId,
    pub token: u64,
    pub kind: i32,
    pub uri: String,
    pub epoch: u64,
}

/// A request with the facts the plan needs, gathered by the `App`.
#[derive(Clone, Debug)]
pub(super) struct Prep {
    pub req: Req,
    /// A browser pane with a view (a tool, popover or Quick Look view is never asked).
    pub browser: bool,
    pub dev_null: bool,
    /// The frame's normalized origin; None when it cannot be keyed (opaque, malformed).
    pub origin: Option<String>,
    /// The top-level page's normalized origin.
    pub top: Option<String>,
    /// The pane is shown (this window's active tab, not buried or hidden): only then may a window
    /// open for it (B1).
    pub visible: bool,
    /// Saved decisions for the type asked and for CameraAndMicrophone.
    pub saved: Vec<(PermissionType, Decision)>,
}

/// The Windows switches for the two kinds that have one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Systems {
    pub notifications: System,
    pub location: System,
}

impl Systems {
    fn of(&self, t: PermissionType) -> System {
        match t {
            PermissionType::Notification => self.notifications,
            PermissionType::Geolocation => self.location,
            _ => System::Allowed,
        }
    }
}

pub(super) struct Waiter {
    pane: PaneId,
    token: u64,
    epoch: u64,
}

/// One open question.
pub(super) struct Ask {
    pub(super) pane: PaneId,
    pub(super) origin: String,
    /// The origin as the dialog names it ("<origin> on <top origin>" for an iframe).
    shown: String,
    pub(super) kind: PermissionType,
    pub(super) dev_null: bool,
    waiting: Vec<Waiter>,
    /// The window's heading and text, kept to ask again after a park.
    heading: String,
    text: String,
    /// Its pane was hidden when the window would open or when it was answered (final review M4):
    /// no window shows until the pane is shown again.
    parked: bool,
}

/// What the `App` carries out.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Act {
    Answer { pane: PaneId, token: u64, answer: PermAnswer },
    /// A saved grant of a mirrored kind: written into the profile through the store's one write
    /// queue (`perm_queue`), and the request answered only once that write came back.
    Mirror { pane: PaneId, token: u64, epoch: u64, kind: i32, origin: String, answer: PermAnswer },
    /// Open question `id` through the alert path.
    Ask { id: u64, heading: String, text: String },
    /// Question `id` has no page left waiting (it navigated or closed): the window goes, queued or
    /// showing, and nothing is saved.
    Withdraw { id: u64 },
}

/// An answered question: what to save and who waits.
pub(super) struct Settled {
    pub(super) origin: String,
    pub(super) t: PermissionType,
    pub(super) d: Decision,
    pub(super) save: bool,
    pub(super) dev_null: bool,
    waiters: Vec<Waiter>,
}

#[derive(Default)]
pub(super) struct Asks {
    next: u64,
    open: HashMap<u64, Ask>,
    /// Requests the events of this tick raised (`browser_event` only pushes here).
    pub(super) tick: Vec<Req>,
    /// Requests behind another open question of their pane, or for a pane that is not shown, in order.
    later: Vec<Req>,
    /// The clock the cooldown reads (milliseconds; the `App` sets it before each plan).
    pub(super) now_ms: u64,
    /// (pane, origin, type, dev null) -> when the cooldown ends.
    cooldown: crate::cooldown::Cooldown<(PaneId, String, PermissionType, bool)>,
}

fn deny(r: &Req) -> Act {
    Act::Answer { pane: r.pane, token: r.token, answer: PermAnswer::Deny }
}

/// The act for an answer of type `t` on `origin`: an answer that `saves` (a saved Allow of a
/// mirrored kind) is mirrored first, anything else is answered at once.
fn answer_act(pane: PaneId, token: u64, epoch: u64, t: PermissionType, origin: &str, answer: PermAnswer) -> Act {
    match (answer, bp::kinds_of(t).first()) {
        (PermAnswer::State { saves: true, .. }, Some(&kind)) => Act::Mirror { pane, token, epoch, kind, origin: origin.to_string(), answer },
        _ => Act::Answer { pane, token, answer },
    }
}

impl Asks {
    /// Groups, plans and answers `preps` (one drain's requests).
    pub(super) fn plan_flush(&mut self, preps: Vec<Prep>, systems: Systems) -> Vec<Act> {
        let mut acts = Vec::new();
        // (pane, origin) -> the kinds 1 and 2 seen together in this drain.
        let mut media: HashMap<(PaneId, String), Vec<PermissionType>> = HashMap::new();
        for p in &preps {
            if let (true, Some(o), Some(t @ (PermissionType::Camera | PermissionType::Microphone))) = (p.browser, p.origin.as_ref(), bp::from_kind(p.req.kind)) {
                media.entry((p.req.pane, o.clone())).or_default().push(t);
            }
        }
        for p in preps {
            let (Some(origin), true) = (p.origin.clone(), p.browser) else {
                acts.push(deny(&p.req));
                continue;
            };
            let Some(asked) = bp::from_kind(p.req.kind) else {
                acts.push(deny(&p.req));
                continue;
            };
            let t = match media.get(&(p.req.pane, origin.clone())) {
                Some(kinds) if matches!(asked, PermissionType::Camera | PermissionType::Microphone) => bp::group(kinds),
                _ => asked,
            };
            // A frame of another origin gets neither, whatever is saved.
            if matches!(t, PermissionType::Notification | PermissionType::Geolocation) && p.top.as_deref() != Some(origin.as_str()) {
                acts.push(deny(&p.req));
                continue;
            }
            let saved = p.saved.iter().find(|(st, _)| *st == t).map(|(_, d)| *d);
            match bp::plan(Some(t), saved, systems.of(t)) {
                // A saved decision answers; `saves` only for the kinds a page reads synchronously.
                Plan::Answer(d) => acts.push(answer_act(p.req.pane, p.req.token, p.req.epoch, t, &origin, bp::perm_answer(t, d, true))),
                Plan::Deny | Plan::Default => acts.push(deny(&p.req)),
                Plan::Ask(t) => self.ask(p, origin, t, &mut acts),
            }
        }
        acts
    }

    fn ask(&mut self, p: Prep, origin: String, t: PermissionType, acts: &mut Vec<Act>) {
        // Each origin keeps its END in the question (the domain that names it, Task 6 review I2).
        let label = |o: &str| bp::origin_label(o, PROMPT_ORIGIN_CHARS);
        let shown = match &p.top {
            Some(top) if *top != origin => format!("{} on {}", label(&origin), label(top)),
            _ => label(&origin),
        };
        let waiter = Waiter { pane: p.req.pane, token: p.req.token, epoch: p.req.epoch };
        // Closed unanswered a moment ago: no window, no grant (B2).
        if self.cooldown.active(&(p.req.pane, origin.clone(), t, p.dev_null), self.now_ms) {
            acts.push(deny(&p.req));
            return;
        }
        if let Some(a) = self.open.values_mut().find(|a| a.origin == origin && a.kind == t && a.shown == shown && a.dev_null == p.dev_null) {
            if a.waiting.len() < WAITING_PER_ASK {
                a.waiting.push(waiter);
            } else {
                acts.push(deny(&p.req));
            }
            return;
        }
        // One prompt at a time per pane, and none for a pane the person cannot see: the request
        // waits its turn, a bounded number, one per origin so a crowd cannot push another site out.
        if !p.visible || self.open.values().any(|a| a.pane == p.req.pane) {
            let same_origin = |r: &Req| bp::normalize_origin(&r.uri).as_deref() == Some(origin.as_str());
            let mine = self.later.iter().filter(|r| r.pane == p.req.pane);
            if self.later.len() < LATER_TOTAL && mine.clone().count() < LATER_PER_PANE && !mine.clone().any(same_origin) {
                self.later.push(p.req);
            } else {
                acts.push(deny(&p.req));
            }
            return;
        }
        self.next += 1;
        let id = self.next;
        let clean = |s: &str| crate::inert_files::display_text(s, 300, false);
        let text = clean(&t.request_message(&shown));
        let heading = t.dialog_title().to_string();
        self.open.insert(id, Ask { pane: p.req.pane, origin, shown, kind: t, dev_null: p.dev_null, waiting: vec![waiter], heading: heading.clone(), text: text.clone(), parked: false });
        acts.push(Act::Ask { id, heading, text });
    }

    /// Question `id` was answered by button `index` (None: closed, or never shown).
    pub(super) fn answered(&mut self, id: u64, index: Option<usize>) -> Option<Settled> {
        let a = self.open.remove(&id)?;
        let (d, save) = bp::answer_of(index);
        if index.is_none() {
            self.cooldown.start((a.pane, a.origin.clone(), a.kind, a.dev_null), self.now_ms);
        }
        Some(Settled { origin: a.origin, t: a.kind, d, save, dev_null: a.dev_null, waiters: a.waiting })
    }

    /// The pane question `id` was asked for.
    pub(super) fn pane_of(&self, id: u64) -> Option<PaneId> {
        self.open.get(&id).map(|a| a.pane)
    }

    /// Question `id`'s pane is hidden as its window would open or as its answer arrives: it waits,
    /// unanswered and unsaved, with no cooldown, still holding its pane's queue (final review M4).
    pub(super) fn park(&mut self, id: u64) -> bool {
        self.open.get_mut(&id).map(|a| a.parked = true).is_some()
    }

    /// The parked questions whose pane is shown now open again, with the same text.
    pub(super) fn unpark(&mut self, shown: &dyn Fn(PaneId) -> bool) -> Vec<Act> {
        let mut ids: Vec<u64> = self.open.iter().filter(|(_, a)| a.parked && shown(a.pane)).map(|(id, _)| *id).collect();
        ids.sort();
        ids.into_iter()
            .filter_map(|id| {
                let a = self.open.get_mut(&id)?;
                a.parked = false;
                Some(Act::Ask { id, heading: a.heading.clone(), text: a.text.clone() })
            })
            .collect()
    }

    /// The requests that were waiting behind `pane`'s question and can ask now.
    pub(super) fn take_later(&mut self, pane: PaneId) -> Vec<Req> {
        if self.open.values().any(|a| a.pane == pane) {
            return Vec::new();
        }
        let (mine, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.later).into_iter().partition(|r| r.pane == pane);
        self.later = rest;
        mine
    }

    /// Panes whose requests wait in the queue with nothing open for them and that are shown now.
    pub(super) fn ready_panes(&self, shown: &dyn Fn(PaneId) -> bool) -> Vec<PaneId> {
        let mut panes: Vec<PaneId> = self.later.iter().map(|r| r.pane).filter(|p| shown(*p) && !self.open.values().any(|a| a.pane == *p)).collect();
        panes.sort();
        panes.dedup();
        panes
    }

    /// `pane` is closing: its requests are forgotten (the host completes a dropped view's requests
    /// refused). A question nobody waits on any more is withdrawn.
    pub(super) fn pane_gone(&mut self, pane: PaneId) -> Vec<Act> {
        self.later.retain(|r| r.pane != pane);
        for a in self.open.values_mut() {
            a.waiting.retain(|w| w.pane != pane);
        }
        self.tick.retain(|r| r.pane != pane);
        self.withdraw_empty()
    }

    /// A page navigated or a pane went: every waiter whose pane is gone (None) is forgotten, every
    /// one whose page changed (another epoch) is denied, and a question with no waiter left is
    /// withdrawn without saving. Queued requests of a changed page are denied too.
    pub(super) fn dismiss(&mut self, epoch_of: &dyn Fn(PaneId) -> Option<u64>) -> Vec<Act> {
        let mut acts = Vec::new();
        for a in self.open.values_mut() {
            a.waiting.retain(|w| match epoch_of(w.pane) {
                None => false,
                Some(now) if now != w.epoch => {
                    acts.push(Act::Answer { pane: w.pane, token: w.token, answer: PermAnswer::Deny });
                    false
                }
                Some(_) => true,
            });
        }
        let (stale, kept): (Vec<Req>, Vec<Req>) = std::mem::take(&mut self.later).into_iter().partition(|r| epoch_of(r.pane).is_some_and(|now| now != r.epoch));
        self.later = kept;
        acts.extend(stale.iter().map(deny));
        acts.extend(self.withdraw_empty());
        acts
    }

    fn withdraw_empty(&mut self) -> Vec<Act> {
        let mut ids: Vec<u64> = self.open.iter().filter(|(_, a)| a.waiting.is_empty()).map(|(id, _)| *id).collect();
        ids.sort();
        for id in &ids {
            self.open.remove(id);
        }
        ids.into_iter().map(|id| Act::Withdraw { id }).collect()
    }
}

/// The answers for a settled question. `stored` says the decision reached the database (a failed
/// save, a full table, blocks this request: never a grant). `epoch_of` is each pane's current
/// navigation epoch, None when it has no view (nothing to answer: the host refuses on drop).
pub(super) fn settle(s: &Settled, stored: bool, epoch_of: &dyn Fn(PaneId) -> Option<u64>) -> Vec<Act> {
    let failed = s.save && !stored;
    let (d, saved) = if failed { (Decision::Denied, false) } else { (s.d, s.save) };
    let mut acts = Vec::new();
    for w in &s.waiters {
        let Some(now) = epoch_of(w.pane) else { continue };
        // Another page now: the answer was for the one that asked.
        let answer = if now != w.epoch || failed { PermAnswer::Deny } else { bp::perm_answer(s.t, d, saved) };
        acts.push(answer_act(w.pane, w.token, w.epoch, s.t, &s.origin, answer));
    }
    acts
}

impl Settled {
    /// Whether any page that asked is still on the page it asked from.
    pub(super) fn any_live(&self, epoch_of: &dyn Fn(PaneId) -> Option<u64>) -> bool {
        self.waiters.iter().any(|w| epoch_of(w.pane) == Some(w.epoch))
    }
}

/// What a change to the saved permissions of one origin does to WebView2 (Task 5), by value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Op {
    /// The page's Revoke: the row goes, the profile state is reset, pages using the origin reload.
    Revoke(PermissionType),
    /// Revoke all of an origin: the types of the rows it held.
    RevokeAll(Vec<PermissionType>),
    /// The toolbar's Reset: the row goes and the profile state is reset (`BVC:1075-1079`); `granted`
    /// says the row it removed was a Granted one.
    Reset { t: PermissionType, granted: bool },
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Effects {
    pub states: Vec<(i32, String, i32)>,
    pub reload: bool,
}

/// The profile resets and the reload an `Op` on `origin` needs. Only mirrored kinds (3 and 4) are
/// ever reset; media is never mirrored (Task 1). A revoke always reloads; a Reset reloads only when
/// it removed a Granted camera, microphone or location row.
pub(super) fn effects(op: &Op, origin: &str) -> Effects {
    let types: Vec<PermissionType> = match op {
        Op::Revoke(t) | Op::Reset { t, .. } => vec![*t],
        Op::RevokeAll(ts) => ts.clone(),
    };
    let mut states: Vec<(i32, String, i32)> = Vec::new();
    for t in types {
        for &k in bp::kinds_of(t) {
            let e = (k, origin.to_string(), bp::STATE_DEFAULT);
            if !states.contains(&e) {
                states.push(e);
            }
        }
    }
    // A Reset of a Granted camera, microphone or location row stops what runs on it (R13x6-T5d).
    let reload = match op {
        Op::Reset { t, granted } => *granted && matches!(t, PermissionType::Camera | PermissionType::Microphone | PermissionType::CameraAndMicrophone | PermissionType::Geolocation),
        _ => true,
    };
    Effects { states, reload }
}

/// How an `Op` runs through the store's write queue: its profile writes, a reload queued behind
/// them (it runs only once they came back), or a reload at once when there is nothing to write
/// (media is never mirrored, so its pages reload with no wait).
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Steps {
    pub states: Vec<(i32, String, i32)>,
    pub reload_after: Option<String>,
    pub reload_now: bool,
}

pub(super) fn steps(fx: Effects, origin: &str) -> Steps {
    let reload_after = (fx.reload && !fx.states.is_empty()).then(|| origin.to_string());
    Steps { reload_now: fx.reload && fx.states.is_empty(), states: fx.states, reload_after }
}

/// How a pane is brought up to date after a revoke: a main origin that matches reloads at once,
/// every other pane runs the sweep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reload {
    Now,
    Sweep,
}

pub(super) fn reload_plan(panes: &[(PaneId, String)], origin: &str) -> Vec<(PaneId, Reload)> {
    panes
        .iter()
        .map(|(p, url)| (*p, if bp::page_uses_origin(url, None, origin) { Reload::Now } else { Reload::Sweep }))
        .collect()
}

/// How the handler judged a navigation it parked (the `Parked` event's fields).
pub(super) struct ParkedBy {
    pub user: bool,
    pub redirect: bool,
    pub by_termurion: bool,
    pub history: bool,
    pub source: Option<String>,
}

/// Whether a browser pane's own page may load now: never while the launch restores windows, and
/// never before its store's profile permissions were synced from the table (13x6 Task 5 fix: a
/// stale profile grant would otherwise work for the first page with no question and no row).
pub(super) fn page_may_load(restoring: bool, synced: bool) -> bool {
    !restoring && synced
}

/// After EVERY profile read (complete or not), resets for the non-default entries of the kinds the
/// sync never mirrors (0 and 5 to 12): the host denies those kinds whatever the profile says, so a
/// legacy grant from before 13x6 (clipboard read, MIDI, file access, window management) must not
/// stand in the profile where a stored Allow could be honored with no request. It also shrinks a
/// profile over the read's cap (`MAX_PERMISSION_STATES`) so a later read can be complete and the
/// store's pages may load. The Termurion table holds none of those kinds as Granted.
pub(super) fn shrink_for(states: &[(i32, String, i32)]) -> Vec<(i32, String, i32)> {
    let mut out: Vec<(i32, String, i32)> = Vec::new();
    for (kind, origin, state) in states {
        let reset = (*kind, origin.clone(), bp::STATE_DEFAULT);
        if !(1..=4).contains(kind) && *state != bp::STATE_DEFAULT && !out.contains(&reset) {
            out.push(reset);
        }
    }
    out
}

/// The plan for a profile read: the table decides kinds 1 to 4. An unreadable table wants
/// nothing, so no grant of those kinds survives (fail closed).
pub(super) fn sync_for(states: &[(i32, String, i32)], rows_newest_first: Option<&[(String, PermissionType, Decision)]>, workers_cleared: bool) -> Vec<(i32, String, i32)> {
    let wanted = match rows_newest_first {
        Some(rows) => {
            let oldest_first: Vec<_> = rows.iter().rev().cloned().collect();
            bp::mirror_entries(&oldest_first)
        }
        None => Vec::new(),
    };
    // LG1-R: with old service workers not cleared, web notifications are off for the run, so the
    // profile holds no kind-4 entry (an existing one is reset to Default); the table is untouched.
    let wanted: Vec<_> = if workers_cleared { wanted } else { wanted.into_iter().filter(|(k, _, _)| *k != 4).collect() };
    bp::sync_plan(states, &wanted)
}

fn systems_now() -> Systems {
    let p = crate::platform::privacy::read();
    Systems { notifications: bp::notifications_system(p.toast), location: bp::location_system(p.machine.as_deref(), p.user.as_deref(), p.non_packaged.as_deref()) }
}

impl App {
    /// A page asked for a permission: held until `flush_permission_requests` (WebView2 may raise one
    /// camera and microphone request as two events; grouping works across one drain).
    pub(super) fn browser_permission_request(&mut self, pane: PaneId, token: u64, kind: i32, uri: &str) {
        let epoch = self.browser_views.get(&pane).map_or(0, |b| b.reader.epoch);
        self.perm_asks.tick.push(Req { pane, token, kind, uri: uri.to_string(), epoch });
    }

    /// Whether Windows lets desktop programs use `t` (never prompted).
    #[allow(dead_code)] // the flush reads both switches once; Task 5 asks per kind
    pub(super) fn permission_system(&self, t: PermissionType) -> System {
        systems_now().of(t)
    }

    fn perm_prep(&mut self, req: Req) -> Prep {
        let browser = self.is_browser_pane(req.pane) && self.browser_views.get(&req.pane).is_some_and(|b| b.view.is_some());
        let dev_null = self.pane_dev_null(req.pane);
        let origin = bp::from_kind(req.kind).and_then(|_| bp::normalize_origin(&req.uri));
        let top = self.panes.get(&req.pane).and_then(|p| p.browser_io()).and_then(|io| bp::normalize_origin(&io.url));
        let mut saved = Vec::new();
        if let (true, Some(o), Some(asked)) = (browser, origin.as_deref(), bp::from_kind(req.kind)) {
            let mut types = vec![asked];
            if matches!(asked, PermissionType::Camera | PermissionType::Microphone) {
                types.push(PermissionType::CameraAndMicrophone);
            }
            if let Some(db) = self.browser_db(dev_null) {
                for t in types {
                    if let Some(row) = db.get_permission(o, t) {
                        saved.push((t, row.decision));
                    }
                }
            }
        }
        let visible = self.browser_pane_shown(req.pane);
        Prep { req, browser, dev_null, origin, top, saved, visible }
    }

    /// Once per drain: groups, plans and answers the requests the events raised. Requests that
    /// waited for their pane to be shown are planned again once it is.
    pub(super) fn flush_permission_requests(&mut self) {
        let shown: HashMap<PaneId, bool> = self.browser_views.keys().map(|p| (*p, self.browser_pane_shown(*p))).collect();
        for pane in self.perm_asks.ready_panes(&|p| shown.get(&p).copied().unwrap_or(false)) {
            let again = self.perm_asks.take_later(pane);
            self.perm_asks.tick.extend(again);
        }
        // Questions parked while their pane was hidden open again once it is shown (final review M4).
        let unparked = self.perm_asks.unpark(&|p| shown.get(&p).copied().unwrap_or(false));
        self.perm_acts(unparked);
        if self.perm_asks.tick.is_empty() {
            return;
        }
        self.perm_asks.now_ms = now_ms();
        let reqs = std::mem::take(&mut self.perm_asks.tick);
        let preps: Vec<Prep> = reqs.into_iter().map(|r| self.perm_prep(r)).collect();
        // The registry is read only when a notification or location request is among them.
        let systems = if preps.iter().any(|p| matches!(p.req.kind, 3 | 4)) { systems_now() } else { Systems { notifications: System::Allowed, location: System::Allowed } };
        let acts = self.perm_asks.plan_flush(preps, systems);
        self.perm_acts(acts);
    }

    /// A page navigated or a pane closed: questions nobody waits on go, unsaved (B1, I3).
    pub(super) fn browser_permission_dismiss(&mut self) {
        let epochs: HashMap<PaneId, u64> = self.browser_views.iter().filter(|(_, b)| b.view.is_some()).map(|(p, b)| (*p, b.reader.epoch)).collect();
        let acts = self.perm_asks.dismiss(&|p| epochs.get(&p).copied());
        self.perm_acts(acts);
    }

    fn perm_acts(&mut self, acts: Vec<Act>) {
        for act in acts {
            match act {
                Act::Answer { pane, token, answer } => {
                    if let Some(v) = self.browser_views.get(&pane).and_then(|b| b.view.as_ref()) {
                        v.answer_permission(token, answer);
                    }
                }
                Act::Mirror { pane, token, epoch, kind, origin, answer } => {
                    let dev_null = self.pane_dev_null(pane);
                    self.perm_queue(dev_null).mirror_then_answer(kind, &origin, pane, token, epoch, answer);
                    self.perm_pump(dev_null);
                }
                Act::Withdraw { id } => self.browser_permission_withdraw(id),
                Act::Ask { id, heading, text } => {
                    let ask = scripts_alerts::ask(&heading, &text, &[bp::ALLOW, bp::BLOCK], None, crate::warnings::Kind::Persistent, Then::BrowserPermission(id));
                    self.ask_scripts(ask);
                }
            }
        }
    }

    /// Question `ask` was answered (None: closed or never shown, which blocks and saves nothing).
    pub(super) fn browser_permission_answered(&mut self, ask: u64, index: Option<usize>) {
        self.perm_asks.now_ms = now_ms();
        // A button pressed while the pane is hidden (the person moved to another tab) is not an
        // answer about a page they see: the question waits and is asked again when the pane is
        // shown (final review M4). A close still blocks, as before.
        if index.is_some() && !self.browser_permission_pane_shown(ask) && self.perm_asks.park(ask) {
            return;
        }
        let Some(s) = self.perm_asks.answered(ask, index) else { return };
        let epochs: HashMap<PaneId, u64> = self.browser_views.iter().filter(|(_, b)| b.view.is_some()).map(|(p, b)| (*p, b.reader.epoch)).collect();
        // A late click for a page that has gone saves nothing (I3).
        let mut s = s;
        s.save = s.save && s.any_live(&|p| epochs.get(&p).copied());
        let stored = !s.save || self.browser_db(s.dev_null).is_some_and(|db| db.save_permission(&s.origin, s.t, s.d, super::warnings_app::unix_now()));
        let acts = settle(&s, stored, &|p| epochs.get(&p).copied());
        let pane = s.waiters.first().map(|w| w.pane);
        self.perm_acts(acts);
        // The pane's next question, if its requests were waiting behind this one.
        let mut panes: Vec<PaneId> = s.waiters.iter().map(|w| w.pane).collect();
        panes.extend(pane);
        panes.sort();
        panes.dedup();
        for p in panes {
            let again = self.perm_asks.take_later(p);
            self.perm_asks.tick.extend(again);
        }
        self.flush_permission_requests();
    }

    /// The write queue of a store's profile (`dev_null` picks it).
    fn perm_queue(&mut self, dev_null: bool) -> &mut ProfileQueue {
        &mut self.perm_queues[usize::from(dev_null)]
    }

    /// Any live view of the store (`dev_null` picks it): where profile calls go. The lowest pane id
    /// wins, so the choice does not hop between views.
    fn store_view_id(&self, dev_null: bool) -> Option<ViewId> {
        let mut views: Vec<(PaneId, ViewId)> = self
            .browser_views
            .iter()
            .filter(|(p, b)| b.view.is_some() && self.pane_dev_null(**p) == dev_null)
            .map(|(p, b)| (*p, b.id))
            .collect();
        views.sort();
        views.first().map(|(_, v)| *v)
    }

    fn view_of_id(&self, view: ViewId) -> Option<&crate::platform::browser::WebView> {
        self.browser_views.values().find(|b| b.id == view).and_then(|b| b.view.as_ref())
    }

    /// Runs the store's write queue as far as it goes: answers and reloads at its head, then the
    /// next write or read on a live view of the store (none live: it waits for the next view).
    pub(super) fn perm_pump(&mut self, dev_null: bool) {
        loop {
            let view = self.store_view_id(dev_null);
            let outs = self.perm_queue(dev_null).step(view);
            if outs.is_empty() {
                return;
            }
            self.perm_outs(dev_null, outs);
        }
    }

    fn perm_outs(&mut self, dev_null: bool, outs: Vec<Out>) {
        for out in outs {
            match out {
                Out::Write { view, seq, kind, origin, state } => match self.view_of_id(view) {
                    Some(v) => v.set_permission_state(seq, kind, &origin, state),
                    None => {
                        let more = self.perm_queue(dev_null).view_gone(view);
                        self.perm_outs(dev_null, more);
                    }
                },
                Out::Read { view } => match self.view_of_id(view) {
                    Some(v) => v.read_permission_states(),
                    None => {
                        let more = self.perm_queue(dev_null).view_gone(view);
                        self.perm_outs(dev_null, more);
                    }
                },
                // The page that asked must still be the page it asked from.
                Out::Answer { pane, token, epoch, answer } => {
                    if let Some(b) = self.browser_views.get(&pane) {
                        let answer = if b.reader.epoch == epoch { answer } else { PermAnswer::Deny };
                        if let Some(v) = &b.view {
                            v.answer_permission(token, answer);
                        }
                    }
                }
                Out::Reload { origin } => self.reload_panes_using(dev_null, &origin),
                Out::Synced => self.browser_release_waiting_loads(Some(dev_null)),
                Out::GaveUp => {
                    crate::dlog!("webhost: the profile permission sync gave up after {} tries; pages wait for the next view", crate::perm_queue::SYNC_TRIES);
                    self.banners.set("window", "Browser pages are waiting: Termurion could not check this browser's site permissions. Open the page again to retry.");
                }
            }
        }
    }

    /// Whether `pane`'s store has synced its profile permissions from the table (its pages may load).
    pub(super) fn perm_synced(&self, pane: PaneId) -> bool {
        self.perm_queues[usize::from(self.pane_dev_null(pane))].synced()
    }

    /// A profile write came back (`Event::PermissionWritten`).
    pub(super) fn perm_written(&mut self, pane: PaneId, view: ViewId, seq: u64, ok: bool) {
        let dev_null = self.pane_dev_null(pane);
        let outs = self.perm_queue(dev_null).written(view, seq, ok);
        self.perm_outs(dev_null, outs);
        self.perm_pump(dev_null);
    }

    /// A web view went away: what its profile queue had in flight on it is sent again elsewhere.
    pub(super) fn perm_view_gone(&mut self, view: ViewId) {
        for dev_null in [false, true] {
            let outs = self.perm_queue(dev_null).view_gone(view);
            self.perm_outs(dev_null, outs);
            self.perm_pump(dev_null);
        }
    }

    /// The store's environment was lost: its queue goes (held answers are refused).
    pub(super) fn perm_store_lost(&mut self, dev_null: bool) {
        let outs = self.perm_queue(dev_null).lost();
        self.perm_outs(dev_null, outs);
    }

    /// At each view of a store: starts its sync unless it runs or is done (`perm_queue::Sync`).
    /// Nothing is stored by WebView2 itself, so what the profile holds from an earlier run is stale
    /// until a complete read's plan has rewritten it from the table.
    pub(super) fn sync_permission_states(&mut self, dev_null: bool) {
        self.perm_queue(dev_null).sync();
        self.perm_pump(dev_null);
    }

    /// The profile's non-default states arrived: the table decides kinds 1 to 4, and the plan goes
    /// through the queue ahead of anything asked after the read. The sync is done only when a
    /// COMPLETE read's plan has landed; an incomplete read fails closed: what was read is
    /// rewritten the same way and the profile is read again, a bounded number of times.
    pub(super) fn permission_states_read(&mut self, pane: PaneId, view: ViewId, states: &[(i32, String, i32)], complete: bool, workers_cleared: bool) {
        let dev_null = self.pane_dev_null(pane);
        let rows: Option<Vec<_>> = self.browser_db(dev_null).map(|db| db.all_permissions().into_iter().map(|r| (r.origin, r.kind, r.decision)).collect());
        let mut plan = sync_for(states, rows.as_deref(), workers_cleared);
        plan.extend(shrink_for(states));
        let Some(outs) = self.perm_queue(dev_null).read_answer(view, plan, complete) else { return };
        if !complete {
            crate::dlog!("webhost: the profile read was incomplete ({} states); read again", states.len());
        }
        self.perm_outs(dev_null, outs);
        self.perm_pump(dev_null);
    }

    /// A revoke or reset: a new generation in the store's queue, its resets, and the reload of
    /// the pages using the origin only once those resets came back (a page reloaded earlier could
    /// read the old state and keep it).
    fn apply_op(&mut self, dev_null: bool, origin: &str, op: Op) {
        let st = steps(effects(&op, origin), origin);
        self.perm_queue(dev_null).revoke(st.states, st.reload_after);
        self.perm_pump(dev_null);
        if st.reload_now {
            self.reload_panes_using(dev_null, origin);
        }
    }

    /// An operation the permissions page asked for (Task 9), through the one write queue, and only
    /// when the pane's own main-frame URL (WebView2's `Source`, kept in `BrowserIo.url`) is the page.
    /// The operation is already typed by `browser_pages::route`; nothing from the message is read here.
    /// Whether it acted: the page shows "revoked" only then (iTerm2 confirms on success, `BPVH:163-183`).
    pub(super) fn permission_page_op(&mut self, pane: PaneId, dev_null: bool, op: crate::browser_pages::PermissionOp) -> bool {
        use crate::browser_pages::PermissionOp;
        let url = self.panes.get(&pane).and_then(|p| p.browser_io()).map(|io| io.url.clone()).unwrap_or_default();
        if !bp::page_message_allowed(&url, None) {
            return false;
        }
        match op {
            PermissionOp::Revoke { origin, kind } => self.revoke_permission(dev_null, &origin, kind),
            PermissionOp::RevokeAll { origin } => self.revoke_all_permissions(dev_null, &origin),
            PermissionOp::ClearAll => {
                let Some(db) = self.browser_db(dev_null) else { return false };
                let origins = bp::clear_origins(&db.all_permissions());
                for origin in origins {
                    self.revoke_all_permissions(dev_null, &origin);
                }
                true
            }
        }
    }

    /// The page's Revoke: the row goes, the profile state is reset, and every pane using the origin reloads.
    pub(super) fn revoke_permission(&mut self, dev_null: bool, origin: &str, t: PermissionType) -> bool {
        let Some(db) = self.browser_db(dev_null) else { return false };
        db.revoke_permission(origin, t);
        self.apply_op(dev_null, origin, Op::Revoke(t));
        if t == PermissionType::Notification {
            self.drop_origin_note(origin);
        }
        true
    }

    /// Revoke all of an origin: every row goes, each saved mirrored kind is reset, panes reload.
    pub(super) fn revoke_all_permissions(&mut self, dev_null: bool, origin: &str) -> bool {
        let Some(db) = self.browser_db(dev_null) else { return false };
        let types: Vec<PermissionType> = db.permissions_for_origin(origin).into_iter().map(|r| r.kind).collect();
        db.revoke_all_permissions(origin);
        let note = types.contains(&PermissionType::Notification);
        self.apply_op(dev_null, origin, Op::RevokeAll(types));
        if note {
            self.drop_origin_note(origin);
        }
        true
    }

    /// The toolbar's Reset: the row goes and the profile state is reset; the pages using the origin
    /// reload when the row was a Granted camera, microphone or location one (R13x6-T5d).
    pub(super) fn reset_permission(&mut self, dev_null: bool, origin: &str, t: PermissionType) {
        let Some(db) = self.browser_db(dev_null) else { return };
        let granted = db.get_permission(origin, t).is_some_and(|r| r.decision == Decision::Granted);
        db.reset_permission(origin, t);
        self.apply_op(dev_null, origin, Op::Reset { t, granted });
        if t == PermissionType::Notification {
            self.drop_origin_note(origin);
        }
    }

    /// A revoked or reset Notification row: the origin's notification on the balloon goes too (Task 6
    /// review minor 3, final review M1), whichever of Reset, Revoke, Revoke All or Clear All did it.
    fn drop_origin_note(&mut self, origin: &str) {
        for gone in self.web_note.take_origin(origin) {
            crate::platform::notify::clear_shown(gone.shown_at);
            self.note_report(gone.pane, gone.token, NoteReport::Closed);
        }
    }

    /// iTerm2's revocation sweep (`BPM:230-241`, `BM:518-586`): a pane whose main origin matches
    /// reloads at once, every other pane of the store asks the page for its frames' and resources'
    /// origins (isolated world) and reloads on a match; a failed script compares the main origin
    /// only, and an unacceptable answer (over a cap) reloads the pane (`bp::sweep_reloads`).
    pub(super) fn reload_panes_using(&mut self, dev_null: bool, origin: &str) {
        let panes: Vec<(PaneId, String)> = self
            .browser_views
            .iter()
            .filter(|(p, b)| b.view.is_some() && self.pane_dev_null(**p) == dev_null)
            .filter_map(|(p, _)| self.panes.get(p).and_then(|pn| pn.browser_io()).map(|io| (*p, io.url.clone())))
            .collect();
        let body = format!("return ({});", bp::check_iframe_origins_js().trim_end().trim_end_matches(';'));
        for (pane, how) in reload_plan(&panes, origin) {
            match how {
                Reload::Now => self.reload_browser_view(pane),
                Reload::Sweep => {
                    let origin = origin.to_string();
                    self.browser_js_call(
                        pane,
                        &body,
                        serde_json::json!({}),
                        Box::new(move |app, pane, r| {
                            // A failed script compares the main origin only; an answer over a cap
                            // or of the wrong shape reloads the whole pane (fail closed).
                            let url = app.panes.get(&pane).and_then(|p| p.browser_io()).map(|io| io.url.clone()).unwrap_or_default();
                            if bp::sweep_reloads(&url, r.as_ref().map_err(|_| ()), &origin) {
                                app.reload_browser_view(pane);
                            }
                        }),
                    );
                }
            }
        }
    }

    /// Every reload of a browser pane (a revoke's, the toolbar's, a recovery's) goes through the
    /// sync gate, like a first navigation: while the store's profile may disagree with the Termurion
    /// table (`page_may_load`), the page does not reload into a stale grant. It is parked and the
    /// pane goes blank until the sync lands (`Out::Synced` loads it); a sync that gives up leaves it
    /// blank with the banner (fail closed).
    pub(super) fn reload_browser_view(&mut self, pane: PaneId) {
        if page_may_load(self.browser_restoring(), self.perm_synced(pane)) {
            if let Some(v) = self.browser_views.get(&pane).and_then(|b| b.view.as_ref()) {
                v.reload();
            }
            return;
        }
        self.browser_park_page(pane);
    }

    /// The flag a store's views read in the one NavigationStarting handler: true while synced.
    pub(super) fn perm_gate(&self, dev_null: bool) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        self.perm_queues[usize::from(dev_null)].gate()
    }

    /// The handler cancelled a main-frame navigation of an unsynced store (a history step, a native
    /// reload key, a page's own navigation) and sent its TARGET. The page on screen stays; the
    /// target waits in `restore_load` and loads, as a new navigation with no blank entry, when the
    /// sync lands (`browser_release_waiting_loads`). A cancelled history step leaves no expectation.
    pub(super) fn browser_navigation_parked(&mut self, pane: PaneId, url: &str, from: ParkedBy) {
        let dev_null = self.pane_dev_null(pane);
        let person = from.by_termurion || from.user || from.history;
        if let Some(bv) = self.browser_views.get_mut(&pane) {
            // A web page's navigation never replaces what the person is waiting for.
            let waiting_for_person = bv.world.restore_load.is_some() && bv.world.restore_from.is_none();
            if person || !waiting_for_person {
                bv.bar.nav.forget_expected();
                bv.bar.transition = None;
                bv.world.restore_load = Some(url.to_string());
                // Termurion's own load keeps its own judgment; a page's is judged again as the page's.
                bv.world.restore_from = (!from.by_termurion).then_some(crate::browser_restore::ParkedFrom { user: from.user, redirect: from.redirect, source: from.source });
            }
        }
        // A sync that gave up starts over, for a person's act only (a page cannot keep it retrying).
        if person {
            self.sync_permission_states(dev_null);
        }
    }

    /// The toolbar's Reload (a person's act): while the store is unsynced the page stays and the
    /// handler parks the reload, with no blank entry; the sync starts over if it gave up. Every other
    /// reload (a revoke's, a recovery) blanks the page (`reload_browser_view`).
    pub(super) fn reload_browser_view_by_person(&mut self, pane: PaneId) {
        if self.browser_restoring() {
            return self.reload_browser_view(pane);
        }
        if let Some(v) = self.browser_views.get(&pane).and_then(|b| b.view.as_ref()) {
            v.reload();
        }
        if !self.perm_synced(pane) {
            let dev_null = self.pane_dev_null(pane);
            self.sync_permission_states(dev_null);
        }
    }

    /// Blanks the pane and keeps its URL for the sync's end (`browser_release_waiting_loads`).
    fn browser_park_page(&mut self, pane: PaneId) {
        let url = self.panes.get(&pane).and_then(|p| p.browser_io()).map(|io| io.url.clone()).filter(|u| !u.is_empty());
        if let (Some(url), Some(bv)) = (url, self.browser_views.get_mut(&pane)) {
            if bv.world.restore_load.is_none() {
                bv.world.restore_load = Some(url);
            }
            if let Some(v) = &bv.view {
                v.navigate_termurion("about:blank");
            }
        }
        // A sync that gave up starts over.
        let dev_null = self.pane_dev_null(pane);
        self.sync_permission_states(dev_null);
    }

    /// A browser pane is closing: its requests are forgotten.
    pub(super) fn browser_permission_pane_gone(&mut self, pane: PaneId) {
        let acts = self.perm_asks.pane_gone(pane);
        self.perm_acts(acts);
    }

    /// A page's notification (13x6 Task 6). The database decides, not the page: only an origin with a
    /// saved Granted notifications row is shown, anything else is released without a sound. It
    /// goes through the one alert path (`post_alert`, `AlertKind::Web`), labelled with its origin.
    pub(super) fn browser_notification(&mut self, pane: PaneId, token: u64, origin: &str, title: &str, body: &str) {
        let origin = bp::normalize_origin(origin);
        let top = self.panes.get(&pane).and_then(|p| p.browser_io()).and_then(|io| bp::normalize_origin(&io.url));
        let allowed = origin.as_deref().filter(|_| self.is_browser_pane(pane)).is_some_and(|o| bp::note_allowed(self.saved_notification(pane, o), o, top.as_deref()));
        let (Some(origin), true) = (origin, allowed) else { return self.note_report(pane, token, NoteReport::Release) };
        // A granted site is still rate limited: one notification an origin every few seconds.
        if !self.web_note_limits.allow(origin.clone(), std::time::Instant::now(), WEB_NOTE_EVERY) {
            return self.note_report(pane, token, NoteReport::Release);
        }
        let kind = crate::alerts::AlertKind::Web { origin: origin.clone(), title: title.to_string(), body: body.to_string() };
        if self.post_alert(pane, kind) {
            // `post_alert` took the balloon from any older web notification; this one is on screen now.
            let gone = self.web_note.shown(pane, token, &origin, crate::platform::notify::shown_count(), crate::platform::notify::KEEPS_OLDER);
            self.note_report(pane, token, NoteReport::Shown);
            // Past the page's limit the oldest is forgotten and leaves the screen (no close event).
            for gone in gone {
                crate::platform::notify::clear_shown(gone.shown_at);
                self.note_report(gone.pane, gone.token, NoteReport::Release);
            }
        } else {
            self.note_report(pane, token, NoteReport::Release);
        }
    }

    /// The page closed its notification: honored only for the one on screen, from an origin that is
    /// still granted (`BNH:58-62`).
    pub(super) fn browser_notification_closed(&mut self, pane: PaneId, token: u64) {
        let Some(origin) = self.web_note.origin_of(pane, token).map(str::to_string) else { return };
        if !bp::close_honored(self.saved_notification(pane, &origin)) {
            return;
        }
        // Only its own: anything else shown is not the page's to clear (Task 6 I1).
        if let Some(gone) = self.web_note.close(pane, token) {
            crate::platform::notify::clear_shown(gone.shown_at);
        }
        self.note_report(pane, token, NoteReport::Closed);
    }

    /// Another alert took the balloon: the web notification on it, if any, is reported closed.
    pub(super) fn web_note_replaced(&mut self) {
        if crate::platform::notify::KEEPS_OLDER {
            return;
        }
        for gone in self.web_note.take_all() {
            self.note_report(gone.pane, gone.token, NoteReport::Closed);
        }
    }

    /// A click on the banner shown as `shown`: the page's own click handler runs, once (iTerm2
    /// 32127a1f9). The session is revealed by the alert's click, as any other.
    pub(super) fn web_note_clicked(&mut self, shown: u64) {
        let Some((gone, origin)) = self.web_note.click(shown) else { return };
        crate::platform::notify::clear_shown(gone.shown_at);
        self.in_pane_window(gone.pane, |a| {
            if bp::show_notification(a.saved_notification(gone.pane, &origin)) {
                a.note_report(gone.pane, gone.token, NoteReport::Clicked);
            }
            a.note_report(gone.pane, gone.token, NoteReport::Release);
        });
    }

    /// The app quits: no page's banner stays to be clicked.
    pub(super) fn web_notes_cleared_on_exit(&mut self) {
        let shown: Vec<u64> = self.web_note.take_all().iter().map(|g| g.shown_at).collect();
        crate::platform::notify::clear_on_exit(&shown);
    }

    /// A navigation or a closed pane: that pane's notifications go.
    pub(super) fn browser_web_note_dropped(&mut self, pane: PaneId) {
        for gone in self.web_note.take_pane(pane) {
            crate::platform::notify::clear_shown(gone.shown_at);
            self.note_report(gone.pane, gone.token, NoteReport::Closed);
        }
    }

    fn saved_notification(&mut self, pane: PaneId, origin: &str) -> Option<Decision> {
        let dev_null = self.pane_dev_null(pane);
        self.browser_db(dev_null)?.get_permission(origin, PermissionType::Notification).map(|r| r.decision)
    }

    fn note_report(&self, pane: PaneId, token: u64, r: NoteReport) {
        if let Some(v) = self.browser_views.get(&pane).and_then(|b| b.view.as_ref()) {
            v.notification_report(token, r);
        }
    }

    /// Takes question `id` away: queued, or showing (its window closes with no answer).
    fn browser_permission_withdraw(&mut self, id: u64) {
        let is = |t: &Then| matches!(t, Then::BrowserPermission(i) if *i == id);
        self.alert_drop_queued(is);
        if self.scripts_alert.as_ref().is_some_and(|(_, a)| is(&a.then)) {
            self.scripts_alert = None;
        }
    }

    /// Whether question `ask`'s pane is shown now (false for a question no longer open).
    pub(super) fn browser_permission_pane_shown(&self, ask: u64) -> bool {
        self.perm_asks.pane_of(ask).is_some_and(|p| self.browser_pane_shown(p))
    }

    /// The queued window of question `ask` is about to open: when its pane is hidden now, the
    /// question parks instead (no window) and opens when the pane is shown (final review M4).
    pub(super) fn browser_permission_may_open(&mut self, ask: u64) -> bool {
        if self.perm_asks.pane_of(ask).is_none() || self.browser_permission_pane_shown(ask) {
            return true;
        }
        !self.perm_asks.park(ask)
    }

    /// Whether pane `pane` is shown to the person: this window's active tab, in a layout (not buried
    /// or a hidden peer).
    fn browser_pane_shown(&self, pane: PaneId) -> bool {
        self.browser_pane_visible(pane)
    }
}

/// Audio muting (Task 7). The state is `bp::AudioState` on the pane; the engine's play events and
/// the person's answers are the only inputs (a page cannot unmute itself: nothing a page sends
/// reaches here).
impl App {
    fn saved_audio(&mut self, pane: PaneId, url: &str) -> Option<Decision> {
        let origin = bp::normalize_origin(url)?;
        let dev_null = self.pane_dev_null(pane);
        self.browser_db(dev_null)?.get_permission(&origin, PermissionType::AudioPlayback).map(|r| r.decision)
    }

    fn browser_set_muted(&mut self, pane: PaneId, on: bool) {
        if let Some(v) = self.browser_views.get(&pane).and_then(|b| b.view.as_ref()) {
            v.set_muted(on);
        }
    }

    /// A main-frame navigation began (called from the one `Starting` dispatch, after it has left
    /// the isolated world's own navigations alone): the page is muted unless its origin is allowed,
    /// both ways, and a new document (not a redirect) resets the state (`BM:1255-1256`).
    pub(super) fn browser_navigation_starting(&mut self, pane: PaneId, url: &str, redirect: bool) {
        let saved = self.saved_audio(pane, url);
        let Some(bv) = self.browser_views.get_mut(&pane) else { return };
        let on = bv.perms.audio.starting(redirect, saved);
        self.browser_set_muted(pane, on);
    }

    /// A view was made (first, or remade): it starts unmuted, so the pane's page is muted now unless
    /// its origin is allowed, before the first `Starting`.
    pub(super) fn browser_audio_created(&mut self, pane: PaneId) {
        let Some(url) = self.panes.get(&pane).and_then(|p| p.browser_io()).map(|io| io.url.clone()) else { return };
        let saved = self.saved_audio(pane, &url);
        self.browser_set_muted(pane, bp::premute(saved));
    }

    /// The document started or stopped playing (the engine's state, `IsDocumentPlayingAudio`).
    /// A pause does nothing (`BAH:67-69`).
    pub(super) fn browser_audio_playing(&mut self, pane: PaneId, playing: bool) {
        if !playing {
            return;
        }
        let Some(url) = self.panes.get(&pane).and_then(|p| p.browser_io()).map(|io| io.url.clone()) else { return };
        let saved = self.saved_audio(pane, &url);
        let muted = self.browser_views.get(&pane).and_then(|b| b.view.as_ref()).is_some_and(|v| v.is_muted());
        let Some(bv) = self.browser_views.get_mut(&pane) else { return };
        let (set, ask) = bv.perms.audio.playing(saved, muted);
        let epoch = bv.perms.audio.epoch;
        if let Some(on) = set {
            self.browser_set_muted(pane, on);
        }
        // An origin that cannot be keyed (opaque) has nothing to remember: muted, not asked.
        let (true, Some(origin)) = (ask, bp::normalize_origin(&url)) else { return };
        let asked = origin.clone();
        let asked_url = url.clone();
        self.browser_announce(pane, &bp::audio_bar_id(&origin), &bp::audio_prompt(&origin), &bp::AUDIO_BUTTONS, Box::new(move |app, pane, index| {
            app.browser_audio_answered(pane, asked, asked_url, epoch, bp::AudioAnswer::parse(index));
        }));
    }

    /// The bar's answer (`BM:2098-2122`). The save happens whatever the page did since; unmuting
    /// and ending the question concern only the page that was asked (`bp::AudioState::answered`).
    pub(super) fn browser_audio_answered(&mut self, pane: PaneId, origin: String, url: String, epoch: u64, answer: bp::AudioAnswer) {
        let now = self.panes.get(&pane).and_then(|p| p.browser_io()).map(|io| io.url.clone()).unwrap_or_default();
        let same_origin = bp::normalize_origin(&now).as_deref() == Some(origin.as_str());
        let Some(bv) = self.browser_views.get_mut(&pane) else { return };
        let out = bv.perms.audio.answered(epoch, now == url, same_origin, answer);
        if let Some(d) = out.save {
            let dev_null = self.pane_dev_null(pane);
            if let Some(db) = self.browser_db(dev_null) {
                let _ = db.save_permission(&origin, PermissionType::AudioPlayback, d, super::warnings_app::unix_now());
            }
        }
        if out.unmute {
            self.browser_set_muted(pane, false);
        }
    }

    /// A pick of the toolbar menu's site rows, `label` being the id after the pane. Only a pick
    /// from the menu built for `pane` counts; the person chose it, a page cannot reach it.
    pub(super) fn browser_perm_menu_picked_in(&mut self, pane: PaneId, label: &str) -> bool {
        if bp::menu_pick(label).is_none() {
            return false;
        }
        if self.perm_menu.as_ref().is_some_and(|(p, _)| *p == pane) {
            self.browser_perm_menu_picked(label);
        }
        true
    }

    /// The toolbar's Reset and Unmute (`BT:397-409`): Reset goes through `reset_permission` (the
    /// one serialized write queue, then the reloads), for the origin the menu was built for.
    pub(super) fn browser_perm_menu_picked(&mut self, id: &str) -> bool {
        let Some(pick) = bp::menu_pick(id) else { return false };
        let Some((pane, origin)) = self.perm_menu.clone() else { return true };
        match pick {
            bp::MenuPick::Reset(t) => {
                let dev_null = self.pane_dev_null(pane);
                self.reset_permission(dev_null, &origin, t);
            }
            bp::MenuPick::Unmute => self.browser_unmute(pane),
        }
        true
    }

    /// "Unmute Current Page" (`BM:594-600`).
    pub(super) fn browser_unmute(&mut self, pane: PaneId) {
        if let Some(bv) = self.browser_views.get_mut(&pane) {
            bv.perms.audio.unmute();
        }
        self.browser_set_muted(pane, false);
    }

    /// Whether Termurion muted the current page on a play event (`currentPageIsMuted`, `BM:590-592`).
    pub(super) fn browser_page_muted(&self, pane: PaneId) -> bool {
        self.browser_views.get(&pane).is_some_and(|b| b.perms.audio.muted_by_us)
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use PermissionType::*;

    const SYS: Systems = Systems { notifications: System::Allowed, location: System::Allowed };

    fn req(pane: PaneId, token: u64, kind: i32, uri: &str) -> Req {
        Req { pane, token, kind, uri: uri.into(), epoch: 7 }
    }

    fn prep(r: Req, saved: &[(PermissionType, Decision)]) -> Prep {
        let origin = if bp::from_kind(r.kind).is_some() { bp::normalize_origin(&r.uri) } else { None };
        // Notifications (4) and location (3) are asked by the page's own origin only.
        let top = if matches!(r.kind, 3 | 4) { origin.clone() } else { Some("https://a.b".into()) };
        Prep { origin, top, req: r, browser: true, dev_null: false, saved: saved.to_vec(), visible: true }
    }

    fn asked(acts: &[Act]) -> Vec<(u64, String, String)> {
        acts.iter().filter_map(|a| if let Act::Ask { id, heading, text } = a { Some((*id, heading.clone(), text.clone())) } else { None }).collect()
    }

    fn answers(acts: &[Act]) -> Vec<(u64, PermAnswer)> {
        acts.iter()
            .filter_map(|a| match a {
                Act::Answer { token, answer, .. } | Act::Mirror { token, answer, .. } => Some((*token, *answer)),
                _ => None,
            })
            .collect()
    }

    fn alive(_: PaneId) -> Option<u64> {
        Some(7)
    }

    #[test]
    fn site_menu_picks_follow_iterm2() {
        let me = include_str!("browser_perms_app.rs");
        let prod = me.split("\n#[cfg(test)]\nmod tests").next().unwrap();
        let pick = &prod[prod.find("pub(super) fn browser_perm_menu_picked(").unwrap()..prod.find("/// \"Unmute Current Page\"").unwrap()];
        assert!(pick.contains("let Some(pick) = bp::menu_pick(id) else { return false }"), "an unknown id answers false and changes nothing");
        assert!(pick.contains("self.reset_permission(dev_null, &origin, t)"), "Reset goes through the one write path, for the origin the menu was built for");
        assert!(pick.contains("self.browser_unmute(pane)"));
        assert!(!pick.contains("db.") && !pick.contains("perm_queue"), "no second write path");
        let inn = &prod[prod.find("pub(super) fn browser_perm_menu_picked_in(").unwrap()..prod.find("pub(super) fn browser_perm_menu_picked(").unwrap()];
        assert!(inn.contains("*p == pane"), "a pick counts only from the menu built for that pane");
        let app = include_str!("browser_app.rs");
        let picked = &app[app.find("pub(super) fn browser_menu_picked(").unwrap()..];
        assert!(picked.find("browser_perm_menu_picked_in(pane, label)").unwrap() < picked.find("\"Add Bookmark\"").unwrap(), "the site rows are tried first");
        let site = &app[app.find("fn browser_site_menu(").unwrap()..];
        assert!(site[..1500].contains("normalize_origin(&io.url)") && site[..1500].contains("menu_origin_line"), "the menu names the normalized origin");
        let close = &app[app.find("pub(super) fn close_browser_view(").unwrap()..];
        assert!(close[..400].contains("self.perm_menu = None"));
    }

    #[test]
    fn browser_permission_flow_follows_iterm2() {
        let mut asks = Asks::default();
        let p: PaneId = 1;
        let acts = asks.plan_flush(vec![prep(req(p, 1, 4, "https://a.b/x"), &[])], SYS);
        let q = asked(&acts);
        assert_eq!(q.len(), 1);
        assert_eq!((q[0].1.as_str(), q[0].2.as_str()), ("Allow Notifications", "The website https://a.b wants to send you notifications."));
        // The same origin and kind while it is open waits for it: no second question.
        let acts = asks.plan_flush(vec![prep(req(p, 2, 4, "https://a.b/y"), &[])], SYS);
        assert!(acts.is_empty());
        let s = asks.answered(q[0].0, Some(0)).unwrap();
        assert_eq!((s.origin.as_str(), s.t, s.d, s.save), ("https://a.b", Notification, Decision::Granted, true));
        let acts = settle(&s, true, &alive);
        assert_eq!(answers(&acts), vec![(1, PermAnswer::State { state: 1, saves: true }), (2, PermAnswer::State { state: 1, saves: true })]);
        // A saved Denied answers at once, with no question.
        let acts = asks.plan_flush(vec![prep(req(p, 3, 4, "https://a.b/"), &[(Notification, Decision::Denied)])], SYS);
        assert_eq!(answers(&acts), vec![(3, PermAnswer::State { state: 2, saves: false })], "a Deny is never mirrored into the profile");
        assert!(asked(&acts).is_empty());
        // Camera (2) and Microphone (1) drained together: one question for both.
        let acts = asks.plan_flush(vec![prep(req(2, 4, 2, "https://c.d/"), &[]), prep(req(2, 5, 1, "https://c.d/"), &[])], SYS);
        let q = asked(&acts);
        assert_eq!(q.len(), 1);
        assert_eq!(q[0].1, "Allow Camera and Microphone");
        let s = asks.answered(q[0].0, Some(0)).unwrap();
        assert_eq!(s.t, CameraAndMicrophone);
        let both = settle(&s, true, &alive);
        assert_eq!(answers(&both), vec![(4, PermAnswer::State { state: 1, saves: false }), (5, PermAnswer::State { state: 1, saves: false })]);
        // With a flush between them they ask twice.
        let mut asks = Asks::default();
        let a = asks.plan_flush(vec![prep(req(3, 6, 2, "https://c.d/"), &[])], SYS);
        let b = asks.plan_flush(vec![prep(req(4, 7, 1, "https://c.d/"), &[])], SYS);
        assert_eq!((asked(&a)[0].1.as_str(), asked(&b)[0].1.as_str()), ("Allow Camera", "Allow Microphone"));
        // A saved CameraAndMicrophone row does not answer a Camera request (exact type).
        let mut asks = Asks::default();
        let acts = asks.plan_flush(vec![prep(req(5, 8, 2, "https://c.d/"), &[(CameraAndMicrophone, Decision::Granted)])], SYS);
        assert_eq!(asked(&acts)[0].1, "Allow Camera");
        // An opaque origin is denied with no question.
        let acts = asks.plan_flush(vec![prep(req(6, 9, 4, "data:text/html,x"), &[])], SYS);
        assert_eq!(answers(&acts), vec![(9, PermAnswer::Deny)]);
        assert!(asked(&acts).is_empty());
        // Notifications off in Windows: denied, no question.
        let off = Systems { notifications: System::Denied, location: System::Allowed };
        let acts = asks.plan_flush(vec![prep(req(7, 10, 4, "https://a.b/"), &[])], off);
        assert_eq!(answers(&acts), vec![(10, PermAnswer::Deny)]);
    }

    #[test]
    fn the_permission_cooldown_is_the_shared_bounded_one() {
        let mut asks = Asks::default();
        for n in 0..(crate::cooldown::KEPT as u64 + 40) {
            let q = asked(&asks.plan_flush(vec![prep(req(1, n * 2, 4, &format!("https://h{n}.example/")), &[])], SYS));
            assert_eq!(q.len(), 1);
            asks.answered(q[0].0, None).unwrap();
            assert!(asks.cooldown.len() <= crate::cooldown::KEPT);
        }
        let src = include_str!("browser_perms_app.rs");
        assert!(!src.contains(&format!("const {}", "COOLDOWNS_KEPT")), "one cooldown owner");
    }

    #[test]
    fn closed_permission_alert_blocks_and_saves_nothing() {
        let mut asks = Asks::default();
        let p: PaneId = 1;
        let q = asked(&asks.plan_flush(vec![prep(req(p, 1, 4, "https://a.b/"), &[]), prep(req(p, 2, 4, "https://a.b/"), &[])], SYS));
        assert_eq!(q.len(), 1);
        let s = asks.answered(q[0].0, None).unwrap();
        assert!(!s.save, "a closed window saves nothing");
        let acts = settle(&s, true, &alive);
        assert_eq!(answers(&acts), vec![(1, PermAnswer::State { state: 2, saves: false }), (2, PermAnswer::State { state: 2, saves: false })], "both once, no third");
        assert!(asks.answered(q[0].0, None).is_none(), "an answered question answers once");
        // Within 60 s the same origin and kind in the same pane is denied with no window (B2); after
        // it, and for anything else, it asks again.
        let again = asks.plan_flush(vec![prep(req(p, 3, 4, "https://a.b/"), &[])], SYS);
        assert!(asked(&again).is_empty() && answers(&again) == vec![(3, PermAnswer::Deny)], "the cooldown denies quietly");
        let other = asked(&asks.plan_flush(vec![prep(req(p, 4, 3, "https://a.b/"), &[])], SYS));
        assert_eq!(other.len(), 1, "another kind asks");
        asks.answered(other[0].0, Some(1)).unwrap();
        let pane2 = asked(&asks.plan_flush(vec![prep(req(2, 5, 4, "https://a.b/"), &[])], SYS));
        assert_eq!(pane2.len(), 1, "another pane asks");
        asks.answered(pane2[0].0, Some(1)).unwrap();
        asks.now_ms = 60_001;
        assert_eq!(asked(&asks.plan_flush(vec![prep(req(p, 6, 4, "https://a.b/"), &[])], SYS)).len(), 1, "after the cooldown it asks again");
        // The source routes a close and a dropped ask to the same blocking path.
        let src = include_str!("scripts_alerts.rs");
        assert!(src.contains("Then::BrowserPermission(id) => self.browser_permission_answered(id, None)"));
    }

    #[test]
    fn refused_requests_are_denied_never_untouched() {
        let mut asks = Asks::default();
        // Clipboard read (6) from a browser pane, and any kind from a tool view.
        let mut tool = prep(req(2, 2, 4, "https://a.b/"), &[]);
        tool.browser = false;
        let acts = asks.plan_flush(vec![prep(req(1, 1, 6, "https://a.b/"), &[]), tool], SYS);
        assert_eq!(answers(&acts), vec![(1, PermAnswer::Deny), (2, PermAnswer::Deny)]);
        assert!(asked(&acts).is_empty());
    }

    #[test]
    fn one_prompt_at_a_time_per_pane_and_the_queue_is_bounded() {
        let mut asks = Asks::default();
        let p: PaneId = 1;
        let first = asked(&asks.plan_flush(vec![prep(req(p, 1, 4, "https://a.b/"), &[])], SYS));
        // Different origins from the same pane wait behind it; past the cap they are denied.
        let reqs: Vec<Prep> = (0..8).map(|i| prep(req(p, 10 + i, 4, &format!("https://s{i}.example/")), &[])).collect();
        let acts = asks.plan_flush(reqs, SYS);
        assert!(asked(&acts).is_empty(), "no second window for the pane");
        assert_eq!(answers(&acts).len(), 8 - LATER_PER_PANE, "the rest are denied at once");
        assert!(answers(&acts).iter().all(|(_, a)| *a == PermAnswer::Deny));
        // Another pane is not held up.
        assert_eq!(asked(&asks.plan_flush(vec![prep(req(2, 30, 4, "https://z.example/"), &[])], SYS)).len(), 1);
        // After the first is answered the pane's waiting requests are released.
        assert!(asks.answered(first[0].0, Some(1)).is_some());
        let again = asks.take_later(p);
        assert_eq!(again.len(), LATER_PER_PANE);
        // A question with too many waiters denies the excess.
        let mut asks = Asks::default();
        let reqs: Vec<Prep> = (0..WAITING_PER_ASK as u64 + 3).map(|i| prep(req(p, i, 4, "https://a.b/"), &[])).collect();
        let acts = asks.plan_flush(reqs, SYS);
        assert_eq!(answers(&acts).len(), 3);
    }

    #[test]
    fn a_failed_save_blocks_and_a_stale_page_is_denied() {
        let mut asks = Asks::default();
        let p: PaneId = 1;
        let q = asked(&asks.plan_flush(vec![prep(req(p, 1, 4, "https://a.b/"), &[])], SYS));
        let s = asks.answered(q[0].0, Some(0)).unwrap();
        // The table is full: Allow is never granted.
        assert_eq!(answers(&settle(&s, false, &alive)), vec![(1, PermAnswer::Deny)]);
        // The page moved on (another epoch): the answer is for the one that asked.
        let q = asked(&asks.plan_flush(vec![prep(req(p, 2, 4, "https://a.b/"), &[])], SYS));
        let s = asks.answered(q[0].0, Some(0)).unwrap();
        assert_eq!(answers(&settle(&s, true, &|_| Some(8))), vec![(2, PermAnswer::Deny)]);
        // A pane with no view is not answered (its view's drop refuses).
        assert!(settle(&s, true, &|_| None).is_empty());
    }

    #[test]
    fn the_prompt_names_punycode_and_the_top_page_of_an_iframe() {
        let mut asks = Asks::default();
        let mut pr = prep(req(1, 1, 2, "https://xn--bcher-kva.example/"), &[]);
        pr.top = Some("https://top.example".into());
        let q = asked(&asks.plan_flush(vec![pr], SYS));
        assert_eq!(q[0].1, "Allow Camera");
        assert_eq!(q[0].2, "The website https://xn--bcher-kva.example on https://top.example wants to use your camera.");
        // The stored key is the frame's own origin.
        let s = asks.answered(q[0].0, Some(0)).unwrap();
        assert_eq!(s.origin, "https://xn--bcher-kva.example");
        // Unicode never reaches a prompt: such a host has no origin and is denied.
        assert_eq!(bp::normalize_origin("https://b\u{fc}cher.example/"), None);
        // Task 6 review I2: long origins keep their END in the prompt, and the question still
        // ends with what it asks.
        let mut asks = Asks::default();
        let frame = format!("https://login.bank.example.{}.evil.example", "a".repeat(60).repeat(3).chars().collect::<Vec<_>>().chunks(60).map(|c| c.iter().collect::<String>()).collect::<Vec<_>>().join("."));
        let mut pr = prep(req(1, 1, 2, &format!("{frame}/")), &[]);
        pr.top = Some(format!("https://top.{}.example", "b".repeat(60).repeat(3).chars().collect::<Vec<_>>().chunks(60).map(|c| c.iter().collect::<String>()).collect::<Vec<_>>().join(".")));
        let q = asked(&asks.plan_flush(vec![pr], SYS));
        let text = &q[0].2;
        assert!(text.contains(".evil.example on https://\u{2026}") && text.ends_with(".example wants to use your camera."), "{text}");
    }

    /// I1: an iframe of another origin gets no notifications and no location, whatever is saved,
    /// decided here on every OS (Windows hands the frame's own URI; Linux's helper also blocks it
    /// in the frame).
    #[test]
    fn cross_origin_frames_get_no_notifications_or_location() {
        for kind in [3, 4] {
            let t = bp::from_kind(kind).unwrap();
            for saved in [&[][..], &[(t, Decision::Granted)][..]] {
                let mut asks = Asks::default();
                let mut p = prep(req(1, 1, kind, "https://evil.example/frame"), saved);
                p.top = Some("https://a.example".into());
                let acts = asks.plan_flush(vec![p], SYS);
                assert_eq!(answers(&acts), vec![(1, PermAnswer::Deny)], "kind {kind}");
                assert!(asked(&acts).is_empty(), "no prompt");
            }
            // A page whose origin cannot be keyed matches no frame.
            let mut p = prep(req(1, 1, kind, "https://a.example/"), &[]);
            p.top = None;
            assert_eq!(answers(&Asks::default().plan_flush(vec![p], SYS)), vec![(1, PermAnswer::Deny)]);
        }
        // The page's own frames ask as before, and camera in an iframe still asks.
        let mut p = prep(req(1, 1, 4, "https://a.example/frame"), &[]);
        p.top = Some("https://a.example".into());
        assert_eq!(asked(&Asks::default().plan_flush(vec![p], SYS)).len(), 1);
        let mut p = prep(req(1, 1, 2, "https://cam.example/"), &[]);
        p.top = Some("https://a.example".into());
        assert_eq!(asked(&Asks::default().plan_flush(vec![p], SYS)).len(), 1);
    }

    #[test]
    fn browser_notification_follows_iterm2() {
        // An App cannot be built in a unit test (browser_test_seam); the pure rules are tested in
        // `browser_perms` and `alerts`, and this pins the wiring of the app side.
        let me = include_str!("browser_perms_app.rs");
        let body = me.split("pub(super) fn browser_notification(").nth(1).unwrap().split("pub(super) fn browser_notification_closed").next().unwrap();
        assert!(body.contains("bp::note_allowed(") && body.contains("normalize_origin"), "only a granted, normalized, same-origin frame");
        assert!(body.contains("AlertKind::Web") && body.contains("self.post_alert(") && !body.contains("show_with"), "the one alert path");
        assert!(body.contains("NoteReport::Release") && body.contains("NoteReport::Shown"));
        assert!(body.contains("web_note_limits.allow"), "a per-origin cap");
        let closed = me.split("pub(super) fn browser_notification_closed").nth(1).unwrap().split("pub(super) fn web_note_replaced").next().unwrap();
        assert!(closed.contains("bp::close_honored(") && closed.contains("clear_shown(gone.shown_at)") && closed.contains("NoteReport::Closed"));
        let prod = me.split("\n#[cfg(test)]\nmod tests").next().unwrap();
        assert!(!prod.contains(concat!("clear_", "info(")) && prod.matches("clear_shown(gone.shown_at)").count() >= 2, "a page clears only its own balloon (Task 6 I1)");
        assert!(prod.contains("self.web_note.shown(pane, token, &origin, crate::platform::notify::shown_count(), crate::platform::notify::KEEPS_OLDER)"), "the count right after it was shown");
        let ev = include_str!("browser_app.rs");
        assert!(ev.contains("self.browser_notification(pane, *token, origin, title, body)") && ev.contains("self.browser_notification_closed(pane, *token)"));
        let alerts = include_str!("alerts_ui.rs");
        assert!(alerts.contains("self.web_note_replaced()"), "another alert reports the web notification closed");
        assert!(include_str!("browser_reader_app.rs").contains("self.browser_web_note_dropped(pane)"), "a navigation drops it");
        assert!(ev.contains("self.browser_web_note_dropped(pane)"), "a closed pane drops it");
    }

    /// iTerm2 32127a1f9: a click finds the banner's page by its show and takes the record, so the
    /// page's handler never runs twice (the engines' side is tested live: webkit and webkitgtk probes).
    #[test]
    fn notification_click_reveals_the_session() {
        let mut n = bp::NoteScreen::default();
        n.shown(3, 9, "https://a.b", 12, true);
        n.shown(3, 10, "https://a.b", 13, true);
        assert_eq!(n.click(14), None);
        assert_eq!(n.click(12).map(|(g, o)| (g.pane, g.token, o)), Some((3, 9, "https://a.b".to_string())), "an older banner is found by its show");
        assert_eq!(n.click(12), None, "clicked once");
        assert_eq!(n.origin_of(3, 9), None, "it no longer counts toward the page's limit");
        assert_eq!(n.origin_of(3, 10), Some("https://a.b"));
    }

    #[test]
    fn the_flow_is_wired() {
        let ev = include_str!("browser_app.rs");
        assert!(ev.contains("self.browser_permission_request(pane, *token, *kind, uri)"));
        let tick = include_str!("webhost_app.rs");
        assert!(tick.contains("self.flush_permission_requests()"));
        let me = include_str!("browser_perms_app.rs");
        assert!(me.contains("RRF_RT_REG_DWORD") && !me.contains(concat!("RegSet", "Value")), "registry reads only");
    }

    #[test]
    fn a_pane_that_is_not_shown_waits_and_asks_when_shown() {
        let mut asks = Asks::default();
        let mut hidden = prep(req(1, 1, 4, "https://a.b/"), &[]);
        hidden.visible = false;
        let acts = asks.plan_flush(vec![hidden], SYS);
        assert!(acts.is_empty(), "no window and no answer yet for a pane nobody sees");
        assert!(asks.ready_panes(&|_| false).is_empty(), "still hidden");
        assert_eq!(asks.ready_panes(&|p| p == 1), vec![1]);
        let again = asks.take_later(1);
        assert_eq!(again.len(), 1);
        assert_eq!(asked(&asks.plan_flush(again.into_iter().map(|r| prep(r, &[])).collect(), SYS)).len(), 1, "shown now: it asks");
        // The queue for a hidden pane is bounded, one request per origin.
        let mut asks = Asks::default();
        let mk = |t: u64, uri: &str| {
            let mut p = prep(req(2, t, 4, uri), &[]);
            p.visible = false;
            p
        };
        let acts = asks.plan_flush(vec![mk(1, "https://a.b/"), mk(2, "https://a.b/x"), mk(3, "https://c.d/")], SYS);
        assert_eq!(answers(&acts), vec![(2, PermAnswer::Deny)], "a second request of one origin is denied, not queued");
    }

    /// Final review M4: the shown-pane rule holds when the queued window would open and when its
    /// answer arrives, not only when the request was planned. A question whose pane is hidden then
    /// is parked (no window, no answer, nothing saved, no cooldown) and asked again, the same text,
    /// once the pane is shown; it still blocks the pane's later requests.
    #[test]
    fn a_question_whose_pane_was_hidden_is_parked_until_shown() {
        let mut asks = Asks::default();
        let q = asked(&asks.plan_flush(vec![prep(req(1, 1, 4, "https://a.b/"), &[])], SYS));
        assert_eq!(q.len(), 1);
        let (id, heading, text) = q[0].clone();
        assert_eq!(asks.pane_of(id), Some(1));
        assert!(asks.park(id), "an open question parks");
        assert!(!asks.park(99), "an unknown one does not");
        assert!(asks.unpark(&|_| false).is_empty(), "still hidden: no window");
        assert!(asked(&asks.plan_flush(vec![prep(req(1, 2, 3, "https://c.d/"), &[])], SYS)).is_empty(), "one question per pane, parked or not");
        assert!(asks.take_later(1).is_empty(), "the parked question still holds the pane's queue");
        let again = asks.unpark(&|p| p == 1);
        assert_eq!(asked(&again), vec![(id, heading, text)], "shown: the same question opens again");
        assert!(asks.unpark(&|p| p == 1).is_empty(), "once");
        // Parking is not a close, and a parked question keeps its waiter for the answer once shown.
        assert!(asks.park(id));
        assert!(asks.cooldown.is_empty(), "parking is not a close: no cooldown");
        let s = asks.answered(id, Some(0)).expect("still open");
        assert_eq!(s.waiters.len(), 1);
        // Wired: the queued window checks before it opens, a button answer checks as it arrives, and
        // each drain opens the parked questions of shown panes.
        assert!(include_str!("scripts_alerts.rs").contains("if !self.browser_permission_may_open(id) {"));
        let me = include_str!("browser_perms_app.rs");
        let prod = me.split("\n#[cfg(test)]\nmod tests").next().unwrap();
        assert!(prod.contains("if index.is_some() && !self.browser_permission_pane_shown(ask) && self.perm_asks.park(ask) {"));
        assert!(prod.contains("let unparked = self.perm_asks.unpark(&|p| shown.get(&p).copied().unwrap_or(false));"));
    }

    #[test]
    fn one_origin_cannot_crowd_out_another() {
        let mut asks = Asks::default();
        let q = asked(&asks.plan_flush(vec![prep(req(1, 1, 4, "https://a.b/"), &[])], SYS));
        assert_eq!(q.len(), 1);
        let uris = ["https://x1.test/", "https://x1.test/p", "https://x1.test/q", "https://x1.test/r", "https://top.test/"];
        let acts = asks.plan_flush(uris.iter().enumerate().map(|(i, u)| prep(req(1, 10 + i as u64, 4, u), &[])).collect(), SYS);
        assert_eq!(answers(&acts).iter().map(|a| a.0).collect::<Vec<_>>(), vec![11, 12, 13], "an origin's repeats are denied; the top page still waits");
        assert_eq!(asks.take_later(1).len(), 0, "the first question is still open");
    }

    #[test]
    fn navigation_or_closing_dismisses_the_prompt() {
        let mut asks = Asks::default();
        let q = asked(&asks.plan_flush(vec![prep(req(1, 1, 4, "https://a.b/"), &[])], SYS));
        // The page it asked from navigated (epoch 8): its waiter is denied and the question withdrawn.
        let acts = asks.dismiss(&|_| Some(8));
        assert_eq!(answers(&acts), vec![(1, PermAnswer::Deny)]);
        assert!(acts.contains(&Act::Withdraw { id: q[0].0 }));
        assert!(asks.answered(q[0].0, Some(0)).is_none(), "a late Allow click finds nothing to save");
        // Still the same page: nothing happens.
        let q = asked(&asks.plan_flush(vec![prep(req(1, 2, 4, "https://a.b/"), &[])], SYS));
        assert!(asks.dismiss(&|_| Some(7)).is_empty());
        // The pane closed.
        let acts = asks.pane_gone(1);
        assert_eq!(acts, vec![Act::Withdraw { id: q[0].0 }]);
        // Backstop: an answer for a page that has moved on saves nothing.
        let q = asked(&asks.plan_flush(vec![prep(req(1, 3, 4, "https://a.b/"), &[])], SYS));
        let s = asks.answered(q[0].0, Some(0)).unwrap();
        assert!(s.any_live(&|_| Some(7)) && !s.any_live(&|_| Some(9)) && !s.any_live(&|_| None));
    }

    #[test]
    fn profile_changes_follow_iterm2() {
        let origin = "https://a.b";
        let reset = |k: i32| (k, origin.to_string(), bp::STATE_DEFAULT);
        let fx = effects(&Op::Revoke(Notification), origin);
        assert_eq!((fx.states, fx.reload), (vec![reset(4)], true));
        let fx = effects(&Op::Revoke(Camera), origin);
        assert_eq!((fx.states, fx.reload), (vec![], true), "media is never mirrored but the pages still reload");
        let fx = effects(&Op::RevokeAll(vec![Notification, Geolocation, Camera, AudioPlayback]), origin);
        assert_eq!((fx.states, fx.reload), (vec![reset(4), reset(3)], true));
        // Reset of a Granted camera, microphone or location row is a revocation from the person's
        // side: the pages using it reload (R13x6-T5d, a deviation from BVC:1075-1079). A Denied
        // row, and notifications (the table is checked at each one), reload nothing.
        let fx = effects(&Op::Reset { t: Geolocation, granted: true }, origin);
        assert_eq!((fx.states, fx.reload), (vec![reset(3)], true));
        for t in [Camera, Microphone, CameraAndMicrophone] {
            assert_eq!(effects(&Op::Reset { t, granted: true }, origin), Effects { states: vec![], reload: true }, "{t:?}");
        }
        assert!(!effects(&Op::Reset { t: Geolocation, granted: false }, origin).reload, "a Denied row");
        assert!(!effects(&Op::Reset { t: Camera, granted: false }, origin).reload);
        assert_eq!(effects(&Op::Reset { t: Notification, granted: true }, origin), Effects { states: vec![reset(4)], reload: false });
        let st = steps(effects(&Op::Reset { t: Geolocation, granted: true }, origin), origin);
        assert_eq!(st.reload_after.as_deref(), Some(origin), "after its reset landed");
        // A pane on the origin reloads at once, any other runs the sweep.
        let panes = vec![(1, "https://a.b/x".to_string()), (2, "https://c.d/".to_string())];
        assert_eq!(reload_plan(&panes, origin), vec![(1, Reload::Now), (2, Reload::Sweep)]);
    }

    #[test]
    fn the_start_up_sync_fails_closed() {
        // A clipboard grant is kept; with an empty database nothing is sent for it.
        assert!(sync_for(&[(6, "https://a.b".into(), 1)], Some(&[]), true).is_empty());
        // A stale grant the table does not hold is reset; one it holds as Denied becomes Deny.
        let rows = [("https://c.d".to_string(), Notification, Decision::Denied)];
        let states = [(4, "https://a.b".to_string(), 1), (4, "https://c.d".to_string(), 1)];
        assert_eq!(sync_for(&states, Some(&rows), true), vec![(4, "https://a.b".to_string(), 0), (4, "https://c.d".to_string(), 2)]);
        // Every read (complete too) resets the other kinds it saw (the host denies them all anyway):
        // a legacy grant never stands, and a profile over the read's cap shrinks.
        let legacy = [(6, "https://a.b".to_string(), 1), (4, "https://c.d".to_string(), 1)];
        assert_eq!(shrink_for(&legacy), vec![(6, "https://a.b".to_string(), 0)]);
        assert!(shrink_for(&[(6, "https://a.b".to_string(), 0)]).is_empty());
        // A legacy clipboard-read, MIDI and file grant is reset on a complete read too.
        let kinds: Vec<_> = [0, 5, 6, 7, 8, 9, 10, 11, 12].iter().map(|k| (*k, "https://a.b".to_string(), 1)).collect();
        assert_eq!(shrink_for(&kinds).len(), 9, "every other kind that is not default");
        assert!(shrink_for(&[(1, "https://a.b".to_string(), 1), (4, "https://a.b".to_string(), 2)]).is_empty(), "kinds 1 to 4 are the table's");
        // An unreadable table wants nothing: no Allow of kinds 1 to 4 survives.
        assert_eq!(sync_for(&states, None, true), vec![(4, "https://a.b".to_string(), 0), (4, "https://c.d".to_string(), 0)]);
        // Newest-first rows: the newest wins.
        let rows = [("https://a.b".to_string(), Notification, Decision::Denied), ("https://a.b".to_string(), Notification, Decision::Granted)];
        assert_eq!(sync_for(&[], Some(&rows), true), vec![(4, "https://a.b".to_string(), 2)]);
    }

    /// LG1-R: when the start-up service-worker clear failed, the plan mirrors no kind-4 entry and
    /// resets every existing one to Default, whatever the table holds; other kinds are unchanged.
    #[test]
    fn a_failed_worker_clear_writes_default_for_every_notification_entry() {
        let rows = [("https://a.b".to_string(), Notification, Decision::Granted), ("https://c.d".to_string(), Notification, Decision::Denied), ("https://e.f".to_string(), Geolocation, Decision::Granted)];
        let states = [(4, "https://a.b".to_string(), 1), (4, "https://c.d".to_string(), 2), (4, "https://x.y".to_string(), 1)];
        let plan = sync_for(&states, Some(&rows), false);
        assert!(plan.iter().all(|(k, _, s)| *k != 4 || *s == 0), "no kind-4 entry is written other than Default: {plan:?}");
        for o in ["https://a.b", "https://c.d", "https://x.y"] {
            assert!(plan.contains(&(4, o.to_string(), 0)), "{o} reset: {plan:?}");
        }
        assert!(plan.iter().any(|(k, o, s)| *k != 4 && o == "https://e.f" && *s == 1), "other kinds still mirror: {plan:?}");
        assert!(sync_for(&[], Some(&rows), false).iter().all(|(k, _, _)| *k != 4), "nothing to mirror for kind 4");
    }

    /// Final review M1: the page's Revoke, Revoke All and Clear All clear the origin's notification
    /// from the balloon, as the toolbar's Reset does, through the one helper.
    #[test]
    fn every_revoke_clears_the_origins_balloon() {
        let me = include_str!("browser_perms_app.rs");
        let prod = me.split("\n#[cfg(test)]\nmod tests").next().unwrap();
        let body = |name: &str| prod.split(&format!("pub(super) fn {name}(")).nth(1).unwrap().split("\n    }\n").next().unwrap().to_string();
        assert!(body("revoke_permission").contains("if t == PermissionType::Notification {\n            self.drop_origin_note(origin);"), "the page's Revoke of a Notification row");
        let all = body("revoke_all_permissions");
        assert!(all.contains("let note = types.contains(&PermissionType::Notification);") && all.contains("if note {\n            self.drop_origin_note(origin);"), "Revoke All and Clear All");
        assert!(body("reset_permission").contains("if t == PermissionType::Notification {\n            self.drop_origin_note(origin);"), "the toolbar's Reset");
        assert_eq!(prod.matches("self.web_note.take_origin(").count(), 1, "one place takes an origin's note");
    }

    #[test]
    fn revocation_is_wired() {
        let me = include_str!("browser_perms_app.rs");
        let prod = me.split("\n#[cfg(test)]\nmod tests").next().unwrap();
        assert!(prod.contains("db.revoke_permission(origin, t)") && prod.contains("db.reset_permission(origin, t)") && prod.contains("db.revoke_all_permissions(origin)"));
        assert!(prod.contains("self.browser_js_call(") && prod.contains("bp::sweep_reloads(&url, r.as_ref().map_err(|_| ()), &origin)") && prod.contains("bp::check_iframe_origins_js()"), "the one sweep script runs in the isolated world");
        let ev = include_str!("browser_app.rs");
        assert!(ev.contains("self.sync_permission_states(dev_null)") && ev.contains("self.permission_states_read(pane, *view, states, *complete, *workers_cleared)"));
        let rd = include_str!("browser_reader_app.rs");
        assert!(rd.contains("self.browser_permission_dismiss()"), "a navigation dismisses the question");
        assert!(include_str!("webhost_app.rs").contains("self.perm_store_lost("), "a lost environment is synced again");
        // The dev-null store never reaches the shared profile: calls pick the view by store.
        assert!(prod.contains("self.pane_dev_null(**p) == dev_null"));
    }

    #[test]
    fn a_saved_grant_is_mirrored_through_the_queue_before_the_answer() {
        // A saved Allow of a mirrored kind becomes a Mirror act (the queue writes, then answers);
        // a Deny, an unsaved answer and media are answered at once.
        let allow = PermAnswer::State { state: 1, saves: true };
        assert_eq!(answer_act(1, 2, 7, Notification, "https://a.b", allow), Act::Mirror { pane: 1, token: 2, epoch: 7, kind: 4, origin: "https://a.b".into(), answer: allow });
        assert_eq!(answer_act(1, 2, 7, Geolocation, "https://a.b", allow), Act::Mirror { pane: 1, token: 2, epoch: 7, kind: 3, origin: "https://a.b".into(), answer: allow });
        let media = PermAnswer::State { state: 1, saves: false };
        assert_eq!(answer_act(1, 2, 7, Camera, "https://a.b", media), Act::Answer { pane: 1, token: 2, answer: media });
        assert_eq!(answer_act(1, 2, 7, Notification, "https://a.b", PermAnswer::Deny), Act::Answer { pane: 1, token: 2, answer: PermAnswer::Deny });
        let mut asks = Asks::default();
        let q = asked(&asks.plan_flush(vec![prep(req(1, 1, 4, "https://a.b/"), &[])], SYS));
        let s = asks.answered(q[0].0, Some(0)).unwrap();
        assert!(matches!(settle(&s, true, &alive)[..], [Act::Mirror { kind: 4, .. }]), "the dialog's Allow is mirrored first");
        let saved = asks.plan_flush(vec![prep(req(1, 2, 3, "https://a.b/"), &[(Geolocation, Decision::Granted)])], SYS);
        assert!(matches!(saved[..], [Act::Mirror { kind: 3, .. }]), "a saved grant answering a new request too");
    }

    #[test]
    fn every_profile_write_goes_through_the_one_queue() {
        let me = include_str!("browser_perms_app.rs");
        let prod = me.split("\n#[cfg(test)]\nmod tests").next().unwrap();
        assert!(!prod.contains(concat!("set_permission_", "states(")), "no batch write");
        assert_eq!(prod.matches(concat!(".set_permission_", "state(")).count(), 1, "one place issues writes: the queue's output");
        assert_eq!(prod.matches(concat!(".read_permission_", "states()")).count(), 1, "one place issues reads: the queue's output");
        let op = &prod[prod.find("fn apply_op(").unwrap()..];
        assert!(op[..900].contains(".revoke(st.states"), "revoke and reset write through the queue with a new generation");
        assert!(prod.contains(".mirror_then_answer(kind, &origin, pane, token, epoch, answer)"), "a grant is mirrored, then answered");
        let ev = include_str!("browser_app.rs");
        assert!(ev.contains("Event::PermissionWritten { view, seq, ok } => self.perm_written(pane, *view, *seq, *ok)"));
        let host = include_str!("webhost_app.rs");
        let dropped = &host[host.find("pub(super) fn web_view_dropped(").unwrap()..];
        assert!(dropped[..300].contains("self.perm_view_gone(view)"), "a view that goes hands its write on");
        assert!(include_str!("adblock_app.rs").contains("self.perm_store_lost(true)"));
    }

    #[test]
    fn the_sync_is_done_only_after_a_complete_read_landed() {
        let me = include_str!("browser_perms_app.rs");
        let prod = me.split("\n#[cfg(test)]\nmod tests").next().unwrap();
        let read = &prod[prod.find("pub(super) fn permission_states_read(").unwrap()..prod.find("fn apply_op(").unwrap()];
        assert!(read.contains(".read_answer(view, plan, complete)"), "the queue decides from the answer's completeness");
        assert!(read.contains("self.perm_outs(dev_null, outs)") && read.contains("self.perm_pump(dev_null)"));
        let sync = &prod[prod.find("pub(super) fn sync_permission_states(").unwrap()..prod.find("pub(super) fn permission_states_read(").unwrap()];
        assert!(sync.contains("self.perm_queue(dev_null).sync()"), "every view of a store starts its sync unless it runs or is done");
        assert!(!prod.contains("SyncState"), "no second record of the sync");
        let ev = include_str!("browser_app.rs");
        let created = &ev[ev.find("Event::Created(_) => {").unwrap()..];
        assert!(created[..600].contains("self.sync_permission_states(dev_null)"));
    }

    #[test]
    fn no_page_loads_before_its_store_synced() {
        assert!(page_may_load(false, true));
        assert!(!page_may_load(false, false), "not synced: the page waits");
        assert!(!page_may_load(true, true), "restoring: the page waits");
        let rs = include_str!("browser_restore_app.rs");
        let own = &rs[rs.find("pub(super) fn browser_load_own").unwrap()..rs.find("pub(super) fn browser_nav_starting").unwrap()];
        let gate = own.find("page_may_load(self.browser_restoring(), self.perm_synced(pane))").expect("the one road for a pane's own load is gated");
        assert!(gate < own.find("navigate_termurion").unwrap() && own[gate..].contains("restore_load = Some("), "it waits, never loads");
        let done = &rs[rs.find("fn browser_release_waiting_loads").unwrap()..rs.find("pub(super) fn browser_load_own").unwrap()];
        assert!(done.contains("restore_load.take()") && done.contains("self.browser_load_own(pane, &url)"));
        let app = include_str!("browser_app.rs");
        let nav = &app[app.find("pub(super) fn browser_navigate(").unwrap()..app.find("pub(super) fn browser_suggest").unwrap()];
        assert!(nav.contains("let synced = self.perm_synced(pane);") && nav.find("if !synced").unwrap() < nav.find("navigate_termurion").unwrap(), "a typed page waits too");
        let me = include_str!("browser_perms_app.rs");
        assert!(me.contains("Out::Synced => self.browser_release_waiting_loads(Some(dev_null))"), "the sync's end loads what waits");
    }

    #[test]
    fn a_revoke_reloads_only_after_its_reset_landed() {
        let o = "https://a.b";
        let st = steps(effects(&Op::Revoke(Notification), o), o);
        assert_eq!(st, Steps { states: vec![(4, o.into(), 0)], reload_after: Some(o.into()), reload_now: false }, "the reset first, the reload behind it");
        let st = steps(effects(&Op::RevokeAll(vec![Notification, Geolocation]), o), o);
        assert_eq!((st.states.len(), st.reload_after.as_deref(), st.reload_now), (2, Some(o), false), "behind the last reset");
        let st = steps(effects(&Op::Revoke(Camera), o), o);
        assert_eq!(st, Steps { states: vec![], reload_after: None, reload_now: true }, "nothing to write: reload at once");
        let me = include_str!("browser_perms_app.rs");
        let prod = me.split("\n#[cfg(test)]\nmod tests").next().unwrap();
        let op = &prod[prod.find("fn apply_op(").unwrap()..prod.find("pub(super) fn revoke_permission(").unwrap()];
        assert!(op.contains("steps(effects(&op, origin), origin)") && op.contains(".revoke(st.states, st.reload_after)"), "the queue runs the reload after the writes");
        assert!(op.find("if st.reload_now").is_some() && !op.contains("if fx.reload"), "no reload races the reset");
    }

    #[test]
    fn audio_is_wired_to_the_engine_and_the_person() {
        let me = include_str!("browser_perms_app.rs");
        let prod = me.split("\n#[cfg(test)]\nmod tests").next().unwrap();
        let audio = &prod[prod.find("fn saved_audio").unwrap()..];
        assert!(audio.contains("bp::AUDIO_BUTTONS") && audio.contains("self.browser_announce(") && audio.contains("bp::audio_bar_id("), "the one announcement bar");
        assert!(audio.contains("PermissionType::AudioPlayback") && audio.matches("set_muted(").count() >= 2);
        assert!(audio.contains("perms.audio.answered(epoch"), "stale answers are matched by the navigation epoch");
        assert!(!audio.contains("Event::Message") && !audio.contains("json"), "no page message reaches the mute state");
        let ev = include_str!("browser_app.rs");
        assert!(ev.contains("Event::AudioPlaying { playing, .. } => self.browser_audio_playing(pane, *playing)") && ev.contains("self.browser_audio_created(pane)"));
        let restore = include_str!("browser_restore_app.rs");
        let f = &restore[restore.find("pub(super) fn browser_nav_starting").unwrap()..];
        let guard = f.find("bv.world.setup.is_some()").unwrap();
        let call = f.find("self.browser_navigation_starting(pane, url, redirect)").unwrap();
        assert!(guard < call, "the isolated world's own navigations never reach the audio state (B8)");
        assert!(ev.matches("Event::Starting {").count() >= 1 && !ev.contains("browser_navigation_starting"), "one Starting dispatch");
    }

    /// Review r1 New 1: every reload of a browser pane goes through the sync gate.
    #[test]
    fn every_reload_goes_through_the_sync_gate() {
        let me = include_str!("browser_perms_app.rs");
        let prod = me.split("\n#[cfg(test)]\nmod tests").next().unwrap();
        let f = &prod[prod.find("pub(super) fn reload_browser_view").unwrap()..prod.find("pub(super) fn perm_gate").unwrap()];
        assert!(f.contains("page_may_load(self.browser_restoring(), self.perm_synced(pane))") && f.find("page_may_load").unwrap() < f.find("v.reload()").unwrap());
        assert!(f.contains("browser_park_page(pane)"));
        let park = &prod[prod.find("fn browser_park_page").unwrap()..];
        assert!(park.contains("restore_load = Some(url)") && park.contains("about:blank") && park.contains("sync_permission_states"), "blank, kept for the sync's end, sync started");
        let app = include_str!("browser_app.rs");
        let app = app.split("\n#[cfg(test)]\nmod tests").next().unwrap();
        assert!(!app.contains("v.reload()"), "the toolbar and the recovery reload through the gate");
        assert!(!app.contains("browser_history_step_allowed"), "history steps are gated by the one handler, not at the call sites");
        assert!(app.matches("self.reload_browser_view(pane)").count() >= 1 && app.matches("self.reload_browser_view_by_person(pane)").count() == 1, "recovery blanks, the toolbar keeps the page");
    }

    /// Review r2 New 1: the sync gate has ONE owner, the main-frame NavigationStarting handler, so
    /// every route (history menu, native F5 and Alt+Left, mouse back, page navigations, toolbar) is
    /// cancelled while the store is unsynced and its TARGET parked; no call site gates history.
    #[test]
    fn the_navigation_handler_owns_the_sync_gate() {
        let host = include_str!("../webhost_win.rs");
        let h = &host[host.find("fn starting_handler(").unwrap()..host.find("fn register_navigation_rest(").unwrap()];
        let verdict = h.find("webhost::nav_verdict(").unwrap();
        let gate = h.find("webhost::nav_gate(gate, &uri, by_termurion, webhost::cap_url(&uri).1)").unwrap();
        assert!(verdict < gate, "r3: the gate runs AFTER the verdict, so a refused navigation is never parked");
        assert!(h[gate..].contains("Event::Parked { view: i.id") && h[gate..].contains("SetCancel(true)"));
        assert!(h[gate..].contains("user, redirect, by_termurion") && h[gate..].contains("source }"), "how it was judged travels with the target");
        assert!(h[..gate].contains("if frame {"), "the subframe branch returns before the main-frame gate");
        let me = include_str!("browser_perms_app.rs");
        let prod = me.split("\n#[cfg(test)]\nmod tests").next().unwrap();
        let p = &prod[prod.find("pub(super) fn browser_navigation_parked(").unwrap()..prod.find("/// Blanks the pane").unwrap()];
        assert!(p.contains("restore_load = Some(url.to_string())") && !p.contains("about:blank") && !p.contains("navigate_termurion"), "the target is kept, no blank entry");
        let app = include_str!("browser_app.rs");
        assert!(app.contains("Event::Parked { url, user, redirect, by_termurion, history, source, .. } => {") && app.contains("self.browser_navigation_parked(pane, url, super::browser_perms_app::ParkedBy"));
        let rel = include_str!("browser_restore_app.rs");
        let rel = rel.split("\n#[cfg(test)]\nmod tests").next().unwrap();
        assert!(rel.contains("Some(from) => self.browser_load_parked(pane, &url, &from)"), "a page's parked target is judged again as the page's");
        let lp = &rel[rel.find("fn browser_load_parked").unwrap()..rel.find("pub(super) fn browser_load_own").unwrap()];
        assert!(lp.contains("browser_restore::parked_load(") && !lp.contains("own_load("), "never judged as Termurion's own");
        assert!(prod.contains("let waiting_for_person") && prod.contains("if person {"), "a page cannot replace the person's target or restart the sync");
        assert!(app.contains("self.reload_browser_view_by_person(pane)"), "the toolbar Reload keeps the page");
        assert!(app.contains("setup.nav_gate = Some(gate)") && app.contains("self.perm_gate(io.dev_null)"), "every browser view reads its store's gate");
        let q = include_str!("../perm_queue.rs");
        assert_eq!(q.matches("self.sync = ").count(), 1, "the gate follows every sync change (set_sync)");
    }
}
