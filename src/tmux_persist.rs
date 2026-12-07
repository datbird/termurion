//! What Termurion keeps in the tmux session (iTerm2's session options: `@hidden` and
//! `@affinities`, hex with a prefix), and the questions for closing tmux tabs and windows.

use std::collections::BTreeSet;

/// iTerm2's encodedString: the prefix, then lowercase hex of the UTF-8.
pub fn encode_option(text: &str, prefix: &str) -> String {
    let hex: String = text.bytes().map(|b| format!("{b:02x}")).collect();
    format!("{prefix}{hex}")
}

/// A pane's `user.*` variables as iTerm2's `@uservars`: `key=value` pairs (a value ends at
/// its first NUL) joined by NUL, encoded with `u_`.
pub fn user_vars_value(vars: &std::collections::BTreeMap<String, String>) -> String {
    let pairs: Vec<String> = vars.iter().map(|(k, v)| format!("{k}={}", v.split('\0').next().unwrap_or(""))).collect();
    encode_option(&pairs.join("\0"), "u_")
}

/// `@uservars` back to variables: `u_` hex (or plain text), NUL-separated, each split at its
/// first `=`; parts without `=` are skipped.
pub fn parse_user_vars(value: &str) -> std::collections::BTreeMap<String, String> {
    crate::tmux_windows::decode_option(value, "u_").split('\0').filter_map(|p| p.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

pub fn user_vars_command(pane: u32, value: &str) -> String {
    format!("set -p -t %{pane} @uservars \"{value}\"")
}

/// A window's saved size (iTerm2's per-window `size=`): `{W, H}`, or `fs` for full screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WinSize {
    Size(i64, i64),
    FullScreen,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct WindowSettings {
    pub size: Option<WinSize>,
}

/// `@per_window_settings` (plain): `terminal:key=value&key=value;terminal:...`.
pub fn per_window_value(windows: &[(String, WindowSettings)]) -> String {
    windows
        .iter()
        .filter_map(|(t, w)| {
            let size = match w.size? {
                WinSize::Size(x, y) => format!("{{{x}, {y}}}"),
                WinSize::FullScreen => "fs".into(),
            };
            Some(format!("{t}:size={size}"))
        })
        .collect::<Vec<_>>()
        .join(";")
}

pub fn parse_per_window(value: &str) -> std::collections::HashMap<String, WindowSettings> {
    let text = crate::tmux_windows::decode_option(value, "w_");
    let mut out = std::collections::HashMap::new();
    for part in text.split(';') {
        let Some((terminal, settings)) = part.split_once(':') else { continue };
        let mut w = WindowSettings::default();
        for kv in settings.split('&') {
            match kv.split_once('=') {
                Some(("size", "fs")) => w.size = Some(WinSize::FullScreen),
                Some(("size", v)) => {
                    let nums: Vec<f64> = v.trim_matches(['{', '}']).split(',').filter_map(|n| n.trim().parse().ok()).collect();
                    if let [x, y] = nums[..]
                        && x > 0.0 && y > 0.0 {
                            w.size = Some(WinSize::Size(x as i64, y as i64));
                        }
                }
                _ => {}
            }
        }
        out.insert(terminal.to_string(), w);
    }
    out
}

/// `@per_tab_settings` (plain): `window:t=<base64 of the title override>;...`.
pub fn per_tab_value(tabs: &[(u32, String)]) -> String {
    use base64::Engine;
    tabs.iter().map(|(w, t)| format!("{w}:t={}", base64::engine::general_purpose::STANDARD.encode(t))).collect::<Vec<_>>().join(";")
}

pub fn parse_per_tab(value: &str) -> std::collections::HashMap<u32, String> {
    use base64::Engine;
    let text = crate::tmux_windows::decode_option(value, "T_");
    let mut out = std::collections::HashMap::new();
    for part in text.split(';') {
        let Some((w, settings)) = part.split_once(':') else { continue };
        let Ok(w) = w.parse::<u32>() else { continue };
        for kv in settings.split('&') {
            if let Some(("t", b64)) = kv.split_once('=') {
                let title = base64::engine::general_purpose::STANDARD.decode(b64).ok().map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
                if !title.is_empty() {
                    out.insert(w, title);
                }
            }
        }
    }
    out
}

/// `@origins` (plain): `w1,w2:x,y w3:x,y`.
pub fn origins_value(groups: &[(Vec<u32>, (i32, i32))]) -> String {
    groups
        .iter()
        .map(|(ws, (x, y))| format!("{}:{x},{y}", ws.iter().map(u32::to_string).collect::<Vec<_>>().join(",")))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn parse_origins(value: &str) -> std::collections::HashMap<u32, (i32, i32)> {
    let text = crate::tmux_windows::decode_option(value, "o_");
    let mut out = std::collections::HashMap::new();
    for group in text.split(' ') {
        let parts: Vec<&str> = group.split(':').collect();
        let [ids, point] = parts[..] else { continue };
        let xy: Vec<&str> = point.split(',').collect();
        let [x, y] = xy[..] else { continue };
        let (Ok(x), Ok(y)) = (x.trim().parse::<i32>(), y.trim().parse::<i32>()) else { continue };
        for id in ids.split(',').filter_map(|i| i.trim().parse::<u32>().ok()) {
            out.insert(id, (x, y));
        }
    }
    out
}

/// `@buried_indexes` (plain): `terminal:window=index,window=index terminal:...`.
pub fn buried_value(windows: &[(String, Vec<(u32, usize)>)]) -> String {
    windows
        .iter()
        .map(|(t, pairs)| format!("{t}:{}", pairs.iter().map(|(w, i)| format!("{w}={i}")).collect::<Vec<_>>().join(",")))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn parse_buried(value: &str) -> std::collections::HashMap<String, Vec<(u32, usize)>> {
    let text = crate::tmux_windows::decode_option(value, "b_");
    let mut out = std::collections::HashMap::new();
    for group in text.split(' ') {
        let Some((terminal, pairs)) = group.split_once(':') else { continue };
        let list: Vec<(u32, usize)> = pairs.split(',').filter_map(|p| p.split_once('=')).filter_map(|(w, i)| Some((w.parse().ok()?, i.parse().ok()?))).collect();
        out.insert(terminal.to_string(), list);
    }
    out
}

/// A tab color as `@tab_colors` writes it: `#rrggbb`, or `none`.
pub fn hex_string(color: Option<(u8, u8, u8)>) -> String {
    match color {
        Some((r, g, b)) => format!("#{r:02x}{g:02x}{b:02x}"),
        None => "none".into(),
    }
}

/// `@tab_colors` (plain): `pane=color` joined by spaces.
pub fn tab_colors_value(panes: &[(u32, Option<(u8, u8, u8)>)]) -> String {
    panes.iter().map(|(p, c)| format!("{p}={}", hex_string(*c))).collect::<Vec<_>>().join(" ")
}

/// `@tab_colors` back: each pane's color (None: `none`), and whether iTerm2's pure red
/// (`p3#ffff00000000`) was found.
pub fn parse_tab_colors(value: &str) -> (std::collections::HashMap<u32, Option<(u8, u8, u8)>>, bool) {
    let text = crate::tmux_windows::decode_option(value, "t_");
    let mut out = std::collections::HashMap::new();
    let mut red = false;
    for part in text.split(' ') {
        let Some((pane, color)) = part.split_once('=').filter(|(p, c)| !p.is_empty() && !c.is_empty()) else { continue };
        let Ok(pane) = pane.parse::<u32>() else { continue };
        red |= color == "p3#ffff00000000";
        out.insert(pane, parse_color(color));
    }
    (out, red)
}

/// The most bytes of `@hotkeys` (decoded) and the most entries read: the value comes from the tmux
/// server, which may be a stranger's.
pub const MAX_HOTKEYS_BYTES: usize = 4096;
pub const MAX_HOTKEYS: usize = 64;

/// `@hotkeys` (plain): `pane=shortstring` joined by spaces, in pane order, for the panes in
/// `live` only (tmux's option would grow for ever with panes that are gone).
pub fn hotkeys_string(map: &[(u32, crate::hotkey::Shortcut)], live: &BTreeSet<u32>) -> String {
    let mut entries: Vec<&(u32, crate::hotkey::Shortcut)> = map.iter().filter(|(p, _)| live.contains(p)).collect();
    entries.sort_by_key(|(p, _)| *p);
    entries.iter().map(|(p, s)| format!("{p}={}", crate::session_hotkeys::short_string(s))).collect::<Vec<_>>().join(" ")
}

/// `@hotkeys` back (`getHotkeysResponse:`): each pane's shortcut. Bounded: a value over
/// `MAX_HOTKEYS_BYTES` is ignored, only the first `MAX_HOTKEYS` entries count, and each shortcut
/// goes through `from_short_string`'s own cap.
pub fn parse_hotkeys(value: &str) -> std::collections::HashMap<u32, crate::hotkey::Shortcut> {
    let mut out = std::collections::HashMap::new();
    // The hex form is twice as long as its text, plus the prefix.
    if value.len() > 2 * MAX_HOTKEYS_BYTES + 2 {
        return out;
    }
    let text = crate::tmux_windows::decode_option(value, "h_");
    if text.len() > MAX_HOTKEYS_BYTES {
        return out;
    }
    for part in text.split(' ').take(MAX_HOTKEYS) {
        let Some((pane, short)) = part.split_once('=').filter(|(p, s)| !p.is_empty() && !s.is_empty()) else { continue };
        let Ok(pane) = pane.parse::<u32>() else { continue };
        if let Some(s) = crate::session_hotkeys::from_short_string(short) {
            out.insert(pane, s);
        }
    }
    out
}

/// `#rrggbb` or iTerm2's Display P3 `p3#rrrrggggbbbb` (16 bits a channel, shown as sRGB).
fn parse_color(text: &str) -> Option<(u8, u8, u8)> {
    let (hex, wide) = match text.strip_prefix("p3#") {
        Some(h) => (h, true),
        None => (text.strip_prefix('#')?, false),
    };
    let n = if wide { 4 } else { 2 };
    if hex.len() != n * 3 || !hex.is_ascii() {
        return None;
    }
    let ch = |i: usize| -> Option<u8> {
        let v = u32::from_str_radix(&hex[i * n..(i + 1) * n], 16).ok()?;
        Some(if wide { (v as f64 / 65535.0 * 255.0).round() as u8 } else { v as u8 })
    };
    Some((ch(0)?, ch(1)?, ch(2)?))
}

/// A saved window origin kept on a monitor (`monitors`: x, y, width, height): on one as it
/// is, else moved into the nearest one.
pub fn visible_origin(point: (i32, i32), size: (i32, i32), monitors: &[(i32, i32, i32, i32)]) -> (i32, i32) {
    let (x, y) = point;
    let inside = |&(mx, my, w, h): &(i32, i32, i32, i32)| x >= mx && x < mx + w && y >= my && y < my + h;
    if monitors.is_empty() || monitors.iter().any(inside) {
        return point;
    }
    let clamp = |&(mx, my, w, h): &(i32, i32, i32, i32)| (x.clamp(mx, mx + w - 1), y.clamp(my, my + h - 1));
    let dist = |m: &(i32, i32, i32, i32)| {
        let (cx, cy) = clamp(m);
        (cx - x) as i64 * (cx - x) as i64 + (cy - y) as i64 * (cy - y) as i64
    };
    // The whole window goes on the nearest monitor (its left or top edge when it is larger).
    let fit = |&(mx, my, w, h): &(i32, i32, i32, i32)| (x.clamp(mx, (mx + w - size.0).max(mx)), y.clamp(my, (my + h - size.1).max(my)));
    monitors.iter().min_by_key(|m| dist(m)).map(fit).unwrap_or(point)
}

/// The pure red of an early iTerm2 3.6 bug (a pane whose saved color is it).
pub const PURE_RED: (u8, u8, u8) = (255, 0, 0);

/// `set -t $S @name "<encoded>"`: the prefix and hex, with iTerm2's quote escaping first
/// where it does it (origins, buried indexes, tab colors).
pub fn option_command(session: u32, name: &str, plain: &str) -> String {
    let (prefix, escape) = match name {
        "@per_window_settings" => ("w_", false),
        "@per_tab_settings" => ("T_", false),
        "@origins" => ("o_", true),
        "@buried_indexes" => ("b_", true),
        "@tab_colors" => ("t_", true),
        "@hotkeys" => ("h_", true),
        "@tab_groups" => ("g_", false),
        "@tab_group_parents" => ("p_", false),
        _ => ("", false),
    };
    let text = if escape { escape_quotes(plain) } else { plain.to_string() };
    format!("set -t ${session} {name} \"{}\"", encode_option(&text, prefix))
}

/// iTerm2's stringByEscapingQuotes: backslashes double, then quotes get a backslash.
pub fn escape_quotes(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

pub fn hidden_command(session: u32, hidden: &BTreeSet<u32>) -> String {
    let list: Vec<String> = hidden.iter().map(u32::to_string).collect();
    format!("set -t ${session} @hidden \"{}\"", encode_option(&list.join(","), "i_"))
}

/// One tmux window's tab group and the group's definition (iTerm2's iTermTmuxTabGroupMembership).
#[derive(Clone, Debug, PartialEq)]
pub struct GroupMember {
    pub id: String,
    pub name: Option<String>,
    pub color: Option<(u8, u8, u8)>,
    pub collapsed: bool,
}

/// `@tab_groups` (plain): JSON with sorted keys, so equal state always encodes alike. Empty when
/// no window is in a group. When members of one group disagree, the lowest window id decides
/// its definition.
pub fn tab_groups_value(members: &std::collections::BTreeMap<u32, GroupMember>) -> String {
    use serde_json::Value;
    use std::collections::BTreeMap;
    if members.is_empty() {
        return String::new();
    }
    let mut groups: BTreeMap<String, Value> = BTreeMap::new();
    let mut tabs: BTreeMap<String, Value> = BTreeMap::new();
    for (w, m) in members {
        tabs.insert(w.to_string(), Value::String(m.id.clone()));
        if groups.contains_key(&m.id) {
            continue;
        }
        let mut g: BTreeMap<String, Value> = BTreeMap::new();
        g.insert("collapsed".into(), Value::Bool(m.collapsed));
        if let Some(n) = &m.name {
            g.insert("name".into(), Value::String(n.clone()));
        }
        if let Some((r, gr, b)) = m.color {
            g.insert("color".into(), Value::String(format!("#{r:02x}{gr:02x}{b:02x}")));
        }
        groups.insert(m.id.clone(), serde_json::to_value(g).unwrap_or(Value::Null));
    }
    let mut root: BTreeMap<String, Value> = BTreeMap::new();
    root.insert("groups".into(), serde_json::to_value(groups).unwrap_or(Value::Null));
    root.insert("tabs".into(), serde_json::to_value(tabs).unwrap_or(Value::Null));
    serde_json::to_string(&root).unwrap_or_default()
}

fn parse_hex_color(s: &str) -> Option<(u8, u8, u8)> {
    let h = s.strip_prefix('#')?;
    if h.len() != 6 || !h.is_ascii() {
        return None;
    }
    let n = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
    Some((n(0)?, n(2)?, n(4)?))
}

/// `@tab_groups` back to memberships. Malformed text gives none; a tab naming a group that is
/// not defined, or a window id that is not a number, is skipped.
pub fn parse_tab_groups(value: &str) -> std::collections::BTreeMap<u32, GroupMember> {
    let text = crate::tmux_windows::decode_option(value, "g_");
    let mut out = std::collections::BTreeMap::new();
    let Ok(serde_json::Value::Object(root)) = serde_json::from_str::<serde_json::Value>(&text) else { return out };
    let (Some(serde_json::Value::Object(groups)), Some(serde_json::Value::Object(tabs))) = (root.get("groups"), root.get("tabs")) else { return out };
    for (w, g) in tabs {
        let (Ok(w), Some(id)) = (w.parse::<u32>(), g.as_str()) else { continue };
        let Some(serde_json::Value::Object(def)) = groups.get(id) else { continue };
        out.insert(
            w,
            GroupMember {
                id: id.to_string(),
                name: def.get("name").and_then(|n| n.as_str()).map(str::to_string),
                color: def.get("color").and_then(|c| c.as_str()).and_then(parse_hex_color),
                collapsed: def.get("collapsed").and_then(|c| c.as_bool()).unwrap_or(false),
            },
        );
    }
    out
}

/// A tab group lives in one window, but an older iTerm2 can move a member into another window
/// without updating `@tab_groups`. Each group stays with the window holding most of its saved
/// members (the lowest window id on a tie); members saved in other windows leave it. `key`
/// names the Termurion window a tmux window opens in, None when unknown (left alone).
pub fn confine_groups(members: &std::collections::BTreeMap<u32, GroupMember>, key: impl Fn(u32) -> Option<String>) -> std::collections::BTreeMap<u32, GroupMember> {
    use std::collections::BTreeMap;
    let mut placement: BTreeMap<&str, BTreeMap<String, Vec<u32>>> = BTreeMap::new();
    for (w, m) in members {
        if let Some(k) = key(*w) {
            placement.entry(m.id.as_str()).or_default().entry(k).or_default().push(*w);
        }
    }
    let mut out = members.clone();
    for windows in placement.values().filter(|w| w.len() > 1) {
        let owner = windows.iter().max_by(|a, b| a.1.len().cmp(&b.1.len()).then_with(|| b.1.iter().min().cmp(&a.1.iter().min()))).map(|(k, _)| k.clone());
        for (k, ws) in windows {
            if Some(k) != owner.as_ref() {
                for w in ws {
                    out.remove(w);
                }
            }
        }
    }
    out
}

/// `@tab_group_parents` (plain): JSON mapping each sub-group id to its parent's definition
/// (`{"<sub-group id>": {"id": "<parent id>", ...}}`). Empty when no group has a parent.
pub fn tab_group_parents_value(parents: &std::collections::BTreeMap<String, GroupMember>) -> String {
    use serde_json::Value;
    use std::collections::BTreeMap;
    if parents.is_empty() {
        return String::new();
    }
    let mut root: BTreeMap<String, Value> = BTreeMap::new();
    for (sub_id, p) in parents {
        let mut g: BTreeMap<String, Value> = BTreeMap::new();
        g.insert("id".into(), Value::String(p.id.clone()));
        g.insert("collapsed".into(), Value::Bool(p.collapsed));
        if let Some(n) = &p.name {
            g.insert("name".into(), Value::String(n.clone()));
        }
        if let Some((r, gr, b)) = p.color {
            g.insert("color".into(), Value::String(format!("#{r:02x}{gr:02x}{b:02x}")));
        }
        root.insert(sub_id.clone(), serde_json::to_value(g).unwrap_or(Value::Null));
    }
    serde_json::to_string(&root).unwrap_or_default()
}

/// `@tab_group_parents` back to `sub-group id -> parent GroupMember`. Malformed entries or
/// self-referential ids are skipped.
pub fn parse_tab_group_parents(value: &str) -> std::collections::BTreeMap<String, GroupMember> {
    let text = crate::tmux_windows::decode_option(value, "p_");
    let mut out = std::collections::BTreeMap::new();
    let Ok(serde_json::Value::Object(root)) = serde_json::from_str::<serde_json::Value>(&text) else { return out };
    for (sub_id, v) in root {
        let serde_json::Value::Object(def) = v else { continue };
        let Some(pid) = def.get("id").and_then(|s| s.as_str()).filter(|pid| *pid != sub_id) else { continue };
        out.insert(
            sub_id,
            GroupMember {
                id: pid.to_string(),
                name: def.get("name").and_then(|n| n.as_str()).map(str::to_string),
                color: def.get("color").and_then(|c| c.as_str()).and_then(parse_hex_color),
                collapsed: def.get("collapsed").and_then(|c| c.as_bool()).unwrap_or(false),
            },
        );
    }
    out
}

/// Keeps only parents of sub-groups referenced by `members` and drops any two-level nesting
/// (`parentsByPruning:toGroupsOfMemberships:`, `iTermTmuxTabGroups.swift`).
pub fn prune_parents(
    parents: &std::collections::BTreeMap<String, GroupMember>,
    members: &std::collections::BTreeMap<u32, GroupMember>,
) -> std::collections::BTreeMap<String, GroupMember> {
    let referenced: BTreeSet<&str> = members.values().map(|m| m.id.as_str()).collect();
    parents
        .iter()
        .filter(|(sub_id, p)| referenced.contains(sub_id.as_str()) && !parents.contains_key(&p.id))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// A parent with direct members also has a definition in `@tab_groups`, which is the authority
/// (lowest window id wins).
pub fn adopt_parent_definitions(
    parents: &std::collections::BTreeMap<String, GroupMember>,
    members: &std::collections::BTreeMap<u32, GroupMember>,
) -> std::collections::BTreeMap<String, GroupMember> {
    let mut defs: std::collections::BTreeMap<&str, &GroupMember> = std::collections::BTreeMap::new();
    for m in members.values() {
        defs.entry(m.id.as_str()).or_insert(m);
    }
    parents
        .iter()
        .map(|(sub_id, p)| (sub_id.clone(), defs.get(p.id.as_str()).copied().unwrap_or(p).clone()))
        .collect()
}

/// Confines each parent group to a single Termurion window (direct members win; otherwise most
/// sub-group members, tie-broken by lowest window id). Sub-groups in other windows lose their
/// parent (`parentsByConfiningEachParentToOneWindow:`).
pub fn confine_parents(
    parents: &std::collections::BTreeMap<String, GroupMember>,
    members: &std::collections::BTreeMap<u32, GroupMember>,
    key: impl Fn(u32) -> Option<String>,
) -> std::collections::BTreeMap<String, GroupMember> {
    use std::collections::BTreeMap;
    let mut direct_owners: BTreeMap<&str, String> = BTreeMap::new();
    let mut placement: BTreeMap<&str, BTreeMap<String, Vec<u32>>> = BTreeMap::new();
    for (w, m) in members {
        let Some(k) = key(*w) else { continue };
        if let Some(p) = parents.get(&m.id) {
            placement.entry(p.id.as_str()).or_default().entry(k).or_default().push(*w);
        } else {
            direct_owners.insert(m.id.as_str(), k);
        }
    }
    let mut owners = direct_owners;
    for (pid, windows) in &placement {
        if !owners.contains_key(pid)
            && let Some((owner, _)) = windows.iter().max_by(|a, b| a.1.len().cmp(&b.1.len()).then_with(|| b.1.iter().min().cmp(&a.1.iter().min())))
        {
            owners.insert(pid, owner.clone());
        }
    }
    let mut out = parents.clone();
    for (w, m) in members {
        if let (Some(p), Some(k)) = (parents.get(&m.id), key(*w))
            && let Some(owner) = owners.get(p.id.as_str())
            && k != *owner
        {
            out.remove(&m.id);
        }
    }
    out
}

/// What `@per_tab_settings` holds after a save: the saved titles of windows with no open tab are
/// kept (a hidden window keeps its title), and each open tab decides its own window's.
pub fn merge_per_tab(saved: &std::collections::HashMap<u32, String>, open: &BTreeSet<u32>, titles: &[(u32, String)]) -> std::collections::BTreeMap<u32, String> {
    let mut out: std::collections::BTreeMap<u32, String> = saved.iter().filter(|(w, _)| !open.contains(w)).map(|(w, t)| (*w, t.clone())).collect();
    out.extend(titles.iter().filter(|(w, _)| open.contains(w)).cloned());
    out
}

/// One Termurion window's tmux windows (in tab order), its name (`pty-...`), and whether it
/// is full screen.
pub struct Group {
    pub windows: Vec<u32>,
    pub terminal: String,
    pub full_screen: bool,
}

/// The affinities text: each group `w1,w2,pty-...;options`, separated by spaces.
pub fn affinities_value(groups: &[Group]) -> String {
    groups
        .iter()
        .filter(|g| !g.windows.is_empty())
        .map(|g| {
            let mut siblings: Vec<String> = g.windows.iter().map(u32::to_string).collect();
            siblings.push(g.terminal.clone());
            let options = if g.full_screen { "WindowStyle=FullScreen" } else { "" };
            format!("{};{options}", siblings.join(","))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn affinities_command(session: u32, value: &str) -> String {
    format!("set -t ${session} @affinities \"{}\"", encode_option(&escape_quotes(value), "a_"))
}

/// Closing one tmux tab while the window has others of the same session:
/// (text, buttons), buttons in iTerm2's order.
pub fn close_tab_question() -> (&'static str, [&'static str; 3]) {
    ("Kill tmux window, terminating its jobs, or hide it? Hidden windows may be restored from the tmux dashboard.", ["Hide", "Cancel", "Kill"])
}

/// Closing a window (or its last tmux tab) with `n` attached tmux tabs; None for none.
pub fn close_window_question(n: usize) -> Option<(&'static str, [&'static str; 4])> {
    let text = match n {
        0 => return None,
        1 => "Kill window and its jobs, hide window from view, or detach from tmux session?\n\nHidden windows may be restored from the tmux dashboard.",
        _ => "Kill all tmux windows and their jobs, hide windows from view, or detach from tmux session?\n\nHidden windows may be restored from the tmux dashboard.",
    };
    Some((text, ["Hide", "Detach tmux Session", "Kill", "Cancel"]))
}

/// The bar id of a window question: `gw` 0 means every tmux session in the window;
/// `whole`: the window closes too (Close Window), else only the tmux tabs (Close Tab).
pub fn close_win_id(gw: u64, whole: bool) -> String {
    format!("tmux-close-win:{gw}:{}", u8::from(whole))
}

pub fn parse_close_win(id: &str) -> Option<(u64, bool)> {
    let (gw, whole) = id.strip_prefix("tmux-close-win:")?.split_once(':')?;
    Some((gw.parse().ok()?, whole == "1"))
}

/// Attaching to a session this Termurion already shows (iTerm2's tmuxDoubleAttachForSessionGUID):
/// (heading, text, buttons); only OK when the other connection is gone.
pub fn attach_warning(other: bool) -> (&'static str, &'static str, Vec<&'static str>) {
    let buttons = if other { vec!["OK", "Reveal", "Force Detach Other"] } else { vec!["OK"] };
    ("Cannot Attach", "This instance of Termurion is already attached to this session", buttons)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tmux_windows::{Affinities, decode_option, hidden};

    #[test]
    fn options_encode_round_trip() {
        assert_eq!(encode_option("1,5", "i_"), "i_312c35");
        assert_eq!(decode_option(&encode_option("h\u{e9}", "o_"), "o_"), "h\u{e9}");
        let set: BTreeSet<u32> = [5, 1].into();
        let cmd = hidden_command(2, &set);
        assert_eq!(cmd, "set -t $2 @hidden \"i_312c35\"");
        let value = cmd.split('"').nth(1).unwrap();
        assert_eq!(hidden(value), set, "8b reads what 8c writes");
        let groups = [Group { windows: vec![1, 2], terminal: "pty-A".into(), full_screen: false }, Group { windows: vec![3], terminal: "pty-B".into(), full_screen: true }, Group { windows: vec![], terminal: "pty-C".into(), full_screen: false }];
        let v = affinities_value(&groups);
        assert_eq!(v, "1,2,pty-A; 3,pty-B;WindowStyle=FullScreen");
        let cmd = affinities_command(0, &v);
        let a = Affinities::parse(cmd.split('"').nth(1).unwrap());
        assert!(a.class_of("1").contains("2") && a.class_of("3").contains("pty-B"));
        assert_eq!(escape_quotes("a\"b\\"), "a\\\"b\\\\");
    }

    #[test]
    fn close_bars_carry_their_scope() {
        assert_eq!(parse_close_win(&close_win_id(7, false)), Some((7, false)), "a tab's close closes only the tab");
        assert_eq!(parse_close_win(&close_win_id(0, true)), Some((0, true)), "a window's close: every session, the whole window");
        assert_eq!(parse_close_win("tmux-close-win:x"), None);
        assert_eq!(parse_close_win("other"), None);
    }

    #[test]
    fn close_questions_follow_iterm2() {
        assert_eq!(close_tab_question().1, ["Hide", "Cancel", "Kill"]);
        assert!(close_tab_question().0.starts_with("Kill tmux window, terminating its jobs, or hide it?"));
        assert_eq!(close_window_question(0), None);
        assert!(close_window_question(1).unwrap().0.starts_with("Kill window and its jobs"));
        assert!(close_window_question(2).unwrap().0.starts_with("Kill all tmux windows"));
        assert_eq!(close_window_question(1).unwrap().1, ["Hide", "Detach tmux Session", "Kill", "Cancel"]);
    }

    #[test]
    fn user_vars_round_trip() {
        let mut vars = std::collections::BTreeMap::new();
        vars.insert("user.a".to_string(), "x=y".to_string());
        vars.insert("user.b".to_string(), "\u{e9}".to_string());
        let v = user_vars_value(&vars);
        assert_eq!(v, format!("u_{}", "user.a=x=y\0user.b=\u{e9}".bytes().map(|b| format!("{b:02x}")).collect::<String>()));
        assert_eq!(parse_user_vars(&v), vars);
        assert_eq!(parse_user_vars("user.c=1\0junk")["user.c"], "1", "plain text, a part without = skipped");
        assert_eq!(parse_user_vars("user.c=1\0junk").len(), 1);
        assert_eq!(parse_user_vars(&format!("{v}f")), vars, "an odd trailing digit is ignored");
        let mut nul = std::collections::BTreeMap::new();
        nul.insert("user.n".to_string(), "a\0b".to_string());
        assert_eq!(parse_user_vars(&user_vars_value(&nul))["user.n"], "a", "a value ends at its NUL");
        assert_eq!(user_vars_command(3, "u_61"), "set -p -t %3 @uservars \"u_61\"");
        assert!(parse_user_vars("").is_empty());
    }

    fn hexed(prefix: &str, text: &str) -> String {
        encode_option(text, prefix)
    }

    #[test]
    fn per_window_settings_round_trip() {
        let v = per_window_value(&[("pty-1".into(), WindowSettings { size: Some(WinSize::Size(800, 600)) }), ("pty-2".into(), WindowSettings { size: Some(WinSize::FullScreen) })]);
        assert_eq!(v, "pty-1:size={800, 600};pty-2:size=fs");
        let m = parse_per_window(&hexed("w_", &v));
        assert_eq!(m["pty-1"].size, Some(WinSize::Size(800, 600)));
        assert_eq!(m["pty-2"].size, Some(WinSize::FullScreen));
        let iterm = parse_per_window("ABCD-1:toolbelt=1&size={1024.5, 700}");
        assert_eq!(iterm["ABCD-1"].size, Some(WinSize::Size(1024, 700)), "iTerm2's text with a fraction and a toolbelt");
        assert!(parse_per_window("").is_empty());
        assert_eq!(option_command(2, "@per_window_settings", "a\"b"), format!("set -t $2 @per_window_settings \"{}\"", hexed("w_", "a\"b")), "no quote escaping here");
    }

    #[test]
    fn per_tab_settings_round_trip() {
        let v = per_tab_value(&[(3, "logs".into()), (5, "a;b".into())]);
        assert_eq!(v, "3:t=bG9ncw==;5:t=YTti");
        let m = parse_per_tab(&hexed("T_", &v));
        assert_eq!((m[&3].as_str(), m[&5].as_str()), ("logs", "a;b"));
        assert!(parse_per_tab("3:t=").is_empty(), "an empty title is skipped");
    }

    #[test]
    fn origins_decode_like_iterm2() {
        let v = origins_value(&[(vec![1, 2], (100, -20)), (vec![3], (0, 0))]);
        assert_eq!(v, "1,2:100,-20 3:0,0");
        assert_eq!(option_command(1, "@origins", &v), format!("set -t $1 @origins \"{}\"", hexed("o_", &escape_quotes(&v))));
        let m = parse_origins(&hexed("o_", &v));
        assert_eq!((m[&1], m[&2], m[&3]), ((100, -20), (100, -20), (0, 0)));
        assert!(parse_origins("1:2 4:5,6,7").is_empty(), "malformed groups are skipped");
    }

    #[test]
    fn buried_indexes_round_trip() {
        let v = buried_value(&[("pty-1".into(), vec![(4, 0), (7, 2)])]);
        assert_eq!(v, "pty-1:4=0,7=2");
        let m = parse_buried(&hexed("b_", &escape_quotes(&v)));
        assert_eq!(m["pty-1"], vec![(4, 0), (7, 2)]);
        assert_eq!(parse_buried("pty-1:4=x,5=1")["pty-1"], vec![(5, 1)], "both numbers are needed");
    }

    #[test]
    fn tab_colors_decode_like_iterm2() {
        assert_eq!(hex_string(Some((0x12, 0xab, 0x00))), "#12ab00");
        assert_eq!(hex_string(None), "none");
        let v = tab_colors_value(&[(1, Some((255, 128, 0))), (2, None)]);
        assert_eq!(v, "1=#ff8000 2=none");
        let (m, red) = parse_tab_colors(&hexed("t_", &escape_quotes(&v)));
        assert_eq!((m[&1], m[&2], red), (Some((255, 128, 0)), None, false));
        let (m, red) = parse_tab_colors("3=p3#ffff00000000 4=p3#80008000ffff");
        assert!(red, "iTerm2's red bug");
        assert_eq!((m[&3], m[&4]), (Some(PURE_RED), Some((128, 128, 255))));
    }

    #[test]
    fn origins_stay_on_a_monitor() {
        let mons = [(0, 0, 1920, 1080), (1920, 0, 2560, 1440)];
        let size = (800, 600);
        assert_eq!(visible_origin((100, 50), size, &mons), (100, 50));
        assert_eq!(visible_origin((2000, 1300), size, &mons), (2000, 1300), "the second monitor");
        assert_eq!(visible_origin((-500, 200), size, &mons), (0, 200), "left of every monitor");
        assert_eq!(visible_origin((5000, 5000), size, &mons), (3680, 840), "the whole window fits on the right one");
        assert_eq!(visible_origin((5000, 50), (3000, 600), &mons), (1920, 50), "wider than the monitor: its left edge");
        assert_eq!(visible_origin((7, 7), size, &[]), (7, 7), "no monitors known");
    }

    #[test]
    fn hotkeys_option_round_trips() {
        let s = crate::hotkey::Shortcut { keycode: 18, flags: 1048576, chars: "1".into(), chars_ignoring: "1".into() };
        let live: BTreeSet<u32> = [3].into_iter().collect();
        assert_eq!(hotkeys_string(&[(3, s.clone())], &live), "3=18,1048576,1,1");
        assert_eq!(hotkeys_string(&[(3, s.clone()), (4, s.clone())], &live), "3=18,1048576,1,1", "pane 4 is not live");
        let value = option_command(5, "@hotkeys", "3=18,1048576,1,1");
        let hex = value.split('"').nth(1).expect("quoted value");
        assert_eq!(parse_hotkeys(hex).get(&3), Some(&s));
        assert_eq!(parse_hotkeys("3=18,1048576,1,1").get(&3), Some(&s), "a value with no prefix is plain");
    }

    #[test]
    fn tmux_hotkeys_parse_is_bounded() {
        let many: Vec<String> = (0..100).map(|i| format!("{i}=18,1048576,1,1")).collect();
        let m = parse_hotkeys(&many.join(" "));
        assert_eq!(m.len(), MAX_HOTKEYS, "only the first entries count");
        assert!(!m.contains_key(&64));
        assert!(parse_hotkeys(&"1=18,1048576,1,1 ".repeat(400)).is_empty(), "a value over 4 KiB is ignored");
        assert!(parse_hotkeys(&hexed("h_", &"x".repeat(5000))).is_empty(), "so is a hex value that decodes to over 4 KiB");
        assert!(parse_hotkeys(&format!("1=1,2,{},x", "a".repeat(65))).is_empty(), "text is capped per entry");
        assert!(parse_hotkeys("x=1,2,3,4 =1,2,3,4 5= 6=1,2,3").is_empty(), "malformed entries are skipped");
    }

    #[test]
    fn tab_group_parents_round_trip_and_confine() {
        use std::collections::BTreeMap;
        let p = GroupMember { id: "P".into(), name: Some("Parent".into()), color: Some((0, 122, 255)), collapsed: false };
        let s = GroupMember { id: "S".into(), name: Some("Sub".into()), color: Some((52, 199, 89)), collapsed: true };
        let parents = BTreeMap::from([("S".into(), p.clone())]);
        let enc = tab_group_parents_value(&parents);
        let cmd = option_command(1, "@tab_group_parents", &enc);
        let hex = cmd.split('"').nth(1).unwrap();
        assert!(hex.starts_with("p_"));
        assert_eq!(parse_tab_group_parents(hex), parents);

        // Adopt definition from direct member and prune deeper nesting.
        let p_newer = GroupMember { id: "P".into(), name: Some("NewName".into()), color: Some((255, 59, 48)), collapsed: true };
        let members = BTreeMap::from([(1, p_newer.clone()), (2, s.clone())]);
        assert_eq!(adopt_parent_definitions(&parents, &members)["S"], p_newer);
        let two_deep = BTreeMap::from([("P".into(), GroupMember { id: "R".into(), name: None, color: None, collapsed: false }), ("S".into(), p)]);
        assert!(!prune_parents(&two_deep, &members).contains_key("S"));
    }
}
