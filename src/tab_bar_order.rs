//! Vertical tab bar search, sort order, section headings, and 2-second pointer-activity
//! snapshot hold (`iTerm2 3c658db0b fb962c884 cf8da29d3 2ee0b8dbd 955bfdcd4 f8832b2e3`).

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::time::{Duration, Instant};

use unicode_normalization::char::{decompose_canonical, is_combining_mark};

/// Placeholder text in the vertical tab bar search field (`TabBarSearchController.swift`).
pub const SEARCH_PLACEHOLDER: &str = "Search Tabs";
/// Arrangement dictionary key (`TERMINAL_ARRANGEMENT_TAB_BAR_ORDER`).
pub const ARRANGEMENT_KEY: &str = "Tab Bar Order";
/// Prefix on section heading identifiers so they cannot collide with real tab group ids.
pub const SECTION_ID_PREFIX: &str = "iTermTabBarOrderSection:";
/// Identifier for the Directory order's fallback `"Other"` section.
pub const OTHER_SECTION_ID: &str = "iTermTabBarOrderSection:other";
/// Indent in points applied to tabs under a section heading (`PSMTabBarControl.sectionGuideOffset`).
pub const SECTION_INDENT: f32 = 12.0;
/// How long pointer activity holds a sorted/searched vertical tab bar before re-sorting (`f8832b2e3`).
pub const POINTER_HOLD_INTERVAL: Duration = Duration::from_secs(2);

/// Search match highlight background (`srgb(1, 0.9, 0.2)` in `PSMTabSearchHighlight.swift`).
pub const SEARCH_HIGHLIGHT_BG_SRGB: [f32; 4] = [1.0, 0.9, 0.2, 1.0];
/// Search match highlight text color (`NSColor.black` in `PSMTabSearchHighlight.swift`).
pub const SEARCH_HIGHLIGHT_FG: crate::palette::Rgb = crate::palette::rgb(0, 0, 0);

/// How a vertical tab bar groups tabs into sections (`TabBarOrderMode` in `TabBarOrder.swift`,
/// shown as the Group By menu). 1.1.19 saved this as the whole order, with the same integers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum TabGroupBy {
    /// The window's order, with its tab groups.
    #[default]
    None = 0,
    Status = 1,
    Directory = 2,
}

impl TabGroupBy {
    pub const ALL: [TabGroupBy; 3] = [Self::None, Self::Status, Self::Directory];

    pub fn from_int(v: i64) -> Option<Self> {
        match v {
            0 => Some(Self::None),
            1 => Some(Self::Status),
            2 => Some(Self::Directory),
            _ => None,
        }
    }

    pub fn as_int(self) -> i64 {
        self as i64
    }

    /// Exact menu item title (`TabBarGroup.*MenuItem`).
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Status => "Status",
            Self::Directory => "Directory",
        }
    }

    /// Exact menu item tooltip (`TabBarGroup.*ToolTip`).
    pub fn menu_tooltip(self) -> &'static str {
        match self {
            Self::None => "Don\u{2019}t group tabs. Your own tab groups are still shown.",
            Self::Status => "Show tabs in a section for each status, most urgent first. Snoozed tabs go last.",
            Self::Directory => "Show tabs in a section for each working directory",
        }
    }

    /// Exact group button tooltip (`TabBarGroup.ButtonToolTip.*`).
    pub fn button_tooltip(self) -> &'static str {
        match self {
            Self::None => "Group tabs. Tabs aren\u{2019}t grouped, apart from your own tab groups.",
            Self::Status => "Group tabs. Tabs are in a section for each status.",
            Self::Directory => "Group tabs. Tabs are in a section for each directory.",
        }
    }

    /// Sections replace the window's tab groups (`tabBarHidesTabGroups`).
    pub fn hides_tab_groups(self) -> bool {
        self != Self::None
    }
}

/// How a vertical tab bar sorts tabs within each section (`TabBarSortMode`). The integers are
/// iTerm2's saved values; 6 was removed upstream before it shipped and is never reused.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum TabSortBy {
    #[default]
    Manual = 0,
    Name = 1,
    CreationTime = 2,
    LastOutput = 3,
    RecentlyUsed = 4,
    UnreadFirst = 5,
}

impl TabSortBy {
    /// Menu order: Unsorted; Name; Recently Used, Last Output, Creation Time; Unread First.
    pub const MENU: [TabSortBy; 6] =
        [Self::Manual, Self::Name, Self::RecentlyUsed, Self::LastOutput, Self::CreationTime, Self::UnreadFirst];

    pub fn from_int(v: i64) -> Option<Self> {
        match v {
            0 => Some(Self::Manual),
            1 => Some(Self::Name),
            2 => Some(Self::CreationTime),
            3 => Some(Self::LastOutput),
            4 => Some(Self::RecentlyUsed),
            5 => Some(Self::UnreadFirst),
            _ => None,
        }
    }

    pub fn as_int(self) -> i64 {
        self as i64
    }

    /// Exact menu item title (`TabBarSort.*MenuItem`).
    pub fn label(self) -> &'static str {
        match self {
            Self::Manual => "Unsorted",
            Self::Name => "Name",
            Self::RecentlyUsed => "Recently Used",
            Self::LastOutput => "Last Output",
            Self::CreationTime => "Creation Time",
            Self::UnreadFirst => "Unread First",
        }
    }

    /// Whether a separator comes before this item in the menu (between kinds).
    pub fn separator_before(self) -> bool {
        matches!(self, Self::Name | Self::RecentlyUsed | Self::UnreadFirst)
    }
}

/// The two choices a drawn vertical bar needs to know (the direction only changes the order).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct OrderMode {
    pub group: TabGroupBy,
    pub sort: TabSortBy,
}

/// The tooltip of the vertical tab bar's button under the pointer: Group By's names the current
/// grouping. Menu items show none (the native menus take no tooltips).
pub fn button_tip(hit: Option<crate::tab_layout::Hit>, group: TabGroupBy) -> Option<&'static str> {
    match hit? {
        crate::tab_layout::Hit::OrderButton => Some(group.button_tooltip()),
        crate::tab_layout::Hit::SortButton => Some(SORT_BUTTON_TOOLTIP),
        _ => None,
    }
}

/// A button's tooltip after a pointer move, as the tab tips wait (NSButton's toolTip waits too):
/// `hovered` is the tip of the button under the pointer. A shown tip stays while the pointer is on
/// its button; until it shows, each move starts the wait again. It shows once `delay` has passed.
pub fn rest_button_tip(cur: Option<(&'static str, std::time::Instant)>, hovered: Option<&'static str>, now: std::time::Instant, delay: std::time::Duration) -> Option<(&'static str, std::time::Instant)> {
    let t = hovered?;
    match cur {
        Some((u, since)) if u == t && now >= since + delay => Some((u, since)),
        _ => Some((t, now)),
    }
}

/// Exact sort button tooltip (`TabBarSort.ButtonToolTip`).
pub const SORT_BUTTON_TOOLTIP: &str = "Sort tabs within each group. Pick the sort that\u{2019}s shown again to reverse it.";

/// What picking `picked` in the Sort By menu does: the sort that is shown again reverses, a new
/// one starts in its usual direction, and Unsorted never reverses (`sortMenuItemPicked`).
pub fn pick_sort(sort: TabSortBy, reversed: bool, picked: TabSortBy) -> (TabSortBy, bool) {
    if picked == sort {
        (sort, picked != TabSortBy::Manual && !reversed)
    } else {
        (picked, false)
    }
}

/// The grouping, sort and direction a window saves (`Tab Bar Order`, `Tab Bar Sort`,
/// `Tab Bar Sort Reversed`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SavedOrder {
    pub group: TabGroupBy,
    pub sort: TabSortBy,
    pub reversed: bool,
}

impl SavedOrder {
    /// Reads the saved integers. Old saves have only the order (0, 1, 2); an unknown value is
    /// the default, and an unknown sort drops its direction too.
    pub fn from_saved(order: Option<i64>, sort: Option<i64>, reversed: bool) -> Self {
        let group = order.and_then(TabGroupBy::from_int).unwrap_or_default();
        match sort.and_then(TabSortBy::from_int) {
            Some(sort) if sort != TabSortBy::Manual => Self { group, sort, reversed },
            _ => Self { group, sort: TabSortBy::Manual, reversed: false },
        }
    }

    /// `(order, sort, reversed)` as saved; the sort is `None` while unsorted.
    pub fn to_saved(self) -> (i64, Option<i64>, bool) {
        let sorted = self.sort != TabSortBy::Manual;
        (self.group.as_int(), sorted.then(|| self.sort.as_int()), sorted && self.reversed)
    }
}

pub fn is_section_id(id: Option<&str>) -> bool {
    id.is_some_and(|s| s.starts_with(SECTION_ID_PREFIX))
}

/// Folds `text` to lowercase base characters (NFD with combining marks stripped), recording
/// for each folded byte the byte range `[orig_start, orig_end)` in `text`. Trailing combining
/// marks on a base character extend that character's `orig_end` so highlights cover the whole
/// accented cluster.
fn fold_with_byte_map(text: &str) -> (String, Vec<(usize, usize)>) {
    let mut folded = String::with_capacity(text.len());
    let mut map: Vec<(usize, usize)> = Vec::with_capacity(text.len());
    let mut last_group_start_folded: Option<usize> = None;

    for (start, ch) in text.char_indices() {
        let end = start + ch.len_utf8();
        if is_combining_mark(ch) {
            if let Some(gs) = last_group_start_folded {
                for span in &mut map[gs..] {
                    span.1 = end;
                }
            }
            continue;
        }
        let group_start = folded.len();
        let mut emitted = false;
        decompose_canonical(ch, |d| {
            if is_combining_mark(d) {
                return;
            }
            for lc in d.to_lowercase() {
                if is_combining_mark(lc) {
                    continue;
                }
                let mut buf = [0u8; 4];
                let s = lc.encode_utf8(&mut buf);
                folded.push_str(s);
                for _ in 0..s.len() {
                    map.push((start, end));
                }
                emitted = true;
            }
        });
        if emitted {
            last_group_start_folded = Some(group_start);
        }
    }
    (folded, map)
}

fn fold_query(query: &str) -> String {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    fold_with_byte_map(trimmed).0
}

/// Returns non-overlapping byte ranges in `text` matching `query` case- and diacritic-insensitively
/// (`PSMTabSearchHighlight.highlighting`).
pub fn match_spans(text: &str, query: &str) -> Vec<Range<usize>> {
    let q = fold_query(query);
    if q.is_empty() || text.is_empty() {
        return Vec::new();
    }
    let (folded, map) = fold_with_byte_map(text);
    if folded.is_empty() || q.len() > folded.len() {
        return Vec::new();
    }
    let mut spans: Vec<Range<usize>> = Vec::new();
    let mut pos = 0;
    while pos + q.len() <= folded.len() {
        let Some(rel) = folded[pos..].find(&q) else {
            break;
        };
        let fstart = pos + rel;
        let fend = fstart + q.len();
        let orig_start = map[fstart].0;
        let orig_end = map[fend - 1].1;
        if let Some(prev) = spans.last_mut()
            && orig_start <= prev.end
        {
            prev.end = prev.end.max(orig_end);
        } else {
            spans.push(orig_start..orig_end);
        }
        pos = fend;
    }
    spans
}

/// True when any string in `texts` matches `query` case- and diacritic-insensitively.
pub fn matches_texts<'a, I>(texts: I, query: &str) -> bool
where
    I: IntoIterator<Item = &'a str>,
{
    let q = fold_query(query);
    if q.is_empty() {
        return true;
    }
    texts.into_iter().any(|t| {
        if t.is_empty() {
            return false;
        }
        let (folded, _) = fold_with_byte_map(t);
        folded.contains(&q)
    })
}

/// One tab's inputs for `apply_search` (`TabBarSearchTab`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchTab {
    pub texts: Vec<String>,
    pub group_names: Vec<String>,
    pub group_id: Option<String>,
    pub parent_group_id: Option<String>,
    pub hidden: bool,
    pub parent_collapsed: bool,
}

/// Output of `apply_search` (`TabBarSearchResult`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchResult {
    pub group_ids: Vec<Option<String>>,
    pub parent_group_ids: Vec<Option<String>>,
    pub hidden: Vec<bool>,
    pub parent_collapsed: Vec<bool>,
    pub matches: Vec<bool>,
    pub is_searching: bool,
}

impl SearchResult {
    pub fn first_match_index(&self) -> Option<usize> {
        self.matches.iter().position(|&m| m)
    }

    pub fn group_keys(&self, pinned: &[bool]) -> Vec<String> {
        self.group_ids
            .iter()
            .enumerate()
            .map(|(i, g)| {
                let group = g.as_deref().unwrap_or("");
                let parent = self.parent_group_ids[i].as_deref().unwrap_or("");
                let is_pinned = pinned.get(i).copied().unwrap_or(false);
                format!("{}\u{1}{parent}\u{1}{group}", if is_pinned { "pinned" } else { "unpinned" })
            })
            .collect()
    }
}

/// Filters tabs by `query`, keeping groups with a match expanded and dropping groups without one.
pub fn apply_search(query: &str, tabs: &[SearchTab]) -> SearchResult {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return SearchResult {
            group_ids: tabs.iter().map(|t| t.group_id.clone()).collect(),
            parent_group_ids: tabs.iter().map(|t| t.parent_group_id.clone()).collect(),
            hidden: tabs.iter().map(|t| t.hidden).collect(),
            parent_collapsed: tabs.iter().map(|t| t.parent_collapsed).collect(),
            matches: vec![true; tabs.len()],
            is_searching: false,
        };
    }
    let matches: Vec<bool> = tabs
        .iter()
        .map(|t| {
            matches_texts(t.texts.iter().map(String::as_str), trimmed)
                || matches_texts(t.group_names.iter().map(String::as_str), trimmed)
        })
        .collect();
    let mut kept_groups: HashSet<&str> = HashSet::new();
    for (tab, &shown) in tabs.iter().zip(&matches) {
        if !shown {
            continue;
        }
        if let Some(g) = tab.group_id.as_deref() {
            kept_groups.insert(g);
        }
        if let Some(p) = tab.parent_group_id.as_deref() {
            kept_groups.insert(p);
        }
    }
    let mut group_ids = Vec::with_capacity(tabs.len());
    let mut parent_group_ids = Vec::with_capacity(tabs.len());
    for tab in tabs {
        if let Some(g) = tab.group_id.as_deref().filter(|g| kept_groups.contains(g)) {
            group_ids.push(Some(g.to_string()));
            parent_group_ids.push(tab.parent_group_id.clone());
        } else if let Some(p) = tab.parent_group_id.as_deref().filter(|p| kept_groups.contains(p)) {
            group_ids.push(Some(p.to_string()));
            parent_group_ids.push(None);
        } else {
            group_ids.push(None);
            parent_group_ids.push(None);
        }
    }
    SearchResult {
        group_ids,
        parent_group_ids,
        hidden: matches.iter().map(|&m| !m).collect(),
        parent_collapsed: vec![false; tabs.len()],
        matches,
        is_searching: true,
    }
}

/// One tab's metadata for ordering (`TabBarOrderTab` / `TabBarOrderLiveTab`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OrderTab {
    pub key: u64,
    pub pinned: bool,
    /// `0..patterns.len()` for matched pattern, `patterns.len()` for unmatched, `> patterns.len()` for none.
    pub status_priority: usize,
    pub snoozed: bool,
    pub directory: Option<String>,
    /// The tab's own group id: a move stays inside it, and a run of tabs sharing it sorts together.
    pub group: Option<String>,
    /// Plain title, for the Name sort.
    pub title: String,
    /// When it was created, in microseconds on any clock shared by all tabs.
    pub created: u64,
    /// When it last showed output (or was created), on the same clock.
    pub last_output: u64,
    /// Higher for a tab used more recently; 0 if it never was.
    pub last_used: u64,
    /// Output, a bell, or an end of output not yet seen.
    pub unread: bool,
}

impl OrderTab {
    /// Whether anything that places it, other than whether it is pinned and its group, differs.
    fn placement_differs(&self, other: &OrderTab) -> bool {
        self.status_priority != other.status_priority
            || self.snoozed != other.snoozed
            || self.directory != other.directory
            || self.title != other.title
            || self.created != other.created
            || self.last_output != other.last_output
            || self.last_used != other.last_used
            || self.unread != other.unread
    }
}

/// Section heading in a sorted vertical tab bar (`TabBarOrderSection`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrderSection {
    pub identifier: String,
    pub name: String,
    /// Dimmed parent path shown before `name` (e.g. `"~/git/"`), or `None`.
    pub detail: Option<String>,
    /// Full standardized path for tooltip, or `None`.
    pub tool_tip: Option<String>,
}

/// Result of applying `TabBarOrder` to a list of tabs (`TabBarOrderResult`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrderResult {
    /// Indices into the input tabs in display order.
    pub order: Vec<usize>,
    /// Per tab in manual order: its section identifier or `None`.
    pub section_identifiers: Vec<Option<String>>,
    /// Section headings in the order they appear.
    pub sections: Vec<OrderSection>,
    /// Per tab in manual order: equal for tabs that `move_order_sorted` can swap.
    pub move_keys: Vec<String>,
}

/// How two tabs compare under a sort, before it is reversed (`TabBarOrder.compare`).
fn compare_tabs(l: &OrderTab, r: &OrderTab, sort: TabSortBy) -> Ordering {
    match sort {
        TabSortBy::Manual => Ordering::Equal,
        TabSortBy::Name => compare_component_natural(&l.title, &r.title),
        TabSortBy::CreationTime => l.created.cmp(&r.created),
        // Most recent first.
        TabSortBy::LastOutput => r.last_output.cmp(&l.last_output),
        TabSortBy::RecentlyUsed => r.last_used.cmp(&l.last_used),
        // Unread first.
        TabSortBy::UnreadFirst => r.unread.cmp(&l.unread),
    }
}

/// Computes the sorted tab order and section headings (`TabBarOrder.apply`). `sort` and
/// `reversed` say how tabs are sorted within a section; ties keep manual order either way round.
pub fn apply_order(
    mode: TabGroupBy,
    tabs: &[OrderTab],
    sort: TabSortBy,
    reversed: bool,
    status_patterns: &[&str],
    home: Option<&str>,
) -> OrderResult {
    let n = tabs.len();
    let pinned: Vec<usize> = (0..n).filter(|&i| tabs[i].pinned).collect();
    let unpinned: Vec<usize> = (0..n).filter(|&i| !tabs[i].pinned).collect();
    // Equal for tabs that can trade places: in the same section (or run) and group. A sort would
    // undo a move past a tab it tells apart, so only tabs it ties trade. Tied tabs are next to
    // each other once sorted, so comparing neighbors finds them. Pinned tabs are never sorted,
    // so any two of them can.
    let move_keys = |order: &[usize], key: &dyn Fn(usize) -> String| -> Vec<String> {
        let mut tie = vec![0usize; n];
        let mut current = 0;
        let mut previous: Option<usize> = None;
        for &i in order {
            if previous.is_some_and(|p| compare_tabs(&tabs[p], &tabs[i], sort) != Ordering::Equal) {
                current += 1;
            }
            tie[i] = current;
            previous = Some(i);
        }
        (0..n)
            .map(|i| {
                let t = &tabs[i];
                let (prefix, tie_key) = if t.pinned { ("pinned".to_string(), String::new()) } else { (key(i), tie[i].to_string()) };
                format!("{prefix}\u{1}{}\u{1}{tie_key}", t.group.as_deref().unwrap_or(""))
            })
            .collect()
    };
    let precedes = |a: &usize, b: &usize| -> Ordering {
        let o = compare_tabs(&tabs[*a], &tabs[*b], sort);
        (if reversed { o.reverse() } else { o }).then(a.cmp(b))
    };

    match mode {
        TabGroupBy::None => {
            if sort == TabSortBy::Manual {
                let order: Vec<usize> = (0..n).collect();
                let move_keys = move_keys(&order, &|_| "unpinned".to_string());
                return OrderResult { order, section_identifiers: vec![None; n], sections: Vec::new(), move_keys };
            }
            // The bar shows the window's tab groups, so sort within each run of tabs that share
            // one. Every run keeps its place and pinned tabs are not sorted. A move stays in its
            // run: in another, the sort would show it somewhere else.
            let mut order = Vec::with_capacity(n);
            let mut runs = vec![0usize; n];
            let (mut start, mut run) = (0, 0);
            while start < n {
                let mut end = start + 1;
                while end < n && tabs[end].pinned == tabs[start].pinned && tabs[end].group == tabs[start].group {
                    end += 1;
                }
                let mut members: Vec<usize> = (start..end).collect();
                if !tabs[start].pinned {
                    members.sort_by(precedes);
                }
                for &i in &members {
                    runs[i] = run;
                }
                order.extend(members);
                run += 1;
                start = end;
            }
            let move_keys = move_keys(&order, &|i| format!("run:{}", runs[i]));
            OrderResult { order, section_identifiers: vec![None; n], sections: Vec::new(), move_keys }
        }
        TabGroupBy::Status => {
            let mut sorted = unpinned;
            sorted.sort_by(|&a, &b| {
                let (la, lb) = (&tabs[a], &tabs[b]);
                la.snoozed.cmp(&lb.snoozed).then_with(|| {
                    // Snoozed tabs share one section. They keep the order of their status only
                    // when nothing else sorts them.
                    if la.status_priority != lb.status_priority && (!la.snoozed || sort == TabSortBy::Manual) {
                        la.status_priority.cmp(&lb.status_priority)
                    } else {
                        precedes(&a, &b)
                    }
                })
            });
            let mut order = Vec::with_capacity(n);
            order.extend(pinned);
            order.extend(sorted.iter().copied());
            let keys = move_keys(&order, &|i| {
                let t = &tabs[i];
                if t.snoozed && sort != TabSortBy::Manual {
                    "status:snoozed".to_string()
                } else {
                    format!("status:{}:{}", t.snoozed, t.status_priority)
                }
            });
            let mut sections: Vec<OrderSection> = Vec::new();
            let mut identifiers = vec![None; n];
            for &i in &sorted {
                let sec = status_section(&tabs[i], status_patterns);
                if sections.last().is_none_or(|last| last.identifier != sec.identifier) {
                    sections.push(sec.clone());
                }
                identifiers[i] = Some(sec.identifier);
            }
            OrderResult { order, section_identifiers: identifiers, sections, move_keys: keys }
        }
        TabGroupBy::Directory => {
            let mut section_order: Vec<String> = Vec::new();
            let mut members: HashMap<String, Vec<usize>> = HashMap::new();
            let mut section_map: HashMap<String, OrderSection> = HashMap::new();
            let mut identifiers = vec![None; n];
            for i in unpinned {
                let sec = directory_section(tabs[i].directory.as_deref(), home);
                if !members.contains_key(&sec.identifier) {
                    if sec.identifier != OTHER_SECTION_ID {
                        section_order.push(sec.identifier.clone());
                    }
                    section_map.insert(sec.identifier.clone(), sec.clone());
                }
                members.entry(sec.identifier.clone()).or_default().push(i);
                identifiers[i] = Some(sec.identifier);
            }
            section_order.sort_by(|a, b| {
                let pa = section_map.get(a).and_then(|s| s.tool_tip.as_deref()).unwrap_or("");
                let pb = section_map.get(b).and_then(|s| s.tool_tip.as_deref()).unwrap_or("");
                if directory_precedes(pa, pb) {
                    Ordering::Less
                } else if directory_precedes(pb, pa) {
                    Ordering::Greater
                } else {
                    Ordering::Equal
                }
            });
            if members.contains_key(OTHER_SECTION_ID) {
                section_order.push(OTHER_SECTION_ID.to_string());
            }
            let mut order = Vec::with_capacity(n);
            order.extend(pinned);
            for sid in &section_order {
                if let Some(m) = members.get_mut(sid) {
                    m.sort_by(precedes);
                    order.extend(m.iter().copied());
                }
            }
            let move_keys = move_keys(&order, &|i| identifiers[i].clone().unwrap_or_default());
            let sections = section_order.iter().filter_map(|sid| section_map.get(sid).cloned()).collect();
            OrderResult { order, section_identifiers: identifiers, sections, move_keys }
        }
    }
}

fn status_section(tab: &OrderTab, patterns: &[&str]) -> OrderSection {
    let prefix = format!("{SECTION_ID_PREFIX}status:");
    if tab.snoozed {
        return OrderSection {
            identifier: format!("{prefix}snoozed"),
            name: "Snoozed".to_string(),
            detail: None,
            tool_tip: None,
        };
    }
    let p = tab.status_priority;
    if p < patterns.len() {
        let pattern = patterns[p];
        return OrderSection {
            identifier: format!("{prefix}{p}:{pattern}"),
            name: status_section_name(pattern),
            detail: None,
            tool_tip: None,
        };
    }
    if p == patterns.len() {
        return OrderSection {
            identifier: format!("{prefix}unmatched"),
            name: "Other".to_string(),
            detail: None,
            tool_tip: None,
        };
    }
    OrderSection {
        identifier: format!("{prefix}none"),
        name: "No Status".to_string(),
        detail: None,
        tool_tip: None,
    }
}

fn status_section_name(pattern: &str) -> String {
    match pattern.to_lowercase().as_str() {
        "wait" => "Waiting".to_string(),
        "done" => "Done".to_string(),
        "error" => "Error".to_string(),
        "work" => "Working".to_string(),
        "background" => "Background".to_string(),
        "idle" => "Idle".to_string(),
        _ => {
            let mut chars = pattern.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        }
    }
}

/// Lexically standardizes a path without touching the filesystem (`localfs` safe).
/// Converts OSC 7 `file` Windows paths like `/C:/foo` to `C:\foo`, expands `~` when `home` is
/// given, resolves `.` and `..`, and strips trailing slashes (preserving `/` or `C:\`).
pub fn standardize_path(raw: &str, home: Option<&str>) -> String {
    let mut s = raw.trim().to_string();
    if let Some(rest) = s.strip_prefix('/') {
        let bytes = rest.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            s = rest.replace('/', "\\");
        }
    }
    if let Some(h) = home.filter(|h| !h.is_empty()) {
        let h_norm = h.trim_end_matches(['/', '\\']);
        if s == "~" {
            s = h_norm.to_string();
        } else if let Some(rest) = s.strip_prefix("~/").or_else(|| s.strip_prefix("~\\")) {
            let sep = if h_norm.contains('\\') { '\\' } else { '/' };
            s = format!("{h_norm}{sep}{rest}");
        }
    }
    let is_win = s.as_bytes().get(1) == Some(&b':') || s.starts_with("\\\\");
    let sep = if is_win { '\\' } else { '/' };
    if is_win {
        s = s.replace('/', "\\");
        let (drive, rest) = if s.as_bytes().get(1) == Some(&b':') {
            (&s[..2], &s[2..])
        } else {
            ("", s.as_str())
        };
        let rooted = rest.starts_with('\\');
        let mut parts: Vec<&str> = Vec::new();
        for comp in rest.split('\\') {
            match comp {
                "" | "." => {}
                ".." => {
                    if let Some(&last) = parts.last()
                        && last != ".."
                    {
                        parts.pop();
                    } else if !rooted {
                        parts.push("..");
                    }
                }
                c => parts.push(c),
            }
        }
        if drive.is_empty() {
            if rooted {
                format!("\\{}", parts.join("\\"))
            } else {
                parts.join("\\")
            }
        } else if parts.is_empty() {
            format!("{drive}\\")
        } else {
            format!("{drive}\\{}", parts.join("\\"))
        }
    } else {
        let rooted = s.starts_with('/');
        let mut parts: Vec<&str> = Vec::new();
        for comp in s.split('/') {
            match comp {
                "" | "." => {}
                ".." => {
                    if let Some(&last) = parts.last()
                        && last != ".."
                    {
                        parts.pop();
                    } else if !rooted {
                        parts.push("..");
                    }
                }
                c => parts.push(c),
            }
        }
        if rooted {
            format!("{sep}{}", parts.join("/"))
        } else {
            parts.join("/")
        }
    }
}

fn is_win_root(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() == 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
}

fn abbreviate_home(path: &str, home: Option<&str>) -> String {
    let Some(h) = home.filter(|h| !h.is_empty()) else {
        return path.to_string();
    };
    let h_norm = standardize_path(h, None);
    if path == h_norm {
        return "~".to_string();
    }
    if let Some(rest) = path.strip_prefix(&h_norm)
        && (rest.starts_with('/') || rest.starts_with('\\'))
    {
        return format!("~{}", rest.replace('\\', "/"));
    }
    path.to_string()
}

fn split_parent_and_name(standardized: &str) -> (&str, &str) {
    if standardized == "/" || is_win_root(standardized) {
        return ("", standardized);
    }
    if let Some(pos) = standardized.rfind(['/', '\\']) {
        let name = &standardized[pos + 1..];
        let parent = if pos == 0 {
            "/"
        } else if pos == 2 && standardized.as_bytes().get(1) == Some(&b':') {
            &standardized[..3]
        } else {
            &standardized[..pos]
        };
        (parent, name)
    } else {
        ("", standardized)
    }
}

fn directory_section(directory: Option<&str>, home: Option<&str>) -> OrderSection {
    let Some(dir) = directory.filter(|d| !d.is_empty()) else {
        return OrderSection {
            identifier: OTHER_SECTION_ID.to_string(),
            name: "Other".to_string(),
            detail: None,
            tool_tip: None,
        };
    };
    let standardized = standardize_path(dir, home);
    let home_std = home.filter(|h| !h.is_empty()).map(|h| standardize_path(h, None));
    let is_home = home_std.as_deref() == Some(standardized.as_str());
    let (name, detail) = if is_home {
        ("Home".to_string(), None)
    } else if standardized == "/" || is_win_root(&standardized) {
        (standardized.clone(), None)
    } else {
        let (parent, name) = split_parent_and_name(&standardized);
        let parent_abbrev = abbreviate_home(parent, home);
        let detail = if parent_abbrev.is_empty() {
            None
        } else if parent_abbrev.ends_with('/') || parent_abbrev.ends_with('\\') {
            Some(parent_abbrev)
        } else if parent_abbrev.starts_with('~') || !parent_abbrev.contains('\\') {
            Some(format!("{parent_abbrev}/"))
        } else {
            Some(format!("{parent_abbrev}\\"))
        };
        (name.to_string(), detail)
    };
    OrderSection {
        identifier: format!("{SECTION_ID_PREFIX}dir:{standardized}"),
        name,
        detail,
        tool_tip: Some(standardized),
    }
}

fn path_components(path: &str) -> Vec<&str> {
    if path.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    if path.starts_with('/') {
        out.push("/");
        for p in path[1..].split('/').filter(|s| !s.is_empty()) {
            out.push(p);
        }
    } else if path.as_bytes().get(1) == Some(&b':') {
        out.push(&path[..2]);
        for p in path[2..].split(['\\', '/']).filter(|s| !s.is_empty()) {
            out.push(p);
        }
    } else {
        for p in path.split(['/', '\\']).filter(|s| !s.is_empty()) {
            out.push(p);
        }
    }
    out
}

fn read_number_run<'a>(iter: &mut std::iter::Peekable<std::str::CharIndices<'a>>, src: &'a str) -> (&'a str, usize) {
    let start = iter.peek().unwrap().0;
    let mut end = start;
    while let Some(&(idx, c)) = iter.peek() {
        if c.is_ascii_digit() {
            end = idx + c.len_utf8();
            iter.next();
        } else {
            break;
        }
    }
    let slice = &src[start..end];
    (slice.trim_start_matches('0'), slice.len())
}

/// Finder-like natural component comparison (`localizedStandardCompare` equivalent).
fn compare_component_natural(a: &str, b: &str) -> Ordering {
    let mut ia = a.char_indices().peekable();
    let mut ib = b.char_indices().peekable();
    while let (Some(&(_, ca)), Some(&(_, cb))) = (ia.peek(), ib.peek()) {
        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let (na, la) = read_number_run(&mut ia, a);
            let (nb, lb) = read_number_run(&mut ib, b);
            let ord = na.len().cmp(&nb.len()).then_with(|| na.cmp(nb)).then_with(|| la.cmp(&lb));
            if ord != Ordering::Equal {
                return ord;
            }
            continue;
        }
        ia.next();
        ib.next();
        let ord = ca.to_lowercase().cmp(cb.to_lowercase());
        if ord != Ordering::Equal {
            return ord;
        }
    }
    match (ia.peek(), ib.peek()) {
        (None, None) => a.cmp(b),
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        _ => unreachable!(),
    }
}

/// Compares two directory paths component by component so subdirectories immediately follow
/// their parent directory (`TabBarOrder.directoryPrecedes`).
pub fn directory_precedes(lhs: &str, rhs: &str) -> bool {
    let l = path_components(lhs);
    let r = path_components(rhs);
    for (a, b) in l.iter().zip(r.iter()) {
        match compare_component_natural(a, b) {
            Ordering::Less => return true,
            Ordering::Greater => return false,
            Ordering::Equal => {}
        }
    }
    l.len() < r.len()
}

/// Next or previous visible tab index in `visible` (in manual order), wrapping around.
pub fn adjacent_visible_in_manual(visible: &[bool], selected_index: usize, offset: i32) -> Option<usize> {
    let count = visible.len();
    if count == 0 || offset == 0 || selected_index >= count {
        return None;
    }
    let step: isize = if offset > 0 { 1 } else { -1 };
    let mut i = selected_index;
    for _ in 1..count.max(2) {
        let next = ((i as isize + step).rem_euclid(count as isize)) as usize;
        i = next;
        if i == selected_index {
            break;
        }
        if visible[i] {
            return Some(i);
        }
    }
    None
}

/// Next or previous visible tab index (in manual order) following `display_order`.
pub fn adjacent_visible_in_order(
    order: &[usize],
    visible: &[bool],
    selected_index: usize,
    offset: i32,
) -> Option<usize> {
    let pos = order.iter().position(|&i| i == selected_index)?;
    let visible_in_order: Vec<bool> = order.iter().map(|&i| visible.get(i).copied().unwrap_or(false)).collect();
    adjacent_visible_in_manual(&visible_in_order, pos, offset).map(|p| order[p])
}

/// Nearest visible tab to select when closing `closing_index` (`TabBarSearch.replacementIndex`).
pub fn replacement_index_in_manual(visible: &[bool], closing_index: usize, prefer_left: bool) -> Option<usize> {
    if closing_index >= visible.len() {
        return None;
    }
    let left = (0..closing_index).rev().find(|&i| visible[i]);
    let right = ((closing_index + 1)..visible.len()).find(|&i| visible[i]);
    if prefer_left { left.or(right) } else { right.or(left) }
}

/// Nearest visible tab to select when closing `closing_index` in `display_order`.
pub fn replacement_index_in_order(
    order: &[usize],
    visible: &[bool],
    closing_index: usize,
    prefer_left: bool,
) -> Option<usize> {
    let pos = order.iter().position(|&i| i == closing_index)?;
    let visible_in_order: Vec<bool> = order.iter().map(|&i| visible.get(i).copied().unwrap_or(false)).collect();
    replacement_index_in_manual(&visible_in_order, pos, prefer_left).map(|p| order[p])
}

/// Nearest visible tab to select when closing `closing_index` using a captured `display_ids` order
/// (e.g. captured before tab removal cleared the closing tab's status).
pub fn replacement_index_from_display_ids(
    live_ids: &[u64],
    display_ids: &[u64],
    visible: &[bool],
    closing_index: usize,
    prefer_left: bool,
) -> Option<usize> {
    let order = tabs_in_display_order(live_ids, display_ids);
    replacement_index_in_order(&order, visible, closing_index, prefer_left)
}

/// Move Tab Left/Right in a sorted bar: swaps with nearest visible peer in the same section/status
/// and group (`TabBarOrder.moveOrder`).
pub fn move_order_sorted(
    result: &OrderResult,
    visible: &[bool],
    selected_index: usize,
    offset: i32,
) -> Option<Vec<usize>> {
    let count = result.move_keys.len();
    if visible.len() != count || selected_index >= count || !visible[selected_index] || offset == 0 {
        return None;
    }
    let key = &result.move_keys[selected_index];
    let shown: Vec<usize> = result
        .order
        .iter()
        .copied()
        .filter(|&i| result.move_keys[i] == *key && visible[i])
        .collect();
    if shown.len() <= 1 {
        return None;
    }
    let pos = shown.iter().position(|&i| i == selected_index)?;
    let mut new_shown = shown.clone();
    new_shown.remove(pos);
    if offset > 0 {
        if pos + 1 < shown.len() {
            new_shown.insert(pos + 1, selected_index);
        } else {
            new_shown.insert(0, selected_index);
        }
    } else if pos > 0 {
        new_shown.insert(pos - 1, selected_index);
    } else {
        new_shown.push(selected_index);
    }
    let mut order: Vec<usize> = (0..count).collect();
    let mut places = shown;
    places.sort_unstable();
    for (place, tab) in places.into_iter().zip(new_shown) {
        order[place] = tab;
    }
    Some(order)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct SearchKeyParts<'a> {
    pinned: &'a str,
    parent: &'a str,
    group: &'a str,
}

impl<'a> SearchKeyParts<'a> {
    fn parse(key: &'a str) -> Self {
        let mut it = key.split('\u{1}');
        Self {
            pinned: it.next().unwrap_or(""),
            parent: it.next().unwrap_or(""),
            group: it.next().unwrap_or(""),
        }
    }

    fn top_level(&self) -> &'a str {
        if self.parent.is_empty() { self.group } else { self.parent }
    }
}

/// Move Tab Left/Right while searching in Manual mode (`TabBarSearch.moveOrder`).
pub fn move_order_searching(
    group_keys: &[String],
    visible: &[bool],
    selected_index: usize,
    offset: i32,
) -> Option<Vec<usize>> {
    let count = group_keys.len();
    if count != visible.len() || selected_index >= count || !visible[selected_index] || offset == 0 {
        return None;
    }
    let mine = SearchKeyParts::parse(&group_keys[selected_index]);
    let step: isize = if offset > 0 { 1 } else { -1 };

    let mut j = selected_index as isize + step;
    while (0..count as isize).contains(&j) && !visible[j as usize] {
        j += step;
    }
    if (0..count as isize).contains(&j) {
        let ju = j as usize;
        let theirs = SearchKeyParts::parse(&group_keys[ju]);
        if theirs.pinned == mine.pinned {
            if mine.top_level().is_empty() && !theirs.top_level().is_empty() {
                let mut end = ju as isize;
                while (0..count as isize).contains(&(end + step)) {
                    let k = SearchKeyParts::parse(&group_keys[(end + step) as usize]);
                    if k.pinned == theirs.pinned && k.top_level() == theirs.top_level() {
                        end += step;
                    } else {
                        break;
                    }
                }
                let mut order: Vec<usize> = (0..count).collect();
                order.remove(selected_index);
                order.insert(end as usize, selected_index);
                return Some(order);
            }
            if mine.parent.is_empty() && !mine.group.is_empty() && theirs.parent == mine.group {
                let mut end = ju as isize;
                while (0..count as isize).contains(&(end + step)) {
                    if SearchKeyParts::parse(&group_keys[(end + step) as usize]) == theirs {
                        end += step;
                    } else {
                        break;
                    }
                }
                let mut order: Vec<usize> = (0..count).collect();
                order.remove(selected_index);
                order.insert(end as usize, selected_index);
                return Some(order);
            }
        }
    }

    // Swap with nearest visible peer with the same group key.
    let mut k = selected_index as isize + step;
    while (0..count as isize).contains(&k) {
        let ku = k as usize;
        if visible[ku] && group_keys[ku] == group_keys[selected_index] {
            let mut order: Vec<usize> = (0..count).collect();
            order.swap(selected_index, ku);
            return Some(order);
        }
        k += step;
    }

    if mine.parent.is_empty() {
        let in_section = |k: SearchKeyParts<'_>| {
            k.pinned == mine.pinned && (mine.top_level().is_empty() || k.top_level() == mine.top_level())
        };
        let shown: Vec<usize> = (0..count)
            .filter(|&i| i != selected_index && visible[i] && in_section(SearchKeyParts::parse(&group_keys[i])))
            .collect();
        let forward = offset > 0;
        let mut edge = if forward { *shown.first()? } else { *shown.last()? };
        let ep = SearchKeyParts::parse(&group_keys[edge]);
        let back_step: isize = if forward { -1 } else { 1 };
        while (0..count as isize).contains(&(edge as isize + back_step)) {
            let next = (edge as isize + back_step) as usize;
            let kp = SearchKeyParts::parse(&group_keys[next]);
            let same_run = if mine.top_level().is_empty() {
                !ep.top_level().is_empty() && kp.pinned == ep.pinned && kp.top_level() == ep.top_level()
            } else {
                !ep.parent.is_empty() && kp == ep
            };
            if same_run {
                edge = next;
            } else {
                break;
            }
        }
        let mut order: Vec<usize> = (0..count).collect();
        order.remove(selected_index);
        order.insert(edge, selected_index);
        return Some(order);
    }

    let key = &group_keys[selected_index];
    let peers: Vec<usize> = (0..count).filter(|&i| visible[i] && &group_keys[i] == key).collect();
    if peers.len() <= 1 {
        return None;
    }
    let mut order: Vec<usize> = (0..count).collect();
    order.remove(selected_index);
    if offset > 0 {
        order.insert(peers[0], selected_index);
    } else {
        order.insert(*peers.last().unwrap(), selected_index);
    }
    Some(order)
}

/// Maps `live_tab_ids` into the display order recorded in `applied_tab_ids`, appending any
/// new tabs not yet in `applied_tab_ids` at the end in manual order (`PseudoTerminal+TabNumbers.swift`).
pub fn tabs_in_display_order(live_tab_ids: &[u64], applied_tab_ids: &[u64]) -> Vec<usize> {
    let mut id_to_idx: HashMap<u64, usize> = HashMap::with_capacity(live_tab_ids.len());
    for (i, &id) in live_tab_ids.iter().enumerate() {
        id_to_idx.insert(id, i);
    }
    let mut seen: HashSet<usize> = HashSet::with_capacity(live_tab_ids.len());
    let mut out = Vec::with_capacity(live_tab_ids.len());
    for &id in applied_tab_ids {
        if let Some(&idx) = id_to_idx.get(&id)
            && seen.insert(idx)
        {
            out.push(idx);
        }
    }
    for idx in 0..live_tab_ids.len() {
        if seen.insert(idx) {
            out.push(idx);
        }
    }
    out
}

/// Maps each tab in `live_tab_ids` to its 1-based display number in `applied_tab_ids` order
/// (computing all N numbers in a single O(N) pass).
pub fn display_numbers(live_tab_ids: &[u64], applied_tab_ids: &[u64]) -> Vec<usize> {
    let order = tabs_in_display_order(live_tab_ids, applied_tab_ids);
    let mut out = vec![0usize; live_tab_ids.len()];
    for (pos, &tab_idx) in order.iter().enumerate() {
        if let Some(slot) = out.get_mut(tab_idx) {
            *slot = pos + 1;
        }
    }
    out
}

/// Resolved view of a vertical tab bar combining order, search filtering, and section headings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BarView {
    pub order: OrderMode,
    pub is_searching: bool,
    pub is_sorted: bool,
    /// Indices into the window's manual tab list in the order the bar shows them.
    pub display_order: Vec<usize>,
    /// Parallel to manual tabs: true when hidden by a collapsed group or non-matching search.
    pub hidden: Vec<bool>,
    /// Parallel to manual tabs: true when matching search (all true when not searching).
    pub matches: Vec<bool>,
    /// Section headings in display order (empty in Manual mode).
    pub sections: Vec<OrderSection>,
    /// Parallel to manual tabs: index into `sections` when sorted and in a section.
    pub tab_section: Vec<Option<usize>>,
    /// Parallel to manual tabs: effective group id during Manual search (kept groups expanded).
    pub group_ids: Vec<Option<String>>,
    pub parent_group_ids: Vec<Option<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct OrderSummary {
    order: Vec<usize>,
    sections: Vec<String>,
    membership: Vec<Option<String>>,
}

impl OrderSummary {
    fn of(res: &OrderResult) -> Self {
        Self {
            order: res.order.clone(),
            sections: res.sections.iter().map(|s| s.identifier.clone()).collect(),
            membership: res.section_identifiers.clone(),
        }
    }
}

/// Per-window controller state for vertical tab bar search, sort order, and 2s pointer hold.
#[derive(Clone, Debug, Default)]
pub struct BarOrderState {
    /// Group By.
    pub mode: TabGroupBy,
    /// Sort By, and whether it runs the other way.
    pub sort: TabSortBy,
    pub reversed: bool,
    /// Set when a selection holds tabs in their places (`holdForSelection`), until it is released.
    selection_hold_until: Option<Instant>,
    pub search_query: String,
    snapshot: HashMap<u64, OrderTab>,
    search_text_snapshot: HashMap<u64, (String, String)>,
    applied_tab_ids: Vec<u64>,
    applied_summary: Option<OrderSummary>,
    last_pointer_activity: Option<Instant>,
    pointer_inside_bar: bool,
    pointer_down: bool,
    /// A tab or group is being dragged: tabs keep their places wherever the pointer is.
    drag_hold: bool,
    held_back: bool,
    /// Pre-built buffers reused across frames so `BarCache` probes allocate zero bytes.
    pub cached_display_order: Vec<usize>,
    /// 1-based display number per manual tab index from the last `build_view(..., store = true)` pass.
    pub cached_display_numbers: Vec<usize>,
    pub cached_tab_sections: Vec<Option<usize>>,
    pub cached_section_inputs: Vec<OrderSection>,
    /// Held search filter result from the last `build_view(..., store = true)` pass.
    pub cached_search: Option<SearchResult>,
}

impl BarOrderState {
    pub fn is_searching(&self) -> bool {
        !self.search_query.trim().is_empty()
    }

    pub fn is_holding_back(&self) -> bool {
        self.held_back
    }

    pub fn is_pointer_down(&self) -> bool {
        self.pointer_down
    }

    pub fn applied_tab_ids(&self) -> &[u64] {
        &self.applied_tab_ids
    }

    pub fn set_mode(&mut self, mode: TabGroupBy) -> bool {
        if self.mode == mode {
            return false;
        }
        self.mode = mode;
        self.reset_applied();
        true
    }

    /// A tab drag began or ended. True when it released held changes.
    pub fn set_drag_hold(&mut self, on: bool) -> bool {
        let ended = self.drag_hold && !on;
        self.drag_hold = on;
        if ended && self.held_back && !self.is_holding(Instant::now()) {
            self.held_back = false;
            return true;
        }
        false
    }

    /// Sets Sort By and its direction. True when either changed.
    pub fn set_sort(&mut self, sort: TabSortBy, reversed: bool) -> bool {
        let reversed = reversed && sort != TabSortBy::Manual;
        if self.sort == sort && self.reversed == reversed {
            return false;
        }
        self.sort = sort;
        self.reversed = reversed;
        self.reset_applied();
        true
    }

    /// What a drawn bar needs to know of the order.
    pub fn order_mode(&self) -> OrderMode {
        OrderMode { group: self.mode, sort: self.sort }
    }

    /// The order can differ from the window's: it groups tabs, or sorts them.
    pub fn reorders_tabs(&self) -> bool {
        self.mode != TabGroupBy::None || self.sort != TabSortBy::Manual
    }

    /// Sections take the place of the window's tab groups (`tabBarHidesTabGroups`).
    pub fn hides_tab_groups(&self) -> bool {
        self.mode.hides_tab_groups()
    }

    fn reset_applied(&mut self) {
        self.snapshot.clear();
        self.applied_summary = None;
        self.applied_tab_ids.clear();
        self.held_back = false;
        self.cached_display_order.clear();
        self.cached_display_numbers.clear();
        self.cached_tab_sections.clear();
        self.cached_section_inputs.clear();
        self.cached_search = None;
    }

    pub fn clear_search(&mut self) -> bool {
        let had = !self.search_query.is_empty() || self.cached_search.is_some();
        self.search_query.clear();
        self.search_text_snapshot.clear();
        self.cached_search = None;
        if !self.reorders_tabs() {
            self.held_back = false;
        }
        had
    }

    pub fn reset_search_snapshot(&mut self) {
        self.search_text_snapshot.clear();
        self.cached_search = None;
        if !self.is_searching() && !self.reorders_tabs() {
            self.forget_applied();
        }
    }

    pub fn forget_applied(&mut self) {
        self.applied_summary = None;
        self.applied_tab_ids.clear();
        self.snapshot.clear();
        self.search_text_snapshot.clear();
        self.held_back = false;
        self.cached_display_order.clear();
        self.cached_display_numbers.clear();
        self.cached_tab_sections.clear();
        self.cached_section_inputs.clear();
        self.cached_search = None;
    }

    /// True while the pointer is over the vertical bar and either a mouse button is down or
    /// pointer activity happened within the last 2 seconds (`PSMTabBarControl.pointerIsHoldingTabs`).
    pub fn pointer_is_holding(&self, now: Instant) -> bool {
        if !self.pointer_inside_bar {
            return false;
        }
        if self.pointer_down {
            return true;
        }
        self.last_pointer_activity
            .is_some_and(|t| now.saturating_duration_since(t) < POINTER_HOLD_INTERVAL)
    }

    /// How long after a selection tabs keep their places (`TabBarOrderController.selectionHoldDuration`).
    pub const SELECTION_HOLD: Duration = Duration::from_secs(1);

    /// A tab was selected: tabs keep their places until selections stop for `SELECTION_HOLD`
    /// (`holdForSelection`). Selecting can move a tab, as under Recently Used, so stepping
    /// through tabs would otherwise go back and forth as each selected tab moved.
    pub fn hold_for_selection(&mut self, now: Instant) {
        if self.reorders_tabs() {
            self.selection_hold_until = Some(now + Self::SELECTION_HOLD);
        }
    }

    /// Whether a recent selection holds tabs in their places.
    pub fn is_holding_for_selection(&self, now: Instant) -> bool {
        self.selection_hold_until.is_some_and(|t| now < t)
    }

    /// Whether tabs should keep their places: a drag is under way, the pointer holds the bar, or
    /// a tab was just selected.
    pub fn is_holding(&self, now: Instant) -> bool {
        self.drag_hold || self.is_holding_for_selection(now) || self.pointer_is_holding(now)
    }

    /// Next deadline to wake and unfreeze a held snapshot, or `None` when idle (zero idle wakeups).
    pub fn hold_deadline(&self) -> Option<Instant> {
        if !self.held_back || self.drag_hold {
            return None;
        }
        let pointer = (self.pointer_inside_bar && !self.pointer_down)
            .then(|| self.last_pointer_activity.map(|t| t + POINTER_HOLD_INTERVAL))
            .flatten();
        match (pointer, self.selection_hold_until) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    }

    /// Records pointer motion/wheel inside or outside the vertical tab bar.
    /// Returns `true` when leaving the bar releases a held snapshot immediately.
    pub fn on_pointer_activity(&mut self, inside: bool, now: Instant) -> bool {
        self.pointer_inside_bar = inside;
        if inside {
            self.last_pointer_activity = Some(now);
            return false;
        }
        if self.held_back && !self.drag_hold && !self.pointer_down && !self.is_holding_for_selection(now) {
            self.held_back = false;
            return true;
        }
        false
    }

    /// Records mouse button press/release over the vertical tab bar.
    /// Returns `true` when releasing outside the hold window unfreezes held changes.
    pub fn set_pointer_down(&mut self, down: bool, now: Instant) -> bool {
        self.pointer_down = down;
        if down {
            if self.pointer_inside_bar {
                self.last_pointer_activity = Some(now);
            }
            return false;
        }
        if self.held_back && !self.is_holding(now) {
            self.held_back = false;
            return true;
        }
        false
    }

    /// Called when the pointer leaves the window (`WindowEvent::CursorLeft`).
    /// Returns `true` if held changes were released.
    pub fn on_pointer_left(&mut self) -> bool {
        self.pointer_inside_bar = false;
        self.pointer_down = false;
        if self.held_back && !self.drag_hold && !self.is_holding_for_selection(Instant::now()) {
            self.held_back = false;
            return true;
        }
        false
    }

    /// Checks whether the 2-second pointer-hold deadline has elapsed.
    /// Returns `true` if held changes are now released and the bar should rebuild.
    pub fn tick_hold(&mut self, now: Instant) -> bool {
        if !self.held_back || self.pointer_down {
            return false;
        }
        if !self.is_holding(now) {
            self.selection_hold_until = None;
            self.held_back = false;
            return true;
        }
        false
    }

    /// Evaluates the sorted order for `live_tabs`, using the held snapshot when `use_snapshot`
    /// is true and storing the applied snapshot when `store` is true.
    pub fn resolve_order(
        &mut self,
        live_tabs: &[OrderTab],
        status_patterns: &[&str],
        home: Option<&str>,
        use_snapshot: bool,
        store: bool,
    ) -> OrderResult {
        let mut differs_from_snapshot = false;
        let mut order_tabs = Vec::with_capacity(live_tabs.len());
        for live in live_tabs {
            if use_snapshot && let Some(held) = self.snapshot.get(&live.key) {
                if held.placement_differs(live) {
                    differs_from_snapshot = true;
                }
                order_tabs.push(OrderTab { pinned: live.pinned, group: live.group.clone(), ..held.clone() });
            } else {
                if store {
                    self.snapshot.insert(live.key, live.clone());
                }
                order_tabs.push(live.clone());
            }
        }
        if store {
            let keys: HashSet<u64> = live_tabs.iter().map(|t| t.key).collect();
            self.snapshot.retain(|k, _| keys.contains(k));
        }
        let result = apply_order(self.mode, &order_tabs, self.sort, self.reversed, status_patterns, home);
        if store && differs_from_snapshot && !self.held_back {
            let live_summary = OrderSummary::of(&apply_order(self.mode, live_tabs, self.sort, self.reversed, status_patterns, home));
            let shown_summary = OrderSummary::of(&result);
            if live_summary != shown_summary {
                self.held_back = true;
            }
        }
        if store {
            self.applied_summary = Some(OrderSummary::of(&result));
            self.applied_tab_ids = result.order.iter().filter_map(|&i| live_tabs.get(i).map(|t| t.key)).collect();
            if !use_snapshot {
                // Only clear if search isn't also holding changes (search checks below).
                if !self.is_searching() {
                    self.held_back = false;
                }
            }
        }
        result
    }

    /// Resolves `(title, subtitle)` for search matching, holding changes back while `use_snapshot`
    /// is true so tabs don't jump in or out from under the pointer.
    pub fn resolve_search_texts(
        &mut self,
        live: &[(u64, String, String)],
        use_snapshot: bool,
        store: bool,
    ) -> Vec<(String, String)> {
        let mut out = Vec::with_capacity(live.len());
        for (id, title, subtitle) in live {
            if use_snapshot && let Some(held) = self.search_text_snapshot.get(id) {
                if held.0 != *title || held.1 != *subtitle {
                    self.held_back = true;
                }
                out.push(held.clone());
            } else {
                if store {
                    self.search_text_snapshot.insert(*id, (title.clone(), subtitle.clone()));
                }
                out.push((title.clone(), subtitle.clone()));
            }
        }
        if store {
            let keys: HashSet<u64> = live.iter().map(|(id, _, _)| *id).collect();
            self.search_text_snapshot.retain(|k, _| keys.contains(k));
        }
        out
    }

    /// Computes the full `BarView` for a vertical bar (and updates `cached_*` buffers when `store`
    /// is true so `BarCache` probing allocates zero bytes).
    #[allow(clippy::too_many_arguments)]
    pub fn build_view(
        &mut self,
        vertical_active: bool,
        live_tabs: &[OrderTab],
        live_texts: &[(u64, String, String)],
        search_tabs: &[SearchTab],
        status_patterns: &[&str],
        home: Option<&str>,
        now: Instant,
        store: bool,
    ) -> BarView {
        let sorted = vertical_active && self.reorders_tabs();
        let hides_groups = sorted && self.hides_tab_groups();
        let searching = vertical_active && self.is_searching();
        let use_snapshot = (sorted || searching) && (self.held_back || self.is_holding(now));

        let texts = if searching {
            self.resolve_search_texts(live_texts, use_snapshot, store)
        } else {
            if store {
                self.search_text_snapshot.clear();
            }
            Vec::new()
        };

        let mut adjusted_search_tabs: Vec<SearchTab> = Vec::with_capacity(search_tabs.len());
        for (i, st) in search_tabs.iter().enumerate() {
            let mut copy = st.clone();
            if searching && let Some((title, subtitle)) = texts.get(i) {
                copy.texts = if !live_tabs[i].pinned && !subtitle.is_empty() {
                    vec![title.clone(), subtitle.clone()]
                } else {
                    vec![title.clone()]
                };
            }
            if hides_groups {
                copy.group_id = None;
                copy.parent_group_id = None;
                copy.hidden = false;
                copy.parent_collapsed = false;
            }
            adjusted_search_tabs.push(copy);
        }

        let query = if vertical_active { self.search_query.as_str() } else { "" };
        let search_res = apply_search(query, &adjusted_search_tabs);

        let view = if sorted {
            let ord = self.resolve_order(live_tabs, status_patterns, home, use_snapshot, store);
            // A section with no shown tabs goes away (`PseudoTerminal.m:10456-10468`).
            let mut shown_section_ids: HashSet<&str> = HashSet::new();
            for (i, sid) in ord.section_identifiers.iter().enumerate() {
                if let Some(s) = sid.as_deref()
                    && !search_res.hidden[i]
                {
                    shown_section_ids.insert(s);
                }
            }
            let mut sections: Vec<OrderSection> = Vec::new();
            let mut id_to_idx: HashMap<&str, usize> = HashMap::new();
            for sec in &ord.sections {
                if shown_section_ids.contains(sec.identifier.as_str()) {
                    let idx = sections.len();
                    id_to_idx.insert(sec.identifier.as_str(), idx);
                    sections.push(sec.clone());
                }
            }
            let tab_section: Vec<Option<usize>> = ord
                .section_identifiers
                .iter()
                .map(|sid| sid.as_deref().and_then(|s| id_to_idx.get(s).copied()))
                .collect();
            BarView {
                order: OrderMode { group: self.mode, sort: self.sort },
                is_searching: search_res.is_searching,
                is_sorted: true,
                display_order: ord.order,
                hidden: search_res.hidden,
                matches: search_res.matches,
                sections,
                tab_section,
                group_ids: if hides_groups { vec![None; live_tabs.len()] } else { search_res.group_ids },
                parent_group_ids: if hides_groups { vec![None; live_tabs.len()] } else { search_res.parent_group_ids },
            }
        } else {
            if store {
                self.applied_tab_ids.clear();
                self.applied_summary = None;
                self.snapshot.clear();
                if !use_snapshot {
                    self.held_back = false;
                }
            }
            BarView {
                order: OrderMode::default(),
                is_searching: search_res.is_searching,
                is_sorted: false,
                display_order: (0..live_tabs.len()).collect(),
                hidden: search_res.hidden,
                matches: search_res.matches,
                sections: Vec::new(),
                tab_section: vec![None; live_tabs.len()],
                group_ids: search_res.group_ids,
                parent_group_ids: search_res.parent_group_ids,
            }
        };

        if store {
            if !use_snapshot {
                self.held_back = false;
            }
            self.cached_display_order.clone_from(&view.display_order);
            self.cached_display_numbers.resize(live_tabs.len(), 0);
            self.cached_display_numbers.fill(0);
            for (pos, &tab_idx) in view.display_order.iter().enumerate() {
                if let Some(slot) = self.cached_display_numbers.get_mut(tab_idx) {
                    *slot = pos + 1;
                }
            }
            self.cached_tab_sections.clone_from(&view.tab_section);
            self.cached_section_inputs.clone_from(&view.sections);
            self.cached_search = if view.is_searching {
                Some(SearchResult {
                    group_ids: view.group_ids.clone(),
                    parent_group_ids: view.parent_group_ids.clone(),
                    hidden: view.hidden.clone(),
                    parent_collapsed: vec![false; live_tabs.len()],
                    matches: view.matches.clone(),
                    is_searching: true,
                })
            } else {
                None
            };
        }
        view
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorted_bar_keeps_its_display_order_during_a_drag() {
        let t0 = Instant::now();
        let mut state = BarOrderState { sort: TabSortBy::Name, ..Default::default() };
        let tab = |key: u64, title: &str| OrderTab { key, title: title.into(), ..Default::default() };
        let before = [tab(1, "a"), tab(2, "b")];
        state.resolve_order(&before, &[], None, false, true);
        state.set_drag_hold(true);
        // The pointer leaves the bar and the window, the button comes up, time passes.
        state.set_pointer_down(true, t0);
        state.on_pointer_activity(false, t0);
        let renamed = [tab(1, "z"), tab(2, "b")];
        let shown = state.resolve_order(&renamed, &[], None, state.is_holding(t0), true);
        assert_eq!(shown.order, vec![0, 1], "the rename waits");
        assert!(!state.on_pointer_left());
        assert!(!state.on_pointer_activity(false, t0));
        assert!(!state.set_pointer_down(false, t0));
        assert!(!state.tick_hold(t0 + Duration::from_secs(60)));
        assert_eq!(state.hold_deadline(), None, "no wakeups while it lasts");
        assert!(state.is_holding(t0 + Duration::from_secs(60)));
    }

    #[test]
    fn resort_runs_once_the_drag_ends() {
        let t0 = Instant::now();
        let mut state = BarOrderState { sort: TabSortBy::Name, ..Default::default() };
        let tab = |key: u64, title: &str| OrderTab { key, title: title.into(), ..Default::default() };
        state.resolve_order(&[tab(1, "a"), tab(2, "b")], &[], None, false, true);
        state.set_drag_hold(true);
        let renamed = [tab(1, "z"), tab(2, "b")];
        state.resolve_order(&renamed, &[], None, state.is_holding(t0), true);
        assert!(state.set_drag_hold(false), "the end of the drag releases the change");
        assert!(!state.is_holding(t0));
        assert_eq!(state.resolve_order(&renamed, &[], None, state.is_holding(t0), true).order, vec![1, 0]);
        assert!(!state.set_drag_hold(false), "once");
    }

    /// M6: a button's tip waits as a tab's does, then stays while the pointer is on its button.
    #[test]
    fn a_button_tip_waits_before_it_shows() {
        use std::time::{Duration, Instant};
        let delay = Duration::from_millis(500);
        let t0 = Instant::now();
        let shown = |tip: Option<(&'static str, Instant)>, now: Instant| tip.is_some_and(|(_, since)| now >= since + delay);
        let tip = rest_button_tip(None, Some(SORT_BUTTON_TOOLTIP), t0, delay);
        assert!(!shown(tip, t0), "not at once");
        let tip = rest_button_tip(tip, Some(SORT_BUTTON_TOOLTIP), t0 + Duration::from_millis(300), delay);
        assert!(!shown(tip, t0 + Duration::from_millis(600)), "a move before it shows starts the wait again");
        assert!(shown(tip, t0 + Duration::from_millis(800)));
        let later = t0 + Duration::from_millis(900);
        let kept = rest_button_tip(tip, Some(SORT_BUTTON_TOOLTIP), later, delay);
        assert!(shown(kept, later), "a shown tip stays on its button");
        let other = rest_button_tip(kept, Some("Group"), later, delay);
        assert!(!shown(other, later), "another button waits again");
        assert_eq!(rest_button_tip(kept, None, later, delay), None, "off the buttons it goes");
    }

    #[test]
    fn the_bar_buttons_show_their_tooltips() {
        use crate::tab_layout::Hit;
        assert_eq!(button_tip(Some(Hit::OrderButton), TabGroupBy::None), Some("Group tabs. Tabs aren\u{2019}t grouped, apart from your own tab groups."));
        assert_eq!(button_tip(Some(Hit::OrderButton), TabGroupBy::Status), Some("Group tabs. Tabs are in a section for each status."));
        assert_eq!(button_tip(Some(Hit::SortButton), TabGroupBy::Directory), Some(SORT_BUTTON_TOOLTIP));
        assert_eq!(button_tip(Some(Hit::Tab(0)), TabGroupBy::None), None);
        assert_eq!(button_tip(None, TabGroupBy::None), None);
    }

    fn order_tab(key: u64, pinned: bool, status_priority: usize, snoozed: bool, directory: Option<&str>) -> OrderTab {
        OrderTab {
            key,
            pinned,
            status_priority,
            snoozed,
            directory: directory.map(str::to_string),
            group: None,
            ..Default::default()
        }
    }

    #[test]
    fn search_matches_case_and_diacritic_insensitively_with_spans() {
        assert_eq!(match_spans("Cafe\u{0301} Latte", "cafe"), vec![0..6]);
        assert_eq!(match_spans("Café Résumé", "CAFE"), vec![0..5]);
        assert_eq!(match_spans("Café Résumé", "resume"), vec![6..14]);
        assert_eq!(match_spans("foo bar foo", "FOO"), vec![0..3, 8..11]);
        assert!(match_spans("alpha", "   ").is_empty());
        assert!(match_spans("alpha", "beta").is_empty());

        let tabs = vec![
            SearchTab {
                texts: vec!["Café".into(), "Idle".into()],
                group_names: vec!["Work".into()],
                group_id: Some("g1".into()),
                parent_group_id: None,
                hidden: true,
                parent_collapsed: false,
            },
            SearchTab {
                texts: vec!["Other".into()],
                group_names: vec!["Work".into()],
                group_id: Some("g1".into()),
                parent_group_id: None,
                hidden: true,
                parent_collapsed: false,
            },
            SearchTab {
                texts: vec!["Notes".into()],
                group_names: vec!["Personal".into()],
                group_id: Some("g2".into()),
                parent_group_id: None,
                hidden: false,
                parent_collapsed: false,
            },
        ];
        let res = apply_search("cafe", &tabs);
        assert!(res.is_searching);
        assert_eq!(res.matches, vec![true, false, false]);
        assert_eq!(res.hidden, vec![false, true, true]);
        // Group g1 has a match, so kept expanded; g2 has no match, so dropped.
        assert_eq!(res.group_ids, vec![Some("g1".into()), Some("g1".into()), None]);

        // Matching group name matches all its members.
        let by_group = apply_search("work", &tabs);
        assert_eq!(by_group.matches, vec![true, true, false]);
    }

    #[test]
    fn status_order_groups_headings_and_snoozed_in_iterm2_order() {
        let patterns = ["wait", "done", "error", "work", "background", "idle", "custom"];
        let none = patterns.len() + 1;
        let unmatched = patterns.len();
        let tabs = vec![
            order_tab(1, false, none, false, None),
            order_tab(2, false, 3, false, None),      // Working
            order_tab(3, false, 0, true, None),       // Snoozed (even though wait)
            order_tab(4, true, 5, false, None),       // Pinned stays first, no section
            order_tab(5, false, unmatched, false, None), // Other
            order_tab(6, false, 0, false, None),      // Waiting
            order_tab(7, false, 6, false, None),      // Custom
            order_tab(8, false, 1, false, None),      // Done
            order_tab(9, false, 2, false, None),      // Error
            order_tab(10, false, 4, false, None),     // Background
            order_tab(11, false, 5, false, None),     // Idle
        ];
        let res = apply_order(TabGroupBy::Status, &tabs, TabSortBy::Manual, false, &patterns, None);
        // Pinned tab (idx 3) first, then wait(5), done(7), error(8), work(1), background(9), idle(10), custom(6), unmatched(4), none(0), snoozed(2).
        assert_eq!(res.order, vec![3, 5, 7, 8, 1, 9, 10, 6, 4, 0, 2]);
        let headings: Vec<&str> = res.sections.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            headings,
            vec!["Waiting", "Done", "Error", "Working", "Background", "Idle", "Custom", "Other", "No Status", "Snoozed"]
        );
        assert_eq!(res.section_identifiers[3], None, "pinned tab has no section heading");
    }

    #[test]
    fn directory_order_groups_home_root_folders_and_other() {
        let home = "/Users/dev";
        let tabs = vec![
            order_tab(1, false, 99, false, None),
            order_tab(2, false, 99, false, Some("/Users/dev/git/zebra")),
            order_tab(3, false, 99, false, Some("/")),
            order_tab(4, false, 99, false, Some("/Users/dev")),
            order_tab(5, false, 99, false, Some("/Users/dev/git/alpha")),
            order_tab(6, false, 99, false, Some("/Users/dev/git/alpha/sub")),
            order_tab(7, true, 99, false, Some("/tmp")),
        ];
        let res = apply_order(TabGroupBy::Directory, &tabs, TabSortBy::Manual, false, &[], Some(home));
        // Pinned tab (idx 6) first; then "/", Home ("/Users/dev"), alpha, alpha/sub, zebra, then Other (idx 0).
        assert_eq!(res.order, vec![6, 2, 3, 4, 5, 1, 0]);
        let names_details: Vec<(&str, Option<&str>)> =
            res.sections.iter().map(|s| (s.name.as_str(), s.detail.as_deref())).collect();
        assert_eq!(
            names_details,
            vec![
                ("/", None),
                ("Home", None),
                ("alpha", Some("~/git/")),
                ("sub", Some("~/git/alpha/")),
                ("zebra", Some("~/git/")),
                ("Other", None),
            ]
        );
    }

    #[test]
    fn pointer_hold_freezes_order_for_two_seconds_of_activity() {
        let patterns = ["wait", "work", "idle"];
        let mut state = BarOrderState::default();
        state.set_mode(TabGroupBy::Status);

        let t0 = Instant::now();
        let initial = vec![order_tab(1, false, 1, false, None), order_tab(2, false, 2, false, None)];
        let res0 = state.resolve_order(&initial, &patterns, None, false, true);
        assert_eq!(res0.order, vec![0, 1]);
        assert_eq!(state.hold_deadline(), None, "idle bar has zero wakeups");

        // Pointer enters and moves over the vertical bar at t0.
        assert!(!state.on_pointer_activity(true, t0));
        assert!(state.pointer_is_holding(t0));
        assert_eq!(state.hold_deadline(), None, "no changes held back yet, so still zero wakeups");

        // At t0 + 500ms, tab 2 becomes Waiting (priority 0): held back under pointer.
        let t1 = t0 + Duration::from_millis(500);
        let updated = vec![order_tab(1, false, 1, false, None), order_tab(2, false, 0, false, None)];
        let frozen = state.resolve_order(&updated, &patterns, None, state.pointer_is_holding(t1), true);
        assert_eq!(frozen.order, vec![0, 1], "order freezes while pointer is active");
        assert!(state.is_holding_back());
        assert_eq!(state.hold_deadline(), Some(t0 + POINTER_HOLD_INTERVAL));

        // Pointer moves again at t1 -> deadline slides to t1 + 2s.
        assert!(!state.on_pointer_activity(true, t1));
        assert_eq!(state.hold_deadline(), Some(t1 + POINTER_HOLD_INTERVAL));
        assert!(!state.tick_hold(t1 + Duration::from_millis(1999)));
        assert!(state.is_holding_back());

        // After 2 seconds of pointer inactivity -> unfreezes and hold_deadline becomes None.
        let t2 = t1 + POINTER_HOLD_INTERVAL;
        assert!(state.tick_hold(t2));
        assert!(!state.is_holding_back());
        assert_eq!(state.hold_deadline(), None);
        let applied = state.resolve_order(&updated, &patterns, None, state.pointer_is_holding(t2), true);
        assert_eq!(applied.order, vec![1, 0], "re-sorts once pointer is idle for 2s");

        // Also unfreezes immediately when pointer leaves the bar.
        assert!(!state.on_pointer_activity(true, t2));
        let updated2 = vec![order_tab(1, false, 0, false, None), order_tab(2, false, 2, false, None)];
        let frozen2 = state.resolve_order(&updated2, &patterns, None, state.pointer_is_holding(t2), true);
        assert_eq!(frozen2.order, vec![1, 0]);
        assert!(state.is_holding_back());
        assert!(state.on_pointer_activity(false, t2 + Duration::from_millis(100)));
        assert!(!state.is_holding_back());
        assert_eq!(state.hold_deadline(), None);
    }

    #[test]
    fn tab_numbers_follow_display_order_when_sorted() {
        let patterns = ["wait", "work"];
        let mut state = BarOrderState::default();
        state.set_mode(TabGroupBy::Status);

        let tabs = vec![
            order_tab(101, false, 1, false, None), // Work -> 2nd in bar
            order_tab(102, false, 0, false, None), // Wait -> 1st in bar
            order_tab(103, false, 3, false, None), // No Status -> 3rd in bar
        ];
        let res = state.resolve_order(&tabs, &patterns, None, false, true);
        assert_eq!(res.order, vec![1, 0, 2]);
        assert_eq!(state.applied_tab_ids(), &[102, 101, 103]);

        let live_ids = [101, 102, 103];
        let shortcut_order = tabs_in_display_order(&live_ids, state.applied_tab_ids());
        assert_eq!(shortcut_order, vec![1, 0, 2]);

        // Even if a live status/dir hasn't been re-applied yet, shortcut order uses last applied.
        // A newly added tab (104) appends at the end in manual order.
        let with_new = [101, 102, 103, 104];
        assert_eq!(tabs_in_display_order(&with_new, state.applied_tab_ids()), vec![1, 0, 2, 3]);
        assert_eq!(display_numbers(&with_new, state.applied_tab_ids()), vec![2, 1, 3, 4]);

        // Returning to Manual clears stale cached_* vectors.
        assert!(state.set_mode(TabGroupBy::None));
        assert!(state.cached_display_order.is_empty());
        assert!(state.cached_tab_sections.is_empty());
        assert!(state.cached_section_inputs.is_empty());

        // Switching order via set_mode + build_view updates applied_tab_ids and display_numbers on frame 1.
        assert!(state.set_mode(TabGroupBy::Directory));
        let dir_tabs = vec![
            OrderTab { key: 101, pinned: false, status_priority: 0, snoozed: false, directory: Some("/tmp/z".into()), group: None, ..Default::default() },
            OrderTab { key: 102, pinned: false, status_priority: 0, snoozed: false, directory: Some("/tmp/a".into()), group: None, ..Default::default() },
            OrderTab { key: 103, pinned: false, status_priority: 0, snoozed: false, directory: Some("/tmp/m".into()), group: None, ..Default::default() },
        ];
        let search_empty = vec![
            SearchTab { texts: vec![], group_names: vec![], group_id: None, parent_group_id: None, hidden: false, parent_collapsed: false };
            3
        ];
        let _ = state.build_view(true, &dir_tabs, &[], &search_empty, &[], None, Instant::now(), true);
        assert_eq!(state.applied_tab_ids(), &[102, 103, 101]);
        assert_eq!(display_numbers(&live_ids, state.applied_tab_ids()), vec![3, 1, 2]);
    }

    #[test]
    fn closing_background_tab_preserves_active_while_active_close_picks_visible_neighbor() {
        let visible = [false, true, true, false];
        let order = [1, 2, 0, 3];
        // Active close picks the nearest visible neighbor in display order.
        assert_eq!(replacement_index_in_order(&order, &visible, 1, false), Some(2));
        // Background close preserves the active tab regardless of display order.
        assert_eq!(crate::close_rules::active_after_close(2, 0, 3, false), 1);
        assert_eq!(crate::close_rules::active_after_close(1, 3, 3, false), 1);
    }

    #[test]
    fn search_pointer_hold_freezes_visibility_for_two_seconds() {
        let mut state = BarOrderState::default();
        state.search_query = "alpha".into();
        let t0 = Instant::now();
        let order_tabs = vec![order_tab(1, false, 0, false, None), order_tab(2, false, 0, false, None)];
        let search_tabs = vec![
            SearchTab { texts: vec!["alpha".into()], group_names: vec![], group_id: None, parent_group_id: None, hidden: false, parent_collapsed: false },
            SearchTab { texts: vec!["beta".into()], group_names: vec![], group_id: None, parent_group_id: None, hidden: false, parent_collapsed: false },
        ];
        let live1 = vec![(1, "alpha".to_string(), String::new()), (2, "beta".to_string(), String::new())];
        let v1 = state.build_view(true, &order_tabs, &live1, &search_tabs, &[], None, t0, true);
        assert_eq!(v1.hidden, vec![false, true]);
        assert_eq!(state.cached_search.as_ref().unwrap().hidden, vec![false, true]);

        // Pointer enters the bar; tab 1's live title stops matching "alpha" while held.
        assert!(!state.on_pointer_activity(true, t0));
        let t1 = t0 + Duration::from_secs(1);
        let live2 = vec![(1, "gamma".to_string(), String::new()), (2, "beta".to_string(), String::new())];
        let v2 = state.build_view(true, &order_tabs, &live2, &search_tabs, &[], None, t1, true);
        assert!(state.is_holding_back());
        assert_eq!(v2.hidden, vec![false, true], "held search snapshot keeps tab 1 visible under pointer");
        assert_eq!(state.cached_search.as_ref().unwrap().hidden, vec![false, true]);

        // After 2 seconds of inactivity, tick_hold releases the hold and live text hides tab 1.
        assert!(state.tick_hold(t0 + Duration::from_secs(2)));
        let v3 = state.build_view(true, &order_tabs, &live2, &search_tabs, &[], None, t0 + Duration::from_secs(2), true);
        assert!(!state.is_holding_back());
        assert_eq!(v3.hidden, vec![true, true]);
        assert_eq!(state.cached_search.as_ref().unwrap().hidden, vec![true, true]);
    }

    #[test]
    fn closing_in_status_sorted_bar_picks_the_neighbor() {
        // Tabs: 0=Working, 1=Waiting, 2=Working, 3=Done.
        // Status order before closing tab 3: [1 (Waiting), 3 (Done), 0 (Working), 2 (Working)].
        let patterns = ["wait", "done", "work"];
        let pre_tabs = vec![
            order_tab(10, false, 2, false, None),
            order_tab(20, false, 0, false, None),
            order_tab(30, false, 2, false, None),
            order_tab(40, false, 1, false, None),
        ];
        let pre = apply_order(TabGroupBy::Status, &pre_tabs, TabSortBy::Manual, false, &patterns, None);
        assert_eq!(pre.order, vec![1, 3, 0, 2]);
        // Clearing tab 3's status before removal would re-sort it to the end [1, 0, 2, 3].
        let mut cleared_tabs = pre_tabs.clone();
        cleared_tabs[3].status_priority = 4;
        let cleared = apply_order(TabGroupBy::Status, &cleared_tabs, TabSortBy::Manual, false, &patterns, None);
        assert_eq!(cleared.order, vec![1, 0, 2, 3]);
        // Choosing replacement using the pre-removal display order picks tab 0 (below 3 in the bar),
        // rather than tab 2 (to the left of 3 in the cleared order).
        let live_ids = [10u64, 20, 30, 40];
        let pre_ids: Vec<u64> = pre.order.iter().map(|&i| live_ids[i]).collect();
        let visible = [true; 4];
        assert_eq!(
            replacement_index_from_display_ids(&live_ids, &pre_ids, &visible, 3, false),
            Some(0),
            "closing tab 3 picks tab 0 below it in the pre-removal bar"
        );
    }
    fn titled(key: u64, title: &str) -> OrderTab {
        OrderTab { key, title: title.into(), ..Default::default() }
    }

    fn sorted_keys(tabs: &[OrderTab], group: TabGroupBy, sort: TabSortBy, reversed: bool) -> Vec<u64> {
        apply_order(group, tabs, sort, reversed, &[], None).order.iter().map(|&i| tabs[i].key).collect()
    }

    #[test]
    fn old_vertical_order_ints_still_load() {
        // 1.1.19 saved one integer: 0 Ungrouped, 1 By Status, 2 By Directory.
        let load = |n| SavedOrder::from_saved(Some(n), None, false);
        assert_eq!(load(0), SavedOrder { group: TabGroupBy::None, sort: TabSortBy::Manual, reversed: false });
        assert_eq!(load(1), SavedOrder { group: TabGroupBy::Status, sort: TabSortBy::Manual, reversed: false });
        assert_eq!(load(2), SavedOrder { group: TabGroupBy::Directory, sort: TabSortBy::Manual, reversed: false });
        assert_eq!(load(9), SavedOrder::default());
        assert_eq!(SavedOrder::from_saved(None, None, false), SavedOrder::default());
        // The new keys round trip; an unknown sort loads as Unsorted and drops the direction.
        let saved = SavedOrder { group: TabGroupBy::Status, sort: TabSortBy::RecentlyUsed, reversed: true };
        assert_eq!(saved.to_saved(), (1, Some(4), true));
        assert_eq!(SavedOrder::from_saved(Some(1), Some(4), true), saved);
        assert_eq!(SavedOrder::from_saved(Some(1), Some(6), true).sort, TabSortBy::Manual);
        assert!(!SavedOrder::from_saved(Some(1), Some(6), true).reversed);
        assert_eq!(SavedOrder::default().to_saved(), (0, None, false));
    }

    #[test]
    fn sort_by_name_reverses_on_second_click() {
        let (sort, reversed) = pick_sort(TabSortBy::Manual, false, TabSortBy::Name);
        assert_eq!((sort, reversed), (TabSortBy::Name, false));
        let (sort, reversed) = pick_sort(sort, reversed, TabSortBy::Name);
        assert_eq!((sort, reversed), (TabSortBy::Name, true));
        let (sort, reversed) = pick_sort(sort, reversed, TabSortBy::Name);
        assert_eq!((sort, reversed), (TabSortBy::Name, false));
        // A different sort starts in its usual direction; Unsorted never reverses.
        let (sort, reversed) = pick_sort(TabSortBy::Name, true, TabSortBy::LastOutput);
        assert_eq!((sort, reversed), (TabSortBy::LastOutput, false));
        assert_eq!(pick_sort(TabSortBy::Manual, false, TabSortBy::Manual), (TabSortBy::Manual, false));

        let tabs = [titled(1, "beta"), titled(2, "Alpha"), titled(3, "tab 10"), titled(4, "tab 9")];
        assert_eq!(sorted_keys(&tabs, TabGroupBy::None, TabSortBy::Name, false), vec![2, 1, 4, 3]);
        assert_eq!(sorted_keys(&tabs, TabGroupBy::None, TabSortBy::Name, true), vec![3, 4, 1, 2]);
    }

    #[test]
    fn pinned_tabs_stay_first_in_every_sort() {
        // The window keeps pinned tabs at the front.
        let mut tabs = vec![titled(1, "z"), titled(2, "y"), titled(3, "b"), titled(4, "a")];
        tabs[0].pinned = true;
        tabs[1].pinned = true;
        for group in [TabGroupBy::None, TabGroupBy::Status, TabGroupBy::Directory] {
            for sort in [TabSortBy::Manual, TabSortBy::Name, TabSortBy::RecentlyUsed, TabSortBy::LastOutput, TabSortBy::CreationTime, TabSortBy::UnreadFirst] {
                for reversed in [false, true] {
                    let keys = sorted_keys(&tabs, group, sort, reversed);
                    // Pinned stay unsorted, in the window's order.
                    assert_eq!(&keys[..2], &[1, 2], "{group:?} {sort:?} {reversed}");
                }
            }
        }
        // Unpinned tabs sort around them.
        assert_eq!(sorted_keys(&tabs, TabGroupBy::None, TabSortBy::Name, false), vec![1, 2, 4, 3]);
    }

    #[test]
    fn unread_first_sorts_unread_above_read() {
        let mut tabs = vec![titled(1, "a"), titled(2, "b"), titled(3, "c"), titled(4, "d")];
        tabs[1].unread = true;
        tabs[3].unread = true;
        assert_eq!(sorted_keys(&tabs, TabGroupBy::None, TabSortBy::UnreadFirst, false), vec![2, 4, 1, 3]);
        // Ties keep manual order, even reversed.
        assert_eq!(sorted_keys(&tabs, TabGroupBy::None, TabSortBy::UnreadFirst, true), vec![1, 3, 2, 4]);
    }

    #[test]
    fn recent_and_output_sorts_put_the_latest_first_and_creation_oldest_first() {
        let mut tabs = vec![titled(1, "a"), titled(2, "b"), titled(3, "c")];
        tabs[0].last_used = 5;
        tabs[1].last_used = 9;
        tabs[2].last_used = 0;
        tabs[0].last_output = 10;
        tabs[1].last_output = 30;
        tabs[2].last_output = 20;
        tabs[0].created = 300;
        tabs[1].created = 100;
        tabs[2].created = 200;
        assert_eq!(sorted_keys(&tabs, TabGroupBy::None, TabSortBy::RecentlyUsed, false), vec![2, 1, 3]);
        assert_eq!(sorted_keys(&tabs, TabGroupBy::None, TabSortBy::LastOutput, false), vec![2, 3, 1]);
        assert_eq!(sorted_keys(&tabs, TabGroupBy::None, TabSortBy::CreationTime, false), vec![2, 3, 1]);
        assert_eq!(sorted_keys(&tabs, TabGroupBy::None, TabSortBy::CreationTime, true), vec![1, 3, 2]);
    }

    #[test]
    fn no_grouping_sorts_within_each_run_of_a_tab_group_and_every_run_keeps_its_place() {
        let mut tabs = vec![titled(1, "d"), titled(2, "c"), titled(3, "b"), titled(4, "a"), titled(5, "z"), titled(6, "y")];
        for i in [1, 2] {
            tabs[i].group = Some("g".into());
        }
        let res = apply_order(TabGroupBy::None, &tabs, TabSortBy::Name, false, &[], None);
        let keys: Vec<u64> = res.order.iter().map(|&i| tabs[i].key).collect();
        assert_eq!(keys, vec![1, 3, 2, 4, 6, 5]);
        assert!(res.sections.is_empty());
        // A move trades only inside a run: tab 2 and 3 are in the same run, 1 is alone before it.
        assert_eq!(res.move_keys[1].split('\u{1}').next(), res.move_keys[2].split('\u{1}').next());
        assert_ne!(res.move_keys[0], res.move_keys[1]);
    }

    #[test]
    fn move_keys_let_only_tied_tabs_trade_places() {
        let mut tabs = vec![titled(1, "a"), titled(2, "b"), titled(3, "c"), titled(4, "d")];
        for t in &mut tabs[..3] {
            t.unread = true;
        }
        let res = apply_order(TabGroupBy::None, &tabs, TabSortBy::UnreadFirst, false, &[], None);
        // 1, 2 and 3 tie, 4 is apart: 4 cannot trade with them.
        assert_eq!(res.move_keys[0], res.move_keys[1]);
        assert_eq!(res.move_keys[1], res.move_keys[2]);
        assert_ne!(res.move_keys[2], res.move_keys[3]);
        let visible = [true; 4];
        assert_eq!(move_order_sorted(&res, &visible, 3, -1), None);
        assert!(move_order_sorted(&res, &visible, 0, 1).is_some());
        // Pinned tabs can always trade places.
        let mut pinned = tabs.clone();
        pinned[0].pinned = true;
        pinned[3].pinned = true;
        let res = apply_order(TabGroupBy::None, &pinned, TabSortBy::UnreadFirst, false, &[], None);
        assert_eq!(res.move_keys[0].split('\u{1}').next(), res.move_keys[3].split('\u{1}').next());
    }

    #[test]
    fn status_snoozed_tabs_keep_status_order_only_when_unsorted() {
        let mut tabs = vec![titled(1, "b"), titled(2, "a"), titled(3, "c")];
        tabs[0].snoozed = true;
        tabs[0].status_priority = 0;
        tabs[1].snoozed = true;
        tabs[1].status_priority = 1;
        tabs[2].status_priority = 0;
        // Unsorted: the snoozed section follows status priority, then manual order.
        assert_eq!(sorted_keys(&tabs, TabGroupBy::Status, TabSortBy::Manual, false), vec![3, 1, 2]);
        // Sorted: the whole Snoozed section is ordered by the sort.
        tabs[0].status_priority = 1;
        tabs[1].status_priority = 0;
        assert_eq!(sorted_keys(&tabs, TabGroupBy::Status, TabSortBy::Name, false), vec![3, 2, 1]);
    }

    #[test]
    fn directory_sections_sort_their_tabs() {
        let mut tabs = vec![titled(1, "b"), titled(2, "a"), titled(3, "c")];
        for t in &mut tabs[..2] {
            t.directory = Some("/tmp/x".into());
        }
        tabs[2].directory = Some("/tmp/a".into());
        assert_eq!(sorted_keys(&tabs, TabGroupBy::Directory, TabSortBy::Name, false), vec![3, 2, 1]);
    }

    #[test]
    fn a_held_snapshot_keeps_placement_inputs_until_released() {
        let mut state = BarOrderState::default();
        state.set_sort(TabSortBy::UnreadFirst, false);
        let mut tabs = vec![titled(1, "a"), titled(2, "b")];
        let first = state.resolve_order(&tabs, &[], None, false, true);
        assert_eq!(first.order, vec![0, 1]);
        tabs[1].unread = true;
        let held = state.resolve_order(&tabs, &[], None, true, true);
        assert_eq!(held.order, vec![0, 1], "held: nothing moves");
        assert!(state.is_holding_back());
        let freed = state.resolve_order(&tabs, &[], None, false, true);
        assert_eq!(freed.order, vec![1, 0]);
    }

}
