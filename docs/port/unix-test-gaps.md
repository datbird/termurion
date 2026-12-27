# Unix parity status and test gaps

## Status after 1.1.19 (Waves A to H)

Termurion 1.1.16 through 1.1.19 closed the Tier 2A and Tier 2B Unix backends and cross-OS Browser panes across macOS and Linux in `src/platform/unix/`, `src/platform/macos/`, `src/platform/linux/`, `src/bin/`, and `crates/web-*`:

- **Python API IPC, `cc-status`, and `it2` (`platform::unix::ipc`, `src/bin/cc-status.rs`, `src/bin/it2.rs`):** Unix domain socket listener (`0700` dir, `0600` socket) plus loopback TCP peer UID/PID lookup via `SO_PEERCRED` on Linux and `LOCAL_PEERPID` + `getpeereid` on macOS. `cc-status` and standalone `it2` ship on Windows, macOS, and Linux.
- **Local `git` runner (`platform::unix::gitrun::SystemGitRun`):** `localfs`-judged repository directory, safe binary resolution, detached process group, timeout kill, and output cap.
- **CLI utilities and SSH origin secret (`src/bin/termurion-utils.rs`, `platform::unix::utilities`, `platform::unix::ssh_secret`):** `/dev/tty` raw-mode guard, symlink creation for `imgcat`, `it2ssh`, `it2dl`, `it2ul`, `it2check`, `it2copy`, `it2getvar`, `it2git`, `it2attention`, `it2profile`, `it2setcolor`, `it2tip`, and related tools, `ssh-secret.sock` (`0600`) peer-checked IPC, and bundle packaging in `scripts/mac-bundle` and `scripts/linux-appimage`.
- **Password manager CLI runner, bundled adapters, and live folder watchers (`platform::unix::proc::ProcessRunner`, `platform::unix::watch`, `src/dynamic_profiles_trust.rs`):** `DynamicScanner` and `ScriptsScanner` enable live Dynamic Profiles and Scripts scanning on macOS and Linux, and KeePassXC, Bitwarden, and Keeper adapters are bundled on all three OSes.
- **Coprocesses (`platform::unix::coproc`):** Pipe-backed child processes in their own process group with bounded buffers.
- **Trash and Open for Edit (`platform::unix::shellfs`, `platform::unix::files`):** macOS `NSFileManager` / `NSWorkspace` and Linux XDG Trash / `xdg-open`.
- **macOS `DisableAppNap` and HotKey Dock Click Action (`platform::unix::shell_extras`):** macOS uses `NSProcessInfo::beginActivityWithOptions` (`UserInitiatedAllowingIdleSystemSleep`) and enables `HotKey Window Dock Click Action` in Settings.
- **Python `uv` script runtime provisioning and `.its` OS trust verification (1.1.18 Wave D):** Full `uv` + standalone Python provisioning on macOS and Linux, Unix `KillJob` / `ScriptProcess`, macOS `Security.framework` + DER EKU validator, and Linux `rustls-webpki` + `rustls-native-certs`.
- **Printing (1.1.18 Wave D):** macOS `NSPrintOperation` / `NSPageLayout` and Linux pure-Rust PDF 1.4 + XDG Print Portal with `/usr/bin/lp` fallback (zero GTK).
- **Spaces / Virtual Desktops (1.1.18 Wave D):** macOS public AppKit `isOnActiveSpace` / `CanJoinAllSpaces` (All Spaces pinning, zero private CGS/SLS symbols), Linux X11 EWMH virtual desktops, and explicit Wayland refusal (`"Virtual desktop placement is not available on Wayland"`).
- **Bonjour discovery (1.1.18 Wave D):** macOS `dns_sd.h` and Linux Avahi D-Bus discovery.
- **Lock Location display observer (`platform::unix::display`, `platform::macos::display_watch`, `platform::linux::display_watch`):** Listens for screen parameter changes on macOS and RandR events on X11; Wayland reports `"Lock Location is not available on Linux under Wayland yet: Wayland does not let a program place its windows."`.
- **Bell sound player fallback (`platform::unix::clock`):** Linux resolves `pw-play`, `paplay`, or `aplay` on `PATH` and reports `"Bell sound is not available on Linux yet: no pw-play, paplay or aplay was found."` when none exists.
- **Run Command, login-shell wrap, color dialog, beep, RTF copy, port owner (1.1.21):** Run Command lines run as `/bin/sh -c` with the login shell's PATH (read at startup; a command started before it arrives has the app's own PATH), and substituted values are quoted for `/bin/sh` (refused: control characters, and anything but a plain word wherever the template holds syntax the quoting does not follow: comments, `${x:-...}`, heredocs, backtick or arithmetic spans, `[[`, subscripts, `>&word`, assignments, a shell builtin as a command other than `echo`, `cd`, `pwd`, `true`, `false`, `:`, `exit`, `shift`, `printf` and `test`/`[`, anywhere a builtin that macOS and Fedora also ship as a `/usr/bin` script (`read`, `command`, `wait` and the rest, in any letter case or path, or an argument that may expand to one before a value, as in `env $x`), `printf` or `test`/`[` with `-v`, `-R` or any expansion or glob in the line, a command name made by an expansion, and variables the shell evaluates such as `RANDOM` or `PS4`; a `~` command word without `/`; a builtin's name as an argument (`find . -name`) no longer limits, and an expanded argument limits only its own command; a template that builds a program name from data at run time (`echo daer | rev | xargs -I@ env @`) is outside these checks, as in iTerm2; `printf`, `test` and a template that already evaluates also refuse a value starting with `-`; `scripts/sh-line-fuzz` runs the builder against dash, bash, `bash --posix` and bash as `sh`; a template that hands a value to a second parser such as `ssh host cmd` or `sh -c` has it read again there, as in iTerm2); the color dialog is `NSColorPanel` or `zenity --color-selection` (without zenity: "The color dialog is not available on Linux yet"); the beep is `NSBeep` or the desktop's bell sound through the bell player; styled copies add `public.rtf` or `text/rtf` (not on Wayland without data-control); the SSH profile's `it2ssh` runs in the login shell as iTerm2's does (`AB:933-961`), and plain `ssh` is not wrapped; the process on a port is looked up for this user's processes only. Hand checks owed: the zenity picker, the macOS color panel, the audible beep and a paste into a word processor.
- **Shell `PATH` fetch (`platform::shell_path`):** Spawns login-shell `PATH` probes in a new session (`setsid()`) so process-group cleanup works reliably under PTYs.
- **Cross-OS Browser engine (1.1.19 Wave G):** macOS (`WKWebView` in `platform::macos::browser`) and Linux (`WebKitGTK` 2.40+ in the isolated `termurion-web-gtk` helper via `platform::linux::browser` and `crates/web-gtk`) implement browser panes, tool views, popovers, Quick Look, and the SVG rasterizer (`platform::browser::available()`). Linux reports `"Browser is not available on Linux yet"` when `termurion-web-gtk` is not beside the binary. Engine deltas: Linux extensions report `"Browser extensions are not available on Linux yet"`, Linux IME preedit is not shown in the page, macOS extensions require macOS 15.4+, macOS proxy requires macOS 14+, and named `-suite` browser sessions before macOS 14 use a non-persistent store.
- **Remaining OS-specific limits on macOS and Linux:** the AI's `Get-Help` (PowerShell), changing a pane's text or scrolling it to a point from a screen reader (VoiceOver and Orca read, select and scroll panes since 1.1.21; on macOS any assistive app that asks a window for its elements, and on Linux a desktop that keeps the AT-SPI bus enabled without a reader, turns on-change building on, at most every 100 ms, as any UI Automation client does on Windows; only the current window is published, so a background window shows an empty placeholder until it is focused), Wayland double-tap modifier hotkeys, Wayland global hotkeys / virtual desktops / Lock Location, Linux browser extensions and in-page IME preedit, and macOS per-Space window placement (All Spaces pinning works).

## Current 3-OS test baseline (1.1.19)

All three operating systems run at **0 failures** (since Wave F Hotfix H3 cleaned up the historical Windows-only test assumptions):

- **Windows (`scripts/xt test --lib -- --test-threads=1`):** 8,665 passed, 0 failed; `scripts/win-check` 0 errors.
- **macOS (`scripts/check-unix --mac-only --test`):** 8,625 passed, 0 failed; `--probe webkit` 40/40 PASS; `scripts/check-unix --mac-only` 0 errors (`macos_build_has_no_wgpu` clean).
- **Linux (`cargo test --lib -- --test-threads=1`):** 8,767 passed, 0 failed; `termurion-web-ipc` 18/18, `termurion-web-gtk` 17/17, `termurion-web-gtk-ext` 3/3; `--probe webkitgtk` 31/31 PASS; `scripts/check-unix --linux-only` 0 errors.

---

# Historical Unix test gaps record (P3)

P0 made the crate and all programs compile on Linux and macOS. P1 (the Unix core) added the pseudo terminal, the session host, job tracking, paths, the clipboard, opening URLs and files, tmux `-CC` and window restore, and moved the remaining Win32 code under `src/platform/`. P2 (macOS) added the Cmd shortcut key, the native menu bar, Quit and Dock handling, the ad hoc signed `Termurion.app`, system-wide hotkeys, notifications, the Keychain and Touch ID gate, quarantine and Finder aliases, and the iTerm2 settings import. P3 (Linux) added the in-window menu bar and pop-up menus, desktop notifications, the Secret Service and the account password gate, system-wide hotkeys on X11, downloads that keep their origin, and the AppImage. This file records what still fails and why.

Run of 2026-11-05 on the P3 final fix wave tree (debug build, `scripts/check-unix --test`):

- Linux: **6628 passed, 155 failed**, every one named by cause below (Task 8 gave 6602 and 158; the four fixed timing tests below pass now).
- macOS (arm64 in the macOS VM, same tree): **6578 passed, 156 failed**. 153 are the same failures as Linux; 3 fail only on macOS (see "macOS-only differences"). 2 Linux failures pass on the Mac: `extract::tests::one_walk_checks_and_writes` and `synthetic::tests::filtering_a_large_buffer_is_quick`.
- Load flakes, fixed in the P3 final fix wave, each by its cause: `find::tests::find_over_a_large_buffer_is_quick` failed even alone on a Linux debug build (about 1.1 s of CPU against a 500 ms bound) and `ssh_procs::tests::a_huge_remote_list_closes_quickly_and_briefly` under load (a wall clock bound); both now measure this thread's CPU time and compare the full input with a quarter of it, so a debug build or a busy machine passes and a walk that grows faster than its input fails. `trigger_eval::tests::each_line_is_checked_once` and `lines_gone_before_the_check` count lines, but the read's 20 ms time budget ran out under load and skipped lines; they now set a long budget (the budget itself has its own tests). `host::tests::host_launches_and_echoes` waited for the text and then for `Exited`, so an `Exited` that came before the last output was swallowed; it now waits for both together.

The older run, kept for the history. Run of 2026-11-03 on the P2 Task 10 tree (debug build, `scripts/check-unix --test`):

- Linux: **6447 passed, 167 failed**. 165 are named by cause below. The other 2, `trigger_eval::tests::inject_does_not_restart_the_budget` and `trigger_eval::tests::lines_gone_before_the_check`, are load flakes of the full run (they pass alone).
- macOS (arm64 VM, same tree): **6481 passed, 160 failed** at 7e81d1d6; the licenses fix after it moves one to passed (6482 and 159). 155 are the same causes as Linux (the counts differ because some path tests happen to pass on a Mac: Windows path and platform rules 107 of 115, Timing 3 of 5), and 4 fail only on macOS (see "macOS-only differences").
- Nothing fails that is not named here. At the start of P1 Linux gave 6270 passed, 220 failed; at the end of P1 Linux 6403 passed, 173 failed and macOS 6405 passed, 171 failed.

Windows at the P3 Task 8 head: `scripts/win-check` 0 errors, 2 warnings (the same two `fetch_update` deprecations); **`scripts/xt test --lib` PASSES: 6935 passed, 0 failed, 149 ignored**.

Windows at the P2 head: the Windows lib, lib tests and binaries type-check from Linux (`scripts/win-check`: 0 errors, 2 warnings, both the `fetch_update` deprecations in `session_log.rs`). **The Windows test run (`scripts/xt test --lib`) PASSES: 6855 passed, 0 failed, 147 ignored** (2026-11-03, after the P2 head). The first run at 7e81d1d6 gave 3 failures, all tests P2 left behind, none a Windows behavior change: `licenses::tests::every_dependency_is_listed` (it asked for `global-hotkey`, a macOS-only crate), `platform::windows::chrome::menu_bar_replace_tests::install_menus_replaces_through_the_helper` (a source scan still naming `hwnd` after P2 named it `view`) and `remote_prefs::tests::the_live_folder_is_refused` (slash paths, which the judge refuses on Windows). The tests were fixed; the code was not changed.

A failure that passes alone is a flake (see Timing).

## Failures by cause on Linux (every failure is in exactly one cause; the counts sum to 152)

| Cause | Count |
|---|---|
| Coprocesses are Unsupported | 2 |
| Dynamic Profiles are Windows only | 8 |
| Windows-only tools missing | 19 |
| Fonts and text metrics | 0 |
| Windows path and platform rules in assertions | 108 |
| Timing | 4 |
| Text encoding and normalization | 11 |
| Total | 152 |

Gone since P0, because P1 fixed them: "Local shells are Unsupported" (29, the pty backend), "Session host is Unsupported" (19, the Unix socket host), the Licenses test on Linux, and two path-rule tests (`profile::tests::a_missing_start_dir_falls_back_to_home_with_a_warning` and `start_dir_is_home_by_default_and_expands_tilde`). Two of the old "Local shells" tests moved into the new Coprocesses cause.

There is no "other" bucket: every failure is named below.

### Coprocesses are Unsupported (2)

The coprocess backend returns Unsupported on Linux and macOS (P2 or later), and these two pane tests start `cmd.exe` as the coprocess.

- `pane::tests::coprocess_types_into_the_shell`
- `pane::tests::mute_hides_output_from_the_screen`

### Dynamic Profiles are Windows only (8)

"Dynamic Profiles are read on Windows only" (the app no longer raises that alert at a Linux start: it logs once and skips the folder).

- `app::dynamic_profiles_app::tests::a_missing_stamp_is_reported_not_dropped`
- `app::dynamic_profiles_app::tests::rename_names_the_judged_folder`
- `app::dynamic_profiles_app::tests::two_pending_edits_in_one_file_both_land`
- `app::dynamic_profiles_app::tests::write_back_is_atomic`
- `app::dynamic_profiles_app::tests::write_back_refuses_a_changed_file`
- `app::dynamic_profiles_app::tests::write_back_refuses_a_link`
- `app::dynamic_profiles_app::tests::write_back_refuses_a_swapped_identity`
- `app::dynamic_profiles_app::tests::write_back_writes_one_entry_and_keeps_the_rest`

### Windows-only tools missing (19)

tar.exe, powershell.exe, cmd.exe (mklink), zip creation, and the Windows log-folder rule.

- `app::scripts_app::tests::export_round_trips_through_tar`
- `app::scripts_app::tests::recovery_follows_iterm2`
- `app::scripts_app::tests::staging_walk_refuses_links`
- `app::settings_export_ui::tests::export_carries_scripts_and_folders`
- `app::settings_export_ui::tests::export_skips_scripts_that_are_not_local`
- `app::settings_export_ui::tests::export_writes_the_archive`
- `app::settings_export_ui::tests::import_never_writes_through_a_link_at_the_destination`
- `app::settings_export_ui::tests::import_refuses_links`
- `app::settings_export_ui::tests::import_round_trips_an_export`
- `extract::tests::a_deflated_zip_extracts`
- `inline_file::tests::saved_downloads_are_marked_as_from_the_internet`
- `script_provision::tests::system_tools_never_come_from_path`
- `semantic::tests::batch_programs_are_known`
- `semantic::tests::url_handler_follows_iterm2`
- `session_log::tests::an_automatic_log_name_always_ends_in_dot_log`
- `session_log::tests::auto_log_path_follows_iterm2`
- `session_log::tests::program_set_values_are_one_path_segment`
- `util_tip::tests::it2tip_follows_the_script`
- `workgroup_run::tests::cmd_parsed_lines_refuse_cmd_syntax`

### Fonts and text metrics (0)

All three passed after the render plugin fixes of 2026-11-08 (cf3bfaad and the commit after it):

- `every_effect_lights_both_box_lines_on_enter`: Embers' Enter effect stopped 5.5 rows above the cursor (`p.y > center.y + 5.5 * cellH`). Termurion's input box patch did not match that form, so a 6-row prompt at a large cell size left the top line dark. The patch now also stretches a summed bound to the box top (`above_re`), and `the_input_box_patch_reaches_every_builtin` checks it.
- `face_lookup_does_not_scan_fonts_per_call` and `postscript_names_resolve_to_installed_families` assumed Cascadia Mono was installed. They now pick an installed face whose PostScript name differs from its family name (`postscript_pair`), so they test the lookup on any machine.

### Windows path and platform rules in assertions (108)

Expected values are `C:\` paths, `\` separators, drive letters, UNC and subst rules, 8.3 names, PATHEXT, explorer.exe, USERPROFILE, the registry, or a path judge that refuses `/tmp` paths. Named by module below.

- `ai_actions::tests::file_target_follows_windows`
- `ai_actions::tests::get_help_runs_system_powershell`
- `app::dynamic_profiles_app::tests::write_back_stays_in_the_folder`
- `app::git_ui::tests::single_use_windows_follow_iterm2`
- `app::scripts_app::tests::autolaunch_follows_iterm2`
- `app::scripts_app::tests::autolaunch_skips_network_links`
- `app::scripts_app::tests::menu_entries_follow_iterm2`
- `app::scripts_app::tests::script_items_follow_iterm2`
- `app::settings_export_ui::tests::finish_import_applies_once`
- `app::settings_export_ui::tests::finish_import_keeps_the_ai_consent_switches`
- `app::settings_export_ui::tests::finish_import_marks_an_imported_state`
- `app::settings_export_ui::tests::import_never_reaches_a_protected_entry_through_an_alias`
- `app::url_handler_ui::tests::handler_spawns_without_a_shell`
- `app::url_handler_ui::tests::the_working_folder_is_a_local_drive_folder`
- `bell_badge::tests::sound_names_are_judged`
- `browser_extensions::tests::extension_folders_follow_iterm2`
- `browser_pages::file_page_tests::directory_listing_follows_iterm2`
- `chat_input::tests::a_dropped_item_that_links_to_a_network_path_is_never_touched`
- `chat_input::tests::a_folder_names_everything_it_leaves_out`
- `chat_input::tests::inserted_text_and_pending_lists_stay_tidy`
- `chat_input::tests::links_are_followed_only_inside_the_folder`
- `chat_input::tests::message_building_follows_iterm2`
- `chat_view::tests::attachment_paths_stay_under_the_chat`
- `claude_code::tests::config_dir_follows_windows`
- `code_review::tests::a_review_never_runs_git`
- `composer_worker::tests::checks_follow_the_rules`
- `conductor::tests::level_one_follows_iterm2`
- `conductor::tests::payload_order_follows_iterm2`
- `default_term::tests::a_moved_exe_gets_its_handoff_server_repaired`
- `dynamic_profiles::tests::dynamic_profiles_go_through_the_one_path_judge`
- `extract::tests::one_walk_checks_and_writes`
- `git_state::tests::a_git_program_runs_only_through_the_launch`
- `git_state::tests::fetch_state_with_asks_only_for_what_is_wanted`
- `git_state::tests::log_is_hardened_and_truncated_like_iterm2`
- `kitty_dnd::tests::kitty_dnd_is_bounded`
- `launch::tests::hostile_command_lines_are_refused`
- `launch::tests::requests_follow_the_command_line`
- `localfs::tests::a_person_picked_path_may_be_on_a_share`
- `localfs::tests::a_refused_path_is_never_judged`
- `netpath::tests::a_chain_of_relative_links_is_walked_where_windows_resolves_it`
- `netpath::tests::a_link_targets_own_folders_are_walked_root_first`
- `netpath::tests::a_parent_step_is_collapsed_before_any_link_is_read`
- `netpath::tests::ancestor_links_are_followed_root_first_and_checked`
- `netpath::tests::link_reads_count_toward_the_budget`
- `netpath::tests::reparse_data_is_read_and_unknown_tags_are_refused`
- `netpath::tests::subst_letters_are_resolved_and_judged`
- `page_saver::tests::save_destination_follows_windows`
- `remote_prefs::tests::locations_follow_iterm2`
- `script_archive::tests::archive_entries_are_checked`
- `script_archive::tests::archive_layout_follows_iterm2`
- `script_archive::tests::export_follows_iterm2`
- `script_deps::tests::confirmation_names_the_configured_index`
- `script_deps::tests::dependency_editor_follows_iterm2`
- `script_deps::tests::editor_state_follows_iterm2`
- `script_export_ui::tests::export_rows_follow_the_chooser`
- `script_launch::tests::classify_follows_iterm2`
- `script_launch::tests::launch_env_follows_iterm2`
- `script_new::tests::new_script_paths_follow_iterm2`
- `script_provision::tests::failed_rebuild_keeps_the_old_venv`
- `script_provision::tests::install_uv_follows_iterm2`
- `script_provision::tests::interrupted_swap_is_recovered`
- `script_provision::tests::provision_follows_iterm2`
- `script_provision::tests::update_check_follows_iterm2`
- `script_runtime::tests::layout_follows_windows`
- `scripts::tests::dos_device_names_are_never_local_files`
- `scripts::tests::links_are_followed_without_loops`
- `scripts::tests::roots_never_follow_network_links`
- `scripts::tests::script_tree_follows_iterm2`
- `scripts::tests::scripts_folder_follows_iterm2`
- `scripts::tests::the_one_rule_refuses_mapped_drives_and_ancestor_links`
- `semantic::tests::a_relative_program_with_a_folder_is_not_resolved`
- `semantic::tests::a_stream_or_alias_form_never_hides_a_program`
- `semantic::tests::explorer_runs_from_the_windows_folder`
- `semantic::tests::finds_a_path_with_line_and_column`
- `semantic::tests::handler_forwarders_are_refused`
- `semantic::tests::handler_variables_are_one_argument_each`
- `semantic::tests::local_opens_obey_the_probe_rule_and_never_probe_when_planned`
- `semantic::tests::resolve_on_path_prefers_a_runnable_extension`
- `semantic::tests::resolve_program_walks_path_and_pathext`
- `settings_export::tests::erase_plan_follows_iterm2`
- `settings_export::tests::pending_import_follows_iterm2`
- `settings_ssh::tests::browse_looks_only_at_an_absolute_local_folder`
- `settings_ssh::tests::browse_never_probes_a_network_path`
- `ssh_inject::tests::tarball_caps_hold`
- `ssh_inject::tests::tarball_follows_iterm2`
- `ssh_local::tests::final_names_follow_iterm2`
- `start_dir::tests::expanded_directory_refuses_unc`
- `start_dir::tests::resolve_follows_iterm2`
- `start_dir::tests::start_dirs_are_judged_before_is_dir`
- `start_dir::tests::windows_paths_interpolate_through_the_real_parser`
- `tab_icons::tests::icon_lookup_follows_iterm2`
- `transfers::tests::get_info_follows_iterm2`
- `url_schemes::registration_tests::a_moved_exe_is_repaired_only_for_what_the_ok_registered`
- `url_schemes::registration_tests::registration_follows_windows_entries`
- `url_schemes::registration_tests::unregistering_removes_only_what_termurion_wrote`
- `url_schemes::tests::an_exe_path_with_a_percent_is_refused`
- `util_api::tests::python_follows_windows`
- `util_api::tests::script_path_follows_the_program`
- `util_cli::tests::network_paths_are_never_opened`
- `util_cli::tests::path_folders_are_local`
- `util_files::tests::it2dl_follows_the_script`
- `util_git::tests::it2git_follows_the_script`
- `util_query::tests::it2ul_follows_the_script`
- `util_simple::tests::it2copy_follows_the_script`
- `web_replay::tests::the_capture_skips_a_page_with_a_password_field`
- `webhost::tests::dev_null_folders_are_per_run`
- `webhost::tests::folders_and_options_follow_windows`
- `workgroup_run::tests::a_member_never_runs_git_unchecked`

### Timing (4)

Time-bounded tests on a loaded debug build, and thread-count tests. The two known flakes (`find_over_a_large_buffer_is_quick`, `a_huge_remote_list_closes_quickly_and_briefly`) were fixed in the final fix wave (see the top of this file).

- `app::git_ui::tests::a_stuck_path_never_takes_a_second_thread`
- `app::git_ui::tests::worker_bounds_threads_and_abandons_stuck_ones`
- `scripts::tests::slow_scan_follows_iterm2`
- `synthetic::tests::filtering_a_large_buffer_is_quick`

### Text encoding and normalization (11)

Session code page and Unicode normalization assertions. Not diagnosed further in P0 (the expected values may rely on Windows conversion calls).

- `api_buffer::tests::line_contents_follow_the_normalization_form`
- `claude_code::tests::the_same_folder_is_found_by_normalized_path`
- `find::tests::find_follows_the_normalization_form`
- `pane::tests::initial_text_leaves_in_the_session_encoding`
- `pane::tests::input_uses_the_session_encoding_but_tmux_is_utf8`
- `pane::tests::output_is_decoded_with_the_session_encoding`
- `pane::tests::replies_leave_raw_and_text_is_encoded_once`
- `scene::tests::normalization_form_reaches_the_drawn_text`
- `scene::tests::offscreen_band_normalizes`
- `screen::tests::text_leaves_the_grid_normalized`
- `styled_copy::tests::copies_follow_the_normalization_form`

## Known security gaps in the open judge (P2 Task 8)

Recorded after the Task 8 re-review; none is fixed, each is a residual window after the judge and before `open`.

- Only the file's own folder is tested by the owner rule, so a writable ancestor (a 0777 folder without the sticky bit holding your own folder, or a folder another non-root user owns) can still swap a whole folder.
- macOS ACLs are not read: an ACL that lets another user add files or change security on a folder or file is invisible to the mode test.
- Alias targets are screened with the default probe rule, so the person's PathsToIgnore list does not apply to them (it is stricter on network paths, not on ignored slow folders).

## macOS-only differences

macOS has the same failures as Linux except these 2, which fail only on macOS. The licenses test passes there now: it checks only the crates the running target builds (2026-11-03). The pwsh install profile test passes there now (it runs `pwsh` where that is the shell and returns when the program is missing).

- `pane::tests::the_pwsh_script_emits_prompt_marks`: no `pwsh` on the macOS VM
- `pane::tests::the_pwsh_script_keeps_the_prompt_state`: no `pwsh` on the macOS VM

`render::tests::lightning_enter_surge_finds_the_claude_box_lines` passes on macOS since cf3bfaad (2026-11-08). The cause was the same as for the effects that drew nothing in the app on a Mac: naga's Metal output packs `float iChannelTime[4]` 4 bytes apart, the uniform buffer is std140 (16 apart), so every uniform after it read zero on macOS (the cursor looked hidden). The prefix declares it a `vec4` now, and `the_uniform_block_has_no_scalar_array` keeps scalar arrays out of the block.

## Live tmux lines

The tmux `-CC` code is covered by four `unix-gui-check` scenarios on Linux with a live tmux: `tmux` (tabs in the attaching window), `tmux-nolang` (the app starts with no locale variable), `tmux-lcall` (the app starts with `LC_ALL=C`) and `tmux-windows` (the default, a new Termurion window). All four PASS (below). A fifth, `tmux-restore`, relaunches the app on the same config after a gateway was open, in three variants (see "P2 exit checks"). The macOS VM has tmux 3.8 (Homebrew, `/opt/homebrew/bin`, not on the PATH of a plain ssh command): the four live local tmux tests passed there in Task 7 with that tmux on the PATH. The GUI scenarios need Xvfb, so they run on Linux only.

## Tests hidden from Unix on purpose

A `#[cfg(windows)]` on a test or part of one is listed here and in `scripts/cfg-audit.allow` with its reason. In `src/app/`: the DACL check in `adblock_app` (SDDL), the exclusive share mode in `archive_ui`, the links-and-devices test in `emu_ui` (junctions, device names, file symlinks; the symlink test is gated off Unix), the real-HWND tests in `menu_hold_tests`, the Mark of the Web test in `page_saver_app` (NTFS stream), the ICU pattern test in `statusbar_content`. Outside `src/app/`: in `url_launch.rs` the lone-surrogate test and the Windows pipe tests, in `host.rs` the two live ConPTY tests, and the Windows-only tests that sit beside the Windows code they test in `dlog`, `localfs`, `script_provision`, `url_schemes`, `api_auth`, `api_peer`, `desktops`, `workgroup_restore` and others (counted by the whole-file entries; for the modules P1 moved, those entries now count test cfgs only).

## The cfg(unix) unit tests from Tasks 1 to 10

The tests under `platform::unix::*` and the stand-ins ran on both hosts. On Linux none of them is in the failing list. Under load `platform::unix::proc::tests::ctrl_c_and_break_are_int_and_quit` and `the_foreground_job_follows_the_pty` can fail in a full run; they pass alone. On macOS none of them fails either: `a_shell_inherits_no_other_pty` failed there until the final review fixes, because another thread's pipe could reach a new shell in the moment before std set its close-on-exec flag (macOS has no `pipe2`); a new shell now gets every descriptor from 3 up flagged close-on-exec.

## What is left in the cfg-audit allowlist

The whole-file entries whose reason reads "production cfg owed to the port" are Windows code that still sits behind a `#[cfg(windows)]` outside `src/platform/` (for example `url_schemes`, `encoding`, `netpath`, `input_locale`, `git_state`, `dll`, `browser_autofill`). P1 covered the modules moved in Tasks 9 and 10; the rest is owed to the port. `scripts/cfg-audit` exits 0 and stays the gate.

## P1 exit checks

`scripts/unix-gui-check` on Linux (Xvfb), run on the Task 10 tree, 2026-11-02. After the final review fixes (2026-11-03) `host`, `clipboard`, `restore-host` and `tmux-nolang` ran again and PASS; `clipboard` now keeps the pane's highlight when another program takes the primary selection (it fails with the old middle-click order and passes now):

| Scenario | Result |
|---|---|
| shell | PASS |
| layout | PASS |
| host | PASS |
| job | PASS |
| clipboard | PASS |
| tmux | PASS |
| tmux-nolang | PASS |
| tmux-lcall | PASS |
| tmux-windows | PASS |
| restore-windows | PASS |
| restore-host | PASS |

macOS hand checks on the macOS VM (Task 8 and its fix rounds), 2026-11-02:

- Host case (RunJobsInServers true): PASS. After `kill -9` of the app the shell and host stayed alive, the host started Termurion again, and the pane showed the same shell pid and the earlier marker line.
- Stock Quit then relaunch: restores. Quit through the stock Termurion > Quit item saved the windows (`App::exiting`), and the relaunch showed the earlier marker line with the "Session Contents Restored" banner. One pane only, because macOS has no native menu bar until P2.
- Tabs and splits on macOS: covered by the Linux `layout`, `restore-windows` and `restore-host` scenarios and the unit tests (`layout`, `arrangement`, `restore_state`, `shortcut_key` and `keyproto` ran green on macOS). They could not be built by hand on the VM, which has no native menu bar.
- Windows: `scripts/xt test --lib` is PENDING (host on hold; it runs at the end of P1). `scripts/win-check` is the compile proof only.

Parked for P2 (macOS packaging, the native menu bar and first run):

- Stock macOS Quit skips frame saving, notes and log flushing. The window state is saved on that path now; the rest waits for the native Quit going through `App::quit`.
- A windowless relaunch after the macOS Downloads prompt (the unsigned dev bundle asks for Downloads access on each launch; one relaunch left the process running with no window).
- The tmux control-mode dialog on stale saved state ("%begin with empty command queue" at launch after old tmux tests; Termurion's own error dialog, not a crash; cause not proven). Looked at in P2 Task 10: not reproduced (see "P2 exit checks").

## P2 exit checks

Run on 2026-11-03 on the P2 Task 10 tree. The VM checks ran on the macOS VM with the dev bundle (`scripts/mac-dev-app`) or the ad hoc signed bundle (`scripts/mac-bundle`).

### Linux `scripts/unix-gui-check`, every scenario (Xvfb)

| Scenario | Result |
|---|---|
| shell | PASS |
| layout | PASS |
| host | PASS |
| job | PASS |
| clipboard | PASS |
| tmux | PASS |
| tmux-nolang | PASS |
| tmux-lcall | PASS |
| tmux-windows | PASS |
| restore-windows | PASS |
| restore-host | PASS |
| tmux-restore | PASS |

`tmux-restore` runs three variants, each ending with a relaunch on the same config. PASS for a variant means no "tmux Reported a Problem" box after the relaunch (the app log and the stand-in dialog log are searched) and the pane answers a typed `echo $$`:

| Variant | What it does | Result |
|---|---|---|
| a | shells in the app, a tmux `-CC` gateway, quit with the Quit chord, relaunch | PASS (the pane is a plain shell with its restored text) |
| b | shells in the session host, `kill -9` of the app, the host reopens it | PASS (the tmux client is still in control mode) |
| c | b with the tmux server killed before the relaunch | PASS (a plain shell) |
| d | b with a tmux window made 50 ms before the kill, so a reply to the app's own command may be in flight (not in the default run; run three times) | PASS, 3 of 3 |

The macOS VM ran the same three by hand with the dev bundle and the system Quit (a: the Quit question answered OK; the second launch ran a plain shell): no box, the restored window showed the tmux tab and a plain tab, and in b the tmux client was still in control mode after the host reopened the app. Result: the "%begin with empty command queue" dialog is **not reproduced** on Linux or on macOS, so no code changed for it. The check stays as a regression scenario. If the dialog comes back, the layer to look at is `tmux_gateway.rs`: a `%begin` for a command the gateway never sent aborts there as iTerm2 does, and that rule is kept.

### Per-task VM checks (macOS VM)

| Task | VM check | Date |
|---|---|---|
| 1 Cmd key | Cmd-T and Cmd-D gave a tab and a split (3 distinct shells); the window title reads the Mac glyphs | 2026-11-03 |
| 2 Menu bar | menu items, context menu Copy, Settings > Keys recording of Cmd-T and a mapped Send Text, Cmd-V and Cmd-A in Settings, Quit and relaunch restoring tabs | 2026-11-03 |
| 3 Quit and Dock | `osascript` quit: the question, Cancel answered, OK quits; Cmd-H hides | 2026-11-03 |
| 4 Bundle | ten launch rounds: open, window listed, quit through `osascript`, process gone: 10 of 10 PASS; no Downloads prompt at launch | 2026-11-03 |
| 5 Hotkeys | the registration, cloaking and recorder checked; a real press could not be delivered on the VM (it never fires a Carbon hot key); moved to the owner's check | 2026-11-03 |
| 6 Notifications | the permission prompt, the banner, a click bringing Termurion to the front | 2026-11-03 |
| 7 Keychain | the live Keychain test passed; Password Manager opens in front, add, close, reopen, delete | 2026-11-03 |
| 8 Quarantine and aliases | a download carries the quarantine attribute with the Termurion agent name | 2026-11-03 |
| 9 iTerm2 import | the picker, an imported profile in the Profiles list (after the scroll fix) | 2026-11-03 |
| 10 tmux restore | variants a, b and c by hand (above) | 2026-11-03 |
| Final fix round | Settings > Keys recorder took Cmd-T as the chord and no tab opened; the Profiles menu draws a profile's Ctrl+Cmd key as a native key equivalent; with "Require Authentication after Screen Locks" on, a posted `com.apple.screenIsLocked` closed the open password manager and the next open asked for the password again (while still authenticated, a reopen did not ask). A real screen lock was not driven on the VM: the notification was posted from another process, the same delivery path. | 2026-11-03 |

The Windows words in macOS prose (Task 10, B) were checked in the unit tests and by the schema test that fails on any Explorer, taskbar, Win key, Credential Manager, Ctrl key or Alt key word left in a visible row on macOS.

### After the final fix wave

Run on 2026-11-05 at the last commit of the P3 final fix wave.

| Check | Result |
|---|---|
| `scripts/unix-gui-check`, every scenario (shell, layout, menubar, popup, host, job, clipboard, notify, hotkey, hotkey-refused, tmux, tmux-nolang, tmux-lcall, tmux-windows, restore-windows, restore-host, tmux-restore a, b and c) | PASS |
| `scripts/linux-appimage` | built with the pinned runtime (the AppImage's runtime has the pinned release's build id; only the 15 bytes appimagetool fills differ) |
| `unix-gui-check shell` with `TERMURION_BIN` set to the AppImage under Xvfb | PASS, and the shell has none of APPDIR, APPIMAGE, ARGV0, OWD |
| First launch of the AppImage with an empty config | no banner; Settings > Profiles > Text names DejaVu Sans Mono 12 pt, the face drawn (`.superpowers/sdd/2026-11-03-p3-linux/task-8-shots/first-launch-final.png`, `first-launch-settings-text.png`) |
| Linux `scripts/check-unix --linux-only --test` | 6628 passed, 155 failed, all named above |
| macOS in the macOS VM | 6579 passed, 156 failed, the same set as before the wave |
| `scripts/win-check`, `scripts/xt test --lib` | 0 errors, 2 warnings (the known two); 6945 passed, 0 failed, 149 ignored |
| `scripts/cfg-audit`; `cargo tree -d` | exit 0; no duplicate added (wayland-backend, wayland-client and wayland-protocols were already in the tree through winit) |

### The owner's exit check

Run on 2026-11-04 on the owner's own Apple silicon Mac. The last build he ran is 283a4f69. Every step was also run on the macOS VM first (VM checklists 6 and 7), with screenshots read. The VM covers what the owner did not report on.

1. Install from the zip. Owner: PASS, installed over the first beta, with his old settings kept.
2. First open past Gatekeeper. Owner: PASS.
3. Tabs and splits from the menu and from Cmd-T and Cmd-D. VM: PASS.
4. `tmux -CC`, then Shell > tmux > Detach. VM: PASS (one prompt, the window offset from its parent, "Detached").
5. Import from iTerm2. VM: PASS (the picker opens at the iTerm2 settings file, and the profile is imported).
6. The system-wide hotkey. VM: FAIL on 10c6196a (a show after a hide needed two presses), fixed in 6c20c3e1, then PASS (four presses from Finder alternate show and hide). The owner did not report on it.
7. The notification banner. VM: PASS (Notification Center shows "hello").
8. The password manager. Owner: PASS with Touch ID. VM: PASS with the password (add, reopen, delete).
9. A restore after Cmd-Q and after Dock Quit. VM: PASS (the tabs, the splits and the text come back, with no tmux text and no lost blank row).
10. What failed, as the owner found it:
    - A red "Font not installed: Cascadia Mono" banner at launch. The first beta had saved the Windows default font in his profiles.toml. Fixed in d9e283f6 and f1789950: a saved Windows default font becomes Monaco at the same size, and the font Termurion ships as default never raises a banner. Owner: PASS.
    - No menu bar icon when all windows are closed, unlike the Windows tray icon. Added in 3ddee4ff. Owner: PASS.
    - The app stayed in the Dock with no windows open; he wanted it to work like 1Password. Fixed in 998ed6f5 and 283a4f69. Owner: PASS.

The owner's rule for open behavior questions: do what iTerm2 does by default, on every OS. Under that rule, the tmux restore and New Tab in a tmux window follow iTerm2 since 931df532 to effe4191. tmux tabs are not restored. A restored gateway is a real gateway. New Tab in a tmux window asks first. Quit detaches tmux. The VM ran a normal quit, a quit with "kill jobs on quit" off, and a `kill -9` crash.

### Windows test run

`scripts/xt test --lib` at effe4191: 6927 passed, 1 failed (`find_over_a_large_buffer_is_quick`, a timing test that passes when run alone). `scripts/win-check`: 0 errors.

### The macOS test sweep (Task 10)

Before the comparison above, 15 lib tests that failed on macOS and were not in this file were looked at one by one. Each is a real bug (fixed, test first) or a test that hard-coded Windows text or paths (it now asserts the right value per OS and keeps the Windows literal on Windows):

| Test | What it was | Broke at |
|---|---|---|
| `pointer::tests::keys_read_like_iterm2_rows` | real bug: a Cmd+Shift pointer row read "Win+Shift" on macOS; it now goes through the shortcut key's modifier spelling | `0e603aff` (the Cmd key) |
| `localfs::tests::every_path_probe_goes_through_the_judge` | real bug: the Import from iTerm2 picker tested the live settings file with a raw `exists()`; it is judged first now | `680ac1d7` (the iTerm2 import) |
| `ai_keys::tests::the_system_store_is_unsupported_off_windows` | macOS has the Keychain store now; the test skips macOS | `1d9f2ea0` (Keychain) |
| `pane_title::tests::title_text_follows_iterm2`, `scene::tests::tab_bar_draws_the_layout`, `status_tool::tests::shortcuts_follow_iterm2`, `tab_layout::tests::bar_metrics_follow_iterm2`, `tab_layout::tests::build_follows_iterm2`, `tab_layout::tests::numbers_follow_iterm2`, `wintitle::tests::compact_caption_follows_r11`, `wintitle::tests::number_label_follows_iterm2`, `wintitle::tests::window_menu_entry_follows_iterm2`, `workgroup_peers::tests::a_custom_shortcut_matches_its_key`, `workgroup_peers::tests::peer_shortcuts_follow_iterm2`, `profile_menu::tests::profile_shortcut_follows_iterm2` | tests that read Windows shortcut text (Ctrl+Shift+1); the shortcut mode starts as Cmd on macOS, so the labels are Mac glyphs. They use `platform::by_cmd` for the expected text | `0e603aff` and `56794cca` (the initial mode) |
| `script_deps::tests::pip_commands_follow_iterm2`, `script_runtime::tests::commands_follow_iterm2` | tests that built `C:\u\python` paths by hand; the expected paths are joined with the OS separator now | never passed on Unix (listed at the Task 3 review) |
| `app::menu::install_tests::the_pwsh_install_command_adds_one_line_to_the_profile` | the test ran `powershell.exe`; it runs `pwsh` off Windows and returns when pwsh is missing | never passed on macOS |
| `app::prefs_ui::tests::a_folder_linked_to_a_network_path_is_never_read_or_written`, `remote_prefs::tests::a_folder_linked_to_a_network_path_is_never_probed` | tests used a UNC link target and drive paths, which a Unix link reads as a plain name; they use `//h/s` and slash paths off Windows | never passed on Unix |

Left in the failing lists with their causes: the rest of `script_deps` (`confirmation_names_the_configured_index`, `dependency_editor_follows_iterm2`, `editor_state_follows_iterm2`), because `venv_python` and the script layout name a Windows virtual environment (`Scripts\python.exe`) and the Python API scripts are a later phase; and every other listed test, for the causes above.

### Windows words in macOS prose (Task 10)

One table (`platform::native_words`, applied on macOS only; Windows text is unchanged byte for byte, and Linux changes only the credential store's name, see P3 Task 4) names the Mac things: Explorer is Finder, Credential Manager is the Keychain, taskbar is Dock, Alt+Tab is the Cmd-Tab switcher, Left and Right Win are the Command keys, Alt and Ctrl keys are Option and Control. It runs on every Settings schema label, help and choice (`schema::profile`, `schema::global`), on the alert windows and message boxes, and on the tip card. The Keys page draws no empty Shortcut Key group and no Windows shortcut switch on macOS. Left as they are, each a different text needed per OS and not a word swap: the Dock and menu bar icon rows ("Add notification area icon when excluded from Dock", the notification area click choices; macOS has no menu bar icon yet), the desktop messages naming Task View (Win+Tab), the Windows 10 and 11 window border and theme help, the Windows sound names in the bell sound help, the "Windows cannot see the fn key" help, and the Windows-only menu tips (shown only by the Win32 menu tooltip).

### P3 Task 4: the Secret Service on Linux

The password manager and the AI keys use the Secret Service (`platform::linux::secrets`, the `secret-service` crate on the one `zbus` 5 of the tree). Linux failures: no test failed on "Password manager is not available" at the P2 count, so the 165 do not move; the stand-in's own test (`unix_credentials_unsupported`) and the AI keys test that asserted Unsupported (`ai_keys::tests::the_system_store_is_unsupported_off_windows`, which would now reach a real keyring) are gone, replaced by `platform::linux::secrets::tests`, each keyring test in a child process under its own `dbus-run-session`, `gnome-keyring-daemon` and scratch HOME. On Linux `native_words` maps "Credential Manager" to "the Secret Service". The unlock prompt is tested with a stand-in for the desktop prompter (`org.gnome.keyring.SystemPrompter`) on the private bus: a call made while the prompt is open answers "locked" at once, a dismissal lets the next call ask again, and a hung service trips a latch so later calls fail at once until a background probe gets an answer.

The password manager gate and the screen lock on Linux (P3 Task 5): the gate is the account password, asked in Termurion's own window and checked by PAM (`platform::linux::user_auth`, service `login`, authenticate only; libpam.so.0 is opened at run time, so there is no build dependency). Three wrong passwords fail it. The check runs on a worker thread and answers through `UserEvent::PwmGate`. A browser basic-auth save that needs the gate opens the same window at save time and saves after a grant (cancel or failure reports it unsaved); a basic-auth picker keeps its challenge alive while the gate waits. The screen lock is logind's `Session.Lock` for this login session plus `ActiveChanged(true)` of `org.freedesktop.ScreenSaver` and `org.gnome.ScreenSaver` (`platform::linux::screen_lock`); tests run a fake logind on a private bus. No Linux failure count moves: the full lib run showed three extra load flakes (render, two in trigger_eval) that pass alone.

## P3 exit checks

Run on 2026-11-05 on the P3 Task 8 tree. The AppImage is `target/linux/Termurion-0.0.1-beta10-x86_64.AppImage`, built by `scripts/linux-appimage` (the release build, an AppDir with `termurion`, `termurion-host`, `termurion-git` and `termurion-utils` side by side, the `.desktop` file and the icon, packed by appimagetool 1.9.1 with its SHA-256 checked first; after the final fix wave the type2 runtime is pinned too, release 20251108 by URL and SHA-256, cached in `~/.cache/termurion/`, checked before use and passed with `--runtime-file`, so a build no longer takes the moving "continuous" runtime; `AppRun` clears `APPDIR`, `APPIMAGE`, `ARGV0` and `OWD`, so a hosted shell never has them). The session host is found by the lookup the app already does (the file beside the running binary), so `AppRun` only starts `usr/bin/termurion`.

### The AppImage

| Check | Result |
|---|---|
| `unix-gui-check shell` with `TERMURION_BIN` set to the AppImage (`--appimage-extract-and-run`) on Xvfb | PASS |
| `xprop WM_CLASS` on its window | `"termurion", "dev.termurion.Termurion"` (the class is the app id and equals the `.desktop` `StartupWMClass`) |
| First launch with an empty config under Xvfb | a window with the menu bar and the login shell; no banner (screenshot `.superpowers/sdd/2026-11-03-p3-linux/task-8-shots/first-launch.png`). Cascadia Mono is not installed, and the font Termurion ships as default never raises a banner, so the pane draws with DejaVu Sans Mono and nothing is shown. |
| Wayland smoke: headless `weston --socket=wl-test`, no `DISPLAY` | the window opened on Wayland (`xdg_toplevel.set_app_id("dev.termurion.Termurion")`, title "Termurion") and the shell started (`pty: start 80x25` in host.log). The Settings hotkey row's Wayland reason is pinned by `platform::unix::keys::tests::hotkeys_on_wayland_name_wayland` and, since the Linux laptop fixes, drawn at the top of the Hotkey section (`settings_hotkey::tests::the_hotkey_section_says_why_wayland_has_none`). A weston nested in Xvfb (x11 backend, kiosk shell) now gives the GUI check a Wayland path it can type into and photograph (`unix-gui-check paste wayland`). |

### Linux `scripts/unix-gui-check`, every scenario (Xvfb, the debug build)

| Scenario | Result |
|---|---|
| shell, layout, menubar, popup, host, job, notify, hotkey, hotkey-refused | PASS |
| tmux, tmux-nolang, tmux-lcall, tmux-windows | PASS |
| restore-windows, restore-host | PASS |
| clipboard | PASS after a fix to the script: it dragged at screen point (2, 10), which was the window's corner before the window was centered and the menu bar took the top strip. It now drags inside the window under the bar. No app change. |
| tmux-restore a, b | PASS |
| tmux-restore c | FAIL at Task 8, PASS after the final fix wave. The cause, traced: tmux 3.2 and later keep a `-CC` client whose server went in wait-exit, reading its tty until an empty line. The restored gateway gets the replayed `%exit` before it knows tmux's version (its handshake is held a second and the dead server never answers), and the gateway writes the wait-exit newline only for a server known to be 3.2 or later, so every typed line went to the waiting client. The restore's ^C also sits in the waiting client's line (its tty is not canonical), so one newline only ends that line and a second, empty one releases the client (shown on a bare pty: ^C then one newline keeps the client, the next ends it). Now a gateway with no known version sends the newline itself when the pane's job is still the tmux client (process name `tmux: client`), looks again 300 ms later and sends another only while the client still waits (at most twice more), so no newline goes into a shell, and drops the restore's held handshake so it is not typed into the shell a second later (`app::tmux_ui::tests::an_exit_before_the_version_releases_a_waiting_client_and_drops_the_held_writes`, `a_release_looks_again_a_bounded_number_of_times`). |

### Tests

- Linux `scripts/check-unix --linux-only --test`: 6602 passed, 158 failed, all named above.
- macOS in the macOS VM: 6568 passed, 156 failed (see the top of this file).
- `scripts/win-check`: 0 errors, 2 warnings. `scripts/xt test --lib`: 6935 passed, 0 failed.
- `scripts/cfg-audit`: exit 0.

### The owner's exit check

Pending. The steps are in the P3 plan, Task 8 Step 8; each answer is recorded here when he has run them.

## Linux laptop hand check 1 fixes (2026-11-06)

The first hand check on the Linux laptop (GNOME 50.1 Wayland) found eight faults. The second round fixed what the re-review found still wrong on that desktop. Each fix is pinned by a test:

- F1 Copy then Paste pasted nothing. On a Wayland session without the data-control protocol (GNOME 50.1 offers neither `zwlr_data_control_manager_v1` nor `ext_data_control_manager_v1`; weston neither) arboard fell back to X11 (Xwayland, or no X at all under weston), which a Wayland window's paste never sees. The clipboard text and the primary selection now go through the window's own Wayland connection (core `wl_data_device`, smithay-clipboard on winit's display) when the compositor has no data-control; X11 sessions and data-control compositors (KDE, sway) keep arboard as before (`platform::unix::clipboard`). Reads run on one loader thread, and a caller waits at most 2 s, so an owner that never answers (a hung or stopped program) holds up no Copy, Paste or Quit (`a_clipboard_read_that_never_ends_holds_up_no_caller`). At most four reads wait behind a stuck one; more are refused at once and never run later (`reads_behind_a_stuck_one_are_capped`). A read still stuck at Quit keeps smithay-clipboard's worker on winit's display, so the loop's `exiting` ends the process itself (after saving the windows and the teardown) before winit closes the display; in that rare case a pending relaunch after Import All Settings and Data does not happen. The GUI check `paste` copies a word in one pane and pastes it in the other, on Xvfb (`paste x11`) and on a weston nested in Xvfb with no Xwayland (`paste wayland`); the Wayland run failed before the fix and passes now. Limits on such a desktop: Copy with Styles is refused with a message, and with "Copy to pasteboard on selection includes color and font style" on, that means every copy on selection is refused (the message says to turn the setting off); Copy Image and pasting an image still go through arboard, which there is X11 through Xwayland, so an image copy may not reach a Wayland app (not checked on the Linux laptop); and a password manager copy carries no clipboard-history hint.
- F2 Settings > Keys: the Hotkey section is drawn inside the page's scroll area, and on Wayland it starts with the reason no system-wide hotkey can work (`settings_keys::tests::the_keys_page_tail_scrolls_with_the_page`, `settings_hotkey::tests::the_hotkey_section_says_why_wayland_has_none`).
- F3 In-window menus taller than the window show a scroll arrow at the bottom (and at the top once scrolled); the pointer resting on one scrolls the menu, as a Mac menu does, and a key that closes or swaps that menu ends the scroll. A submenu with no room on either side goes against the window edge on the roomier side, so each parent row keeps a reachable part (`menu_overlay::tests::a_menu_taller_than_the_window_shows_scroll_arrows`, `a_key_that_closes_the_scrolling_level_ends_the_scroll`, `a_submenu_without_room_leaves_the_parent_rows_reachable`).
- F4 Shell > tmux on Linux: Ctrl+Alt+F1 to F12 switch to a text console, so the five tmux chords are Shift+Alt+F10 (Detach), Shift+Alt+F11 (New Tmux Window), Shift+Alt+End (New Tmux Tab), Ctrl+Shift+F12 (Pause Pane) and Shift+Alt+Home (Dashboard). Shift+Alt+F12 is avoided: KWin takes it for Suspend Compositing. Windows keeps Ctrl+Alt+F1 to F5 (`shortcut_key::tests::no_default_is_a_linux_console_switch`, `no_linux_press_is_kwins_suspend_compositing`). The new chords were not pressed on a real desktop.
- F5 A notification names the desktop entry only when one is installed in the XDG data dirs (the app id's own file, or an integrator's renamed copy found by `StartupWMClass`); otherwise GNOME shows the app name Termurion. The dock icon: GNOME 50.1 offers no window icon protocol (no `xdg_toplevel_icon_manager_v1`), so the dock takes the icon only from an installed desktop entry. An AppImage run therefore installs one: AppRun hands the AppImage's path to the app in `TERMURION_APPIMAGE` (taken out of the environment at once, so no shell has it), and the app writes `~/.local/share/applications/dev.termurion.Termurion.desktop` (marked `X-Termurion-AppImage=true`, Exec on the AppImage) and the 256 px icon under `~/.local/share/icons/hicolor`, with no prompt. A later run from a moved AppImage points Exec at the new place. An entry a package installed in a system data dir, or an unmarked one in the user's, is left alone. A path with a control character (a line break would add lines to the entry) or that is not UTF-8 gets no entry, and the release log says why. The data folders follow the XDG spec: a relative XDG_DATA_HOME or XDG_DATA_DIRS entry is ignored, and the user's own folder listed in XDG_DATA_DIRS is not taken for a package's (`platform::linux::app_entry` tests in a scratch tree; the GUI check's shell scenario checks the entry and icon under its scratch HOME when it runs the AppImage).
- F6 Linux wording: the Remap Modifiers rows say Super for the Win key, and "Windows keeps the Win key" reads "The desktop keeps the Super key" (the Shortcut key help, the key recorder's note); "Respect shortcuts from ..." and "Remap modifiers globally" are hidden on Linux (no global hook there, as the first is hidden on macOS); Termurion > Make Termurion Default Term, Make Terminal Default Term (a Windows registry setting) and the empty Services submenu are left out of Linux menus.
- F7 The OS window title leaves out a character the font that draws the title bar lacks. On a Wayland desktop without server-side decorations (GNOME: no `zxdg_decoration_manager_v1`) winit draws the bar itself (sctk-adwaita) with one face and no fallback: the `fc-match` of GNOME's `titlebar-font` ('Adwaita Sans Bold 11' on the Linux laptop, which fontconfig gives as NotoSans-Bold.ttf, with no U+21A3). Termurion asks fontconfig for that face's charset once a run, on a thread started with the first window (a title set before it is ready is shown as it is), and drops what it lacks, so the tmux prefix arrow no longer draws as a box. On X11, or a compositor that draws the bar itself, the window manager falls back across fonts, so the set is every installed font's characters (one `fc-list` once a run). The tab bar, drawn with Termurion's own fonts, keeps the arrow (`platform::unix::window::title_glyphs` tests; `noto_sans_bold_has_no_tmux_arrow` asks the real fontconfig and needs NotoSans-Bold.ttf, so it is ignored by default and run with `--ignored`).
- F8 The password gate is a fixed-size dialog with no window-manager frame and its own title row, which has only a close button (Cancel); a press and drag on the row starts one window move (`a_press_on_the_title_row_starts_one_move`: egui never hears the release while the window manager moves the window, so no later frame asks again). winit 0.30.13 ignores enabled buttons on Wayland and X11, and GNOME's frame on Wayland (sctk-adwaita) always draws minimize and maximize when it cannot read the button layout, so a framed window could not lose them. Its height follows its content: the minimum and maximum size move with each fit, since winit pins a fixed-size window's to its first size on Wayland (`pwm_ui::tests::the_gate_is_a_fixed_size_dialog`). It was not looked at on the Linux laptop.

## Linux laptop hand check 2 (2026-11-06)

F1 to F8 passed on the Linux laptop (AppImage at e4b056a7, GNOME 50.1 Wayland). Two new findings, fixed:

- G1 The dock and banner icon stayed generic: gnome-shell loads its icon theme once, at its start, so a themed `Icon=` name installed into `~/.local/share/icons` later is not found until it restarts. The AppImage's entry now names the copied PNG by its absolute path (`Icon=<data dir>/icons/hicolor/256x256/apps/dev.termurion.Termurion.png`), which the owner proved by hand on GNOME 50.1; with no icon to copy it keeps the themed name, and an entry written earlier with the name is rewritten on the next run. The entry and icon are written first thing in `run`, before the event loop exists, so before any window maps (`platform::linux::app_entry` tests; the GUI check's shell scenario checks the Icon line against the AppImage).
- G2 Every alert and small dialog on Linux now has the gate's frame, through one shared path (`dialog_frame`, `EguiHost::open_dialog`/`as_dialog` and `paint_dialog`): no window-manager frame, a title row with the window's name and a close button (it closes the window as the window manager's close would, through `UserEvent::CloseWindow`; Alt+F4 still reaches the window as a close), a press on the row moves it, and the height follows the content on Wayland and X11 (min and max move with each fit). Escape stays each dialog's own Cancel. The dialogs: every alert and question (`prompt_ui::ConfirmWindow`, among them "Authentication Failed" and "Check for updates automatically?"), the text prompt (`PromptWindow`), the account password gate, the web login sheet, the AI key and Engage AI questions, Save Review, New Clipping, Locale and the bookmark tag editor (`dialog_frame::tests::every_alert_and_small_dialog_uses_the_frame`). Larger windows that people resize (Settings, managers, the note editor, the update window) keep the system's frame. Windows and macOS are unchanged: there a dialog is the window it was, and the password gate keeps its fixed-size, close-only system frame (`pwm_ui::tests::the_gate_window_is_the_old_one_off_linux`; the gate opens only on Linux today). Not looked at on the Linux laptop.

  The fit settles in one step: the body lays out in a fixed budget (`BODY_CAP`, 480 pt), never in the window's height, so what it draws does not depend on the last fit. An alert's text shows whole up to that cap and scrolls past it; New Clipping's Detail editor has a height of its own (170 pt) on Linux. Multi-frame tests run the fit 30 frames, each window as tall as the last frame asked (`dialog_frame::settle`; `prompt_ui::tests::a_long_alert_settles_with_its_text_shown`, `clip_add_ui::tests::the_detail_editor_keeps_its_height_as_the_window_fits`); before this the long alert shrank to a 60 pt scroll box and the editor to two lines. The fit counts the frame's edge (`the_fit_counts_the_edge_on_both_sides`), a long title is cut with an ellipsis before the close button (`a_long_title_keeps_the_close_button_in_the_window`), and a dialog with a drop-down list keeps a least height for its whole life: Locale its old height, a prompt with History about nine rows of room under the list. egui sizes a list to the room under it in the frame it opens and never grows it, so the room must be there before it opens (`a_dialog_with_a_list_shows_about_nine_rows` clicks the list open and counts the rows drawn: 5 when the room came only once it was open, 9 or more now).

## Linux laptop hand check 3 (2026-11-06)

G1 and the new dialog frame passed on the Linux laptop (AppImage at 9fb3d803). Two findings, fixed:

- H1 On GNOME 50.1 an alert did not shrink to its content: it was created at a guessed height with a fixed size, mapped, and the fit's smaller size sent 30 ms later was answered by Mutter with `configure(480, 130)`, the creation size (WAYLAND_DEBUG in `the local Wayland check log`); a frame drawn for 90 in the 130 surface left an unpainted band. Now a fitted dialog is made resizable and hidden (X11), so its first commit names no size; its first frame is laid out and measured but not drawn (`DialogFit`); then its size is fixed at the measured height (`set_resizable(false)`, min, max, size) before its first buffer, so it maps at that height. A compositor that still answers with another height is asked again, twice at most. Every frame first sets the surface to the window's size, so egui never draws a smaller frame into a larger surface. Proven under weston (desktop shell, `unix-gui-check alert wayland` with WAYLAND_DEBUG): every frame the alert draws is at its fitted height (105), and weston's configures are all (0, 0); the same check fails on the old code (drawn at 142, then 105). Weston never sent the creation size back the way Mutter did, so only GNOME can prove that Mutter now keeps the measured height. On X11 (`alert x11`) the alert shows at its fitted height and keeps it (the old code also ended there, so X11 was not a red case).
- H2 The main window sent `set_title` with the same text every 500 ms; a title now goes to the window system only when it changes (`TitleCache`; the alert scenario's Wayland log shows 4 set_title calls where the old code sent 439).
- Re-review of round 7: the title record now lives in each window's own state (`SentTitle` in `Gpu`), so it goes with the window; an id table could match a new window that got a closed window's id back (a freed address on Wayland and macOS, a reused HWND) and leave it showing "Termurion". A fit's retry is spent only when the window system really sized the window since the last frame (a Resized), so frames that read the old height before a late X11 window manager answers spend nothing. `FitStep::ops` (Fix, Size, Show) and a source test pin that `paint_dialog` never presents the measuring frame and shows the window only after its size is set.

## Tart check of P3 (2026-11-08)

K1 On macOS "See Tips of the Day?" opened about 170 pt tall for about 90 pt of content. Owner ruling: fix it on macOS now. macOS alerts and small dialogs now take the Linux fit (`dialog_frame::FIT`, `DIALOGS_FIT_CONTENT`) under the system's own title bar and traffic lights: created hidden, the first frame measures the body (no title row of Termurion's own) and is not drawn, the size is fixed at the measured height, then the window shows. Checked in the macOS VM with a mac-bundle build (VM config backed up and restored): "Check for updates automatically?" and "See Tips of the Day?" each open 480x105 including the title bar, with no band and nothing cut; Run Coprocess opens 420x127 with its field, check box and buttons. The password gate opens only on Linux, so it was not seen on macOS (its window is hidden until measured there too). Locale's list floor is shared code (`set_dialog_floor`) and was not opened in the VM. Windows is unchanged and still opens each dialog at the height it guesses (the same band shows there).

Round 10 (owner ruling: Windows too): alerts and small dialogs fit their content on every OS (`DIALOGS_FIT_CONTENT`), under the system's title bar on Windows as on macOS. Windows sends no WM_PAINT to a hidden window, so `as_dialog` also asks the app for the measuring frame (`dialog_frame::request_first_frame`, `UserEvent::DialogFirstFrame`, run as the window's redraw). A `focus()` asked while a dialog is hidden is done when it shows. On macOS and Windows the first fit keeps the window's center where it was placed (`WinOp::KeepCenter`): in the macOS VM both launch questions now share AppKit's center line (top 266, 105 tall), where round 9 left them 35 pt higher, kept at the top edge of their larger first guess. Linux leaves placement to its window manager. Windows was checked by unit tests only (`xt`); no window was shown on the Windows host, so the visual check there is the owner's.
Round 11: the kept center is a pure function (`dialog_frame::kept_center`, unit tested) and is clamped to the monitor's work area (Windows without the taskbar, macOS without the menu bar and the Dock; the whole monitor when the work area is unknown), the title bar first: the top edge is never above the work area's top.
Round 12 (owner ruling after his Windows check: the update question fits at client 480x73, no band, in the foreground): Windows alerts and small dialogs have only a close button (`DIALOGS_CLOSE_ONLY`, `with_enabled_buttons(CLOSE)` in `dialog_frame::attributes`), as Linux's own title row; macOS keeps its traffic lights. Full windows are unchanged.

## Linux resident icon (2026-11-09)

The owner saw no icon on Ubuntu 26.04 (GNOME 50, Wayland, `ubuntu-appindicators@ubuntu.com` on). Linux now shows the resident icon under the same rule as Windows and macOS (`resident::icon_wanted`; with default settings, only while resident).

- `platform::linux::tray`: an `org.kde.StatusNotifierItem` on the session bus (bus name `org.kde.StatusNotifierItem-<pid>-<n>`, registered with `org.kde.StatusNotifierWatcher`), Title "Termurion", Category ApplicationStatus, `ItemIsMenu` false, `IconPixmap` from the 16, 32 and 48 px window art plus the AppImage's 256 px art (ARGB32, network order). `Activate` (left click) is the dock click. Taking the icon down drops its connection, so the watcher sees the name go. With no watcher, the add fails with a message naming the watcher and the AppIndicator extension; `tray_tick` retries and banners as on Windows. A second connection follows the watcher's name from the start, and a watcher that comes back is Windows' TaskbarCreated (the icon is added again).
- The menu: GNOME's panel draws the menu itself, so `show_tray_menu` is unchanged and its popup on the icon's anchor (`tray::VIEW`, `MENU_AT_ICON` is now true on Linux as on macOS) exports the muda tree as `com.canonical.dbusmenu` (labels without `&&` and shortcuts, `_` doubled, enabled, separators, check marks, submenus). `AboutToShow` on the root asks the app to build it again and waits up to 250 ms for it; the icon's first appearance asks for one too. A `clicked` event on a row sends its muda id as `UserEvent::Menu`, the path a popup pick takes.
- Resident on Wayland: winit cannot hide a Wayland window, so with a watcher on the bus the resident window is destroyed (`drop_resident_window`, its instance, adapter, device and queue kept in `prefs_gpu`) and every wake makes a new one in the resident slot first (`remake_resident_window`: `open_window_with`'s resident branch covers New Window, the dock click, the tray's New Window, the hotkey window; an in-place wake, an arrangement as tabs or a recording, is paid on the next `UserEvent::Wake`). Settings opens on the kept device with no window. With no watcher, closing the last window quits as before (`resident::after_last_window_where`). X11 keeps hiding the window.
- Tests: `platform::linux::tray::tests` (pixmap, labels, the flat menu and its properties, muda to rows, and on a private `dbus-daemon`: no watcher, registration, the item's properties, GetLayout with a submenu, clicks, Activate, AboutToShow, the name going on removal, a watcher coming back), `resident::tests::a_window_that_cannot_hide_stays_only_with_a_tray`, and source checks in `app::resident_ui::tests::a_resident_window_on_wayland_is_destroyed_and_made_again`.
- Smoke run (weston nested in Xvfb, a private session bus with a stand-in watcher): the last window's `exit` left Termurion running with no window and `resident: window destroyed (0 other holders)`, the item registered, GetLayout listed the tray items, `Activate` made a window again with a new shell, and after a second close a dbusmenu `clicked` on New Window did the same (`tray: pick Shell > New Window`).
- Only a person can check: the icon in GNOME's top bar and its look, the menu opening from it with the right items (window list, New Window through Quit, Main Menu's submenus), a pick doing what it does on Windows, the left click, closing the last window on Wayland leaving no window on screen and the icon up, New Window and the left click bringing a window back (and whether it comes to the front: see "Linux tray fixes" for the activation token), and the icon coming back after `gnome-extensions disable` and `enable` of the AppIndicator extension.

## Linux tray fixes (2026-11-10)

A review of the resident icon round found ways to leave Termurion running with no window and no way back. Fixed:

- One rule for having no window (`resident::may_be_windowless`, asked through `App::windowless_allowed`): Termurion may be left with no window only while its icon is up, being added, or a panel is there to take it (or a hotkey window can be called), on X11 and Wayland alike. Closing the last window quits when no panel shows tray icons (X11 included now), and burying the last session is refused with a banner there. Windows and macOS always count the icon as up, so nothing changed for them.
- `resident_upkeep`, each pass while resident: an icon whose add failed, a watcher that left, or a watcher thread that ended (`tray::state`, `resident::stranded`) makes a window again: the tabs waiting in the resident slot, else the newest buried session, else Termurion quits (`resident::rescue`). A rescue whose window fails is tried again on a later pass, at most every 30 s (nothing schedules a wake while resident).
- Wayland: the destroyed resident window is made again on the next pass, unmapped (a resident window on a desktop that cannot hide is never drawn, `render_frame`), so the slot has a window as on Windows. Tool windows from the tray's Main Menu, launch requests, links and device recovery find it. A tray pick that comes before it makes it first.
- The add runs on its own thread; a failure arrives as `UserEvent::TrayLost` and counts as `tray_tick`'s own failures do. A layout signal no longer holds a removed icon's connection.
- dbusmenu ids are kept per row across exports (a command row by its muda id) and never reused, so a click on a menu the panel showed before a rebuild runs the same command or nothing. A single `&` mnemonic shows as dbusmenu's `_`.
- A tray menu request after the icon went is ignored instead of drawn in the window.
- A second start wakes the running Termurion: `launch.sock` in the private runtime folder (`$XDG_RUNTIME_DIR/termurion`, 0700, the socket 0600, a peer of another user dropped, a dead copy's socket replaced, one listener per user by the lock), the Windows pipe's messages, and the server's program checked by name. The second start's `XDG_ACTIVATION_TOKEN` (or `DESKTOP_STARTUP_ID`) travels before the request, and the panel's `ProvideXdgActivationToken` before `Activate` is kept: a woken or new window asks `xdg_activation_v1` with it.
- A remake that fails buries the tabs on their way again and says so in a notification; a device lost while windowless no longer blocks the next window (fresh handles, and a recovery with no terminal window succeeds).
- GPU: the OpenGL look for an integrated GPU runs on Linux only, and a device-loss recovery repeats it, so a window moved to OpenGL stays there. A validation error whose text says "lost" is no device loss; once 64 distinct GPU errors are logged, new ones are counted in a line at most once a minute. Effects choose their path from the adapter that draws the window.
- Tests: `resident::tests::a_windowless_termurion_needs_a_way_back` and `a_stranded_termurion_comes_back_or_quits`, `platform::linux::tray::tests::ids_survive_a_rebuild`, `the_icon_state_needs_the_watcher`, the label test, `launch::tests::a_token_travels_before_the_request`, `url_launch::sock::tests` (every kind and a token over the socket, 0600, a refused server, a second listener losing, a stale socket replaced, an open folder refused, the program check), `gpu_pick::tests` (Linux-only look, loss from a validation error, the full error set), and source checks in `app::resident_ui::tests`.
- Only a person can check: on GNOME Wayland with the AppIndicator extension, a click on the dock icon or a second `termurion` start while resident opening a window in the running copy and that window coming to the front; Settings, Check For Updates and the Main Menu's tool windows opening from the tray with no window; turning the extension off while resident bringing a window back (or quitting with no session); the menu's mnemonics.

## Linux tray fixes, round 2 (2026-11-10)

- The resident window never counts as on screen (`frames_ui::current_on_screen`): winit on Wayland answers None for an unmapped window, so a tray click or a bare second start saw a "visible" window and opened nothing, and the never-drawn window was forced a frame every 0.5 s.
- The icon's states are now Up, Adding, Idle (nothing failed, the add starts this pass), Retrying (the last add failed, waiting for its retry), Unknown (the watcher has not answered yet, at most `tray::KNOWN_WAIT` = 5 s) and Absent. `may_be_windowless` and `stranded` are one rule's two faces, so a closed last window never bounces back. A start whose plan opened no window opens one when nothing can reach it, instead of quitting.
- The launch socket: a stray file at its path or a path too long for a socket lets Termurion run without it (logged, with the banner); a dead socket answers at once; a start that lost the lock to another waits up to 1 s for that one's socket (`/proc/locks`); a silent client holds only its own reader (up to 4), and past that the next start waits in the socket's backlog, never closed unanswered (a burst of 10 starts reaches the one Termurion; a start closed without the ack tries again, 6 tries over about 2.5 s, with one request id on every try so a request already taken is acked and not run twice); the server's program is checked by its full path, an AppImage's by its path inside the mount.
- An add made before the panel's first answer is early, not a failure (retried in 0.5 s, no banner), and the tray banner goes once the icon is up.
- An activation token no window took is dropped, except a file start's, which belongs to its file batch alone (the first token of a batch, carried through that batch's worker to the window its files open in, dropped with an empty or ignored-only batch); a failed remake of the resident window is tried again at most every 30 s (a person's tray pick tries at once).
- Smoke run (weston 13 nested in Xvfb, a private `dbus-daemon`, a stand-in StatusNotifierWatcher, scratch HOME and XDG dirs, a shell that ends after 6 s): the last window's close left no window, the icon registered, and the resident window was made again without a buffer (unmapped, no frames after it); `Activate` opened a window with a new shell; a bare second start of the binary handed over and exited in 18 ms and the first process opened the window (one process); from the tray menu with no window, Settings, the Password Manager and the Script Console opened and drew, and no terminal window was woken. Not seen: the activation token raising a window (weston 13 has no `xdg_activation_v1`).

## Checking for updates on macOS and Linux (2026-11-10)

- Checking for updates works on macOS and Linux as on Windows: the manual check and the scheduled one read the GitHub releases feed and the Software Update window shows the answer (it was the Unsupported text before). Nothing is downloaded; Learn More opens the release page.
- curl comes from `/usr/bin/curl`, else `/bin/curl`, never PATH (a folder the user can write, such as Homebrew's, could hold a curl that trusts anything); macOS always has `/usr/bin/curl`. No curl in either: the check fails with "curl was not found in /usr/bin/curl or /bin/curl".
- curl runs with the same fixed arguments (`update::fetch_args`, `-q` first, https only), the same filtered environment (`curl_env`), stdin empty, from `/`, in a process group of its own. Cancel and quitting (`cancel_running`, called by the teardown) kill the group, so curl and anything it started end. The exit is seen with `waitid(WNOWAIT)`, so the group id is never reused before the kill. If something else reaps curl first (an inherited SIGCHLD ignore), the check fails with "could not wait for curl" and curl's id is never signalled or waited on again.
- curl's environment on Unix also drops OpenSSL's and GnuTLS's config variables (`OPENSSL_CONF`, `OPENSSL_CONF_INCLUDE`, `OPENSSL_MODULES`, `OPENSSL_ENGINES`, `GNUTLS_SYSTEM_PRIORITY_FILE`; `curl_never_reads_the_tls_library_config`). Windows keeps its list.
- When Termurion is killed or crashes instead of quitting: on Linux curl gets SIGKILL with it (`PR_SET_PDEATHSIG`, `curl_dies_with_the_thread_that_started_it`). macOS has no such call, so there a running curl lives on until its own 30 s `--max-time`; it writes nothing and has no shell. An orderly quit ends it on both.
- A panic in a fetch is a failed check ("the update check failed"), so the Checker never stays busy (`a_panic_in_the_fetch_leaves_the_checker_free`, every OS).
- The watching, the caps (feed size, 35 s), the result rules and the worker are shared with Windows in `update_run.rs`; each OS keeps only its start (`update_fetch_win.rs` with the job, `platform/unix/update_fetch.rs` with the group).
- Tests (Linux, loopback server only, never GitHub): `update_run::tests` (`curl_reports_the_status`, `quitting_cancels_a_running_fetch`, `feed_over_the_cap_is_a_transport_error`, `exits_become_fetches`, `curl_never_reads_its_trust_from_the_environment`, `checker_uses_the_fake`) run on every OS now; `platform::unix::update_fetch::tests::a_cancel_ends_what_curl_started` checks the group kill ends a child left behind.

## Deferred after P3

Each with its reason.

- The tray icon (StatusNotifierItem): done after P3, see "Linux resident icon" below.
- System-wide hotkeys on Wayland through the GlobalShortcuts portal: the spec says "Wayland portal later".
- Double-tap hotkeys on Linux: they need a global key monitor, which X11 gives only through XInput2 raw events and Wayland not at all.
- Packages beyond the AppImage (deb, rpm, Flatpak): the spec says "AppImage first".
- aarch64 Linux: x86_64 first.
- A systemd user unit for the session host (the spec's call): P1's detached host already does the job, as on macOS (P2 Decision 1).
- Printing through `lp`: the spec lists it under "Later: printing panels".
- The CI matrix (Decision 13).
- The Unix stand-ins P1 named for later phases (coprocesses, saving debug logs, Python API scripts, password manager command-line tools, Dynamic Profiles, the automation API peer check).
- A notification click raising the window on Wayland: the click carries the server's `ActivationToken` (Notifications spec 1.2) and the window asks `xdg_activation_v1.activate` with it (`platform::linux::activation`). It could not be run here: weston 13, the only headless compositor on this box, has no `xdg_activation_v1`, so there the request fails, is logged, and the window asks winit's own focus instead. Degraded path, named: a notification server that sends no `ActivationToken` (older than spec 1.2) gives no token, and the window then asks winit's focus, which mutter answers with a "Termurion is ready" notice instead of raising the window. The Linux laptop hand check is where this is seen.

## Deferred after P2

Each with its reason.

- Secure Keyboard Entry on macOS: a security mode with its own lifecycle (`EnableSecureEventInput`, focus, a stuck-on state); its own step after P2, not part of the spec's P2 list.
- Double-tap hotkeys on macOS: a global modifier monitor needs the Input Monitoring permission and its prompt.
- Notarization and a Developer ID signature: the spec puts them later. Until then each rebuild may ask once more for Keychain access and TCC grants.
- A launchd agent for the session host (Decision 1); `$TMPDIR` aging stays covered by P1's hourly refresh.
- Opening URLs and files handed over by Finder or other apps (`application:openURLs:`), and the Default Term handler for `ssh:` and `.command`: not in the spec's P2 list.
- A second copy started from the bare binary (no launch pipe on macOS, Decision 18; Linux has its launch socket since 2026-11-10).
- The Windows Transfers menu's Open without the open judge (parked from P1): Windows behavior does not change in the port; it belongs to a Windows fix.
- Quarantine on Linux: done in P3 Task 7. Downloads there carry the freedesktop origin attributes (`user.xdg.origin.url`, `user.xdg.referrer.url`) and no longer fail with "Failed to quarantine". Six tests that failed only on that mark now pass (`app::page_saver_app::tests::a_huge_url_list_is_capped`, `a_large_resource_is_saved_up_to_the_stated_cap`, `save_flow_follows_iterm2`, `the_alert_shows_sanitized_text_and_the_door_refuses_types`, `write_failures_follow_iterm2`, and `inert_files::tests::write_new_checked_never_overwrites_and_marks`).
- The Unix stand-ins P1 named for later phases (coprocesses, saving debug logs, Python API scripts, password manager command-line tools, Dynamic Profiles, the automation API peer check): not in the spec's P2 list.
- Reading iTerm2's own Keychain items (its passwords): another app's items ask for access one by one; the import copies settings, not secrets.
- The CI matrix (Decision 17).
- The open judge's three known gaps (above): a writable ancestor, ACLs, and the ignore list for alias targets.
- Known macOS limit: a profile with shortcut key Q never opens from its key. Its chord is Ctrl+Cmd+Q, which macOS takes system-wide for Lock Screen before any app sees it. iTerm2 has the same clash (its profile shortcuts are also Ctrl+Cmd+letter). The Profiles menu item still opens it.
- Chord collisions that predate P2 and match Windows (Decrease and Increase Height against Select Pane Above and Below; Cmd+Shift+= Show Clippings against Make Text Bigger): FIXES.md item 20.
- The Python API scripts' virtual environment layout is Windows-only (`Scripts\python.exe`); macOS and Linux use `bin/python` when that phase lands.
