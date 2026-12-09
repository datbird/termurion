//! Temp folders for tests. Every test that needs scratch space uses `TempDir`, which deletes
//! itself on drop (also while a failed test unwinds), so a test run leaves nothing behind.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A fresh, empty folder under the temp folder for one test, removed when dropped.
pub(crate) struct TempDir(pub PathBuf);

impl TempDir {
    /// `name` is a short tag; a leading "termurion-" is not repeated. Keep it short (socket paths).
    pub fn new(name: &str) -> TempDir {
        TempDir::new_in(&std::env::temp_dir(), name)
    }

    /// Like `new`, under another base folder (one the code under test accepts).
    pub fn new_in(base: &Path, name: &str) -> TempDir {
        let name = name.strip_prefix("termurion-").unwrap_or(name);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = base.join(format!("termurion-{name}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// A path inside the folder (not created).
    pub fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl std::ops::Deref for TempDir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Every shell a test starts is killed when the test thread ends, whether the test passed,
/// failed or panicked (thread locals drop during the unwind). Each start is recorded with
/// `track`; the whole process tree below it dies, so a flood loop and its subshells go too.
#[derive(Default)]
pub(crate) struct Reaper(Vec<(u32, String)>);

impl Reaper {
    /// Remembers `pid` with its start time, so a reused pid is never killed by mistake.
    pub(crate) fn track(&mut self, pid: u32) {
        self.0.push((pid, started(pid)));
    }

    /// Kills what is still running of what was tracked, and forgets it.
    pub(crate) fn reap(&mut self) {
        let list = std::mem::take(&mut self.0);
        reap_all(&list);
    }
}

impl Drop for Reaper {
    fn drop(&mut self) {
        self.reap();
    }
}

thread_local! {
    static REAPER: std::cell::RefCell<Reaper> = std::cell::RefCell::new(Reaper::default());
}

/// Hands a shell the test just started (its pid) to this test thread's `Reaper`.
pub(crate) fn track(pid: u32) {
    let _ = REAPER.try_with(|r| r.borrow_mut().track(pid));
}

#[cfg(unix)]
fn ps(args: &[&str]) -> String {
    let out = std::process::Command::new("ps").args(args).output();
    out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default()
}

#[cfg(unix)]
fn started(pid: u32) -> String {
    ps(&["-o", "lstart=", "-p", &pid.to_string()])
}

/// True when `pid` is the runner `me` or one of its ancestors: its subtree holds the runner, so
/// killing it would kill the test run.
#[cfg(unix)]
fn holds_runner(table: &[(u32, u32)], me: u32, pid: u32) -> bool {
    let mut at = me;
    for _ in 0..=table.len() {
        if at == pid {
            return true;
        }
        match table.iter().find(|(c, _)| *c == at) {
            Some((_, p)) if *p > 0 => at = *p,
            _ => return false,
        }
    }
    false
}

#[cfg(unix)]
fn reap_all(list: &[(u32, String)]) {
    // Parent of every process, read once: the children below a tracked pid die with it.
    let table: Vec<(u32, u32)> = ps(&["-A", "-o", "pid=,ppid="])
        .lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            Some((w.next()?.parse().ok()?, w.next()?.parse().ok()?))
        })
        .collect();
    for (pid, born) in list {
        // A fake host reports pid 1 or 0 for a session: never signal those, or a whole group.
        if *pid <= 1 || born.is_empty() || started(*pid) != *born || holds_runner(&table, std::process::id(), *pid) {
            continue;
        }
        let mut below = vec![*pid];
        let mut i = 0;
        while i < below.len() {
            let at = below[i];
            let kids: Vec<u32> = table.iter().filter(|(c, p)| *p == at && !below.contains(c)).map(|(c, _)| *c).collect();
            below.extend(kids);
            i += 1;
        }
        let (me, mine) = (std::process::id(), unsafe { libc::getpgrp() } as u32);
        for c in below.iter().rev().filter(|c| **c > 1 && **c != me && **c != mine) {
            unsafe {
                libc::kill(-(*c as i32), libc::SIGKILL);
                libc::kill(*c as i32, libc::SIGKILL);
            }
        }
    }
}

#[cfg(not(unix))]
fn started(_pid: u32) -> String {
    String::new()
}

#[cfg(not(unix))]
fn reap_all(_list: &[(u32, String)]) {}

/// Files in these (file:reason) may keep a raw temp_dir() in their test code.
const ALLOW: &[&str] = &[
    "localfs.rs:checks the temp folder itself, creates nothing",
    "platform/paths.rs:the fallback base must equal the temp folder, creates nothing",
    "tmux_live.rs:ignored live tests share one empty psmux config file, reused every run",
    "platform/unix/ipc.rs:own Scratch wrapper removes its folders, links and sockets on drop",
];

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

#[test]
fn no_raw_temp_dir_in_tests() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    walk(&src, &mut files);
    let mut bad = Vec::new();
    for f in files {
        let rel = f.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
        if rel == "test_tmp.rs" || ALLOW.iter().any(|a| a.split(':').next() == Some(rel.as_str())) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&f) else { continue };
        let lines: Vec<&str> = text.lines().collect();
        // The test module is the first `#[cfg(test)]` that is followed by a `mod` line.
        let start = (0..lines.len()).find(|&i| {
            lines[i].trim() == "#[cfg(test)]"
                && lines.get(i + 1).is_some_and(|n| { let n = n.trim_start(); n.starts_with("mod ") || (n.starts_with("pub") && n.contains(" mod ")) })
        });
        let Some(start) = start else { continue };
        for (i, l) in lines.iter().enumerate().skip(start) {
            if l.contains("temp_dir()") || l.contains("env::temp_dir") {
                bad.push(format!("src/{rel}:{}", i + 1));
            }
        }
    }
    assert!(bad.is_empty(), "use test_tmp::TempDir, not temp_dir(), in tests:\n{}", bad.join("\n"));
}

/// A test that gives a drive-letter path or a Windows shell name to a path sink (`Path::new`,
/// `PathBuf::from`, `.join`, a real file or process call, or a `let` that binds it) must say which
/// OS it is for, on that line: `crate::platform::w(..)` or `by_os(..)` around the text, the line
/// inside an `if crate::platform::IS_WINDOWS { .. }` block, or the whole test starting with
/// `windows_only(..)` / `program_available(..)`. Otherwise it is one of the tests below, which are
/// listed on purpose with the reason.
const NEUTRAL: &[&str] = &[
    "localfs.rs:the_guard_catches_planted_probes:the drive text sits inside planted source strings the scanner reads, never a path",
    "pathnav.rs:prompt_paths_become_marks:the drive paths are strings compared in closures and handed to a pure sniffer; no disk is read",
    "globals.rs:badge_keys_are_bounded_at_the_write_point:the drive path is only a value text that must be refused; no file is opened with it",
    "webhost.rs:fixed_runtime_hint_is_bounded_at_the_write:the drive path is only a setting's text kept or refused; the file it writes is a TempDir toml",
];

/// Tests whose drive-letter or PowerShell text only reaches pure functions: nothing is read from disk or
/// started, and each passes on all three OSes (file, tests). A new test with such text goes through
/// `crate::platform::w`, `by_os`, an `if IS_WINDOWS` block or `windows_only`, or is listed here on purpose.
const TEXT_ONLY: &[(&str, &[&str])] = &[
    ("app/undo_ui.rs", &["an_undo_entry_alive_at_quit_is_restorable_after_relaunch", "archived_float_preserves_real_geometry_without_shrinking"]),
    ("import.rs", &["imported_profiles_lose_every_network_path", "imported_profiles_lose_network_folders"]),
    ("pwm_cli.rs", &["resolve_op_follows_iterm2"]),
    ("pwm_keepassxc.rs", &["keepassxc_adapter_follows_iterm2"]),
    ("ai_exec.rs", &["marker_output_follows_iterm2"]),
    ("ai_hard_rules.rs", &["windows_floor_round_three", "windows_floor_round_two"]),
    ("app/claude_code_app.rs", &["claude_questions_close_to_their_safe_answer", "claude_questions_follow_iterm2"]),
    ("app/dynamic_profiles_app.rs", &["the_error_alert_follows_iterm2"]),
    ("app/files_ui.rs", &["a_refused_download_is_not_asked_about", "the_downloads_folder_is_probed_once_per_setting"]),
    ("app/inline_chat_ui.rs", &["each_chat_keeps_its_own_draft_in_the_panel"]),
    ("app/log_ui.rs", &["a_closed_logging_question_starts_nothing"]),
    ("app/menu.rs", &["the_pwsh_install_command_allows_scripts_and_quotes_the_path"]),
    ("app/open_file_ui.rs", &["color_files_import_through_13t"]),
    ("app/page_saver_app.rs", &["the_alert_names_the_right_cause", "the_alert_shows_sanitized_text_and_the_door_refuses_types", "unfinished_saves_send_the_abandon"]),
    ("app/prefs_ui.rs", &["a_folder_linked_to_a_network_path_is_never_read_or_written"]),
    ("app/script_runtime_ui.rs", &["busy_banner_follows_iterm2", "one_build_per_environment"]),
    ("app/scripts_alerts.rs", &["a_capped_open_question_is_counted_not_dropped_silently", "asks_follow_iterm2", "close_result_follows_iterm2", "ssh_upload_close_is_cancel", "the_persons_questions_are_never_dropped"]),
    ("app/scripts_app.rs", &["menu_identifiers_reach_scripts"]),
    ("app/settings_export_ui.rs", &["finish_import_applies_once"]),
    ("app/ssh_panel_app.rs", &["items_of_one_name_land_one_at_a_time"]),
    ("app/toolbelt_more_ui.rs", &["note_file_round_trips"]),
    ("app/warnings_app.rs", &["sites_use_their_identifiers"]),
    ("archive.rs", &["an_automatic_archive_name_keeps_itermarchive_and_a_log_keeps_log", "archive_folders_follow_the_log_network_rule"]),
    ("arrangement.rs", &["start_folder_is_saved_and_restored_locally"]),
    ("browser_autofill.rs", &["card_file_is_in_no_export_list", "card_labels_follow_field_types"]),
    ("browser_db.rs", &["schema_follows_iterm2"]),
    ("browser_download.rs", &["a_page_cannot_start_a_flood"]),
    ("browser_extensions.rs", &["approvals_bind_profile_folder_and_manifest"]),
    ("browser_pages.rs", &["file_urls_follow_windows", "file_view_follows_iterm2"]),
    ("browser_settings_page.rs", &["settings_privacy_follows_iterm2"]),
    ("chat_input.rs", &["a_dropped_item_that_links_to_a_network_path_is_never_touched", "a_folder_names_everything_it_leaves_out", "drops_sort_by_the_model_and_never_probe_network_paths", "links_are_followed_only_inside_the_folder", "message_building_follows_iterm2", "the_limits_are_told_in_their_own_words_and_counted"]),
    ("chat_view.rs", &["attachment_paths_stay_under_the_chat"]),
    ("claude_code.rs", &["config_dir_follows_windows", "menu_rule_follows_iterm2", "settings_read_follows_windows", "strip_follows_iterm2", "texts_follow_iterm2"]),
    ("code_review.rs", &["a_typed_model_is_used_next_review", "review_prompt_is_one_argument"]),
    ("color_presets.rs", &["itermcolors_round_trip"]),
    ("composer_worker.rs", &["listings_are_capped", "listings_follow_the_rules", "the_worker_answers_every_job_once"]),
    ("conductor.rs", &["skipped_files_reach_the_pane"]),
    ("default_term.rs", &["delegation_follows_windows", "embedding_is_only_the_sole_argument", "registration_follows_com", "the_command_line_com_makes_is_an_embedding_start", "the_previous_pair_is_saved_once_and_restored"]),
    ("dlog.rs", &["flush_follows_iterm2"]),
    ("dynamic_profiles.rs", &["dynamic_errors_follow_iterm2", "dynamic_files_follow_iterm2", "dynamic_folder_uses_the_one_network_judge", "dynamic_limits_hold", "dynamic_loader_follows_what_the_handle_says", "dynamic_profiles_go_through_the_one_path_judge", "dynamic_trust_is_a_gate_on_the_folder_and_each_file", "the_error_alert_counts_each_bad_file_once"]),
    ("dynamic_profiles_trust.rs", &["a_folder_the_person_just_made_is_trusted"]),
    ("file_serve.rs", &["every_file_answer_runs_no_script", "inside_compares_whole_components"]),
    ("git_state.rs", &["hostile_repos_are_not_polled", "run_anyway_needs_a_vetted_repository", "worker_cache_follows_iterm2"]),
    ("git_wrapper.rs", &["wrapper_prints_like_iterm2"]),
    ("inline_file.rs", &["the_save_dialog_is_offered_the_neutral_name"]),
    ("jumplist.rs", &["link_arguments_round_trip"]),
    ("kitty_dnd.rs", &["a_big_drop_is_not_read_up_front", "kitty_dnd_is_bounded"]),
    ("kitty.rs", &["windows_config_folder_is_refused"]),
    ("launch.rs", &["forwarding_round_trips", "jump_list_args_round_trip_through_the_parser"]),
    ("netpath.rs", &["drive_kinds_follow_the_ruling", "the_drive_type_is_asked_only_for_a_local_volume"]),
    ("open_file.rs", &["a_flood_of_open_requests_is_capped", "confirm_title_is_safe_text", "explorer_opens_are_batched_not_dropped", "initial_text_follows_iterm2", "open_kinds_follow_iterm2", "open_refuses_a_network_path_before_any_probe", "open_with_entries_name_only_termurion", "run_text_follows_the_shell", "silenced_ok_does_not_cover_a_marked_file"]),
    ("pane.rs", &["relaunch_takes_every_shell_field_from_the_fresh_pane"]),
    ("platform/paths.rs", &["local_path_follows_the_os"]),
    ("probe.rs", &["wsl_path_maps_drive_letters"]),
    ("profile.rs", &["recycle_falls_back_home", "ssh_command_line_follows_iterm2"]),
    ("remote_prefs.rs", &["a_folder_with_only_the_iterm2_plist_uses_it"]),
    ("resident.rs", &["downloads_follow_iterm2"]),
    ("script_console_ui.rs", &["console_buttons_follow_iterm2"]),
    ("script_deps.rs", &["confirmation_names_the_configured_index", "editor_state_follows_iterm2", "pip_commands_follow_iterm2"]),
    ("script_history.rs", &["entries_follow_iterm2"]),
    ("script_new.rs", &["new_script_names_follow_iterm2"]),
    ("script_runtime.rs", &["commands_follow_iterm2", "setup_cfg_follows_iterm2", "versions_follow_iterm2"]),
    ("scripts.rs", &["custom_folder_through_a_network_link_is_never_probed"]),
    ("script_statusbar.rs", &["status_bar_recovery_follows_iterm2"]),
    ("semantic.rs", &["a_pre_quoted_placeholder_stays_one_argument", "editor_spawns_without_a_shell", "executables_are_shown_not_run", "open_file_is_never_a_protocol_open", "percent_never_reaches_cmd", "semantic_history_command_quotes_for_cmd", "send_text_refuses_control_characters_in_values_only", "shell_open_encodes_every_web_target", "url_action_percent_encodes"]),
    ("session_end.rs", &["restart_reuses_the_start_folder"]),
    ("session_env.rs", &["appdata_refuses_network_paths"]),
    ("session_log.rs", &["an_automatic_log_name_always_ends_in_dot_log", "auto_log_path_follows_iterm2", "auto_log_path_never_follows_a_network_folder_a_program_could_name", "file_names_cannot_escape_or_hit_devices", "file_names_follow_iterm2", "program_set_values_are_one_path_segment", "the_joined_path_goes_through_the_network_filter"]),
    ("settings_export.rs", &["archive_follows_the_rule", "import_erase_texts_follow_iterm2"]),
    ("settings_keys.rs", &["prefs_row_enabling_follows_iterm2"]),
    ("settings_ui.rs", &["profile_custom_indicators_follow_iterm2", "url_schemes_control_stores_nothing_in_the_profile"]),
    ("shell_inject.rs", &["inject_refuses_odd_quotes", "injection_command_line_is_quoted", "injection_follows_iterm2"]),
    ("ssh_args.rs", &["ssh_config_follows_ssh"]),
    ("ssh_config.rs", &["add_file_follows_iterm2"]),
    ("ssh_inject.rs", &["destinations_follow_iterm2"]),
    ("ssh_local.rs", &["free_space_is_read"]),
    ("ssh_session.rs", &["profile_it2ssh_follows_ensure"]),
    ("start_dir.rs", &["window_recycle_uses_the_previous_window"]),
    ("statusbar_text.rs", &["directory_variants_follow_iterm2"]),
    ("tab_icons.rs", &["user_maps_follow_iterm2"]),
    ("tmux_launch.rs", &["path_search_tries_the_endings"]),
    ("trigger_file.rs", &["malformed_trigger_files_follow_iterm2"]),
    ("url_launch.rs", &["the_server_must_be_termurion"]),
    ("url_open.rs", &["external_schemes_are_one_list"]),
    ("url_schemes.rs", &["a_system_scheme_is_never_registered"]),
    ("util_tip.rs", &["it2tip_follows_the_script"]),
    ("webhost.rs", &["fixed_runtime_hint_is_judged", "runtime_outcome_follows_iterm2"]),
    ("workgroup_run.rs", &["commands_are_argv_never_quoted_text"]),
];

/// The `#[test]` functions of `text`'s test module with a line that breaks the rule above, as "file:name".
fn ungated_windows_tests(rel: &str, text: &str) -> Vec<String> {
    scan_windows_tests(rel, text, true)
}

/// `ungated_windows_tests`, with or without the lists above taken into account.
fn scan_windows_tests(rel: &str, text: &str, use_lists: bool) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    let is_mod = |l: &str| {
        let l = l.trim_start();
        let l = l.strip_prefix("pub").map_or(l, |r| r.trim_start_matches(|c: char| c != ' ').trim_start());
        l.starts_with("mod ")
    };
    let Some(start) = (0..lines.len().saturating_sub(1)).find(|&i| lines[i].trim() == "#[cfg(test)]" && is_mod(lines[i + 1])) else {
        return Vec::new();
    };
    // "C:\\x" in a plain string, or C:\x right after r" or r#" in a raw one; comments do not count.
    let drive = |l: &str| {
        if l.trim_start().starts_with("//") {
            return false;
        }
        let b = l.as_bytes();
        (0..b.len().saturating_sub(3)).any(|i| {
            let letter = b[i].is_ascii_alphabetic() && b[i + 1] == b':' && b[i + 2] == b'\\';
            let plain = b[i + 3] == b'\\' && (i == 0 || !b[i - 1].is_ascii_alphanumeric());
            let raw = i >= 2 && b[i - 1] == b'"' && (b[i - 2] == b'r' || b[i - 2] == b'#');
            letter && (plain || raw)
        })
    };
    let sinks = ["Path::new(", "PathBuf::from(", ".join(", "std::fs::", "localfs::", "Command::new", "create_dir", ".exists()", ".is_dir()", ".is_file()"];
    let binds = |l: &str| {
        let t = l.trim_start();
        t.starts_with("let ") && (t.contains("= \"") || t.contains("= r\"") || t.contains("= r#\""))
    };
    let mut out = Vec::new();
    let mut i = start;
    while i < lines.len() {
        if lines[i].trim() != "#[test]" {
            i += 1;
            continue;
        }
        let Some(f) = (i + 1..lines.len().min(i + 8)).find(|&j| lines[j].trim_start().starts_with("fn ")) else {
            i += 1;
            continue;
        };
        let indent = &lines[f][..lines[f].len() - lines[f].trim_start().len()];
        let end = (f..lines.len()).find(|&j| lines[j] == format!("{indent}}}")).unwrap_or(lines.len() - 1);
        let name = lines[f].trim_start().trim_start_matches("fn ").split('(').next().unwrap_or("").to_string();
        let body = &lines[f..=end];
        let whole = body.iter().any(|l| l.contains("windows_only(") || l.contains("program_available("));
        let listed = use_lists && (NEUTRAL.iter().any(|n| n.starts_with(&format!("{rel}:{name}:"))) || TEXT_ONLY.iter().any(|(file, names)| *file == rel && names.contains(&name.as_str())));
        let mut gated_depth: Option<i32> = None;
        let mut bad = false;
        for l in body {
            if let Some(d) = gated_depth.as_mut() {
                *d += l.matches('{').count() as i32 - l.matches('}').count() as i32;
                if *d <= 0 {
                    gated_depth = None;
                }
                continue;
            }
            let t = l.trim();
            if (t.starts_with("if crate::platform::IS_WINDOWS {") || t.starts_with("if IS_WINDOWS {")) && !t.contains("else") {
                gated_depth = Some(l.matches('{').count() as i32 - l.matches('}').count() as i32);
                if gated_depth == Some(0) {
                    gated_depth = None;
                }
                continue;
            }
            // `w(..)`, `by(..)` or `by_os(..)`, as imported, aliased or path-qualified: the text names both OSes.
            let spelled = |name: &str| l.match_indices(name).any(|(at, _)| at == 0 || !l[..at].ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_'));
            if spelled("by_os(") || spelled("w(") || spelled("by(") {
                continue;
            }
            if (drive(l) || l.contains("pwsh.exe") || l.contains("powershell.exe")) && (binds(l) || sinks.iter().any(|s| l.contains(s))) {
                bad = true;
            }
        }
        if bad && !whole && !listed {
            out.push(format!("{rel}:{name}"));
        }
        i = end + 1;
    }
    out
}

#[test]
fn no_windows_path_reaches_a_path_sink_ungated_in_tests() {
    for n in NEUTRAL {
        assert!(n.splitn(3, ':').nth(2).is_some_and(|why| !why.trim().is_empty()), "{n} needs its reason");
    }
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    walk(&src, &mut files);
    let mut bad = Vec::new();
    let mut raw = Vec::new();
    for f in files {
        let rel = f.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
        if rel == "test_tmp.rs" || rel.ends_with("_win.rs") || rel.starts_with("platform/windows/") || rel.starts_with("bin/") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&f) else { continue };
        bad.extend(ungated_windows_tests(&rel, &text));
        raw.extend(scan_windows_tests(&rel, &text, false));
    }
    // A listed test the scan no longer flags is a stale entry: the list only holds what it must.
    let listed = NEUTRAL.iter().filter_map(|n| n.split_once(':').and_then(|(f, r)| r.split_once(':').map(|(t, _)| format!("{f}:{t}")))).chain(TEXT_ONLY.iter().flat_map(|(f, ts)| ts.iter().map(move |t| format!("{f}:{t}"))));
    let stale: Vec<String> = listed.filter(|l| !raw.contains(l)).collect();
    assert!(stale.is_empty(), "these tests are listed as text-only but the scan no longer flags them (or they are gone); remove them from the list:\n{}", stale.join("\n"));
    assert!(bad.is_empty(), "these tests hand a drive-letter path or PowerShell to a path sink with no OS gate on that line; wrap the text in crate::platform::w(..) or by_os(..), put the line in an `if crate::platform::IS_WINDOWS {{ .. }}` block, start the test with crate::platform::windows_only(..), or list it in NEUTRAL with the reason:\n{}", bad.join("\n"));
}

/// The scan itself is proven: planted tests it must report and ones it must leave alone.
#[test]
fn the_windows_gate_scan_catches_planted_tests() {
    let wrap = |vis: &str, body: &str| format!("#[cfg(test)]\n{vis}mod tests {{\n    #[test]\n    fn t() {{\n{body}\n    }}\n}}\n");
    let bad = [
        "        std::fs::create_dir_all(r\"C:\\x\").unwrap();",
        "        let p = std::fs::read(\"D:\\\\a\\\\b\");",
        "        let _ = std::fs::metadata(\"pwsh.exe\");",
        "        assert_eq!(prefs_file(Path::new(r\"D:\\s\"), &none), 1);",
        "        let home = PathBuf::from(r\"C:\\Users\\u\");",
        "        let cwd = r\"C:\\w\";",
        "        if crate::platform::IS_WINDOWS {\n            let ok = 1;\n        }\n        let p = Path::new(r\"C:\\w\");",
        "        let p = base.join(\"C:\\\\w\\\\x\");",
    ];
    for vis in ["", "pub(crate) ", "pub(super) ", "pub "] {
        for b in bad {
            assert_eq!(ungated_windows_tests("x.rs", &wrap(vis, b)), ["x.rs:t"], "{vis}{b}");
        }
    }
    let fine = [
        "        assert!(is_unc(r\"C:\\x\"));",
        "        if !crate::platform::windows_only(\"x\") { return; }\n        std::fs::create_dir_all(r\"C:\\x\").unwrap();",
        "        let p = Path::new(crate::platform::w(r\"C:\\x\"));",
        "        let p = by_os(r\"C:\\x\", \"/x\"); std::fs::read(p).ok();",
        "        if crate::platform::IS_WINDOWS {\n            let p = Path::new(r\"C:\\x\");\n        }",
        "        std::fs::read(\"/tmp/a:b\").ok();",
    ];
    for g in fine {
        assert!(ungated_windows_tests("x.rs", &wrap("", g)).is_empty(), "{g}");
    }
}

#[cfg(unix)]
#[test]
fn the_reaper_refuses_the_runner_and_its_ancestors() {
    // runner 30 <- 20 <- 10 <- 1, and an unrelated 40.
    let table = [(30, 20), (20, 10), (10, 1), (40, 1)];
    assert!(holds_runner(&table, 30, 30));
    assert!(holds_runner(&table, 30, 20));
    assert!(holds_runner(&table, 30, 10));
    assert!(!holds_runner(&table, 30, 40));
    assert!(!holds_runner(&table, 30, 31));
    // The real parent of this test process is refused too.
    let me = std::process::id();
    let parent = unsafe { libc::getppid() } as u32;
    let live: Vec<(u32, u32)> = ps(&["-A", "-o", "pid=,ppid="])
        .lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            Some((w.next()?.parse().ok()?, w.next()?.parse().ok()?))
        })
        .collect();
    assert!(holds_runner(&live, me, parent), "the parent {parent} was not refused");
}
