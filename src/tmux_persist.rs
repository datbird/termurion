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

// --- Server-stored tmux workgroups (`TmuxWorkgroupState`, `TmuxWorkgroupAdoption`, `TmuxWorkgroupCommands`) ---

pub const WG_PANE_OPTION: &str = "@iterm2_wg";
pub const WG_PARKED_OPTION: &str = "@iterm2_wg_parked";
pub const WG_INSTANCE_PREFIX: &str = "@iterm2_wg_";
pub const WG_LOCK_OPTION: &str = "@iterm2_wg_lock";
pub const WG_GUARD_FAILED: &str = "iterm2_wg_guard_failed";
pub const WG_VERSION: u32 = 1;
pub const WG_WAITING_SCRIPT: &str = "while :; do sleep 86400; done";

pub const MAX_WG_JSON_BYTES: usize = 64 * 1024;
pub const MAX_WG_JSON_DEPTH: usize = 64;
pub const MAX_WG_ID_LEN: usize = 128;
pub const MAX_WG_STR_LEN: usize = 256;
pub const MAX_WG_LINES: usize = 4096;

/// Strict lowercase hex decoder: non-empty, even length, `0-9a-f` only (`TmuxWorkgroupState.hexDecoded`).
pub fn hex_decode_strict(hex: &str) -> Option<Vec<u8>> {
    if hex.is_empty() || !hex.len().is_multiple_of(2) {
        return None;
    }
    if !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let bytes = hex.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let s = std::str::from_utf8(pair).ok()?;
        out.push(u8::from_str_radix(s, 16).ok()?);
    }
    Some(out)
}

fn valid_wg_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_WG_ID_LEN && !id.chars().any(char::is_control)
}

fn valid_wg_str(s: &str) -> bool {
    s.chars().count() <= MAX_WG_STR_LEN && !s.chars().any(char::is_control)
}

fn json_depth(v: &serde_json::Value, depth: usize) -> usize {
    if depth > MAX_WG_JSON_DEPTH {
        return depth;
    }
    match v {
        serde_json::Value::Array(a) => a.iter().map(|x| json_depth(x, depth + 1)).max().unwrap_or(depth),
        serde_json::Value::Object(m) => m.values().map(|x| json_depth(x, depth + 1)).max().unwrap_or(depth),
        _ => depth,
    }
}

fn decode_prefixed_json(encoded: &str, prefix: &str) -> Option<serde_json::Value> {
    let hex = encoded.strip_prefix(prefix)?;
    if hex.len() > 2 * MAX_WG_JSON_BYTES {
        return None;
    }
    let bytes = hex_decode_strict(hex)?;
    if bytes.len() > MAX_WG_JSON_BYTES {
        return None;
    }
    let val: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    (json_depth(&val, 1) <= MAX_WG_JSON_DEPTH).then_some(val)
}

pub fn wg_instance_option_name(instance_id: &str) -> String {
    let hex: String = instance_id.bytes().map(|b| format!("{b:02x}")).collect();
    format!("{WG_INSTANCE_PREFIX}{hex}")
}

pub fn wg_instance_id_from_option_name(name: &str) -> Option<String> {
    let hex = name.strip_prefix(WG_INSTANCE_PREFIX)?;
    if hex.len() > 2 * MAX_WG_ID_LEN {
        return None;
    }
    let bytes = hex_decode_strict(hex)?;
    let id = String::from_utf8(bytes).ok()?;
    valid_wg_id(&id).then_some(id)
}

/// Value of `@iterm2_wg_<hex of instance ID>`: `"g_<hex of sorted JSON>"`.
#[derive(Clone, Debug, PartialEq)]
pub struct WgInstanceRecord {
    pub version: u32,
    pub workgroup_id: String,
    pub git_base: String,
    pub skeleton: crate::workgroup::TmuxSkeleton,
    pub code_review_model: Option<String>,
    pub unknown_fields: std::collections::BTreeMap<String, serde_json::Value>,
}

impl WgInstanceRecord {
    const PREFIX: &'static str = "g_";

    pub fn encode(&self) -> String {
        let mut map: std::collections::BTreeMap<String, serde_json::Value> = self.unknown_fields.clone();
        map.insert("v".into(), serde_json::json!(self.version));
        map.insert("wg".into(), serde_json::json!(self.workgroup_id));
        map.insert("base".into(), serde_json::json!(self.git_base));
        map.insert("skel".into(), serde_json::to_value(&self.skeleton).unwrap_or(serde_json::Value::Null));
        if let Some(crm) = &self.code_review_model {
            map.insert("crm".into(), serde_json::json!(crm));
        } else {
            map.remove("crm");
        }
        let json = serde_json::to_string(&map).unwrap_or_default();
        encode_option(&json, Self::PREFIX)
    }

    pub fn decode(encoded: &str) -> Option<Self> {
        let val = decode_prefixed_json(encoded, Self::PREFIX)?;
        let serde_json::Value::Object(mut obj) = val else {
            return None;
        };
        let version = obj.remove("v")?.as_u64().and_then(|v| u32::try_from(v).ok())?;
        if version != WG_VERSION {
            return None;
        }
        let workgroup_id = obj.remove("wg")?.as_str()?.to_string();
        if workgroup_id.is_empty() || !valid_wg_str(&workgroup_id) {
            return None;
        }
        let git_base = obj.remove("base")?.as_str()?.to_string();
        if !valid_wg_str(&git_base) {
            return None;
        }
        let skel_val = obj.remove("skel")?;
        let skeleton: crate::workgroup::TmuxSkeleton = serde_json::from_value(skel_val).ok()?;
        let code_review_model = match obj.remove("crm") {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::String(s)) if valid_wg_str(&s) => Some(s),
            Some(_) => return None,
        };
        let unknown_fields: std::collections::BTreeMap<String, serde_json::Value> = obj.into_iter().collect();
        Some(WgInstanceRecord {
            version,
            workgroup_id,
            git_base,
            skeleton,
            code_review_model,
            unknown_fields,
        })
    }
}

/// Value of `@iterm2_wg` on a member pane: `"m_<hex of sorted JSON>"`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WgPaneTag {
    pub instance_id: String,
    pub position: usize,
    pub waiting: bool,
}

impl WgPaneTag {
    const PREFIX: &'static str = "m_";

    pub fn encode(&self) -> String {
        let mut map: std::collections::BTreeMap<&str, serde_json::Value> = std::collections::BTreeMap::new();
        map.insert("i", serde_json::json!(self.instance_id));
        map.insert("n", serde_json::json!(self.position));
        map.insert("v", serde_json::json!(WG_VERSION));
        if self.waiting {
            map.insert("w", serde_json::json!(true));
        }
        let json = serde_json::to_string(&map).unwrap_or_default();
        encode_option(&json, Self::PREFIX)
    }

    pub fn decode(encoded: &str) -> Option<Self> {
        let val = decode_prefixed_json(encoded, Self::PREFIX)?;
        let serde_json::Value::Object(obj) = val else {
            return None;
        };
        let version = obj.get("v")?.as_u64()?;
        if version != u64::from(WG_VERSION) {
            return None;
        }
        let instance_id = obj.get("i")?.as_str()?.to_string();
        if !valid_wg_id(&instance_id) {
            return None;
        }
        let position = obj.get("n")?.as_u64().and_then(|n| usize::try_from(n).ok())?;
        let waiting = match obj.get("w") {
            None => false,
            Some(serde_json::Value::Bool(b)) => *b,
            Some(_) => return None,
        };
        Some(WgPaneTag { instance_id, position, waiting })
    }
}

/// Value of `@iterm2_wg_parked` on a hidden window holding a parked peer: `"p_<hex of sorted JSON>"`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WgParkedTag {
    pub instance_id: String,
}

impl WgParkedTag {
    const PREFIX: &'static str = "p_";

    pub fn encode(&self) -> String {
        let mut map: std::collections::BTreeMap<&str, serde_json::Value> = std::collections::BTreeMap::new();
        map.insert("i", serde_json::json!(self.instance_id));
        map.insert("v", serde_json::json!(WG_VERSION));
        let json = serde_json::to_string(&map).unwrap_or_default();
        encode_option(&json, Self::PREFIX)
    }

    pub fn decode(encoded: &str) -> Option<Self> {
        let val = decode_prefixed_json(encoded, Self::PREFIX)?;
        let serde_json::Value::Object(obj) = val else {
            return None;
        };
        if obj.get("v")?.as_u64()? != u64::from(WG_VERSION) {
            return None;
        }
        let instance_id = obj.get("i")?.as_str()?.to_string();
        valid_wg_id(&instance_id).then_some(WgParkedTag { instance_id })
    }
}

pub fn is_parked_window_tag(value: &str) -> bool {
    WgParkedTag::decode(value.trim()).is_some()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WgPaneSize {
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WgPane {
    pub pane_id: u32,
    pub window_id: u32,
    pub tag: Option<String>,
    pub size: Option<WgPaneSize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WgWindow {
    pub window_id: u32,
    pub parked_tag: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WgProblem {
    DuplicateMember { position: usize, pane_id: u32 },
    UnknownPosition { pane_id: u32, position: usize },
    LeaderMissing,
    ExtraVisiblePeers { host: usize, positions: Vec<usize> },
    NoVisiblePeer { host: usize },
    StrandedInParkedWindow { pane_id: u32 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WgPeerGroup {
    pub host: usize,
    pub members: Vec<usize>,
    pub visible: Option<usize>,
    pub hidden: Vec<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WgInstance {
    pub instance_id: String,
    pub record: WgInstanceRecord,
    pub parked_window_ids: Vec<u32>,
    pub pane_for_position: std::collections::BTreeMap<usize, u32>,
    pub size_for_position: std::collections::BTreeMap<usize, WgPaneSize>,
    pub peer_groups: Vec<WgPeerGroup>,
    pub waiting_positions: BTreeSet<usize>,
    pub missing_positions: Vec<usize>,
    pub problems: Vec<WgProblem>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WgDerivation {
    pub instances: Vec<WgInstance>,
    pub orphan_leader_pane_ids: Vec<u32>,
    pub orphan_member_pane_ids: Vec<u32>,
    pub undecodable_instance_ids: Vec<String>,
}

/// Atomic query list for reading workgroup state from tmux (`TmuxWorkgroupAdoption.queries`).
pub fn wg_adoption_queries(session_id: u32) -> [String; 3] {
    [
        format!("show -q -t ${session_id}"),
        format!("list-panes -s -t ${session_id} -F '#{{pane_id}} #{{window_id}} #{{pane_width}}x#{{pane_height}} #{{{WG_PANE_OPTION}}}'"),
        format!("list-windows -t ${session_id} -F '#{{window_id}} #{{{WG_PARKED_OPTION}}}'"),
    ]
}

fn parse_prefixed_u32(field: &str, prefix: char) -> Option<u32> {
    let digits = field.strip_prefix(prefix)?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn parse_wg_size(field: &str) -> Option<WgPaneSize> {
    let (w, h) = field.split_once('x')?;
    if w.is_empty() || h.is_empty() || !w.bytes().all(|b| b.is_ascii_digit()) || !h.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let width = w.parse::<u32>().ok().filter(|v| *v > 0)?;
    let height = h.parse::<u32>().ok().filter(|v| *v > 0)?;
    Some(WgPaneSize { width, height })
}

pub fn parse_wg_instance_options(show_reply: &str) -> std::collections::BTreeMap<String, String> {
    let mut out = std::collections::BTreeMap::new();
    for line in show_reply.lines().take(MAX_WG_LINES) {
        let Some((name, val)) = line.split_once(' ') else { continue };
        if let Some(instance_id) = wg_instance_id_from_option_name(name) {
            out.insert(instance_id, val.trim().to_string());
        }
    }
    out
}

pub fn parse_wg_panes(reply: &str) -> Vec<WgPane> {
    reply
        .lines()
        .take(MAX_WG_LINES)
        .filter_map(|line| {
            let mut it = line.splitn(4, ' ');
            let pane_id = parse_prefixed_u32(it.next()?, '%')?;
            let window_id = parse_prefixed_u32(it.next()?, '@')?;
            let size = it.next().and_then(parse_wg_size);
            let tag = it.next().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
            Some(WgPane { pane_id, window_id, tag, size })
        })
        .collect()
}

pub fn parse_wg_windows(reply: &str) -> Vec<WgWindow> {
    reply
        .lines()
        .take(MAX_WG_LINES)
        .filter_map(|line| {
            let mut it = line.splitn(2, ' ');
            let window_id = parse_prefixed_u32(it.next()?, '@')?;
            let parked_tag = it.next().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
            Some(WgWindow { window_id, parked_tag })
        })
        .collect()
}

struct TaggedPane {
    pane_id: u32,
    window_id: u32,
    position: usize,
    size: Option<WgPaneSize>,
    waiting: bool,
}

pub fn derive_wg_state(
    panes: &[WgPane],
    windows: &[WgWindow],
    instance_options: &std::collections::BTreeMap<String, String>,
) -> WgDerivation {
    let mut records: std::collections::BTreeMap<String, WgInstanceRecord> = std::collections::BTreeMap::new();
    let mut undecodable = Vec::new();
    for (id, raw) in instance_options {
        if let Some(rec) = WgInstanceRecord::decode(raw) {
            records.insert(id.clone(), rec);
        } else {
            undecodable.push(id.clone());
        }
    }

    let mut sorted_panes = panes.to_vec();
    sorted_panes.sort_by_key(|p| p.pane_id);
    let mut panes_by_instance: std::collections::HashMap<String, Vec<TaggedPane>> = std::collections::HashMap::new();
    let mut orphan_leaders = Vec::new();
    let mut orphan_members = Vec::new();
    for p in &sorted_panes {
        let Some(tag) = p.tag.as_deref().and_then(WgPaneTag::decode) else { continue };
        if !instance_options.contains_key(&tag.instance_id) {
            if tag.position == 0 {
                orphan_leaders.push(p.pane_id);
            } else {
                orphan_members.push(p.pane_id);
            }
        } else {
            panes_by_instance.entry(tag.instance_id).or_default().push(TaggedPane {
                pane_id: p.pane_id,
                window_id: p.window_id,
                position: tag.position,
                size: p.size,
                waiting: tag.waiting,
            });
        }
    }

    let mut sorted_windows = windows.to_vec();
    sorted_windows.sort_by_key(|w| w.window_id);
    let mut parked_by_instance: std::collections::BTreeMap<String, Vec<u32>> = std::collections::BTreeMap::new();
    for w in &sorted_windows {
        if let Some(tag) = w.parked_tag.as_deref().and_then(WgParkedTag::decode) {
            parked_by_instance.entry(tag.instance_id).or_default().push(w.window_id);
        }
    }

    let instances = records
        .into_iter()
        .map(|(instance_id, record)| {
            let parked_window_ids = parked_by_instance.get(&instance_id).cloned().unwrap_or_default();
            let others_parked: BTreeSet<u32> = parked_by_instance
                .iter()
                .filter(|(k, _)| *k != &instance_id)
                .flat_map(|(_, v)| v.iter().copied())
                .collect();
            let pane_ids_in_parked: Vec<u32> = sorted_panes
                .iter()
                .filter(|p| parked_window_ids.contains(&p.window_id))
                .map(|p| p.pane_id)
                .collect();
            derive_wg_instance(
                instance_id,
                record,
                &panes_by_instance,
                parked_window_ids,
                others_parked,
                &pane_ids_in_parked,
            )
        })
        .collect();
    undecodable.sort();
    WgDerivation {
        instances,
        orphan_leader_pane_ids: orphan_leaders,
        orphan_member_pane_ids: orphan_members,
        undecodable_instance_ids: undecodable,
    }
}

fn derive_wg_instance(
    instance_id: String,
    record: WgInstanceRecord,
    panes_by_instance: &std::collections::HashMap<String, Vec<TaggedPane>>,
    parked_window_ids: Vec<u32>,
    others_parked: BTreeSet<u32>,
    pane_ids_in_parked: &[u32],
) -> WgInstance {
    let panes = panes_by_instance.get(&instance_id).map(Vec::as_slice).unwrap_or(&[]);
    let node_count = record.skeleton.nodes().len();
    let shapes = record.skeleton.peer_groups();
    let mut problems = Vec::new();
    let mut pane_for_position: std::collections::BTreeMap<usize, u32> = std::collections::BTreeMap::new();
    let mut window_for_position: std::collections::BTreeMap<usize, u32> = std::collections::BTreeMap::new();
    let mut size_for_position: std::collections::BTreeMap<usize, WgPaneSize> = std::collections::BTreeMap::new();
    let mut waiting_positions = BTreeSet::new();

    for p in panes {
        if p.position >= node_count {
            problems.push(WgProblem::UnknownPosition { pane_id: p.pane_id, position: p.position });
        } else if pane_for_position.contains_key(&p.position) {
            problems.push(WgProblem::DuplicateMember { position: p.position, pane_id: p.pane_id });
        } else {
            pane_for_position.insert(p.position, p.pane_id);
            window_for_position.insert(p.position, p.window_id);
            if let Some(sz) = p.size {
                size_for_position.insert(p.position, sz);
            }
            if p.waiting {
                waiting_positions.insert(p.position);
            }
        }
    }

    if !pane_for_position.contains_key(&0) {
        problems.push(WgProblem::LeaderMissing);
    }

    let is_hidden = |pos: usize| window_for_position.get(&pos).is_some_and(|w| parked_window_ids.contains(w));
    let in_others_parked = |pos: usize| window_for_position.get(&pos).is_some_and(|w| others_parked.contains(w));

    let peer_groups: Vec<WgPeerGroup> = shapes
        .iter()
        .map(|shape| {
            let present: Vec<usize> = shape
                .members
                .iter()
                .copied()
                .filter(|pos| pane_for_position.contains_key(pos) && !in_others_parked(*pos))
                .collect();
            let shown: Vec<usize> = present.iter().copied().filter(|pos| !is_hidden(*pos)).collect();
            let visible = if shown.contains(&shape.host) { Some(shape.host) } else { shown.first().copied() };
            if let Some(v) = visible {
                let extras: Vec<usize> = shown.iter().copied().filter(|pos| *pos != v).collect();
                if !extras.is_empty() {
                    problems.push(WgProblem::ExtraVisiblePeers { host: shape.host, positions: extras });
                }
            } else if !present.is_empty() {
                problems.push(WgProblem::NoVisiblePeer { host: shape.host });
            }
            let hidden = present.into_iter().filter(|pos| is_hidden(*pos)).collect();
            WgPeerGroup { host: shape.host, members: shape.members.clone(), visible, hidden }
        })
        .collect();

    let parked_pane_ids: BTreeSet<u32> = shapes
        .iter()
        .flat_map(|g| g.members.iter())
        .filter_map(|pos| pane_for_position.get(pos).copied())
        .collect();
    let mut stranded: BTreeSet<u32> = pane_ids_in_parked
        .iter()
        .copied()
        .filter(|pid| !parked_pane_ids.contains(pid))
        .collect();
    for pos in pane_for_position.keys().copied().filter(|pos| in_others_parked(*pos)) {
        if let Some(&pid) = pane_for_position.get(&pos) {
            stranded.insert(pid);
        }
    }
    for pane_id in stranded {
        problems.push(WgProblem::StrandedInParkedWindow { pane_id });
    }

    let missing_positions = (1..node_count.max(1)).filter(|pos| !pane_for_position.contains_key(pos)).collect();
    WgInstance {
        instance_id,
        record,
        parked_window_ids,
        pane_for_position,
        size_for_position,
        peer_groups,
        waiting_positions,
        missing_positions,
        problems,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct WgAdoption {
    pub instance_id: String,
    pub workgroup: crate::workgroup::Workgroup,
    pub git_base: String,
    pub leader_pane_id: u32,
    pub member_pane_ids: std::collections::BTreeMap<String, u32>,
    pub peer_pane_ids: std::collections::BTreeMap<String, u32>,
    pub active_config_id: String,
    pub nested_active_config_ids: std::collections::BTreeMap<String, String>,
    pub code_review_model: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum WgAdoptionStep {
    Adopt(WgAdoption),
    Choose { instance: WgInstance, candidates: Vec<crate::workgroup::Workgroup> },
    Unmatched(String),
    RemoveFromServer(String),
    Forget(String),
    CleanUpOrphans { kill_pane_ids: Vec<u32>, untag_pane_ids: Vec<u32> },
}

pub fn wg_adopt_step(instance: &WgInstance, workgroup: &crate::workgroup::Workgroup) -> Option<WgAdoptionStep> {
    let leader_pane_id = *instance.pane_for_position.get(&0)?;
    let config_ids = crate::workgroup::TmuxSkeleton::config_ids_by_position(workgroup)?;
    if crate::workgroup::TmuxSkeleton::from_workgroup(workgroup).as_ref() != Some(&instance.record.skeleton) {
        return None;
    }
    let nodes = instance.record.skeleton.nodes();
    let leaders_group = instance.peer_groups.iter().find(|g| g.host == 0);
    let mut member_pane_ids = std::collections::BTreeMap::new();
    let mut peer_pane_ids = std::collections::BTreeMap::new();
    for (&pos, &pane_id) in &instance.pane_for_position {
        if pos == 0 || pos >= nodes.len() {
            continue;
        }
        match nodes[pos].kind {
            crate::workgroup::TmuxKind::Split | crate::workgroup::TmuxKind::Tab => {
                member_pane_ids.insert(config_ids[pos].clone(), pane_id);
            }
            crate::workgroup::TmuxKind::Peer => {
                peer_pane_ids.insert(config_ids[pos].clone(), pane_id);
            }
            crate::workgroup::TmuxKind::Root => {}
        }
    }
    let mut nested_active_config_ids = std::collections::BTreeMap::new();
    for group in instance.peer_groups.iter().filter(|g| g.host != 0) {
        if let Some(vis) = group.visible {
            nested_active_config_ids.insert(config_ids[group.host].clone(), config_ids[vis].clone());
        }
    }
    let active_pos = leaders_group.and_then(|g| g.visible).unwrap_or(0);
    Some(WgAdoptionStep::Adopt(WgAdoption {
        instance_id: instance.instance_id.clone(),
        workgroup: workgroup.clone(),
        git_base: instance.record.git_base.clone(),
        leader_pane_id,
        member_pane_ids,
        peer_pane_ids,
        active_config_id: config_ids.get(active_pos).cloned().unwrap_or_default(),
        nested_active_config_ids,
        code_review_model: instance.record.code_review_model.clone(),
    }))
}

pub fn plan_wg_adoption(
    derivation: &WgDerivation,
    local_workgroups: &[crate::workgroup::Workgroup],
    adopted_here: &BTreeSet<String>,
) -> Vec<WgAdoptionStep> {
    let mut steps = Vec::new();
    for instance in &derivation.instances {
        if instance.problems.contains(&WgProblem::LeaderMissing) {
            steps.push(WgAdoptionStep::RemoveFromServer(instance.instance_id.clone()));
            continue;
        }
        if adopted_here.contains(&instance.instance_id) {
            continue;
        }
        match crate::workgroup::TmuxWorkgroup::match_skeleton(
            &instance.record.skeleton,
            &instance.record.workgroup_id,
            local_workgroups,
        ) {
            crate::workgroup::TmuxMatch::Unique(wg) => {
                if let Some(step) = wg_adopt_step(instance, &wg) {
                    steps.push(step);
                }
            }
            crate::workgroup::TmuxMatch::Ambiguous(candidates) => {
                steps.push(WgAdoptionStep::Choose { instance: instance.clone(), candidates });
            }
            crate::workgroup::TmuxMatch::NoMatch => {
                steps.push(WgAdoptionStep::Unmatched(instance.instance_id.clone()));
            }
        }
    }
    let mut present: BTreeSet<&str> = derivation.instances.iter().map(|i| i.instance_id.as_str()).collect();
    present.extend(derivation.undecodable_instance_ids.iter().map(String::as_str));
    for id in adopted_here {
        if !present.contains(id.as_str()) {
            steps.push(WgAdoptionStep::Forget(id.clone()));
        }
    }
    if !derivation.orphan_member_pane_ids.is_empty() || !derivation.orphan_leader_pane_ids.is_empty() {
        steps.push(WgAdoptionStep::CleanUpOrphans {
            kill_pane_ids: derivation.orphan_member_pane_ids.clone(),
            untag_pane_ids: derivation.orphan_leader_pane_ids.clone(),
        });
    }
    steps
}

// --- Command builders (`TmuxWorkgroupCommands`) ---

pub fn wg_encoded_command(script: &str) -> String {
    let mut escaped = String::with_capacity(script.len() * 4);
    for b in script.bytes() {
        if b == b'%' {
            escaped.push_str("%%");
        } else {
            escaped.push_str(&format!("\\{b:03o}"));
        }
    }
    format!("/bin/sh -c 'eval \"$(printf \"{escaped}\")\"'")
}

fn shell_quote_single(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

pub fn wg_member_script(command: &str, directory: Option<&str>, instance_id: &str) -> String {
    let run = if command.trim().is_empty() {
        "exec \"${SHELL:-/bin/sh}\" -l"
    } else {
        command
    };
    let mut parts = Vec::new();
    if !instance_id.is_empty() {
        parts.push(format!("export ITERM_WORKGROUP_ID={}", shell_quote_single(instance_id)));
    }
    if let Some(dir) = directory.filter(|d| !d.is_empty()) {
        parts.push(format!("cd {} 2>/dev/null", shell_quote_single(dir)));
    }
    if parts.is_empty() {
        run.to_string()
    } else {
        format!("{}; {run}", parts.join("; "))
    }
}

pub fn wg_publish_commands(
    session_id: u32,
    instance_id: &str,
    leader_pane_id: u32,
    record: &WgInstanceRecord,
) -> [String; 2] {
    let opt = wg_instance_option_name(instance_id);
    let tag = WgPaneTag { instance_id: instance_id.to_string(), position: 0, waiting: false };
    [
        format!("set -t ${session_id} {opt} {}", record.encode()),
        format!("set -p -t %{leader_pane_id} {WG_PANE_OPTION} {}", tag.encode()),
    ]
}

pub fn wg_end_instance_commands(session_id: u32, instance_id: &str, leader_pane_id: Option<u32>) -> Vec<String> {
    let mut cmds = Vec::new();
    if let Some(pid) = leader_pane_id {
        cmds.push(format!("set -p -u -t %{pid} {WG_PANE_OPTION}"));
    }
    cmds.push(format!("set -u -t ${session_id} {}", wg_instance_option_name(instance_id)));
    cmds
}

pub fn wg_release_pane_commands(pane_id: u32) -> [String; 2] {
    [
        format!("set -p -u -t %{pane_id} {WG_PANE_OPTION}"),
        format!("set -p -u -t %{pane_id} remain-on-exit"),
    ]
}

pub fn wg_kill_pane_command(pane_id: u32) -> String {
    format!("kill-pane -t %{pane_id}")
}

pub fn wg_swap_peer_command(visible_pane_id: u32, target_pane_id: u32) -> String {
    format!("swap-pane -d -s \"%{visible_pane_id}\" -t \"%{target_pane_id}\"")
}

pub fn wg_leader_window_query(session_id: u32) -> String {
    format!("list-panes -s -t ${session_id} -F '#{{pane_id}} #{{window_id}} #{{window_panes}} #{{{WG_PARKED_OPTION}}}'")
}

pub fn wg_bring_out_pane_commands(
    session_id: u32,
    pane_id: u32,
    window_id: u32,
    shares_window: bool,
) -> Vec<String> {
    let end = format!("'${session_id}:{{end}}'");
    if shares_window {
        vec![format!("break-pane -d -a -s %{pane_id} -t {end}")]
    } else {
        vec![
            format!("new-window -d -a -t {end} -P -F '#{{pane_id}}' {}", wg_encoded_command(WG_WAITING_SCRIPT)),
            format!("swap-pane -d -t %{pane_id} -s {end}"),
            format!("kill-window -t @{window_id}"),
        ]
    }
}

pub fn wg_bring_out_parked_leader(
    panes_reply: &str,
    leader_pane_id: u32,
    session_id: u32,
) -> Option<Vec<String>> {
    for line in panes_reply.lines().take(MAX_WG_LINES) {
        let mut it = line.splitn(4, ' ');
        let Some(pane_id) = it.next().and_then(|s| parse_prefixed_u32(s, '%')) else { continue };
        if pane_id != leader_pane_id {
            continue;
        }
        let window_id = it.next().and_then(|s| parse_prefixed_u32(s, '@'))?;
        let window_panes = it.next().and_then(|s| s.trim().parse::<u32>().ok())?;
        let parked = it.next().map(str::trim).unwrap_or("");
        if !is_parked_window_tag(parked) {
            return None;
        }
        return Some(wg_bring_out_pane_commands(
            session_id,
            leader_pane_id,
            window_id,
            window_panes > 1,
        ));
    }
    None
}

pub fn wg_member_pane_ids(panes_reply: &str, instance_id: &str, leader_pane_id: Option<u32>) -> Vec<u32> {
    let mut ids = Vec::new();
    for line in panes_reply.lines().take(MAX_WG_LINES) {
        let Some((pane_s, tag_s)) = line.split_once(' ') else { continue };
        let Some(pid) = parse_prefixed_u32(pane_s, '%') else { continue };
        if Some(pid) == leader_pane_id {
            continue;
        }
        if WgPaneTag::decode(tag_s.trim()).is_some_and(|t| t.instance_id == instance_id) {
            ids.push(pid);
        }
    }
    ids
}

pub fn wg_tag_pane_commands(pane_id: u32, tag: &WgPaneTag) -> Vec<String> {
    let mut out = vec![format!("set -p -t %{pane_id} {WG_PANE_OPTION} {}", tag.encode())];
    if tag.position > 0 {
        out.push(format!("set -p -t %{pane_id} remain-on-exit on"));
    }
    out
}

pub fn wg_split_window_commands(
    target_pane_id: u32,
    target_window_id: Option<u32>,
    settings: &crate::workgroup::SplitSettings,
    script: &str,
    tag: &WgPaneTag,
) -> Vec<String> {
    let mut args = vec!["split-window", "-P", "-F", "'#{pane_id}'"];
    args.push(match settings.orientation {
        crate::workgroup::Orientation::Vertical => "-h",
        crate::workgroup::Orientation::Horizontal => "-v",
    });
    if settings.side == crate::workgroup::Side::LeadingOrTop {
        args.push("-b");
    }
    let percent = (settings.location * 100.0).round().clamp(1.0, 99.0) as u32;
    let pct_str = format!("{percent}%");
    let target_str = format!("%{target_pane_id}");
    let cmd_str = wg_encoded_command(script);
    let line = format!("{} -l {pct_str} -t {target_str} {cmd_str}", args.join(" "));
    let mut out = vec![line];
    if let Some(win_id) = target_window_id {
        let win_target = format!("@{win_id}");
        out.push(format!("set -p -t {win_target} {WG_PANE_OPTION} {}", tag.encode()));
        if tag.position > 0 {
            out.push(format!("set -p -t {win_target} remain-on-exit on"));
        }
    }
    out.push(format!("select-pane -t %{target_pane_id}"));
    out
}

pub fn wg_new_window_commands(session_id: u32, script: &str, tag: &WgPaneTag) -> Vec<String> {
    let end = format!("'${session_id}:{{end}}'");
    let mut out = vec![
        format!("new-window -d -a -t {end} -P -F '#{{pane_id}}' {}", wg_encoded_command(script)),
        format!("set -p -t {end} {WG_PANE_OPTION} {}", tag.encode()),
    ];
    if tag.position > 0 {
        out.push(format!("set -p -t {end} remain-on-exit on"));
    }
    out
}

pub fn wg_create_parked_peer_commands(
    session_id: u32,
    instance_id: &str,
    position: usize,
    width: u32,
    height: u32,
    script: &str,
    waiting: bool,
) -> Vec<String> {
    let end = format!("'${session_id}:{{end}}'");
    let tag = WgPaneTag { instance_id: instance_id.to_string(), position, waiting };
    let parked = WgParkedTag { instance_id: instance_id.to_string() };
    let mut out = vec![
        format!("new-window -d -a -t {end} -P -F '#{{pane_id}}' {}", wg_encoded_command(script)),
        format!("set -w -t {end} {WG_PARKED_OPTION} {}", parked.encode()),
        format!("set -p -t {end} {WG_PANE_OPTION} {}", tag.encode()),
    ];
    if tag.position > 0 {
        out.push(format!("set -p -t {end} remain-on-exit on"));
    }
    out.push(format!("resize-window -t {end} -x {} -y {}", width.max(2), height.max(2)));
    out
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

    #[test]
    fn a_workgroup_is_saved_on_the_tmux_server() {
        let w = crate::workgroup::presets::coding_agent_plus_diff();
        let skel = crate::workgroup::TmuxSkeleton::from_workgroup(&w).expect("skeleton");
        let rec = WgInstanceRecord {
            version: WG_VERSION,
            workgroup_id: w.unique_identifier.clone(),
            git_base: "main".into(),
            skeleton: skel.clone(),
            code_review_model: Some("claude-sonnet".into()),
            unknown_fields: Default::default(),
        };
        let encoded_rec = rec.encode();
        assert!(encoded_rec.starts_with("g_"));
        assert_eq!(WgInstanceRecord::decode(&encoded_rec), Some(rec.clone()));

        let opt_name = wg_instance_option_name("wg-ABC");
        assert_eq!(opt_name, "@iterm2_wg_77672d414243");
        assert_eq!(wg_instance_id_from_option_name(&opt_name).as_deref(), Some("wg-ABC"));

        let tag = WgPaneTag { instance_id: "wg-ABC".into(), position: 0, waiting: false };
        let encoded_tag = tag.encode();
        assert!(encoded_tag.starts_with("m_"));
        assert_eq!(WgPaneTag::decode(&encoded_tag), Some(tag.clone()));

        let parked = WgParkedTag { instance_id: "wg-ABC".into() };
        let encoded_parked = parked.encode();
        assert!(encoded_parked.starts_with("p_"));
        assert_eq!(WgParkedTag::decode(&encoded_parked), Some(parked));

        let cmds = wg_publish_commands(3, "wg-ABC", 12, &rec);
        assert_eq!(cmds[0], format!("set -t $3 {opt_name} {encoded_rec}"));
        assert_eq!(cmds[1], format!("set -p -t %12 {WG_PANE_OPTION} {encoded_tag}"));

        // Bounds & untrusted server payload checks.
        assert_eq!(WgInstanceRecord::decode("g_ZZ"), None, "uppercase hex rejected");
        assert_eq!(WgInstanceRecord::decode("g_123"), None, "odd hex rejected");
        let huge = format!("g_{}", "61".repeat(MAX_WG_JSON_BYTES + 1));
        assert_eq!(WgInstanceRecord::decode(&huge), None, "oversized payload rejected");

        // Unknown top-level fields survive re-encoding.
        let mut raw_obj: serde_json::Map<String, serde_json::Value> = serde_json::from_slice(&hex_decode_strict(&encoded_rec[2..]).unwrap()).unwrap();
        raw_obj.insert("futureKey".into(), serde_json::json!("kept"));
        let future_hex = encode_option(&serde_json::to_string(&raw_obj).unwrap(), "g_");
        let decoded_future = WgInstanceRecord::decode(&future_hex).expect("future key decodes");
        let mut modified = decoded_future.clone();
        modified.git_base = "develop".into();
        let reencoded = WgInstanceRecord::decode(&modified.encode()).expect("re-decodes");
        assert_eq!(reencoded.git_base, "develop");
        assert_eq!(reencoded.unknown_fields.get("futureKey"), Some(&serde_json::json!("kept")));
    }

    #[test]
    fn wg_member_script_exports_workgroup_id() {
        assert_eq!(
            wg_member_script("", Some("/tmp/my dir"), "wg-123"),
            "export ITERM_WORKGROUP_ID='wg-123'; cd '/tmp/my dir' 2>/dev/null; exec \"${SHELL:-/bin/sh}\" -l"
        );
        assert_eq!(
            wg_member_script("claude --resume", None, "wg-123"),
            "export ITERM_WORKGROUP_ID='wg-123'; claude --resume"
        );
        assert_eq!(
            wg_member_script("", Some("/tmp/a'b"), "wg-'id"),
            "export ITERM_WORKGROUP_ID='wg-'\\''id'; cd '/tmp/a'\\''b' 2>/dev/null; exec \"${SHELL:-/bin/sh}\" -l"
        );
    }

    #[test]
    fn wg_split_window_commands_target_explicitly_and_reselect_parent() {
        let settings = crate::workgroup::SplitSettings {
            orientation: crate::workgroup::Orientation::Vertical,
            side: crate::workgroup::Side::TrailingOrBottom,
            location: 0.4,
        };
        let tag = WgPaneTag { instance_id: "wg-1".into(), position: 2, waiting: false };
        let with_win = wg_split_window_commands(7, Some(12), &settings, "echo hi", &tag);
        assert!(with_win[0].starts_with("split-window -P -F '#{pane_id}' -h -l 40% -t %7 "));
        assert_eq!(with_win[1], format!("set -p -t @12 {WG_PANE_OPTION} {}", tag.encode()));
        assert_eq!(with_win[2], "set -p -t @12 remain-on-exit on");
        assert_eq!(with_win[3], "select-pane -t %7");
        assert!(!with_win.iter().any(|c| c.starts_with("last-pane")));
        assert!(!with_win.iter().any(|c| c.starts_with("set -p ") && !c.contains(" -t ")));

        let without_win = wg_split_window_commands(7, None, &settings, "echo hi", &tag);
        assert_eq!(without_win.len(), 2);
        assert_eq!(without_win[1], "select-pane -t %7");
        let follow = wg_tag_pane_commands(19, &tag);
        assert_eq!(follow, vec![
            format!("set -p -t %19 {WG_PANE_OPTION} {}", tag.encode()),
            "set -p -t %19 remain-on-exit on".to_string(),
        ]);
    }

    #[test]
    fn wg_bring_out_parked_leader_handles_solo_and_shared_windows() {
        let parked = WgParkedTag { instance_id: "wg-1".into() }.encode();
        let solo = format!("%5 @12 1 {parked}\n%6 @13 1 ");
        let solo_cmds = wg_bring_out_parked_leader(&solo, 5, 2).expect("parked leader commands");
        assert!(solo_cmds[0].starts_with("new-window -d -a -t '$2:{end}'"));
        assert_eq!(solo_cmds[1], "swap-pane -d -t %5 -s '$2:{end}'");
        assert_eq!(solo_cmds[2], "kill-window -t @12");

        let shared = format!("%5 @12 2 {parked}\n%7 @12 2 {parked}");
        let shared_cmds = wg_bring_out_parked_leader(&shared, 5, 2).expect("shared parked leader");
        assert_eq!(shared_cmds, vec!["break-pane -d -a -s %5 -t '$2:{end}'"]);

        assert!(wg_bring_out_parked_leader("%5 @12 1 \n", 5, 2).is_none());
        assert_eq!(wg_swap_peer_command(5, 8), "swap-pane -d -s \"%5\" -t \"%8\"");
    }
}
