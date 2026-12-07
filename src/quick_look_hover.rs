//! Quick Look on Hover (iTerm2 d3ef1b0aa): domain allowlist normalization, private-address
//! protection, hover/auto-close/cue state machine, and once-per-domain offer tracking.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use toml::Value;

use crate::find::Match;
use crate::globals::Globals;
use crate::layout::PaneId;

pub const MODE_KEY: &str = "QuickLookHoverMode";
pub const DELAY_KEY: &str = "QuickLookHoverDelay";
pub const AUTO_CLOSE_DELAY_KEY: &str = "QuickLookHoverAutoCloseDelay";
pub const ALLOWLIST_KEY: &str = "QuickLookHoverDomainAllowlist";
pub const PLAIN_TEXT_URLS_KEY: &str = "QuickLookHoverIncludesPlainTextURLs";
pub const ALLOWS_ALL_KEY: &str = "QuickLookHoverAllowsAllDomains";
pub const USES_BROWSER_ENGINE_KEY: &str = "QuickLookUsesBrowserEngine";
pub const NEVER_OFFER_KEY: &str = "NoSyncQuickLookHoverNeverOfferToAllowDomain";

pub const DEFAULT_HOVER_DELAY: f64 = 0.75;
pub const DEFAULT_AUTO_CLOSE_DELAY: f64 = 1.5;
pub const CUE_SETTLE_DELAY: Duration = Duration::from_millis(100);
pub const OFFER_BAR_ID: &str = "QuickLookHoverAllowDomain";

/// Raw values are stored in globals (`QuickLookHoverMode`); do not renumber.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HoverMode {
    #[default]
    Off = 0,
    Hover = 1,
    CommandHover = 2,
}

impl HoverMode {
    pub fn from_i64(v: i64) -> Self {
        match v {
            1 => Self::Hover,
            2 => Self::CommandHover,
            _ => Self::Off,
        }
    }
}

/// Decides which web URLs may open a Quick Look popover on hover.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Allowlist {
    pub entries: Vec<String>,
    pub allows_all_domains: bool,
}

impl Allowlist {
    pub fn new<S: AsRef<str>>(entries: &[S], allows_all_domains: bool) -> Self {
        let entries = entries.iter().filter_map(|e| Self::normalized_entry(e.as_ref())).collect();
        Self { entries, allows_all_domains }
    }

    pub fn from_globals(g: &Globals) -> Self {
        Self::new(&Self::saved_entries(g), g.bool(ALLOWS_ALL_KEY))
    }

    /// Reads the saved allowlist entries. A legacy single string is split on commas and whitespace.
    pub fn saved_entries(g: &Globals) -> Vec<String> {
        match g.get(ALLOWLIST_KEY) {
            Some(Value::Array(arr)) => arr.iter().filter_map(|v| v.as_str().map(str::to_string)).collect(),
            Some(Value::String(s)) => s
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter(|part| !part.is_empty())
                .map(str::to_string)
                .collect(),
            _ => Vec::new(),
        }
    }

    /// The saved domains, normalized, deduplicated, in their saved order.
    pub fn saved_domains(g: &Globals) -> Vec<String> {
        let mut seen = HashSet::new();
        Self::saved_entries(g)
            .into_iter()
            .filter_map(|entry| {
                let domain = Self::normalized_entry(&entry)?;
                seen.insert(domain.clone()).then_some(domain)
            })
            .collect()
    }

    /// Where `domain` goes in a sorted list of domains (`localizedStandardCompare` order).
    pub fn insertion_index(domain: &str, domains: &[String]) -> usize {
        domains
            .iter()
            .position(|existing| crate::advanced_pane::standard_compare(existing, domain) == std::cmp::Ordering::Greater)
            .unwrap_or(domains.len())
    }

    /// Adds a domain to the saved list in sorted position if not already listed. Returns true when added.
    pub fn save_domain(g: &mut Globals, domain: &str) -> bool {
        let Some(normalized) = Self::normalized_entry(domain) else {
            return false;
        };
        let mut domains = Self::saved_domains(g);
        if domains.contains(&normalized) {
            return false;
        }
        let idx = Self::insertion_index(&normalized, &domains);
        domains.insert(idx, normalized);
        g.set(ALLOWLIST_KEY, Value::Array(domains.into_iter().map(Value::String).collect()));
        true
    }

    /// The domain to offer to allow when the allowlist kept `url` from previewing: its host
    /// without a leading `"www."`, so the offer covers the site's other subdomains too.
    pub fn domain_to_offer(url: &str) -> Option<String> {
        if !Self::is_web_url(url) {
            return None;
        }
        let host = crate::toolbelt::url_host(url)?;
        let domain = Self::normalized_entry(host)?;
        if let Some(rest) = domain.strip_prefix("www.")
            && !rest.is_empty()
        {
            return Some(rest.to_string());
        }
        Some(domain)
    }

    /// True for http and https addresses with a host and no whitespace, control, or bidi characters.
    pub fn is_web_url(url: &str) -> bool {
        crate::web_popover::quick_look_target(url).is_some()
    }

    pub fn allows(&self, url: &str) -> bool {
        if !Self::is_web_url(url) {
            return false;
        }
        let Some(host) = crate::toolbelt::url_host(url).and_then(Self::normalized_host) else {
            return false;
        };
        if self
            .entries
            .iter()
            .any(|entry| host == *entry || host.strip_suffix(entry.as_str()).is_some_and(|prefix| prefix.ends_with('.')))
        {
            return true;
        }
        self.allows_all_domains && !Self::is_private_host(&host) && !crate::webhost::private_host(url)
    }

    /// Normalizes a user-entered allowlist item: trims, strips scheme, path/query/fragment,
    /// userinfo, port, leading `*.` and `.`, and lowercases / punycode-encodes the host.
    pub fn normalized_entry(entry: &str) -> Option<String> {
        let mut s = entry.trim();
        if let Some((_, rest)) = s.split_once("://") {
            s = rest;
        }
        if let Some(idx) = s.find(['/', '?', '#']) {
            s = &s[..idx];
        }
        if let Some((_, rest)) = s.rsplit_once('@') {
            s = rest;
        }
        if let Some(inner) = s.strip_prefix('[') {
            if let Some((v6, rest)) = inner.split_once(']')
                && v6.contains(':')
                && (rest.is_empty() || rest.starts_with(':'))
            {
                s = v6;
            }
        } else if s.matches(':').count() == 1
            && let Some((host, _)) = s.split_once(':')
        {
            s = host;
        }
        while let Some(rest) = s.strip_prefix("*.") {
            s = rest;
        }
        while let Some(rest) = s.strip_prefix('.') {
            s = rest;
        }
        Self::normalized_host(s)
    }

    /// Folds fullwidth/IDNA dot variants, lowercases, validates/canonicalizes IPv6 literals,
    /// strips trailing dots, rejects empty/whitespace/unsafe chars, and punycode-encodes non-ASCII labels.
    pub fn normalized_host(raw: &str) -> Option<String> {
        let folded: String = raw
            .chars()
            .map(|c| match c {
                '\u{3002}' | '\u{ff0e}' | '\u{ff61}' => '.',
                '\u{ff01}'..='\u{ff5e}' => char::from_u32(c as u32 - 0xfee0).unwrap_or(c),
                c => c,
            })
            .collect();
        let mut host = folded.to_lowercase();
        let has_open = host.starts_with('[');
        let has_close = host.ends_with(']');
        if has_open || has_close {
            if !(has_open && has_close) {
                return None;
            }
            let inner = &host[1..host.len() - 1];
            let v6: std::net::Ipv6Addr = inner.parse().ok()?;
            return Some(v6.to_string());
        }
        while host.ends_with('.') {
            host.pop();
        }
        if host.is_empty()
            || host
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '*' | '/' | '\\' | '@' | '%' | '[' | ']'))
        {
            return None;
        }
        if host.contains(':') {
            let v6: std::net::Ipv6Addr = host.parse().ok()?;
            return Some(v6.to_string());
        }
        let mut labels = Vec::new();
        for label in host.split('.') {
            if label.is_empty() {
                return None;
            }
            if label.is_ascii() {
                labels.push(label.to_string());
            } else {
                let encoded = crate::browser::punycode(label)?;
                labels.push(format!("xn--{encoded}"));
            }
        }
        Some(labels.join("."))
    }

    /// Refuses loopback, RFC1918, CGNAT, link-local, ULA IPv6, IPv4-mapped IPv6, unspecified,
    /// shorthand/hex/octal private IPv4, single-label intranet hosts, localhost, .local, .internal,
    /// and .home.arpa.
    pub fn is_private_host(host: &str) -> bool {
        if host.contains(':') {
            let bracketed = if host.starts_with('[') { host.to_string() } else { format!("[{host}]") };
            return crate::webhost::host_is_private(&bracketed);
        }
        crate::webhost::host_is_private(host)
    }
}

/// Hover previews only OSC 8 hyperlinks unless `includes_plain_text_urls` is on.
pub fn should_hover_preview(is_osc8: bool, includes_plain_text_urls: bool) -> bool {
    is_osc8 || includes_plain_text_urls
}

/// Tracks which domains have already been offered for allowlisting in this session.
#[derive(Debug, Default)]
pub struct OfferTracker {
    offered: HashSet<String>,
}

impl OfferTracker {
    pub fn should_offer(&mut self, url: &str, never_offer: bool) -> Option<String> {
        if never_offer {
            return None;
        }
        let domain = Allowlist::domain_to_offer(url)?;
        self.offered.insert(domain.clone()).then_some(domain)
    }
}

/// Cell identity for detecting whether terminal content scrolled or shifted under a resting pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HoverCell {
    pub pane: PaneId,
    pub line: i32,
    pub col: usize,
    pub alt_screen: bool,
}

/// Result of a cheap synchronous lookup on pointer movement (OSC 8 only, no plain-text scan).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImmediateLookup {
    Link { url: String, range: Match },
    NoLink { range: Option<Match> },
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoverCue {
    pub pane: PaneId,
    pub url: String,
    pub range: Match,
    pub immediate: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum HoverEvent {
    NeedResolve { pane: PaneId, point: (f32, f32), for_cue: bool, generation: u64 },
    OpenPreview { pane: PaneId, url: String, point: (f32, f32), range: Match },
    ClosePreview,
    DeclinedLink { pane: PaneId, url: String },
}

/// Deterministic timer-driven state machine for Quick Look on hover (iTermQuickLookHoverController).
#[derive(Debug)]
pub struct HoverState {
    mode: HoverMode,
    delay: Duration,
    auto_close_delay: Duration,
    allowlist: Allowlist,
    includes_plain_text_urls: bool,
    cue_settle_delay: Option<Duration>,

    pending_open_at: Option<Instant>,
    pending_cue_at: Option<Instant>,
    auto_close_at: Option<Instant>,

    pending_pane: Option<PaneId>,
    pending_point: Option<(f32, f32)>,
    resting_point: Option<(f32, f32)>,
    resting_cell: Option<HoverCell>,
    generation: u64,

    cue: Option<HoverCue>,
    rejected_pane: Option<PaneId>,
    rejected_range: Option<Match>,
    rejected_declined: bool,

    command_down: bool,
    option_down: bool,
    window_active: bool,

    open_pane: Option<PaneId>,
    open_url: Option<String>,
    open_range: Option<Match>,
    clicked_in_preview: bool,
    pointer_in_preview: bool,
}

impl Default for HoverState {
    fn default() -> Self {
        Self {
            mode: HoverMode::Off,
            delay: Duration::from_secs_f64(DEFAULT_HOVER_DELAY),
            auto_close_delay: Duration::from_secs_f64(DEFAULT_AUTO_CLOSE_DELAY),
            allowlist: Allowlist::default(),
            includes_plain_text_urls: false,
            cue_settle_delay: Some(CUE_SETTLE_DELAY),
            pending_open_at: None,
            pending_cue_at: None,
            auto_close_at: None,
            pending_pane: None,
            pending_point: None,
            resting_point: None,
            resting_cell: None,
            generation: 0,
            cue: None,
            rejected_pane: None,
            rejected_range: None,
            rejected_declined: false,
            command_down: false,
            option_down: false,
            window_active: false,
            open_pane: None,
            open_url: None,
            open_range: None,
            clicked_in_preview: false,
            pointer_in_preview: false,
        }
    }
}

impl HoverState {
    pub fn from_globals(g: &Globals) -> Self {
        let mut s = Self::default();
        s.configure_from_globals(g);
        s
    }

    pub fn configure_from_globals(&mut self, g: &Globals) {
        let mode = HoverMode::from_i64(g.int(MODE_KEY));
        let delay = Duration::from_secs_f64(g.number(DELAY_KEY).unwrap_or(DEFAULT_HOVER_DELAY).max(0.0));
        let auto_close = Duration::from_secs_f64(g.number(AUTO_CLOSE_DELAY_KEY).unwrap_or(DEFAULT_AUTO_CLOSE_DELAY).max(0.0));
        let allowlist = Allowlist::from_globals(g);
        let includes_plain = g.bool(PLAIN_TEXT_URLS_KEY);
        self.configure(mode, delay, auto_close, allowlist, includes_plain);
    }

    pub fn configure(&mut self, mode: HoverMode, delay: Duration, auto_close_delay: Duration, allowlist: Allowlist, includes_plain_text_urls: bool) {
        self.mode = mode;
        self.delay = delay;
        self.auto_close_delay = auto_close_delay;
        self.allowlist = allowlist;
        self.includes_plain_text_urls = includes_plain_text_urls;
        self.cancel_pending_open();
        self.clear_cue();
        self.forget_rejected_link();
    }

    pub fn mode(&self) -> HoverMode {
        self.mode
    }

    pub fn includes_plain_text_urls(&self) -> bool {
        self.includes_plain_text_urls
    }

    pub fn allowlist(&self) -> &Allowlist {
        &self.allowlist
    }

    pub fn cue(&self) -> Option<&HoverCue> {
        self.cue.as_ref()
    }

    pub fn open_pane(&self) -> Option<PaneId> {
        self.open_pane
    }

    pub fn open_url(&self) -> Option<&str> {
        self.open_url.as_deref()
    }

    pub fn is_open(&self) -> bool {
        self.open_url.is_some()
    }

    pub fn set_cue_settle_delay(&mut self, delay: Option<Duration>) {
        self.cue_settle_delay = delay;
    }

    /// Next deadline the event loop must wake up for; None when completely idle.
    pub fn next_deadline(&self) -> Option<Instant> {
        [self.pending_cue_at, self.pending_open_at, self.auto_close_at].into_iter().flatten().min()
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn pointer_moved<F>(
        &mut self,
        now: Instant,
        target: Option<(PaneId, (f32, f32), HoverCell)>,
        command_down: bool,
        option_down: bool,
        window_active: bool,
        has_deliberate_preview: bool,
        immediate_lookup: F,
    ) where
        F: FnOnce(PaneId, (f32, f32)) -> ImmediateLookup,
    {
        self.command_down = command_down;
        self.option_down = option_down;
        self.window_active = window_active;
        self.cancel_pending_open();
        if has_deliberate_preview {
            return;
        }
        if let Some((pane, _, cell)) = target {
            if self.cue.as_ref().is_some_and(|c| c.pane != pane || !match_contains(&c.range, cell.line, cell.col)) {
                self.clear_pending_cue();
            }
            if self.is_open() {
                if self.is_inside_open_link(pane, cell) || self.pointer_in_preview {
                    self.cancel_auto_close();
                    return;
                }
                self.start_auto_close_if_needed(now);
            }
        } else {
            self.clear_pending_cue();
            if self.is_open() && !self.pointer_in_preview {
                self.start_auto_close_if_needed(now);
            }
        }
        if !self.hover_allowed(command_down, option_down, window_active) {
            self.clear_pending_cue();
            return;
        }
        let Some((pane, point, cell)) = target else {
            self.clear_pending_cue();
            return;
        };
        if (self.cue.is_none() || self.cue_belongs_to_open_preview())
            && self.mode == HoverMode::Hover
            && let Some(settle) = self.cue_settle_delay
        {
            if self.rejected_pane == Some(pane) && self.rejected_range.as_ref().is_some_and(|r| match_contains(r, cell.line, cell.col)) {
                if self.rejected_declined {
                    self.schedule_pending_open(now, pane, point, cell);
                }
                return;
            }
            self.forget_rejected_link();
            match immediate_lookup(pane, point) {
                ImmediateLookup::Link { url, range } => {
                    if !match_contains(&range, cell.line, cell.col) {
                        return;
                    }
                    if !self.allowlist.allows(&url) {
                        self.rejected_pane = Some(pane);
                        self.rejected_range = Some(range);
                        self.rejected_declined = Allowlist::is_web_url(&url);
                        if self.rejected_declined {
                            self.schedule_pending_open(now, pane, point, cell);
                        }
                        return;
                    }
                    self.show_cue_if_wanted(pane, url, range, true);
                }
                ImmediateLookup::NoLink { range } => {
                    if let Some(r) = range
                        && match_contains(&r, cell.line, cell.col)
                    {
                        self.rejected_pane = Some(pane);
                        self.rejected_range = Some(r);
                        self.rejected_declined = false;
                    }
                    return;
                }
                ImmediateLookup::Unknown => {
                    if settle < self.delay {
                        self.pending_pane = Some(pane);
                        self.pending_point = Some(point);
                        self.pending_cue_at = Some(now + settle);
                    }
                }
            }
        }
        self.schedule_pending_open(now, pane, point, cell);
    }

    pub fn modifiers_changed(&mut self, command_down: bool, option_down: bool) {
        self.command_down = command_down;
        self.option_down = option_down;
        if self.mode == HoverMode::CommandHover && !(command_down && !option_down) {
            self.cancel_pending_open();
        }
    }

    pub fn mouse_down(&mut self) {
        self.cancel_pending_open();
        self.clear_pending_cue();
        self.forget_rejected_link();
    }

    pub fn key_down(&mut self) {
        self.cancel_pending_open();
        self.clear_pending_cue();
        self.forget_rejected_link();
    }

    pub fn scrolled(&mut self) {
        self.cancel_pending_open();
        self.clear_pending_cue();
        self.forget_rejected_link();
    }

    pub fn content_changed(&mut self) {
        self.forget_rejected_link();
    }

    /// Called when content shifted (scrollback overflow, screen switch, resize). Returns true if the
    /// caller should replay a pointer move at the current pointer cell.
    pub fn content_shifted(&mut self, current_cell: Option<HoverCell>) -> bool {
        self.forget_rejected_link();
        let has_pending_cue = self.cue.is_some() && !self.cue_belongs_to_open_preview();
        if self.pending_point.is_none() && !has_pending_cue && !self.is_open() {
            return false;
        }
        let Some(cell) = current_cell else {
            self.cancel_pending_open();
            self.clear_pending_cue();
            return false;
        };
        if self.resting_cell == Some(cell) {
            return false;
        }
        self.cancel_pending_open();
        self.clear_pending_cue();
        true
    }

    /// Called when the pointer leaves the terminal window outside the popover: cancels pending
    /// hover/cue work and lets auto-close close any open preview after its delay.
    pub fn cursor_left(&mut self, now: Instant) -> Option<HoverEvent> {
        self.cancel_pending_open();
        if !self.cue_belongs_to_open_preview() {
            self.clear_cue();
        }
        self.pointer_left_preview(now, false);
        None
    }

    pub fn deactivated(&mut self) -> Option<HoverEvent> {
        self.cancel_pending_open();
        self.clear_cue();
        self.forget_rejected_link();
        if self.is_open() && !self.clicked_in_preview {
            self.reset_to_idle();
            return Some(HoverEvent::ClosePreview);
        }
        None
    }

    pub fn pointer_entered_preview(&mut self) {
        if !self.is_open() {
            return;
        }
        self.pointer_in_preview = true;
        self.cancel_auto_close();
    }

    pub fn pointer_left_preview(&mut self, now: Instant, inside_open_link: bool) {
        self.pointer_in_preview = false;
        if !self.is_open() || inside_open_link {
            return;
        }
        self.start_auto_close_if_needed(now);
    }

    pub fn preview_clicked(&mut self) {
        if !self.is_open() {
            return;
        }
        self.clicked_in_preview = true;
        self.cancel_auto_close();
    }

    pub fn preview_closed(&mut self) {
        self.cancel_pending_open();
        self.clear_cue();
        self.reset_to_idle();
    }

    /// Advances due timers (`pending_cue_at`, `pending_open_at`, `auto_close_at`).
    pub fn tick(&mut self, now: Instant) -> Vec<HoverEvent> {
        let mut events = Vec::new();
        if self.auto_close_at.is_some_and(|t| now >= t) {
            self.auto_close_at = None;
            if self.cue_belongs_to_open_preview() {
                self.clear_cue();
            }
            self.reset_to_idle();
            events.push(HoverEvent::ClosePreview);
        }
        if self.pending_cue_at.is_some_and(|t| now >= t) {
            self.pending_cue_at = None;
            if let (Some(pane), Some(point)) = (self.pending_pane, self.pending_point) {
                events.push(HoverEvent::NeedResolve { pane, point, for_cue: true, generation: self.generation });
            }
        }
        if self.pending_open_at.is_some_and(|t| now >= t) {
            self.pending_open_at = None;
            if let (Some(pane), Some(point)) = (self.pending_pane.take(), self.pending_point.take()) {
                if let Some(cue) = self.cue.clone()
                    && cue.pane == pane
                {
                    if let Some(ev) = self.accept_resolved(pane, Some(cue.url), Some(cue.range), point) {
                        events.push(ev);
                    }
                } else {
                    events.push(HoverEvent::NeedResolve { pane, point, for_cue: false, generation: self.generation });
                }
            }
        }
        events
    }

    /// Supplies the result of an async/full link resolution (`NeedResolve`).
    pub fn finish_resolve(
        &mut self,
        generation: u64,
        pane: PaneId,
        point: (f32, f32),
        for_cue: bool,
        url: Option<String>,
        range: Option<Match>,
    ) -> Option<HoverEvent> {
        if generation != self.generation {
            return None;
        }
        if for_cue {
            if let (Some(url), Some(range)) = (url, range)
                && self.allowlist.allows(&url)
            {
                self.show_cue_if_wanted(pane, url, range, false);
            }
            return None;
        }
        self.accept_resolved(pane, url, range, point)
    }

    /// Confirms that the host actually opened the hover preview returned by `HoverEvent::OpenPreview`.
    pub fn mark_preview_opened(&mut self, pane: PaneId, url: String, range: Match) {
        self.cancel_auto_close();
        self.open_pane = Some(pane);
        self.open_url = Some(url);
        self.open_range = Some(range);
        self.clicked_in_preview = false;
        self.pointer_in_preview = false;
    }

    fn accept_resolved(&mut self, pane: PaneId, url: Option<String>, range: Option<Match>, point: (f32, f32)) -> Option<HoverEvent> {
        let (Some(url), Some(range)) = (url, range) else {
            return None;
        };
        if !self.allowlist.allows(&url) {
            return Allowlist::is_web_url(&url).then_some(HoverEvent::DeclinedLink { pane, url });
        }
        self.show_cue_if_wanted(pane, url.clone(), range, false);
        if self.open_url.as_deref() == Some(url.as_str()) && self.open_pane == Some(pane) {
            self.open_range = Some(range);
            self.cancel_auto_close();
            return None;
        }
        Some(HoverEvent::OpenPreview { pane, url, point, range })
    }

    fn hover_allowed(&self, command_down: bool, option_down: bool, window_active: bool) -> bool {
        if !window_active {
            return false;
        }
        match self.mode {
            HoverMode::Off => false,
            HoverMode::Hover => true,
            HoverMode::CommandHover => command_down && !option_down,
        }
    }

    fn is_inside_open_link(&self, pane: PaneId, cell: HoverCell) -> bool {
        self.open_pane == Some(pane) && self.open_range.as_ref().is_some_and(|r| match_contains(r, cell.line, cell.col))
    }

    fn schedule_pending_open(&mut self, now: Instant, pane: PaneId, point: (f32, f32), cell: HoverCell) {
        self.pending_pane = Some(pane);
        self.pending_point = Some(point);
        self.resting_point = Some(point);
        self.resting_cell = Some(cell);
        self.pending_open_at = Some(now + self.delay);
    }

    fn cancel_pending_open(&mut self) {
        self.pending_open_at = None;
        self.pending_cue_at = None;
        self.pending_pane = None;
        self.pending_point = None;
        self.resting_point = None;
        self.resting_cell = None;
        self.generation = self.generation.wrapping_add(1);
    }

    fn forget_rejected_link(&mut self) {
        self.rejected_pane = None;
        self.rejected_range = None;
        self.rejected_declined = false;
    }

    fn cue_belongs_to_open_preview(&self) -> bool {
        self.is_open() && self.cue.as_ref().is_some_and(|c| Some(c.url.as_str()) == self.open_url.as_deref() && Some(c.pane) == self.open_pane)
    }

    fn clear_cue(&mut self) {
        self.cue = None;
    }

    fn clear_pending_cue(&mut self) {
        if !self.cue_belongs_to_open_preview() {
            self.clear_cue();
        }
    }

    fn show_cue_if_wanted(&mut self, pane: PaneId, url: String, range: Match, immediate: bool) {
        if self.mode != HoverMode::Hover || self.cue_settle_delay.is_none() {
            return;
        }
        if self.cue.as_ref().is_some_and(|c| c.pane == pane && c.url == url && c.range == range) {
            return;
        }
        self.cue = Some(HoverCue { pane, url, range, immediate });
    }

    fn cancel_auto_close(&mut self) {
        self.auto_close_at = None;
    }

    fn start_auto_close_if_needed(&mut self, now: Instant) {
        if self.auto_close_at.is_some() || self.clicked_in_preview || self.auto_close_delay.is_zero() {
            return;
        }
        self.auto_close_at = Some(now + self.auto_close_delay);
    }

    fn reset_to_idle(&mut self) {
        self.cancel_auto_close();
        self.open_pane = None;
        self.open_url = None;
        self.open_range = None;
        self.clicked_in_preview = false;
        self.pointer_in_preview = false;
    }
}

pub fn match_contains(m: &Match, row: i32, col: usize) -> bool {
    let row = row.max(0) as usize;
    if row < m.start.row || row > m.end.row {
        return false;
    }
    if row == m.start.row && col < m.start.col {
        return false;
    }
    if row == m.end.row && col > m.end.col {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::find::Pos;

    #[test]
    fn entries_normalize_and_match_subdomains() {
        let forms = [
            "*.github.com",
            ".github.com",
            "https://github.com",
            "https://github.com/",
            "github.com/some/path?q=1",
            "github.com:443",
            "  GitHub.com.  ",
            "user@github.com",
        ];
        for form in forms {
            assert_eq!(Allowlist::normalized_entry(form).as_deref(), Some("github.com"), "{form}");
            let al = Allowlist::new(&[form], false);
            assert!(al.allows("https://github.com/a"), "{form}");
            assert!(al.allows("https://api.github.com/a"), "{form}");
            assert!(!al.allows("https://evilgithub.com/a"), "{form}");
            assert!(!al.allows("https://github.com.evil.com/a"), "{form}");
        }
        assert_eq!(Allowlist::normalized_entry("[::1]:8080").as_deref(), Some("::1"));
        assert_eq!(Allowlist::normalized_entry("[0:0:0:0:0:0:0:1]:8080").as_deref(), Some("::1"));
        for bad in [".", "*.", "", "   ", "https://", "[::1", "::1]", "foo:bar:baz", "[example.com]", "a\\b", "%65xample.com"] {
            assert_eq!(Allowlist::normalized_entry(bad), None, "{bad}");
            assert_eq!(Allowlist::normalized_host(bad), None, "{bad}");
        }
        // Backslash authority confusion cannot spoof allowlists.
        let example = Allowlist::new(&["example.com"], false);
        assert!(!example.allows("http://127.0.0.1\\@example.com/"));
        assert!(!example.allows("http://169.254.169.254\\@example.com/"));
        assert!(!example.allows("http://127.0.0.1\\foo.com"));
        assert!(!example.allows("https://evil.com\\@example.com/"));
        let foo = Allowlist::new(&["foo.com"], false);
        assert!(!foo.allows("http://127.0.0.1\\foo.com"));
        // Canonicalized IPv6 entries match expanded and compressed forms.
        let v6 = Allowlist::new(&["[0:0:0:0:0:0:0:1]"], false);
        assert!(v6.allows("http://[::1]/"));
        // IDN / punycode normalization matches ASCII punycode URLs.
        let idn = Allowlist::new(&["b\u{fc}cher.de"], false);
        assert!(idn.allows("https://xn--bcher-kva.de/"));
        assert!(!idn.allows("https://example.de/"));
        // Userinfo cannot spoof the host.
        let linear = Allowlist::new(&["linear.app"], false);
        assert!(!linear.allows("https://linear.app@evil.com/"));
        assert!(!linear.allows("https://user:linear.app@evil.com/"));
        // Non-web schemes are always refused.
        assert!(!Allowlist::new(&["example.com"], true).allows("file:///tmp/x"));
        assert!(!Allowlist::new(&["example.com"], true).allows("javascript:alert(1)"));
        assert!(!Allowlist::new(&["example.com"], true).allows("data:text/html,hi"));
        // Legacy comma/whitespace string format and sorted insertion.
        let mut g = Globals::empty(std::path::Path::new("ql-allowlist-test.toml"));
        g.set(ALLOWLIST_KEY, Value::String("*.github.com, https://linear.app/x\nGitHub.com .".into()));
        assert_eq!(Allowlist::saved_domains(&g), vec!["github.com", "linear.app"]);
        assert!(Allowlist::save_domain(&mut g, "anthropic.com"));
        assert!(!Allowlist::save_domain(&mut g, "https://GITHUB.com/"));
        assert_eq!(Allowlist::saved_domains(&g), vec!["anthropic.com", "github.com", "linear.app"]);
    }

    #[test]
    fn private_addresses_need_their_own_entry() {
        let allow_all = Allowlist::new::<&str>(&[], true);
        assert!(allow_all.allows("https://example.com/x"));
        assert!(allow_all.allows("http://93.184.216.34/"));
        assert!(allow_all.allows("http://172.32.0.1/"), "just outside 172.16/12");
        assert!(allow_all.allows("http://8.8.2056/"));
        assert!(allow_all.allows("http://1.2.3.example/"));
        for private in [
            "http://localhost:8080/",
            "http://127.0.0.1/",
            "http://127.1/",
            "http://0x7f.0.0.1/",
            "http://0177.0.0.1/",
            "http://0x7f000001/",
            "http://2130706433/",
            "http://10.1.2.3/",
            "http://172.16.0.1/",
            "http://172.31.255.255/",
            "http://192.168.1.1/admin",
            "http://169.254.169.254/latest/meta-data",
            "http://100.64.0.1/",
            "http://0.0.0.0/",
            "http://[::]/",
            "http://[::1]/",
            "http://[fe80::1]/",
            "http://[fd00::1]/",
            "http://[::ffff:192.168.1.1]/",
            "http://printer.local/",
            "http://router/",
            "http://app.localhost/",
            "http://db.internal/",
            "http://nas.home.arpa/",
            "http://127.0.0.1\\@example.com/",
            "http://169.254.169.254\\@example.com/",
            "http://127.0.0.1\\foo.com",
            "http://\u{ff11}\u{ff12}\u{ff17}.0.0.\u{ff11}/",
            "http://127.0.0.1\u{ff0e}/",
            "http://printer.\u{ff4c}\u{ff4f}\u{ff43}\u{ff41}\u{ff4c}/",
            "http://app.\u{ff4c}\u{ff4f}\u{ff43}\u{ff41}\u{ff4c}\u{ff48}\u{ff4f}\u{ff53}\u{ff54}/",
        ] {
            assert!(!allow_all.allows(private), "should refuse under allow_all: {private}");
        }
        let allow_all_plus_example = Allowlist::new(&["example.com"], true);
        assert!(!allow_all_plus_example.allows("http://127.0.0.1\\@example.com/"));
        assert!(!allow_all_plus_example.allows("http://169.254.169.254\\@example.com/"));
        assert!(!allow_all_plus_example.allows("http://127.0.0.1\\foo.com"));
        assert!(allow_all_plus_example.allows("https://example.com/ok"));
        // Explicit entry permits that private host, and only that host.
        let listed = Allowlist::new(&["192.168.1.1", "printer.local", "[::1]"], true);
        assert!(listed.allows("http://192.168.1.1/"));
        assert!(listed.allows("http://printer.local/"));
        assert!(listed.allows("http://[::1]:8080/"));
        assert!(!listed.allows("http://192.168.1.2/"));
    }

    #[test]
    fn hover_opens_after_the_delay_and_closes_after_leaving() {
        let mut st = HoverState::default();
        st.configure(
            HoverMode::Hover,
            Duration::from_millis(750),
            Duration::from_millis(1500),
            Allowlist::new(&["example.com"], false),
            false,
        );
        assert_eq!(st.next_deadline(), None, "no idle wakeups before hovering");

        let t0 = Instant::now();
        let range = Match { start: Pos { row: 1, col: 2 }, end: Pos { row: 1, col: 10 } };
        let link_cell = HoverCell { pane: 1, line: 1, col: 4, alt_screen: false };
        let away_cell = HoverCell { pane: 1, line: 4, col: 0, alt_screen: false };

        st.pointer_moved(t0, Some((1, (40.0, 20.0), link_cell)), false, false, true, false, |_, _| {
            ImmediateLookup::Link { url: "https://example.com/a".into(), range }
        });
        assert!(st.cue().is_some(), "immediate cue for OSC 8 hyperlink");
        assert_eq!(st.next_deadline(), Some(t0 + Duration::from_millis(750)));
        assert!(st.tick(t0 + Duration::from_millis(500)).is_empty());

        let evs = st.tick(t0 + Duration::from_millis(750));
        assert_eq!(evs, vec![HoverEvent::OpenPreview { pane: 1, url: "https://example.com/a".into(), point: (40.0, 20.0), range }]);
        st.mark_preview_opened(1, "https://example.com/a".into(), range);
        assert_eq!(st.next_deadline(), None, "open preview over link has no deadline");

        // Leaving link arms auto-close at 1.5s.
        let t_leave = t0 + Duration::from_millis(800);
        st.pointer_moved(t_leave, Some((1, (10.0, 80.0), away_cell)), false, false, true, false, |_, _| ImmediateLookup::NoLink { range: None });
        assert_eq!(st.next_deadline(), Some(t_leave + Duration::from_millis(1500)));
        assert!(st.tick(t_leave + Duration::from_millis(1000)).is_empty());

        let close = st.tick(t_leave + Duration::from_millis(1500));
        assert_eq!(close, vec![HoverEvent::ClosePreview]);
        assert!(!st.is_open());
        assert_eq!(st.next_deadline(), None, "zero idle wakeups after close");

        // Auto-close delay <= 0 never auto-closes; clicking inside also cancels auto-close.
        st.configure(
            HoverMode::Hover,
            Duration::from_millis(100),
            Duration::ZERO,
            Allowlist::new(&["example.com"], false),
            false,
        );
        let t1 = t_leave + Duration::from_secs(5);
        st.pointer_moved(t1, Some((1, (40.0, 20.0), link_cell)), false, false, true, false, |_, _| {
            ImmediateLookup::Link { url: "https://example.com/b".into(), range }
        });
        let evs = st.tick(t1 + Duration::from_millis(100));
        assert_eq!(evs.len(), 1);
        st.mark_preview_opened(1, "https://example.com/b".into(), range);
        st.pointer_moved(t1 + Duration::from_millis(200), Some((1, (10.0, 80.0), away_cell)), false, false, true, false, |_, _| ImmediateLookup::NoLink { range: None });
        assert_eq!(st.next_deadline(), None, "0 auto-close delay never schedules close");
    }

    #[test]
    fn leaving_the_window_closes_the_hover_preview_after_the_delay() {
        let mut st = HoverState::default();
        st.configure(
            HoverMode::Hover,
            Duration::from_millis(100),
            Duration::from_millis(1500),
            Allowlist::new(&["example.com"], false),
            false,
        );
        let t0 = Instant::now();
        // Simulated buffer-absolute row with scrollback history (e.g. history_size = 50, viewport line = 1).
        let abs_range = Match { start: Pos { row: 51, col: 2 }, end: Pos { row: 51, col: 10 } };
        let abs_cell = HoverCell { pane: 1, line: 51, col: 4, alt_screen: false };

        st.pointer_moved(t0, Some((1, (40.0, 20.0), abs_cell)), false, false, true, false, |_, _| {
            ImmediateLookup::Link { url: "https://example.com/scrollback".into(), range: abs_range }
        });
        assert_eq!(st.tick(t0 + Duration::from_millis(100)).len(), 1);
        st.mark_preview_opened(1, "https://example.com/scrollback".into(), abs_range);
        assert!(st.is_open());

        // Cursor leaves the terminal window outside the popover: must NOT abandon open_url or cancel auto-close.
        let t_left = t0 + Duration::from_millis(200);
        assert_eq!(st.cursor_left(t_left), None);
        assert!(st.is_open(), "hover preview remains open until auto-close elapses");
        assert_eq!(st.next_deadline(), Some(t_left + Duration::from_millis(1500)));

        // Auto-close fires and closes the preview cleanly.
        assert_eq!(st.tick(t_left + Duration::from_millis(1500)), vec![HoverEvent::ClosePreview]);
        assert!(!st.is_open());
        assert_eq!(st.next_deadline(), None);
    }

    #[test]
    fn plain_urls_need_the_setting() {
        assert!(should_hover_preview(true, false));
        assert!(!should_hover_preview(false, false));
        assert!(should_hover_preview(false, true));
        assert!(should_hover_preview(true, true));
    }

    #[test]
    fn an_unlisted_domain_offers_to_allow() {
        let mut tracker = OfferTracker::default();
        assert_eq!(tracker.should_offer("https://www.GitHub.com/owner/repo", false).as_deref(), Some("github.com"));
        // Once per domain.
        assert_eq!(tracker.should_offer("https://www.github.com/other", false), None);
        assert_eq!(tracker.should_offer("https://github.com/another", false), None);
        // Subdomains other than www keep their label.
        assert_eq!(tracker.should_offer("https://api.github.com/x", false).as_deref(), Some("api.github.com"));
        // Non-web schemes never offer.
        assert_eq!(tracker.should_offer("file:///tmp/x", false), None);
        // Never offer suppresses further offers.
        assert_eq!(tracker.should_offer("https://linear.app/", true), None);
    }
}
