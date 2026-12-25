# iTerm2 Feature and Bug Fix Parity (1.1.21) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Termurion 1.1.21 has every applicable non-security iTerm2 change through upstream `e91d51295` (2026-12-15), closes the real gaps in the parity inventory, reopens the macOS rows that were marked n/a only because Windows lacked the piece, and ships TWEAKS item 11, on Windows, macOS and Linux.

**Architecture:** Seven waves, each one leaving `main` green and releasable: A small bug fixes and settings, B emulation sequences, C kitty graphics behavior, D tabs, windows, API and browser, E macOS and Unix platform gaps, F the three large items, G docs, triage file and release. Pure logic goes in the existing model modules with unit tests; OS pieces go behind `src/platform/` with the `platform::Unsupported` text where an OS cannot do it. Waves A to D are portable Rust; Wave E is mostly `src/platform/macos/` and `src/platform/unix/`.

**Tech Stack:** Rust 2024; egui 0.36; winit 0.30 (vendored); vendored `alacritty_terminal`, `vte`, `cosmic-text`; objc2 on macOS; muda menus; WebView2, WKWebView and the `termurion-web-gtk` helper for browser panes; prost 0.14 for the API.

**Spec:** `.superpowers/research/parity-2026-12-15-SUMMARY.md` and its four detail reports (`parity-2026-12-15-upstream-part1.md`, `-upstream-part2.md`, `-inventory.md`, `-leftovers.md`). Upstream source: `target/iterm2-upstream` (`git log c9b64756b..e91d51295`). Wording sources, in order: `xcstrings/Localizable.xcstrings`, the xib catalogs under `sources/**/mul.lproj/`, `sources/Settings/iTermAdvancedSettingsModel.m`, `docs/notes-3.7.*.txt`. Read each named commit with `git -C target/iterm2-upstream show <sha>` before coding its task.

## Global Constraints

- Release: 1.1.21. The security plan (1.1.20, `docs/superpowers/plans/2026-12-15-iterm2-security-parity-1.1.20.md`) lands first. Do not touch these in this plan: `resources/browser/notification-bridge.js` and `geolocation-bridge.js` secret handling, tmux name, directory and format quoting (`src/tmux_edits.rs:83-93`, `src/tmux_dashboard.rs:114`, `src/tmux_persist.rs:271`, `src/tmux_monitor.rs:20`), the kitty APC size cap and APC collection (`src/osc.rs`), kitty file reads (`src/kitty.rs` read_file, read_open), kitty eviction depth, `src/dlog.rs` privacy, and the tmux `%*`/`@*` subscription gate. Tasks C1 and D7 touch neighbors of these: rebase on the security commits first.
- Exact iTerm2 wording and defaults decide on all three OSes ("iTerm2" becomes "Termurion"). The iTerm2 default decides when behavior differs, except where a Termurion performance upgrade is kept.
- Every feature works on Windows, macOS and Linux, or shows and logs "<feature> is not available on <OS> yet" through `platform::Unsupported`, with the reason in the task and the setting's help text.
- `localfs` path judge: every filesystem probe goes through `src/localfs.rs` (`every_path_probe_goes_through_the_judge` must stay green).
- `scripts/cfg-audit` stays clean: no `#[cfg(windows)]` or `#[cfg(not(windows))]` outside `src/platform/`, `src/lib.rs`, `src/bin/`, `build.rs`, `Cargo.toml`, `*_win.rs`.
- A new per-window `App` field goes in `App::swap_live`. A new overlay calls `gpu.scene.invalidate()`.
- Performance gate after any task that touches rendering, parsing or watchers: `scripts/draw-bench` (macOS), `scripts/draw-bench-linux`, `scripts/draw-bench-win.ps1`. No regression against 1.1.19 numbers in `.superpowers/HANDOFF.md`.
- Vendored crate changes are recorded in that crate's `TERMURION-PATCHES.md`.
- Each task names the upstream commits it ports, as `(iTerm2 abc1234)` in the commit subject or body.
- If a task's first test passes on main before any change, the behavior was already there: keep the test, say so in the task report, go on. Never weaken a test.
- No em dashes, no emoji, anywhere. Short human comments only where the why is not obvious. No host or user names, no Claude attribution or `Co-Authored-By` lines in commits, tags or PRs (public repo).
- Patch version bumps only. Implementers do not push, bump the version or edit `docs/FIXES.md`; the controller does at each wave checkpoint.
- Tests: Linux `scripts/check-unix --linux-only --test [FILTER]`; macOS `scripts/check-unix --mac-only --test [FILTER]`; Windows `scripts/xt test --lib -- [FILTER]` (never two `scripts/xt` at once). Every task's last test step runs all three with the task's filters. Known failures are the baselines listed in `.superpowers/HANDOFF.md` for 1.1.19.
- Long runs: never end a turn waiting on a background signal. Log to a file that ends with an `EXIT=` line and wait in the foreground in `timeout 540 ... until grep -q ^EXIT=` chunks.
- Settings: a new setting is a row in `schema/global.toml` or `schema/profile.toml` with iTerm2's key, label, default and help; it lands in the same task as its behavior.
- Work on main. One commit per Commit step.

## Review Focus

1. **A user who has the old behavior saved** (Triggers Menu shown because of the old inverted test, a hotkey profile that was not a sibling before, a saved `TabBarOrder` int from 1.1.19): settings load, nothing is lost, and the new rules apply. Tests: A2 `old_vertical_order_ints_still_load`, A3 `profiles_sharing_one_key_become_siblings`.
2. **A program floods the new sequences** (XTSAVE without XTRESTORE in a loop, DECCARA over the whole screen each frame, kitty feature queries at full speed): memory stays bounded and frames keep drawing. Tests: B1 `xtsave_stack_is_bounded`, B4 `deccara_full_screen_is_one_pass`, C3 `kitty_query_flood_answers_each_once`.
3. **The thing a dialog or menu acts on goes away while it is open** (a selected tab closes while its context menu is up, the link's pane closes while "Open in Termurion?" is up, a browser picked in Open With is uninstalled): the action skips what is gone and never acts on whatever is now current. Tests: D1 `menu_on_selection_skips_closed_tabs`, D6 `copy_url_works_after_the_pane_closes`, D6 `open_with_a_missing_browser_reports_it`.
4. **An OS or desktop without the platform piece** (Linux without `/proc/net/dev` readable, a Mac without a battery, Linux without `xdg-mime`, a Linux compositor without the KDE blur protocol): the row shows, says what is unavailable, and nothing crashes. Tests: E2 `meters_report_missing_proc_files`, E3 `scheme_registration_reports_missing_xdg_mime`, E4 `blur_reports_unsupported_compositor`.
5. **Untrusted text reaches a new action** (a link with credentials or control characters passed to Open With, a `note` variable holding escape sequences shown in a title, a profile_guid from the API that names no profile): the existing gates apply. Tests: D6 `open_with_goes_through_web_link`, A4 `note_variable_is_title_safe`, D4 `unknown_profile_guid_is_an_error`.

---

## File Structure (main touch points)

- Wave A: `src/tmux_controller.rs`, `src/statusbar_components.rs`, `src/app/menu.rs`, `src/hotkey.rs`, `src/api_vars.rs`, `src/prompted.rs`, `src/app/prompted_ui.rs`, `src/status_tool.rs`, `src/triggers.rs`, `src/trigger_file.rs`, `src/toolbelt_tools.rs`, `src/ai_models.rs`, `src/ai_catalog_update.rs`, `src/tab_layout.rs`, `src/screen.rs`, `src/reports.rs`, `src/bin/it2.rs`.
- Wave B: `crates/vte/src/ansi.rs`, `crates/alacritty_terminal/src/term/mod.rs` (patches recorded in each `TERMURION-PATCHES.md`), `src/reports.rs`, `src/marks.rs`, `src/screen.rs`, `src/images.rs`, `src/osc1337.rs`, `src/render.rs` (overline draw).
- Wave C: `src/kitty.rs`, `src/screen.rs`, `src/images.rs`.
- Wave D: `src/tab_menu.rs`, `src/tab_layout.rs`, `src/tab_drag.rs`, `src/tab_bar_order.rs`, `src/placement.rs`, `src/app/windows_ui.rs`, `schema/menus.toml`, `src/app/find_ui.rs`, `src/ai_gate.rs`, `src/api_create.rs`, `src/api_buffer.rs`, `src/browser.rs`, `src/app/browser_app.rs`, `src/app/scripts_alerts.rs`, create `src/browser_list.rs` (installed browser list) with `src/platform/{windows,macos,linux}/browsers.rs`, `resources/browser/*-bridge.js` (non-secret parts), `src/browser_keys.rs`, `src/tab_switcher.rs`.
- Wave E: `src/platform/unix/metrics.rs` split into `src/platform/macos/metrics.rs` and `src/platform/linux/metrics.rs`; create `src/platform/macos/secure_input.rs`; `src/url_schemes.rs`; `src/platform/unix/display.rs`; `src/platform/unix/shell_open.rs`; `src/platform/macos/window.rs`; `src/hotkey_motion.rs`; `src/platform/unix/proc.rs`; `src/platform/unix/dialog.rs`; `src/platform/unix/clock.rs`; `src/platform/unix/clipboard.rs`; `src/platform/unix/tcp_owner.rs`; `crates/web-gtk/`.
- Wave F: `src/platform/unix/a11y.rs` split into `src/platform/macos/a11y.rs` and `src/platform/linux/a11y.rs`; `src/kitty_dnd.rs`; `src/render.rs`, `src/bidi.rs`.
- Wave G: `docs/parity/00-roadmap.md`, `01..03`, `src/parity_audit.rs`, `src/commands.rs`, `src/pointer.rs:61`, create `docs/port/iterm2-upstream-2026-12-15.md`.

---

# Wave A: small bug fixes and settings

### Task A1: tmux paste buffer, Triggers Menu, floating-pane layout subscriptions

Ports 7e24c5c3c, be1e24bf2, 4cb0915ad, 6859ddb03, 4a3f1eedc.

**Files:** Modify `src/tmux_controller.rs:1704` (`show-buffer` flags), `src/statusbar_components.rs:465-472` (`menu_empty`) and its tests at `:942-943`, `src/app/menu.rs:253` (`trigger_items`), the trigger-menu builder that fills it. Test: same files.

**Interfaces:** Produces `trigger_items: Vec<(usize, String, bool)>` where the `usize` is the trigger's index in the profile's full trigger list, never its position in the filtered list.

- [ ] **Step 1: Write the failing tests.** `tmux_controller`: `a_gone_paste_buffer_keeps_the_connection` (send `%paste-buffer-changed buffer3`, answer `%error`, the gateway stays open and the clipboard is unchanged). `statusbar_components`: replace the pinned inversion with `triggers_menu_shows_when_triggers_exist` (`menu_empty(Kind::TriggersMenu, 0, 0, 2) == false`, `menu_empty(Kind::TriggersMenu, 0, 0, 0) == true`). `menu`: `triggers_menu_toggles_the_right_trigger_past_a_malformed_one` (triggers `[ok0, malformed, ok2]`; the second menu item carries index 2). `tmux_controller`: `layout_subscription_only_with_floating_panes` and `one_pane_split_tree_is_sent_as_a_leaf`.
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test a_gone_paste_buffer triggers_menu layout_subscription one_pane_split`. Expected: FAIL.
- [ ] **Step 3: Implement.** `show-buffer` always sends `tolerate: true`. Fix the inverted test. Build menu items from `(full_index, trigger)` pairs, filtering malformed ones after the index is taken.
- [ ] **Step 4: Run** the filters on all three OSes. Expected: PASS.
- [ ] **Step 5: Commit** `tmux paste buffer tolerated, Triggers Menu emptiness and indexes, floating layout subscriptions (iTerm2 7e24c5c3c be1e24bf2 4cb0915ad 6859ddb03 4a3f1eedc)`.

### Task A2: Hotkey siblings share any key; conflict warning covers additional hotkeys

Ports 676b15478, 0422b8dda, 2c16debcc.

**Files:** Modify `src/hotkey.rs:193-217` (`siblings`, `conflicts`). Test: `src/hotkey.rs` tests.

**Interfaces:** Unchanged signatures: `siblings(guid: &str, all: &[(String, Prefs)]) -> Vec<String>`, `conflicts(guid: &str, prefs: &Prefs, all: &[(String, Prefs)]) -> (bool, bool)`.

- [ ] **Step 1: Write the failing tests.** `profiles_sharing_one_key_become_siblings` (A has `[F1, F2]`, B has `[F2]`: siblings). `empty_key_lists_never_match`. `different_double_taps_never_match`. `conflict_warns_on_another_profiles_additional_hotkey` (B's additional chord equals A's primary: first bool true).
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test hotkey::tests`. Expected: FAIL on the new tests.
- [ ] **Step 3: Implement** set intersection over each profile's full chord list (primary plus additional); a double tap matches only the same modifier.
- [ ] **Step 4: Run** on all three OSes. Expected: PASS.
- [ ] **Step 5: Commit** `Hotkeys: siblings share any key, warnings cover additional hotkeys (iTerm2 676b15478 0422b8dda 2c16debcc)`.

### Task A3: Session variable `note` and the full ReportVariable name list

Ports f7b909e01; closes inventory 03:392.

**Files:** Modify `src/api_vars.rs` (session scope values), `src/prompted.rs:150-207`, `src/app/prompted_ui.rs:398`. Test: `src/api_vars.rs`, `src/prompted.rs` tests.

**Interfaces:** Produces session variable `note` (`serde_json::Value::String` of the Session Note text, `Null` when none), readable as `\(session.note)` in titles, badges and rich tab content.

- [ ] **Step 1: Write the failing tests.** `note_variable_follows_the_session_note` (set note "hi": `session.note == "hi"`; clear: `null`). `note_variable_is_title_safe` (a note holding `\x1b]0;x\x07` renders in a title with no control characters). `report_variable_answers_every_iterm2_session_name`: a table copied from upstream `iTermVariableScope+Session.m` at `e91d51295` (every `iTermVariableKeySession*` string); each name the scope can produce answers non-empty in a test session, and the test lists any name Termurion cannot produce with its reason.
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test note_variable report_variable_answers`. Expected: FAIL.
- [ ] **Step 3: Implement** the `note` value and the missing names the diff shows.
- [ ] **Step 4: Run** on all three OSes. Expected: PASS.
- [ ] **Step 5: Commit** `Session variable note and the full ReportVariable name list (iTerm2 f7b909e01)`.

### Task A4: Set Tab Status trigger choices; imported .it2triggers are saved

Ports 0b4164d32, 815d6472c.

**Files:** Modify `src/status_tool.rs:236,635`, `src/triggers.rs` (Set Tab Status catalog entry), `src/trigger_file.rs`. Test: same files.

- [ ] **Step 1: Write the failing tests.** `set_tab_status_offers_done_error_background` (choice list equals upstream's, in order, with its standard colors). `set_tab_status_fires_from_event_triggers`. `imported_triggers_are_saved` (import a `.it2triggers`, reload the profile store, the triggers are there).
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test set_tab_status imported_triggers`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** on all three OSes. Expected: PASS.
- [ ] **Step 5: Commit** `Set Tab Status trigger choices and event triggers; imported triggers saved (iTerm2 0b4164d32 815d6472c)`.

### Task A5: Snippets tool options, AI/ML API preset, Fetch Models dedupe

Ports 82615ac4b, 1d74cd699, cf638e6d6.

**Files:** Modify `src/toolbelt_tools.rs:308-319` (Snippets tree), the Snippets tool context menu, `src/ai_models.rs:874` (`PROVIDER_PRESETS`, becomes length 8), `src/ai_catalog_update.rs`. Test: same files.

**Interfaces:** Produces two global keys copied from upstream 82615ac4b (Show Tags, Show Snippet Content), defaults as upstream.

- [ ] **Step 1: Write the failing tests.** `snippets_tool_hides_tags_when_off`, `snippets_tool_shows_content_when_on`. `aiml_preset_matches_upstream` (name, URL `https://api.aimlapi.com/v1/chat/completions`, API kind, copied from 1d74cd699). `fetch_models_lists_each_model_once`.
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test snippets_tool aiml_preset fetch_models_lists`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** on all three OSes. Expected: PASS.
- [ ] **Step 5: Commit** `Snippets tool options, AI/ML API preset, Fetch Models once (iTerm2 82615ac4b 1d74cd699 cf638e6d6)`.

### Task A6: Wheel and scroll offers; CSI 16 t; XTGETXRES; prompt replies in background tabs

Ports 95e20174f, 338ea67a0, 3b07fd212, 7c35dfc06, a064a1ca4, 3178f9879, 83e4be7e4.

**Files:** Modify `src/screen.rs:2728-2738` (arrow-key offer), the mouse wheel handler, `src/tab_layout.rs:259` (`wheel_scroll`), `src/screen.rs` CSI 16 t reply (uses `cell_px` at `:277` and the window scale), `src/reports.rs` (add XTGETXRES `CSI ? Ps ... ` per 3178f9879), the pane pump path for unselected tabs. Test: same files.

- [ ] **Step 1: Write the failing tests.** `arrow_offer_fires_again_after_setting_off`, `arrow_offer_honors_vertical_only_profile`, `arrow_offer_text_names_key_equivalents` (upstream string). `vertical_wheel_scrolls_horizontal_tab_bar` (`wheel_scroll` returns Some for a plain vertical delta). `csi_16t_reports_device_pixels` (points 8x16 at scale 2 answers `\x1b[6;32;16t`). `xtgetxres_answers_not_found` (xterm's reply bytes copied from 3178f9879). `queries_answer_in_unselected_tabs` (DA1 to a pane in a hidden tab is answered within one pump).
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test arrow_offer vertical_wheel csi_16t xtgetxres queries_answer`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** on all three OSes. Expected: PASS.
- [ ] **Step 5: Commit** `Scroll offer, wheel on horizontal tab bar, CSI 16 t device pixels, XTGETXRES, replies in hidden tabs (iTerm2 95e20174f 338ea67a0 3b07fd212 7c35dfc06 a064a1ca4 3178f9879 83e4be7e4)`.

### Task A7: Profiles, presets, Open Quickly, workgroups, save panels, it2 cookie

Ports 7922f0713, 77f764166, 30a2dbc0b, 904d0c525, 19ccaa4a4, 260b1f8d0, fddb08449, 2691c25c1, 648fc74d4, 010f6fafa, e2bb999fa, dafc41550, d72fd2390, d59143d08, 2d81857ec, 0170b6983, 0b9cc5d98, 032945321, 786cf4b01, fc8926368, c26cda3d7. Read each commit first; skip any that is Cocoa-only and say so in the report.

**Files:** `src/profile.rs` and the color preset code, `src/profile_list.rs:148`, `src/open_quickly.rs`, `src/commands.rs`, `src/workgroup.rs`, the save-dialog helpers in `src/app/`, `src/bin/it2.rs`, `src/api_auth.rs`, `schema/menus.toml:1213`, `src/app/annotations_ui.rs:30`. Test: same files.

- [ ] **Step 1: Write the failing tests.** `color_preset_reset_keeps_light_dark_toggle`, `browser_zoom_saves_to_profile`, `special_font_sizes_clamp_2_to_200`, `open_quickly_prefers_the_tightest_match`, `open_quickly_has_no_fake_exact_score`, `change_profile_renames_session`, `workgroup_error_stops_auto_review_and_send`, `save_panel_remembers_local_folders_only`, `it2_retries_without_a_refused_cookie`, `show_annotations_state_follows_annotations`.
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test color_preset browser_zoom special_font open_quickly_ change_profile_renames workgroup_error save_panel it2_retries show_annotations_state`. Expected: FAIL.
- [ ] **Step 3: Implement** each per its commit. The it2 trusted-parent half (806e1c216) is macOS only: port it to the macOS IPC peer check or record why not.
- [ ] **Step 4: Run** on all three OSes. Expected: PASS.
- [ ] **Step 5: Commit** `Profile, preset, Open Quickly, workgroup, save panel and it2 fixes (iTerm2 <shas>)`.

**Wave A checkpoint:** controller runs the full suites on all three OSes, may cut 1.1.21-pre for a hand check.

# Wave B: emulation sequences

### Task B1: XTSAVE and XTRESTORE

Ports 515ec4aec, 8491ed4ed.

**Files:** Modify `crates/vte/src/ansi.rs` (CSI dispatch near `:1772`: `CSI ? Pm s` and `CSI ? Pm r`), `crates/alacritty_terminal/src/term/mod.rs` (`set_private_mode` at `:3051` neighbors), both `TERMURION-PATCHES.md`. Test: `src/screen.rs` feed tests.

**Interfaces:** Produces `Handler::save_private_modes(&mut self, modes: &[u16])` and `Handler::restore_private_modes(&mut self, modes: &[u16])`.

- [ ] **Step 1: Write the failing tests.** `xtsave_then_xtrestore_brings_back_mode` (save `?7`, reset `?7`, restore: autowrap on). `xtrestore_without_save_changes_nothing`. `xtsave_stack_is_bounded` (100,000 saves of `?7`: memory stays at one slot per mode, as upstream).
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test xtsave xtrestore`. Expected: FAIL.
- [ ] **Step 3: Implement** one saved value per mode number (not a stack), as upstream.
- [ ] **Step 4: Run** on all three OSes, then `scripts/draw-bench-linux`. Expected: PASS, no throughput change.
- [ ] **Step 5: Commit** `XTSAVE and XTRESTORE (iTerm2 515ec4aec 8491ed4ed)`.

### Task B2: Overline (SGR 53 and 55)

Ports abda4180e, 460b882f0.

**Files:** Modify `crates/vte/src/ansi.rs:1939` (`Attr` list: add `Overline`, `CancelOverline`), `crates/alacritty_terminal` cell flags, `src/render.rs` decoration pass (reuse the underline quad path; `crates/cosmic-text/src/render.rs:108` already draws overline for its own text), `src/styled_copy.rs` (SGR out). Test: `src/screen.rs`, `src/render.rs`, `src/styled_copy.rs` tests.

- [ ] **Step 1: Write the failing tests.** `sgr_53_sets_and_55_clears_overline`. `overline_draws_a_line_at_cell_top` (scene contains a decoration rect at y = cell top). `overline_survives_dwl` (DECDWL keeps the flag). `styled_copy_emits_sgr_53`.
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test overline sgr_53`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** on all three OSes and all three draw-bench scripts. Expected: PASS, no regression.
- [ ] **Step 5: Commit** `Overline SGR 53/55 drawn and copied (iTerm2 abda4180e 460b882f0)`.

### Task B3: DECSCA, SPA and EPA protection

Ports d6e14191b, 1945353fd.

**Files:** Modify `crates/vte/src/ansi.rs` (`CSI Ps " q`, `ESC V`, `ESC W`), `crates/alacritty_terminal/src/term/mod.rs` (a `PROTECTED` cell flag; DECSED, DECSEL, DECSERA skip protected cells; ED, EL, ECH do not; RIS and DECSTR end ISO protection). Test: `src/screen.rs`.

- [ ] **Step 1: Write the failing tests.** `decsca_protected_cells_survive_decsed`, `decsca_cells_are_erased_by_plain_ed`, `spa_epa_protects_until_epa`, `reset_ends_iso_protection`, `decrqss_reports_decsca`.
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test decsca spa_epa reset_ends_iso`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** on all three OSes and `scripts/draw-bench-linux`. Expected: PASS.
- [ ] **Step 5: Commit** `DECSCA, SPA and EPA protection (iTerm2 d6e14191b 1945353fd)`.

### Task B4: DECCARA, DECRARA, DECSACE and the esctest2 batch

Ports 29a67ae8f, 9bb64a674, 2b2223314, b0f8dda90, f7b26c134, b49a1fbe6, ac7cb1f9d, bcd7c915d, 3068f9224, dcf638705, 876219284.

**Files:** Modify `crates/vte/src/ansi.rs:1833-1859` (add `CSI Pt;Pl;Pb;Pr;Ps $ r`, `$ t`, `* x`), `crates/alacritty_terminal/src/term/mod.rs`, `src/reports.rs:63` (`decrqss`, XTREPORTSGR). Test: `src/screen.rs`, `src/reports.rs`.

**Interfaces:** Produces `Handler::change_rect_attrs(&mut self, r: Rect1, attrs: &[u16])`, `Handler::reverse_rect_attrs(&mut self, r: Rect1, attrs: &[u16])`, `Handler::set_attr_change_extent(&mut self, stream: bool)`. `Rect1` is the existing type from the 1.1.16 rectangle work.

- [ ] **Step 1: Write the failing tests.** `deccara_sets_bold_in_rect`, `deccara_stream_mode_follows_decsace`, `decrara_0_reverses_all`, `decscl_can_raise_level`, `rects_clamp_in_origin_mode`, `decfra_omitted_char_is_space`, `xtreportsgr_counts_empty_cells`, `bright_bg_100_107`, `direct_color_colon_form_with_empty_colorspace` (`38:2::1:2:3`), `selective_erase_with_wrap_pending`, `csi_s_off_alt_screen_when_saving_off`, `wrap_pending_at_right_margin`, `deccara_full_screen_is_one_pass` (a full-screen DECCARA on a 300x100 grid takes one walk).
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test deccara decrara decscl rects_clamp decfra_omitted xtreportsgr bright_bg direct_color_colon selective_erase csi_s_off wrap_pending_at`. Expected: FAIL.
- [ ] **Step 3: Implement** per xterm and the commits.
- [ ] **Step 4: Run** on all three OSes and `scripts/draw-bench-linux`. Expected: PASS.
- [ ] **Step 5: Commit** `DECCARA, DECRARA, DECSACE and esctest2 fixes (iTerm2 <shas>)`.

### Task B5: Sixel display mode (DECSDM) and drawn-before-save for inline images

Closes inventory 03:428. Ports 60cedbc00.

**Files:** Modify `crates/alacritty_terminal/src/term/mod.rs` (`PrivateMode` 80), `src/sixel.rs` placement, `src/osc1337.rs`, `src/images.rs`. Test: `src/sixel.rs`, `src/screen.rs`.

- [ ] **Step 1: Write the failing tests.** `decsdm_on_places_sixel_at_top_left_without_scrolling`, `decsdm_off_scrolls_as_today`, `decrqm_80_reports_state`, `inline_file_counts_as_drawn_before_cursor_up_save`.
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test decsdm decrqm_80 inline_file_counts`. Expected: FAIL.
- [ ] **Step 3: Implement** with xterm's DECSDM meaning (check upstream's mode 80 polarity at `e91d51295` and copy it).
- [ ] **Step 4: Run** on all three OSes. Expected: PASS.
- [ ] **Step 5: Commit** `Sixel display mode DECSDM, images drawn before a cursor-up save (iTerm2 60cedbc00)`.

### Task B6: Marks and prompt ranges when scrollback clears

Ports c45fd6568, ca1157b8c, bd7639cfb, faec569a0, a1734487c, 5ad4a4a28, 96f92bde1, 5d6262291.

**Files:** Modify `src/marks.rs`, `src/screen.rs:402`, `src/prompt_state.rs`. Test: `src/marks.rs`, `src/screen.rs`.

- [ ] **Step 1: Write the failing tests.** `marks_move_up_when_scrollback_clears`, `prompt_range_survives_scrollback_clear`, `clear_to_last_mark_keeps_a_wrapped_line_once`, `scroll_offer_inferrer_resets_on_leaving_alt_screen`.
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test marks_move_up prompt_range_survives clear_to_last_mark scroll_offer_inferrer`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** on all three OSes. Expected: PASS.
- [ ] **Step 5: Commit** `Marks and prompt ranges follow a scrollback clear (iTerm2 <shas>)`.

**Wave B checkpoint:** full suites and all three draw-bench scripts.

# Wave C: kitty graphics behavior

### Task C1: kitty delete semantics and reply texts

Ports 5df732685, cc4b52d37, bf904c0ff, d86793950, 786be555c, 535b6be45, 7b3871ed3.

**Files:** Modify `src/kitty.rs:601-617` (animation replies), `:832-920` (delete). Test: `src/kitty.rs` tests (`deletes_by_id` at `:1074` is the pattern).

- [ ] **Step 1: Write the failing tests.** `lowercase_delete_keeps_data_uppercase_frees`, `d_i_without_id_is_einval`, `animation_frame_gets_einval_text` (`EINVAL:Animation is not supported`), `ten_thousand_px_is_allowed`, `name_over_2048_is_refused`, `truncated_png_still_loads`.
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test kitty::tests`. Expected: FAIL on the new tests.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** on all three OSes. Expected: PASS.
- [ ] **Step 5: Commit** `kitty delete semantics and reply texts (iTerm2 <shas>)`.

### Task C2: kitty feature queries and indexed color formats

Ports 9f9fe2648, 6662aff1f.

**Files:** Modify `src/kitty.rs:481-560`. Test: `src/kitty.rs`.

- [ ] **Step 1: Write the failing tests.** `feature_query_e_key_answers` (reply bytes from 9f9fe2648). `f8_indexed_decodes_with_palette`, `f16_indexed_decodes`. `kitty_query_flood_answers_each_once` (10,000 queries: 10,000 replies, bounded queue).
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test feature_query f8_indexed f16_indexed kitty_query_flood`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** on all three OSes. Expected: PASS.
- [ ] **Step 5: Commit** `kitty feature queries and indexed formats (iTerm2 9f9fe2648 6662aff1f)`.

### Task C3: kitty geometry, z-index, pixel offsets, placeholders

Ports 7aca7c555, 85c707f07, 8f2c8bbe3, 203e70c1e, a80828c90, 65f23799c. Closes inventory 03:429.

**Files:** Modify `src/kitty.rs:713` (put), `:1391` (placeholder), `src/images.rs`, the image layer in `src/scene.rs` (draw order by z: negative z under text, others over). Test: `src/kitty.rs`, `src/scene.rs`.

- [ ] **Step 1: Write the failing tests.** `negative_z_draws_under_text`, `z_orders_overlapping_images`, `x_y_pixel_offsets_shift_the_image`, `cursor_moves_after_image_unless_c1`, `placeholder_diacritics_parse_per_upstream`.
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test negative_z z_orders x_y_pixel cursor_moves_after placeholder_diacritics`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** on all three OSes and all three draw-bench scripts. Expected: PASS, no regression.
- [ ] **Step 5: Commit** `kitty z-index, pixel offsets, placement geometry (iTerm2 <shas>)`.

### Task C4: kitty images follow the screen

Ports bc7b32306, 3c0402872, 66fba5e68, 1bdee2236, 6321329b6, 608830078, 58d3b00e4, e05147608, c1dc62dd7.

**Files:** Modify `src/kitty.rs` (one store per screen: primary and alternate), `src/screen.rs:402` (ED 2, ED 3, RIS, scroll, fold, width change), `src/restore_state.rs` (saved with session). Test: `src/screen.rs`, `src/kitty.rs`.

- [ ] **Step 1: Write the failing tests.** `alt_screen_has_its_own_kitty_store`, `ed2_clears_visible_kitty_images`, `ed3_clips_scrollback_images`, `ris_clears_all_kitty_images`, `scroll_moves_placements`, `fold_hides_and_unfold_shows_images`, `width_change_keeps_placement`, `image_survives_cursor_up_after_prompt`, `kitty_images_restore_with_session`.
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test alt_screen_has_its_own ed2_clears ed3_clips ris_clears scroll_moves fold_hides width_change_keeps image_survives kitty_images_restore`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** on all three OSes and draw-bench. Expected: PASS.
- [ ] **Step 5: Commit** `kitty images follow the screen (iTerm2 <shas>)`.

# Wave D: tabs, windows, API, browser

### Task D1: Multi-tab selection

Ports 98069181d, 762b87a65, e3afd67a2, 68c08a6cd, 942683520, 6a79cb906, f63a8bd6d.

**Files:** Modify `src/tab_layout.rs:2517` (`press_selects`), `src/tab_menu.rs:149` (`tab_menu` acts on the selection), `src/tab_drag.rs:578`, `src/tab_bar_order.rs`. Test: same files.

**Interfaces:** Produces `TabCtx.selected: Vec<TabId>`; every tab menu action takes the whole selection when the clicked tab is in it, else only the clicked tab.

- [ ] **Step 1: Write the failing tests.** `shortcut_click_toggles_tab_selection` (Cmd on macOS, Ctrl on Windows and Linux, per the Shortcut key map). `menu_acts_on_all_selected_tabs`. `menu_on_selection_skips_closed_tabs`. `dragging_a_selected_tab_moves_the_selection`. `collapsed_group_stays_closed_on_move`. `closing_in_status_sorted_bar_picks_the_neighbor`.
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test shortcut_click_toggles menu_acts_on_all menu_on_selection dragging_a_selected collapsed_group_stays closing_in_status`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** on all three OSes. Expected: PASS.
- [ ] **Step 5: Commit** `Multi-tab selection with the Shortcut key, menus and drags act on it (iTerm2 <shas>)`.

### Task D2: Vertical tab bar Group By and Sort By

Ports 4838e5ab2.

**Files:** Modify `src/tab_bar_order.rs:31-36` (split `TabBarOrder` into `TabGroupBy { None, Status, Directory }` and `TabSortBy { Manual, Name, RecentlyUsed, LastOutput, CreationTime, UnreadFirst }` plus `reversed: bool`), `src/tab_layout.rs:2474`, settings key per upstream. Test: `src/tab_bar_order.rs`.

- [ ] **Step 1: Write the failing tests.** `old_vertical_order_ints_still_load` (1.1.19 values 0, 1, 2 map to Manual, Group By Status, Group By Directory). `sort_by_name_reverses_on_second_click`. `pinned_tabs_stay_first_in_every_sort`. `unread_first_sorts_unread_above_read`.
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test tab_bar_order::tests`. Expected: FAIL on the new tests.
- [ ] **Step 3: Implement** with upstream menu wording.
- [ ] **Step 4: Run** on all three OSes. Expected: PASS.
- [ ] **Step 5: Commit** `Vertical tab bar Group By and Sort By (iTerm2 4838e5ab2)`.

### Task D3: Window > Arrange Windows > Cascade Windows

Ports 857e6facc.

**Files:** Modify `src/placement.rs` (beside `arrange_horizontally` at `:190`), `src/app/windows_ui.rs:2592`, `schema/menus.toml` (then `scripts/gen-menus.py`). Test: `src/placement.rs`.

**Interfaces:** Produces `placement::cascade(work: Rect, windows: &[Rect], step: (f32, f32)) -> Vec<Rect>`.

- [ ] **Step 1: Write the failing tests.** `cascade_staggers_from_top_left_same_size`, `cascade_wraps_inside_the_work_area`. In `windows_ui`: `cascade_skips_fullscreen_locked_hotkey_and_edge_windows`.
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test cascade`. Expected: FAIL.
- [ ] **Step 3: Implement** with upstream's step and the menu item text.
- [ ] **Step 4: Run** on all three OSes. Expected: PASS.
- [ ] **Step 5: Commit** `Cascade Windows (iTerm2 857e6facc)`.

### Task D4: Global Search over workgroup peers; LLM off hides all AI; API profile_guid

Ports 3095d1d69, 98339d24f, eb1658e3c.

**Files:** Modify `src/app/find_ui.rs:1162-1183` (also search peers; reveal with `reveal_as_peer` at `:1209`), `src/ai_gate.rs` plus every AI menu item, tip and offer (grep `engage_ai`, `explain_ai`, `claude_items`, tips in `src/tips*`), `src/api_create.rs:39` and the CreateTab/SplitPane handlers. Test: same files.

**Interfaces:** Produces `ai_gate::llm_allowed(g: &Globals) -> bool` used by every AI surface.

- [ ] **Step 1: Write the failing tests.** `global_search_finds_text_in_a_hidden_peer`. `llm_off_hides_every_ai_menu_item` (walk the built menu: no item whose selector is in the AI list is visible). `llm_off_closes_ai_chat_windows`. `create_tab_uses_profile_guid`, `split_pane_uses_profile_guid`, `unknown_profile_guid_is_an_error` (upstream error code).
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test global_search_finds llm_off create_tab_uses split_pane_uses unknown_profile_guid`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** on all three OSes. Expected: PASS.
- [ ] **Step 5: Commit** `Global Search over peers, LLM setting hides AI, API profile_guid (iTerm2 3095d1d69 98339d24f eb1658e3c)`.

### Task D5: Python API several sub-selections

Closes inventory 03:746.

**Files:** Modify the API selection handlers (`src/api_misc.rs`, `src/api_pb.rs` types), the selection model (a list of ranges kept beside alacritty's single selection). Test: `src/api_misc.rs`.

**Interfaces:** Produces `SelectionSet { ranges: Vec<(Range, SelectionMode)> }` with `SelectionMode::{Character, Word, Smart, Line, WholeLine, Box}`.

- [ ] **Step 1: Write the failing tests.** `set_selection_with_two_ranges_reads_back_two`, `word_mode_reads_back_as_word`, `copy_joins_sub_selections_with_newlines` (upstream join rule).
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test set_selection_with_two word_mode_reads copy_joins_sub`. Expected: FAIL.
- [ ] **Step 3: Implement**; the first range drives the visible alacritty selection, the rest draw as extra highlight rects.
- [ ] **Step 4: Run** on all three OSes. Expected: PASS.
- [ ] **Step 5: Commit** `Python API: several sub-selections and their modes`.

### Task D6: "Open in Termurion?" shows the link, Copy URL, Open With... (TWEAKS 11)

Owner request 2026-12-15 (`docs/TWEAKS.md` item 11).

**Files:** Modify `src/browser.rs:1507` (`open_link_spec`), `src/app/browser_app.rs:1856` (`open_link_answered`), `src/app/scripts_alerts.rs:95` (Cancel index moves). Create `src/browser_list.rs` (pure: parse and dedupe), `src/platform/windows/browsers.rs` (`HKLM` and `HKCU\Software\Clients\StartMenuInternet`), `src/platform/macos/browsers.rs` (`LSCopyApplicationURLsForURL` for https), `src/platform/linux/browsers.rs` (`.desktop` files with `x-scheme-handler/https` from XDG data dirs, through `localfs`). Test: `src/browser.rs`, `src/browser_list.rs`, `src/app/browser_app.rs`.

**Interfaces:** Produces `browser_list::Browser { name: String, launch: Launch }`, `platform::browsers::installed() -> Result<Vec<Browser>, Unsupported>`, `platform::browsers::open_with(b: &Browser, url: &str) -> Result<(), String>`. Buttons in order: Use Default Browser (0), Open in Termurion (1), Copy URL (2), Open With... (3), Cancel (4). Remembered: 0 and 1 only.

- [ ] **Step 1: Write the failing tests.** `open_link_text_shows_the_link` (the text ends with the URL, middle-shortened past 80 chars). `copy_url_copies_and_opens_nothing`. `copy_url_works_after_the_pane_closes`. `copy_url_and_open_with_are_never_remembered`. `open_with_lists_installed_browsers` (fake platform list of 3, deduped by launch target). `open_with_goes_through_web_link` (a link with credentials or a control char is refused before any browser gets it). `open_with_a_missing_browser_reports_it`. Update the existing `assert_eq!(o.labels, ...)` at `src/browser.rs:2592` to the five labels and cancel index 4.
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test open_link copy_url open_with browser_list`. Expected: FAIL.
- [ ] **Step 3: Implement.** Open With shows a small list popup (the existing `list_popup_ui.rs`), not a second dialog.
- [ ] **Step 4: Run** on all three OSes; then a hand check on each OS with two browsers installed.
- [ ] **Step 5: Commit** `Open in Termurion: show the link, Copy URL, Open With`. Move TWEAKS item 11 to Done with the commit.

### Task D7: Browser pane correctness (non-security)

Ports 2bc844723, 1b7b50018, 476467213, b60b56916, db075165a, 7b6360b1e, 32127a1f9, 7383bf467, 9a61dea7c. Closes inventory 03:754 (filter greying). Rebase on the 1.1.20 bridge security commits first.

**Files:** `resources/browser/notification-bridge.js`, `geolocation-bridge.js` (ids, iframes, banner life, WHATWG details only), `src/browser_perms.rs`, `src/app/browser_perms_app.rs`, `src/browser_keys.rs`, `src/tab_switcher.rs`, the Filter path for browser panes. Test: same files plus the JS harness used in Wave G 1.1.19.

- [ ] **Step 1: Write the failing tests.** `notification_ids_are_per_frame_and_tab`, `iframe_notifications_are_delivered`, `banner_stays_until_cleared`, `notification_click_reveals_the_session`, `control_tab_switcher_stays_open_in_browser`, `filter_greys_a_browser_pane` (or reports it is unavailable for that engine).
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test notification_ids iframe_notifications banner_stays notification_click control_tab_switcher filter_greys`. Expected: FAIL.
- [ ] **Step 3: Implement** on all three engines.
- [ ] **Step 4: Run** on all three OSes. Expected: PASS.
- [ ] **Step 5: Commit** `Browser notifications, location and Control-Tab correctness (iTerm2 <shas>)`.

### Task D8: "Reset to <default>" on Settings text fields

Ports 97a204edb, f161880a6, d35b3de3b.

**Files:** The shared Settings text-field widget in `src/settings_*.rs` (find the helper that draws text rows), the terminal type combo. Reuse the label pattern of `src/tab_content_ui.rs:756`. Test: the widget's module.

- [ ] **Step 1: Write the failing test** `text_field_context_menu_offers_reset_to_default` (label `Reset to <default value>` per upstream; picking it writes the schema default).
- [ ] **Step 2: Run.** Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** on all three OSes. Expected: PASS.
- [ ] **Step 5: Commit** `Settings text fields: Reset to default (iTerm2 97a204edb f161880a6 d35b3de3b)`.

**Wave D checkpoint.**

# Wave E: macOS and Unix platform gaps

### Task E1: Secure Keyboard Entry on macOS

Reopens inventory 02:661, 02:938, 03:25.

**Files:** Create `src/platform/macos/secure_input.rs` (`EnableSecureEventInput`, `DisableSecureEventInput`, `IsSecureEventInputEnabled` via Carbon); Windows and Linux report `Unsupported`. Modify `src/commands.rs:106` (`toggleSecureInput:` becomes Done on macOS), the menu check state, iTerm2's keys (`Secure Input`, the warning and the indicator) in `schema/global.toml`. Test: `src/commands.rs`, `src/platform/macos/secure_input.rs`.

**Interfaces:** Produces `platform::secure_input::{set(on: bool) -> Result<(), Unsupported>, active() -> bool}`.

- [ ] **Step 1: Write the failing tests.** `secure_input_menu_is_done_on_macos_only`. `secure_input_follows_the_setting_on_focus` (model: on when Termurion is front and the setting is on; off when it loses focus, as iTerm2). `secure_input_warning_text_matches_upstream`.
- [ ] **Step 2: Run** `scripts/check-unix --mac-only --test secure_input`. Expected: FAIL.
- [ ] **Step 3: Implement**, including the Edit menu check mark and the indicator.
- [ ] **Step 4: Run** on all three OSes; hand check on the Mac: with it on, another app's key logger test (`ioreg -l -w 0 | grep SecureInput`) shows Termurion's pid.
- [ ] **Step 5: Commit** `Secure Keyboard Entry on macOS`.

### Task E2: Status bar meters on macOS and Linux

Leftovers item 1.

**Files:** Split `src/platform/unix/metrics.rs` into `src/platform/macos/metrics.rs` (`host_processor_info` ticks, `host_statistics64` memory, `getifaddrs` `if_data` counters, IOKit `IOPSCopyPowerSourcesInfo`) and `src/platform/linux/metrics.rs` (`/proc/stat`, `/proc/meminfo`, `/proc/net/dev`, `/sys/class/power_supply/*`, all through `localfs`). Keep the `Samplers` trait at `src/statusbar_metrics.rs:430`. Test: parsers in each file with fixture text.

**Interfaces:** Each file provides `pub struct SystemSamplers` implementing `Samplers` and `pub fn has_battery() -> bool`. Linux parsers are pure: `parse_proc_stat(&str) -> Option<CpuTicks>`, `parse_meminfo(&str) -> Option<(u64, u64)>`, `parse_net_dev(&str, exclude_tunnels: bool) -> Option<NetCounters>`, `parse_power_supply(dir_entries) -> Option<PowerState>`.

- [ ] **Step 1: Write the failing tests.** `proc_stat_parses_total_ticks`, `meminfo_parses_total_and_available`, `net_dev_excludes_tun_and_wg_when_asked`, `power_supply_reads_battery_percent_and_ac`, `meters_report_missing_proc_files` (a missing file gives None and one log line). macOS: `macos_samplers_return_values` (runs on the VM).
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test proc_stat meminfo net_dev power_supply meters_report` and `scripts/check-unix --mac-only --test macos_samplers`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** on all three OSes; hand check the CPU, memory, network and battery meters on the Mac and Linux.
- [ ] **Step 5: Commit** `Status bar machine meters on macOS and Linux`.

### Task E3: URL scheme registration on macOS and Linux

Closes inventory 01:42.

**Files:** Modify `src/url_schemes.rs:339-371` (`register_and_bind`, `NoRegistry`); add `SchemeRegistry` impls in `src/platform/macos/` (`LSSetDefaultHandlerForURLScheme` plus `CFBundleURLTypes` in the bundle from `scripts/mac-bundle`) and `src/platform/linux/` (`xdg-mime default termurion.desktop x-scheme-handler/<scheme>`, MimeType line in the AppImage `.desktop`). Test: `src/url_schemes.rs`.

- [ ] **Step 1: Write the failing tests.** `macos_registry_calls_launch_services` (fake), `linux_registry_runs_xdg_mime` (fake runner sees the exact argv), `scheme_registration_reports_missing_xdg_mime`.
- [ ] **Step 2: Run.** Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** on all three OSes; hand check `open ssh://host` on the Mac and `xdg-open ssh://host` on Linux.
- [ ] **Step 5: Commit** `URL scheme registration on macOS and Linux`.

### Task E4: Blur on macOS and KDE

Closes inventory 01:192.

**Files:** Modify `src/platform/unix/display.rs:33` (`set_blur`): macOS uses `CGSSetWindowBackgroundBlurRadius` with the profile radius (as iTerm2); Linux sets `_KDE_NET_WM_BLUR_BEHIND_REGION` on X11 and the `org_kde_kwin_blur` protocol on KDE Wayland, else Unsupported. Test: `src/platform/unix/display.rs`.

**Interfaces:** Changes to `set_blur(window: isize, on: bool, radius: f32) -> bool`; update callers.

- [ ] **Step 1: Write the failing tests.** `blur_radius_passes_through_on_macos` (fake), `blur_reports_unsupported_compositor`.
- [ ] **Step 2: Run.** Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** on all three OSes and draw-bench on macOS; hand check on the Mac.
- [ ] **Step 5: Commit** `Window blur on macOS and KDE`.

### Task E5: macOS window behavior: restoration setting, open in background, proxy icon, native full screen, Reveal alternate

Closes inventory 02:16, 02:472, 03:250; reopens 02:211, 02:133.

**Files:** `src/platform/macos/window.rs`, `src/platform/unix/shell_open.rs:61-93` (macOS `open -g` when `background`), the restoration policy reader, the Scripts menu builder (muda plus objc2 `setAlternate:` for the Reveal item), the title bar represented file (`setRepresentedURL:` from the session's directory when the profile asks), native full screen (`toggleFullScreen:` when `UseLionStyleFullscreen` is on). Test: pure parts in each module.

- [ ] **Step 1: Write the failing tests.** `restoration_policy_0_reads_nsquitalwayskeepswindows`, `open_url_in_background_passes_g`, `reveal_is_the_option_alternate_of_run`, `proxy_icon_follows_the_session_directory`, `lion_fullscreen_setting_picks_native`.
- [ ] **Step 2: Run** `scripts/check-unix --mac-only --test restoration_policy open_url_in_background reveal_is proxy_icon lion_fullscreen`. Expected: FAIL.
- [ ] **Step 3: Implement.** Windows and Linux keep their current rows (rulings).
- [ ] **Step 4: Run** on all three OSes; hand check each on the Mac.
- [ ] **Step 5: Commit** `macOS: system restoration setting, background open, proxy icon, native full screen, Reveal alternate`.

### Task E6: macOS input: Services, Esc feedback, gestures, fn key, double-tap hotkeys

Reopens inventory 03:21, 02:715, 02:720, 02:313-315, 02:450, 02:503-508, 01:298, 02:328; leftovers item 7.

**Files:** `src/platform/macos/` (Services: `NSApp.servicesMenu` plus `validRequestorForSendType:` on the terminal view; gestures: `NSEvent` pressure and swipe from the view key path at `Cargo.toml:104`; fn: `NSEventModifierFlagFunction`; Esc feedback: `NSHapticFeedbackManager`, `NSBeep`, a flash), `src/platform/macos/hotkey.rs` (double tap via an `NSEvent` flags-changed monitor, Input Monitoring prompt), Linux double tap via XInput2 raw events on X11, Unsupported on Wayland. Test: pure state machines (`src/doubletap.rs` already exists).

- [ ] **Step 1: Write the failing tests.** `services_send_selection_as_text`, `esc_feedback_follows_the_three_settings`, `three_finger_tap_runs_the_pointer_action`, `force_touch_runs_the_pointer_action`, `fn_remap_follows_the_setting`, `double_tap_fires_on_macos_monitor_events`, `double_tap_reports_wayland`.
- [ ] **Step 2: Run** `scripts/check-unix --mac-only --test services_send esc_feedback three_finger force_touch fn_remap double_tap` and the Linux filter. Expected: FAIL.
- [ ] **Step 3: Implement.** If winit cannot see a needed event, add the minimal hook in the vendored winit and record it in its patch list.
- [ ] **Step 4: Run** on all three OSes; hand check on the Mac trackpad.
- [ ] **Step 5: Commit** `macOS: Services, Esc feedback, gestures, fn key; double-tap hotkeys on macOS and X11`.

### Task E7: Unix process and dialog leftovers

Leftovers items 8, 9, 11, 12, 13, 15; inventory 01:45.

**Files:** `src/platform/unix/proc.rs:667` (`command_for_line`: `$SHELL -c` with the login shell from `login_shell` at `pty.rs:912`), the profile "Run command in login shell" key on Unix (wrap the custom command with `-l`), `src/platform/unix/dialog.rs:89` (`choose_color`: `NSColorPanel` on macOS, `zenity --color-selection` on Linux), the zenity fallback text, `src/platform/unix/clock.rs:12` (`beep`: `NSBeep` on macOS, the bell player path on Linux), `src/platform/unix/clipboard.rs:25` (RTF: `public.rtf` pasteboard type on macOS, `text/rtf` target on Linux), `src/platform/unix/tcp_owner.rs:14-21` (`/proc/net/tcp*` plus `/proc/*/fd` on Linux, `proc_pidfdinfo` on macOS). Test: each file.

- [ ] **Step 1: Write the failing tests.** `command_for_line_uses_the_login_shell`, `run_command_in_login_shell_wraps_custom_command`, `choose_color_runs_zenity_with_initial`, `beep_uses_the_bell_player`, `copy_with_styles_offers_rtf`, `tcp_rows_parse_proc_net_tcp`.
- [ ] **Step 2: Run.** Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** on all three OSes.
- [ ] **Step 5: Commit** `Unix: Run Command shell, login-shell wrap, color dialog, beep, RTF copy, TCP owner lookup`.

### Task E8: Hotkey fade on Windows; Wave G deferred minors

Inventory 01:309 and 03:706; leftovers item 20.

**Files:** `src/hotkey_motion.rs:105` (`FADE_LAYERED`), `crates/web-gtk/ext/src/lib.rs` (`catch_unwind` around every `extern "C"` callback), `crates/web-gtk/src/view.rs` (open the print temp PDF with `O_NOFOLLOW`), the rest of `.superpowers/sdd/2026-12-09-v1.1.18-wave-g/progress.md` deferred list (check each; fix the ones still absent; list them in the report). Test: same files.

- [ ] **Step 1: Write the failing tests.** `ext_callbacks_catch_panics`, `print_temp_pdf_refuses_a_symlink`, and `fade_layered_is_on` after the owner's desktop check on an Intel and an NVIDIA Windows machine (controller asks; if he declines, the row stays partial and the test is not added).
- [ ] **Step 2: Run.** Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** on all three OSes.
- [ ] **Step 5: Commit** `Hotkey layered fade on Windows; Wave G deferred minors`.

**Wave E checkpoint:** hand checks on the Mac recorded in `docs/port/unix-test-gaps.md`.

# Wave F: large items, each with a done-line

### Task F1: Screen reader bridge on macOS and Linux

Closes inventory 03:903; leftovers item 10.

**Done-line:** VoiceOver on macOS and Orca on Linux (AT-SPI) read the focused pane's visible text, the cursor line on change, and the tab and pane titles; a pane lock is announced. Nothing more in this task.

**Files:** Split `src/platform/unix/a11y.rs` into `src/platform/macos/a11y.rs` (`NSAccessibilityElement` per pane, role text area) and `src/platform/linux/a11y.rs` (the `accesskit` crate with its Unix adapter, or `atspi` directly; pick `accesskit` if it also covers macOS and use it for both). Reuse the Windows UIA text model (`uia_win.rs`) as the pure source of text and ranges, moved to a shared `src/a11y_text.rs`.

**Interfaces:** Produces `a11y_text::PaneText { lines: Vec<String>, cursor: (usize, usize), title: String, locked: bool }` and `platform::a11y::publish(pane: PaneId, t: &PaneText)`.

- [ ] **Step 1: Write the failing tests.** `pane_text_matches_the_visible_grid`, `cursor_line_change_is_announced_once`, `locked_pane_label_matches_upstream`.
- [ ] **Step 2: Run.** Expected: FAIL.
- [ ] **Step 3: Implement**; keep idle CPU unchanged (publish only on change, coalesced to 100 ms).
- [ ] **Step 4: Run** on all three OSes and draw-bench; hand check with VoiceOver and Orca.
- [ ] **Step 5: Commit** `Screen reader bridge on macOS and Linux`.

### Task F2: kitty drag and drop full tier

Closes inventory 03:435.

**Done-line:** OSC 72 offers, drags out to the desktop, and directory handles (`t=r:Y=`) work locally on all three OSes, matching kitty's protocol doc as upstream implements it at `e91d51295`. The SSH tier and drag-move reports stay out (winit limit, ruling).

**Files:** `src/kitty_dnd.rs` (`:301`, `:732`), the drag source per OS in `src/platform/`. Test: `src/kitty_dnd.rs`.

- [ ] **Step 1: Write the failing tests.** `directory_handle_lists_entries` (through `localfs`), `offer_is_answered_per_spec`, `drag_out_writes_the_file_to_the_drop_target` (fake platform).
- [ ] **Step 2: Run.** Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** on all three OSes; hand check a drag out on each OS.
- [ ] **Step 5: Commit** `kitty drag and drop: offers, drags out, directory handles`.

### Task F3: Natural-width complex scripts

Ports 89ed9c888, 4059f0fa9, 00d501628, 33ea85c75, 6d7dafcb5, 2ac0efa2e, 944ac95c8 and the rest of that group (list them in the commit).

**Done-line:** behind upstream's setting (same key, default off), shaped Indic and other complex-script words draw at their natural width, and click, selection, cursor and bidi mouse hit testing follow the drawn glyphs. With the setting off, rendering and benchmarks are unchanged.

**Files:** `src/render.rs`, `src/bidi.rs`, `src/bidi_mirror.rs`, the shaped-word cache. Test: `src/render.rs`, `src/bidi.rs`.

- [ ] **Step 1: Write the failing tests.** `devanagari_word_draws_at_natural_width`, `click_maps_to_the_drawn_glyph`, `selection_covers_whole_clusters`, `setting_off_is_byte_identical_scene`.
- [ ] **Step 2: Run.** Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** on all three OSes and all three draw-bench scripts with the setting off and on.
- [ ] **Step 5: Commit** `Natural-width complex scripts behind upstream's setting (iTerm2 <shas>)`.

### Task F9: Leftovers from the 1.1.20 security review

**Files:** `src/platform/macos/browser/perms.rs:620-635,1190`, `resources/browser/mute-audio.js`, `src/screen.rs:2016`, `tests/webkit_probe.rs`, `src/dlog.rs` tests.

- [ ] **Step 1:** Unmute reaches a late-installed page restored from the back-forward cache: on `set_muted(false)` with `!may_call_audio`, inject a late copy with a fresh one-shot secret, then unmute. Probe: permissions off, mute late, navigate away, go back, unmute, page plays.
- [ ] **Step 2:** A page with a late copy shows the audio indicator after permissions are turned on mid-page (accept `play`/`audioContextCreated` once a fresh one-shot is installed, or re-install on the permission change). Moot, not done: permissions are set only at view creation and every production view starts with them on, so no mid-page change exists.
- [ ] **Step 3:** Copy capture keeps a given-back ESC that is followed by `ESC _` (`ESC` held in an APC, then `ESC _...`): test in the copy-capture tests.
- [ ] **Step 4:** Tests that the one-shot secret is refused a second time and refused for `play`.
- [ ] **Step 5:** Fix the flaky 50 ms timing test `send_never_blocks_when_helper_stalls` (failed in 2 of 4 full Linux runs under load during 1.1.20, passes alone): wait on a signal, not a fixed time.
- [ ] **Step 6:** On macOS a plain quit of Termurion was undone: the host relaunched the app (seen 2026-12-16 while installing 1.1.20 on the work Mac). Find why the host restarts an app that quit on purpose, fix it, and add a test.
- [ ] **Step 7: Commit** `fix: 1.1.20 review leftovers (mute after cache restore, copy capture ESC, one-shot tests, flaky stall test)`.

# Wave G: docs, triage, release

### Task G1: Parity docs and the 2026-12-15 triage file

**Files:** `docs/parity/01..03-*.md`, `docs/parity/00-roadmap.md` (table and the 1.1.21 paragraph), `src/parity_audit.rs`, `src/commands.rs` (n/a reasons that name Windows only), `src/pointer.rs:61` (Quick Look status string), create `docs/port/iterm2-upstream-2026-12-15.md` (window `c9b64756b..e91d51295`, 442 commits, classes, what landed in 1.1.20 and 1.1.21, sync point `e91d51295`).

- [ ] **Step 1:** Fix the STALE rows (01:43, 01:44, 02:452, 02:492, 03:387, 03:488, 03:491, 03:883) and 03:76 to `have` with evidence. Mark Hide Others and Show All (03:23, 03:24) `have` on macOS (`HAS_APP_HIDING` is true in `src/platform/macos/app_events.rs:15`). Reword 02:717 (useOpenDirectory), 03:854, 01:311, 03:397, 03:758 per the inventory report. Mark every row this plan closed.
- [ ] **Step 2:** Run `scripts/check-unix --linux-only --test parity_audit`. Expected: PASS with the new counts; update the 00 table to match.
- [ ] **Step 3:** Write the triage file.
- [ ] **Step 4: Commit** `Parity docs for 1.1.21 and upstream triage through e91d51295`.

### Task G2: Release 1.1.21 (controller)

- [ ] Full suites on all three OSes, all three draw-bench scripts against 1.1.19, `scripts/cfg-audit`, `scripts/unix-gui-check`.
- [ ] Bump to 1.1.21, update `docs/FIXES.md` and the help pages, tag, build and publish for all three OSes, install on every host the release rule names, and record it in `.superpowers/HANDOFF.md`.

---

## Not in this plan

| Item | Reason |
|---|---|
| All 1.1.20 security items (see Global Constraints), plus the Unix open-judge gaps (writable ancestor, macOS ACLs, alias ignore list) | Security plan 1.1.20 |
| P3 profile colors (02:676) | Owner ruling in Wave F of 1.1.18: clip to sRGB |
| Wayland global hotkeys, hotkey window, virtual desktops, Lock Location | No Wayland protocol (design non-goal) |
| Move a window to a specific macOS Space | Owner ruling: public AppKit only |
| Linux browser extensions, Linux in-page IME preedit | WebKitGTK has no WebExtensions; IME ruled out for 1.1.19 |
| Block mark and Button mark, StealFocus remember, OpenURL schemes, Touch Bar labels, it2check on Windows | Rulings m13y2-10, security, hardware gone, ConPTY |
| Print rows with inline images (03:78-80) | Ruling m13y2 Task 10; recheck whether macOS and Linux print paths can draw images, file a new task if so |
| bootstrapDaemon (02:877), disclaimChildren and usePosixSpawn (02:1119-1120), Cocoa text input work-arounds (02:1071-1126) | No reported bug; macOS launchd daemon is L with no user ask. Reopen on a report |
| dockIconTogglesWindow and hotkeyWindowFloatsAboveOtherWindows (02:696-697) | Check during E5 hand check; open a task only if the Mac behaves differently from iTerm2 |
| Smart Selection log to Console.app (03:952) | Low value |
| tmux 3.9 by-name keys | Waits for tmux 3.9 |
| Live HDR checks and probe-desktop runs | Need the owner's hardware; tracked in HANDOFF |
| Upstream 3faac4e17, 6253bac39 | Docs and a Python typo |
