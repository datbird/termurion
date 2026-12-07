//! Settings > General > Magic "Manage Permissions..." sheet (`ScriptingPermissionsWindowController`):
//! two tabs ("Browser Scripting" and "API Access over SSH").

use crate::globals::Globals;
use crate::it2_host_grants::{self, IT2HostGrant};
use toml::Value;

pub const BUTTON_LABEL: &str = "Manage Permissions\u{2026}";
pub const SHEET_TITLE: &str = "Manage Permissions";
pub const TAB_BROWSER: &str = "Browser Scripting";
pub const TAB_SSH: &str = "API Access over SSH";

pub const BROWSER_JS_PREFIX: &str = crate::builtin_fns::EVAL_JS_ID_PREFIX;
pub const BROWSER_LOAD_PREFIX: &str = "NoSyncLoadURLAllowed_";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    BrowserScripting,
    ApiAccessOverSsh,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BrowserKind {
    #[default]
    RunJavaScript,
    LoadUrl,
}

impl BrowserKind {
    pub fn label(self) -> &'static str {
        match self {
            BrowserKind::RunJavaScript => "Run JavaScript",
            BrowserKind::LoadUrl => "Load URL",
        }
    }

    pub fn prefix(self) -> &'static str {
        match self {
            BrowserKind::RunJavaScript => BROWSER_JS_PREFIX,
            BrowserKind::LoadUrl => BROWSER_LOAD_PREFIX,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserEntry {
    pub key: String,
    pub site: String,
    pub kind: BrowserKind,
    pub allowed: bool,
}

fn now_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// Collects remembered browser scripting / URL load permissions from `Globals` (`iTermWarning` format).
pub fn browser_entries(g: &Globals) -> Vec<BrowserEntry> {
    let now = now_secs();
    let mut out = Vec::new();
    for (key, _) in g.values() {
        if key.ends_with("_selection") || key.ends_with("_SilenceUntil") {
            continue;
        }
        let (kind, site) = if let Some(site) = key.strip_prefix(BROWSER_JS_PREFIX) {
            (BrowserKind::RunJavaScript, site)
        } else if let Some(site) = key.strip_prefix(BROWSER_LOAD_PREFIX) {
            (BrowserKind::LoadUrl, site)
        } else {
            continue;
        };
        if !crate::warnings::is_silenced(g, key, now) {
            continue;
        }
        let allowed = crate::warnings::saved_selection(g, key) == 0;
        out.push(BrowserEntry {
            key: key.clone(),
            site: site.to_string(),
            kind,
            allowed,
        });
    }
    out.sort_by(|a, b| a.site.cmp(&b.site).then_with(|| a.kind.label().cmp(b.kind.label())));
    out
}

pub fn save_browser_entry(g: &mut Globals, site: &str, kind: BrowserKind, allowed: bool) {
    let site = site.trim();
    if site.is_empty() {
        return;
    }
    let key = format!("{}{}", kind.prefix(), site);
    g.set(&key, Value::Boolean(true));
    g.set(&crate::warnings::selection_key(&key), Value::Integer(if allowed { 0 } else { 1 }));
}

pub fn remove_browser_entry(g: &mut Globals, key: &str) {
    crate::warnings::clear_saved(g, key);
}

pub fn host_grants(g: &Globals) -> Vec<IT2HostGrant> {
    let mut grants = it2_host_grants::load_from_globals(g);
    grants.sort_by(|a, b| a.host.cmp(&b.host));
    grants
}

pub fn format_granted_timestamp(secs: f64) -> String {
    if !secs.is_finite() || secs <= 0.0 {
        return String::from("-");
    }
    let total = secs as i64;
    let days = total.div_euclid(86_400);
    let rem = total.rem_euclid(86_400);
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    // Howard Hinnant civil-from-days algorithm.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y = y + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {hour:02}:{min:02} UTC")
}

#[derive(Default)]
pub struct Sheet {
    pub tab: Tab,
    pub selected_browser: Option<usize>,
    pub selected_host: Option<usize>,
    pub new_site: String,
    pub new_kind: BrowserKind,
    pub new_allowed: bool,
}

#[derive(Default)]
pub struct Outcome {
    pub changed: bool,
    pub close: bool,
    pub revoked_hosts: Vec<String>,
}

pub fn show(ctx: &egui::Context, sh: &mut Sheet, g: &mut Globals) -> Outcome {
    let mut out = Outcome::default();
    egui::Window::new(SHEET_TITLE)
        .collapsible(false)
        .resizable(true)
        .default_width(560.0)
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut sh.tab, Tab::BrowserScripting, TAB_BROWSER);
                ui.selectable_value(&mut sh.tab, Tab::ApiAccessOverSsh, TAB_SSH);
            });
            ui.separator();
            match sh.tab {
                Tab::BrowserScripting => {
                    ui.label("Websites where scripts may load URLs or run JavaScript in a browser session:");
                    ui.add_space(4.0);
                    let entries = browser_entries(g);
                    if entries.is_empty() {
                        ui.weak("No browser scripting permissions saved.");
                    } else {
                        egui::ScrollArea::vertical().id_salt("perm-browser").max_height(200.0).show(ui, |ui| {
                            egui::Grid::new("perm-browser-grid").num_columns(3).striped(true).show(ui, |ui| {
                                ui.strong("Site");
                                ui.strong("Permission");
                                ui.strong("Allowed");
                                ui.end_row();
                                for (i, e) in entries.iter().enumerate() {
                                    if ui.selectable_label(sh.selected_browser == Some(i), crate::inert_files::shown_name(&e.site)).clicked() {
                                        sh.selected_browser = Some(i);
                                    }
                                    ui.label(e.kind.label());
                                    if ui.button(if e.allowed { "Yes" } else { "No" }).clicked() {
                                        save_browser_entry(g, &e.site, e.kind, !e.allowed);
                                        out.changed = true;
                                    }
                                    ui.end_row();
                                }
                            });
                        });
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        let can_remove = sh.selected_browser.and_then(|i| entries.get(i)).is_some();
                        if ui.add_enabled(can_remove, egui::Button::new("Remove")).clicked()
                            && let Some(e) = sh.selected_browser.and_then(|i| entries.get(i))
                        {
                            remove_browser_entry(g, &e.key);
                            sh.selected_browser = None;
                            out.changed = true;
                        }
                    });
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut sh.new_site).hint_text("https://example.com").desired_width(200.0));
                        egui::ComboBox::from_id_salt("perm-kind")
                            .selected_text(sh.new_kind.label())
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut sh.new_kind, BrowserKind::RunJavaScript, BrowserKind::RunJavaScript.label());
                                ui.selectable_value(&mut sh.new_kind, BrowserKind::LoadUrl, BrowserKind::LoadUrl.label());
                            });
                        ui.checkbox(&mut sh.new_allowed, "Allow");
                        if ui.add_enabled(!sh.new_site.trim().is_empty(), egui::Button::new("Add")).clicked() {
                            save_browser_entry(g, &sh.new_site, sh.new_kind, sh.new_allowed);
                            sh.new_site.clear();
                            out.changed = true;
                        }
                    });
                }
                Tab::ApiAccessOverSsh => {
                    ui.label("These hosts can use the Termurion API over SSH integration without asking first. Removing a host makes it ask again the next time it connects.");
                    ui.add_space(4.0);
                    let grants = host_grants(g);
                    if grants.is_empty() {
                        ui.weak("No remote hosts are always allowed. Choose Always Allow This Host when a remote host asks to control Termurion.");
                    } else {
                        egui::ScrollArea::vertical().id_salt("perm-ssh").max_height(200.0).show(ui, |ui| {
                            egui::Grid::new("perm-ssh-grid").num_columns(2).striped(true).show(ui, |ui| {
                                ui.strong("Host");
                                ui.strong("Allowed Since");
                                ui.end_row();
                                for (i, gr) in grants.iter().enumerate() {
                                    if ui.selectable_label(sh.selected_host == Some(i), crate::inert_files::shown_name(&gr.host)).clicked() {
                                        sh.selected_host = Some(i);
                                    }
                                    ui.label(format_granted_timestamp(gr.granted));
                                    ui.end_row();
                                }
                            });
                        });
                    }
                    ui.add_space(6.0);
                    let can_remove = sh.selected_host.and_then(|i| grants.get(i)).is_some();
                    if ui.add_enabled(can_remove, egui::Button::new("Remove")).clicked()
                        && let Some(gr) = sh.selected_host.and_then(|i| grants.get(i))
                    {
                        out.revoked_hosts.push(gr.host.clone());
                        sh.selected_host = None;
                        out.changed = true;
                    }
                }
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Done").clicked() {
                    out.close = true;
                }
            });
        });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::it2_host_grants::{add_grant, IT2GrantToken};

    #[test]
    fn lists_and_removes_browser_and_ssh_permissions() {
        let mut g = Globals::empty(std::path::Path::new("perm-test.toml"));
        save_browser_entry(&mut g, "https://one.example", BrowserKind::RunJavaScript, true);
        save_browser_entry(&mut g, "https://two.example", BrowserKind::LoadUrl, false);
        let list = browser_entries(&g);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].site, "https://one.example");
        assert!(list[0].allowed);
        assert_eq!(list[1].kind, BrowserKind::LoadUrl);
        assert!(!list[1].allowed);

        remove_browser_entry(&mut g, &list[0].key);
        assert_eq!(browser_entries(&g).len(), 1);

        let token = IT2GrantToken::mint();
        add_grant(&mut g, token.into_grant("web.example port 2222", 1_700_000_000.0));
        let hosts = host_grants(&g);
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].host, "web.example port 2222");
        assert_eq!(format_granted_timestamp(1_700_000_000.0), "2023-11-14 22:13 UTC");
    }

    #[test]
    fn browser_entries_follow_iterm_warning_storage_and_toggle() {
        let mut g = Globals::empty(std::path::Path::new("perm-warning.toml"));
        // Denied in iTermWarning: base key is true (silenced) and `_selection` is 1 (Cancel).
        let spec_js = crate::builtin_fns::eval_js_spec("https://denied.example", "script");
        crate::warnings::remember(&spec_js, &mut g, 1, true, 100.0);
        // Allowed in iTermWarning: base key is true and `_selection` is 0 (OK).
        let spec_ok = crate::builtin_fns::eval_js_spec("https://ok.example", "script");
        crate::warnings::remember(&spec_ok, &mut g, 0, true, 100.0);

        let list = browser_entries(&g);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].site, "https://denied.example");
        assert!(!list[0].allowed);
        assert_eq!(list[1].site, "https://ok.example");
        assert!(list[1].allowed);

        // Toggling denied -> allowed keeps base key = true and sets `_selection` = 0.
        save_browser_entry(&mut g, "https://denied.example", BrowserKind::RunJavaScript, true);
        assert_eq!(g.get(&list[0].key), Some(Value::Boolean(true)));
        assert_eq!(g.get(&crate::warnings::selection_key(&list[0].key)), Some(Value::Integer(0)));
        assert!(browser_entries(&g)[0].allowed);

        // Removal calls clear_saved (clears base key, `_selection`, and `_SilenceUntil`).
        g.set(&crate::warnings::until_key(&list[0].key), Value::Float(9_999_999_999.0));
        remove_browser_entry(&mut g, &list[0].key);
        assert!(g.get(&list[0].key).is_none());
        assert!(g.get(&crate::warnings::selection_key(&list[0].key)).is_none());
        assert!(g.get(&crate::warnings::until_key(&list[0].key)).is_none());
        assert_eq!(browser_entries(&g).len(), 1);
    }

    #[test]
    fn host_grants_display_strips_control_and_bidi() {
        let clean = crate::inert_files::shown_name("bad\nhost\u{202E}port 22");
        assert!(!clean.contains('\n') && !clean.contains('\u{202E}'));
        assert_eq!(clean, "badhostport 22");
    }
}
