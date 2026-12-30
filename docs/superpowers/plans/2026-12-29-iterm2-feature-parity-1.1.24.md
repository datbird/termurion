# iTerm2 Feature and Bug Fix Parity (1.1.24) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Termurion 1.1.24 has every applicable non-security iTerm2 change from `e91d51295` through `d54edaaf6` (2026-12-15 to 2026-12-28), plus the two natural-width commits left open by 1.1.21 (`689f9ab4b`, `d3d3ee714`), on Windows, macOS and Linux.

**Architecture:** Seven waves, each leaving `main` green and releasable: A small fixes batched by shape, B tmux integration, C kitty animation (wiring the 1.1.23 frame model), D tabs, windows and tools, E shell integration and SSH, F the four large items, G docs and release. Pure logic goes in the existing model modules with unit tests; OS pieces go behind `src/platform/` with the `platform::Unsupported` text where an OS cannot do it.

**Tech Stack:** Rust 2024; egui 0.36; winit 0.30 (vendored); vendored `alacritty_terminal`, `vte`, `cosmic-text`; objc2 on macOS; muda menus; prost 0.14 for the API; the bundled shell integration scripts under `resources/ssh/shell_integration/`.

**Spec:** `docs/port/iterm2-upstream-2026-12-29.md` (every item marked F, its OS parity matrix and its corrections). Upstream source: `target/iterm2-upstream`. Wording sources, in order: the commit's own `defaultValue:` and xib titles, `xcstrings/Localizable.xcstrings`, `sources/Settings/iTermAdvancedSettingsModel.m`, `docs/notes-3.7.txt`. Read each named commit with `git -c gc.auto=0 -C target/iterm2-upstream show <sha>` before coding its task; never `git gc`, `repack` or `git log -S` there.

## Global Constraints

- Release: 1.1.24, a patch bump from 1.1.23. The security plan (`docs/superpowers/plans/2026-12-29-iterm2-security-parity-1.1.23.md`) ships first. Do not change in this plan the rules it set: the trust gates in `src/marks.rs` and `src/ssh_hook.rs`, `ssh_hook_expect`, `ssh_secret` bind and claim, kitty file media (`read_media`, `read_open`, `file_keys_allowed`), the limits and error texts in `src/kitty_anim.rs`, and the rules of `src/clone_state.rs`. Tasks C1 and F2 build on those modules; they consume them and add no way around them. Task E2 may change the log filter in `src/session_log.rs` and where it is seeded, as its text says. Order: E2 lands before F2, because the 1.1.23 filter does not recognize a `CloneState` report cut across SSH framer blocks in the raw stream.
- Exact iTerm2 wording and defaults decide on all three OSes ("iTerm2" becomes "Termurion"; "this Mac" stays on macOS and becomes "this computer" on Windows and Linux; other Mac words go through `ui_labels::mac_words`). The iTerm2 default decides when behavior differs, except where a Termurion performance upgrade is kept.
- Every feature works on Windows, macOS and Linux, or shows and logs "<feature> is not available on <OS> yet" through `platform::Unsupported`, with the reason from the spec's OS parity matrix in the task and the setting's help text.
- `localfs` path judge: every filesystem probe goes through `src/localfs.rs` (`every_path_probe_goes_through_the_judge` must stay green).
- `scripts/cfg-audit` stays clean: no `#[cfg(windows)]` or `#[cfg(not(windows))]` outside `src/platform/`, `src/lib.rs`, `src/bin/`, `build.rs`, `Cargo.toml`, `*_win.rs`.
- A new per-window `App` field goes in `App::swap_live`. A new overlay calls `gpu.scene.invalidate()`.
- Performance gate after any task that touches rendering, parsing or watchers: `scripts/draw-bench` (macOS), `scripts/draw-bench-linux`, `scripts/draw-bench-win.ps1`. No regression against the 1.1.23 numbers in `.superpowers/HANDOFF.md`.
- Vendored crate changes are recorded in that crate's `TERMURION-PATCHES.md`.
- Settings: a new setting is a row in `schema/global.toml` or `schema/profile.toml` with iTerm2's key, label, default and help; it lands in the same task as its behavior. A moved or replaced setting keeps reading the old saved value.
- Commit subjects name the upstream commits and end `(iTerm2 <sha> ...)`. No em dashes, no emoji, anywhere. Short human comments only where the why is not obvious. No host or user names, no AI attribution or `Co-Authored-By` lines in commits, tags or PRs (public repo).
- If a task's first test passes on main before any change, the behavior was already there: keep the test, say so in the task report, go on. Never weaken a test.
- Patch version bumps only. Implementers do not push, bump the version, edit `docs/FIXES.md` or release; the controller does at each wave checkpoint and at G2.
- Tests: Linux `scripts/check-unix --linux-only --test [FILTER]`; macOS `scripts/check-unix --mac-only --test [FILTER]`; Windows `scripts/xt test --lib -- [FILTER]` (never two `scripts/xt` at once). Every task's last test step runs all three with the task's filters. `check-unix` runs under its memory cap, one suite at a time; full Linux runs split render and non-render. Known failures are the 1.1.23 baselines in `.superpowers/HANDOFF.md`.
- Long runs: never end a turn waiting on a background signal. Log to a file that ends with an `EXIT=` line and wait in the foreground in `timeout 540 ... until grep -q ^EXIT=` chunks.
- Work on main. One commit per Commit step.

## Review Focus

1. **A user with the old settings saved** (`HTMLTabTitles = true`, `NaturalWidthComplexScripts` under Advanced, `LeftTabBarWidth` set while windows are open): settings load, nothing is lost, the new rules apply. Tests: D2 `checked_html_titles_becomes_mode_html`, `out_of_range_mode_is_plain_text`; F3 `natural_width_value_survives_the_move`; A4 `left_tab_bar_width_reaches_open_windows`.
2. **psmux on Windows**, which reports tmux 3.4 and refuses several tmux commands: attach still works and windows keep their sizes. Test: B1 `psmux_keeps_the_old_attach_path` (unless the live check shows psmux takes `refresh-client -C @W:WxH`).
3. **The thing a drag or menu acts on changes under it** (a sorted bar re-sorts mid-drag, the source session of a Clone closes before the clone opens, a tmux window closes while the initial windows open): the action uses what was there when it began, skips what is gone, and never acts on whatever is now current. Tests: D1 `sorted_bar_keeps_its_display_order_during_a_drag`, F2 `clone_of_a_closed_session_reports_it`, B1 `window_closed_during_attach_is_skipped`.
4. **A kitty animation nobody looks at** (in a hidden tab, scrolled off, or a gapless loop): it costs no CPU and no refreshes, and resumes at the right frame when drawn again. Tests: C1 `hidden_animation_schedules_no_refresh`, `gapless_loop_never_runs_the_active_cadence`.
5. **Copy Special over a selection that has no prompt marks, or a box selection, or a program that drew over its command**: the items that need prompts are disabled, and the copied command is the cells as shown. Tests: F1 `prompt_items_disabled_without_prompt_marks`, `copied_command_is_the_cells_not_the_recorded_text`.

---

## File Structure (main touch points)

- Wave A: `src/user_actions.rs`, `src/snippets.rs`, `src/cc_status.rs`, `resources/ai/ai-models.json`, `dist/downloads/ai/manifest.json`, `src/ai_catalog.rs`, `src/settings_search.rs`; `crates/vte/src/lib.rs`, `crates/vte/src/ansi.rs`, `src/osc.rs`, `src/osc1337.rs`; `src/ssh_jumps.rs`, `src/util_it2ssh.rs`, `resources/ssh/it2ssh`, `src/profile.rs`; `proto/api.proto`, `src/api_pb.rs`, `src/script_statusbar.rs`, `src/app/api_requests.rs`, `src/app/workgroup_app.rs`, `src/settings_triggers.rs`, `src/app/mod.rs`, `src/app/windows_ui.rs`.
- Wave B: `src/tmux_controller.rs`, `src/tmux_state.rs`, `src/tmux_windows.rs`, `src/app/tmux_tabs_ui.rs`, `src/app/restore_ui.rs`, `src/app/pane_title_ui.rs`, `src/screen.rs` (scrolled-lines count); create `src/tmux_scrolled.rs`.
- Wave C: `src/kitty.rs`, `src/kitty_anim.rs` (consumed), `src/images.rs`, `src/render.rs`, `src/scene.rs`, the pane refresh cadence (`src/app/mod.rs`); create `src/anim_refresh.rs`.
- Wave D: `src/tab_drag.rs`, `src/app/tab_drag_ui.rs`, `src/tab_bar_order.rs`, `src/api_layout.rs`; `src/scene.rs` (`progress_bar`), `src/tab_layout.rs`, `src/tab_content.rs`, `src/settings_keys.rs`, `schema/global.toml`; `src/app/fonts_ui.rs`, `src/chrome.rs`; `src/platform/macos/hotkey.rs`, `src/frames.rs`; `src/toolbelt_tools.rs`, the toolbelt UI and `src/platform/*/` child window helpers.
- Wave E: `src/app/pane_nav_ui.rs`, `src/app/ssh_framer_app.rs`, `src/warnings.rs`; `src/pane.rs`, `src/ssh_hook.rs`, `src/session_log.rs`; `resources/ssh/shell_integration/*`, `src/shell_version.rs`, the key map for Alt-arrows.
- Wave F: create `src/command_transcript.rs`; `src/styled_copy.rs`, `src/seltext.rs`, `src/cmdsel.rs`, `src/composer.rs`, `schema/menus.toml`; `src/clone_state.rs` (consumed), create `src/clone_session.rs`, `src/osc1337.rs`, `src/marks.rs`, `src/session_env.rs`, `src/host_proto.rs`, `src/bin/it2.rs`, `src/conductor_framer.rs`; `src/natural_width.rs`, `src/screen.rs` (`rule_width`), `crates/alacritty_terminal/src/term/mod.rs`; `src/scene.rs`, `src/render.rs`.
- Wave G: `docs/parity/00-roadmap.md`, `docs/port/iterm2-upstream-2026-12-29.md`, `docs/help/*.md`.

---

# Wave A: small fixes, batched by shape

### Task A1: Saved data and catalogs: wrong-typed actions and snippets, Claude Code monitors, AI catalog 8, search folding

Ports 24d1b2bec, 147861379, 8d6de11ab, c223303e1, efbae542e.

**Files:** Modify `src/user_actions.rs:33-44` (`from_json`), `src/snippets.rs` (`Snippet::from_json`, `Store::from_file_text`), `src/cc_status.rs:266` (`background_count`), `resources/ai/ai-models.json`, `dist/downloads/ai/manifest.json`, `src/ai_catalog.rs` tests (the `gpt-5-nano` reference), `src/settings_search.rs` (`words`). Test: same files.

**Interfaces:** Produces `cc_status::is_websocket_monitor(entry: &serde_json::Map<String, Value>) -> bool`; `settings_search::fold(word: &str) -> String` used for both the index and the query.

- [ ] **Step 1: Write the failing tests.**
  - `user_actions`: `wrong_typed_apply_mode_skips_the_action`, `wrong_typed_title_skips_the_action`, `numeric_string_action_reads_as_int` (`"action": "2"` reads 2, as `-intValue`), `missing_keys_keep_defaults`, `import_with_a_wrong_typed_entry_is_malformed`, `fallback_guid_index_counts_every_position`. `snippets`: the same four for `value`, `guid`, `tags` (a non-string tag skips the snippet).
  - `cc_status`: the three payload fixtures from 8d6de11ab's tests: `artifact_watch_monitors_are_not_background_tasks` (type "monitor", no command, server or tool, id `s` plus eight of 0-9a-z: not counted), `bash_monitor_still_counts` (has a command), `monitor_with_another_id_shape_still_counts`.
  - `ai_catalog`: `catalog_is_version_8`, `gpt_6_3_astra_is_first_and_recommended` (1.05M context, 128K output, efforts low through max, tiers auto, default and priority, no temperature, copied from c223303e1), `retired_models_are_gone` (gpt-5, gpt-5-mini, gpt-5-nano, o3, o3-pro, claude-sonnet-4-5).
  - `settings_search`: `accentless_query_finds_accented_label`, `sharp_s_folds_to_ss`, `fullwidth_letters_fold`.
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test "user_actions snippets cc_status ai_catalog settings_search"`. Expected: FAIL on the new tests.
- [ ] **Step 3: Implement** per the commits. Catalog: copy upstream's entry and removals; tests that looked up a removed model use `gpt-5.1` (as upstream).
- [ ] **Step 4: Run** the filters on all three OSes. Expected: PASS.
- [ ] **Step 5: Commit** `Saved actions and snippets skip wrong types, Claude Code monitors not counted, AI catalog 8, settings search folds letters (iTerm2 24d1b2bec 147861379 8d6de11ab c223303e1 efbae542e)`.

### Task A2: Emulation: non-ASCII bytes in a DCS, unknown underline styles, Fi in the feature report

Ports c7f29ab63, 691f87977 (underline part), 753be4a4e.

**Files:** Modify `crates/vte/src/lib.rs:324-344` (`advance_dcs_passthrough`), `crates/vte/src/ansi.rs:2071-2076` (`attrs_from_sgr_parameters`), `crates/vte/TERMURION-PATCHES.md`, `src/osc.rs:846-848` (DCS byte filter), `src/osc1337.rs:215` (`capabilities`) and its test `capabilities_follow_features`, `src/session_env.rs` (TERM_FEATURES uses the same string). Test: `src/osc.rs`, `src/screen.rs`, `src/osc1337.rs`.

- [ ] **Step 1: Write the failing tests** (from `VT100DCSParserTests.swift` and `SGRParsingAndReportTests.swift`):
  - `dcs_keeps_utf8_continuation_bytes`: a DCS payload holding `é` and a character whose UTF-8 has a `0x9C` continuation byte reaches the DCS handler whole and nothing after it shows as text.
  - `dcs_in_8bit_c1_mode_still_ends_at_0x9c` (non-UTF-8 encoding keeps C1 ST).
  - `sgr_4_6_and_up_is_ignored`: `CSI 4:3 m` then `CSI 4:6 m`: the cell keeps curly underline; `CSI 4 m` alone still sets single underline.
  - `capabilities_report_files_as_fi`: the string ends `HSxFi`; `term_features_report_files_as_fi`.
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test "dcs_keeps dcs_in_8bit sgr_4_6 capabilities_report term_features_report"`. Expected: FAIL.
- [ ] **Step 3: Implement.** Passthrough collects `0x80..=0xFF` when C1 controls are not recognized (UTF-8) and `0xA0..=0xFF` where they are; `osc.rs` keeps them.
- [ ] **Step 4: Run** on all three OSes, then `scripts/draw-bench-linux`. Expected: PASS, no throughput change.
- [ ] **Step 5: Commit** `DCS keeps non-ASCII bytes, unknown underline styles ignored, files reported as Fi (iTerm2 c7f29ab63 691f87977 753be4a4e)`.

### Task A3: SSH small fixes: POSIX jump script, it2ssh combined options, bare it2ssh path in the login shell

Ports 6481023cd, c4a26a009 (it2ssh part), 4d7d64a41, 6ced1cb28 (login shell part).

**Files:** Modify `src/ssh_jumps.rs:37` (`jump_script`) and its tests at `:330-333`, `src/conductor_framer.rs` tests that decode the script, `src/util_it2ssh.rs` (`parse`, pre-host `_ if a.starts_with('-')` arm), `resources/ssh/it2ssh:170-176`, `src/profile.rs:494-512` (`command_line`). Test: same files.

**Interfaces:** Produces `ssh_jumps::jump_script(it2ssh: &str, sshargs: &str, inject_si: bool) -> String` (POSIX sh); `profile::program_word_for_login_shell(path: &str) -> String` (bare when every character is in `A-Za-z0-9/._-+`, else single-quoted).

- [ ] **Step 1: Write the failing tests** (from `ConductorJumpScriptTests.swift`, `It2sshNoShellIntegrationTests.swift`, `LoginShellCommandTests.swift`):
  - `jump_script_is_posix_sh`: starts `#!/bin/sh\nrm "$SELF"\nunset SELF\n`, checks `command -v bash`, prints `Termurion SSH Integration: bash is needed to continue to the next host, but it was not found on this host.` to stderr when missing, and ends `exec bash -c '<code>' it2ssh_jump`; the bash code inside, with every `'` written `'\''`, is today's function and call unchanged.
  - `jump_script_runs_under_dash` (runs it with `/bin/dash` when installed, else `/bin/sh`, with a stub it2ssh: the stub gets the hop words exactly).
  - `it2ssh_reads_combined_flags_before_the_host`: `-AX host` takes no value; `-p2222 host` takes no value; `-p 2222 host` takes one; same for the bash script (run it with a stub ssh and `BOOLEAN_ARGS`).
  - `it2ssh_path_is_bare_when_plain`, `it2ssh_path_is_quoted_when_it_has_a_space` (macOS and Linux login-shell wrap); `windows_it2ssh_path_keeps_its_quotes`.
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test "jump_script it2ssh_reads it2ssh_path"`. Expected: FAIL.
- [ ] **Step 3: Implement.** The pre-host arm uses the existing `option_wants_next_word(a, boolean)`. The bash file takes upstream's diff of 4d7d64a41; update the `IT2SSH` line-count test to the new count.
- [ ] **Step 4: Run** on all three OSes; live check a nested hop through an Ubuntu host (dash) from each OS.
- [ ] **Step 5: Commit** `SSH: POSIX jump script for dash hosts, it2ssh reads combined options, bare it2ssh path for the login shell (iTerm2 6481023cd c4a26a009 4d7d64a41 6ced1cb28)`.

### Task A4: API and settings: NOT_VISIBLE popovers, workgroup browser URLs, empty workgroup menu, live left tab bar width

Ports e1adbdf8d, 1696fb138, 9c495bbcc, 8377af62b.

**Files:** Modify `proto/api.proto` (`StatusBarComponentResponse.Status`: add `NOT_VISIBLE = 4;` with upstream's comment), `src/api_pb.rs`, `src/script_statusbar.rs:293` (`popover_status`), `src/app/api_requests.rs:1432`, `src/app/statusbar_ui.rs` (`open_html_popover`), `src/app/workgroup_app.rs:246` (`set_member_variable`), `src/it2_session.rs`, `src/settings_triggers.rs:144` (`workgroup_choices`) and the trigger popup that draws it, `src/app/mod.rs:1802,4128,10990` (side bar width), `src/app/windows_ui.rs`, `src/api_props.rs`. Test: same files.

**Interfaces:** Changes `popover_status(r, session: bool, component: bool, on_screen: bool) -> Status`; produces `workgroup::browser_url_refusal(value: &str) -> Option<String>`; produces `Trigger::empty_popup_placeholder() -> Option<String>`.

- [ ] **Step 1: Write the failing tests.**
  - `popover_for_a_hidden_component_is_not_visible`, `popover_in_an_unselected_tab_is_not_visible`, `popover_on_screen_is_ok` (nothing opens for NOT_VISIBLE).
  - `workgroup_browser_refuses_a_file_url`: the error equals `“file:///x” can’t be shown in the workgroup browser, which shows only http and https URLs. To show a local file, serve its folder from this computer with a command like python3 -m http.server --bind 127.0.0.1 and use the http://127.0.0.1 URL it prints.` ("this Mac" on macOS); nothing is set; `empty_value_still_unsets`; a member still starting is judged by its configured URL.
  - `enter_workgroup_empty_menu_says_how_to_add_one`: the only item, disabled, is `No workgroups. Add one in “<path>”.` where `<path>` is the Workgroups page's path as Termurion's Settings window names it.
  - `left_tab_bar_width_reaches_open_windows` (a script sets it: every open window with a side bar takes it; a too-narrow window keeps it stored and draws the clamp), `top_tab_bar_only_stores_the_width`, `dragging_the_edge_changes_only_that_window`.
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test "popover_ workgroup_browser_refuses empty_value_still enter_workgroup_empty left_tab_bar_width top_tab_bar_only dragging_the_edge"`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** on all three OSes. Expected: PASS.
- [ ] **Step 5: Commit** `API NOT_VISIBLE popovers, workgroup browser URLs refused, empty workgroup menu, live left tab bar width (iTerm2 e1adbdf8d 1696fb138 9c495bbcc 8377af62b)`.

**Wave A checkpoint:** the controller runs the full suites on all three OSes.

# Wave B: tmux integration

### Task B1: Attach and quit: pin sizes from 3.4, select tmux's current window, stay attached when quit keeps jobs

Ports 0207cecb8, dd7219cb5, 6229f3999.

**Files:** Modify `src/tmux_controller.rs:1804` (`can_pin_window_sizes`), the initial `list-windows` format and `Action::Open` building, `src/app/tmux_tabs_ui.rs` (`InitialWindowsOpened`), `src/app/restore_ui.rs` (`save_state_for_quit`, the test `quit_detaches_tmux`). Test: same files.

**Interfaces:** Produces `TmuxController::current_window_at_attach: Option<WindowId>`; `Action::SelectTabQuietly(WindowId)` (selects the tab, sends no `select-window`).

- [ ] **Step 1: Write the failing tests.** `pins_window_sizes_on_tmux_3_4_to_3_7` (3.4, 3.5, 3.7 send `refresh-client -C @W:WxH` before `list-windows`; 3.3 does not). `psmux_keeps_the_old_attach_path` (a psmux gateway sends no pin; the controller asks the live check below and removes this test only if psmux takes the command). `attach_selects_tmux_current_window`, `no_select_window_while_initial_windows_open`, `window_closed_during_attach_is_skipped`, `session_change_selects_its_current_window`. `quit_keeping_jobs_leaves_tmux_attached` (a gateway saved as a gateway, `keep_jobs_on_quit` on: no `detach`), `quit_detaches_an_attaching_gateway`, and rename `quit_detaches_tmux` to `quit_without_keeping_jobs_detaches_tmux`.
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test "pins_window_sizes psmux_keeps attach_selects no_select_window window_closed_during session_change_selects quit_"`. Expected: FAIL.
- [ ] **Step 3: Implement.** Read `#{window_active}` in the initial list.
- [ ] **Step 4: Run** on all three OSes; live check tmux 3.4 and 3.8 on Linux (clear a tall pane, detach, reattach: same rows, cursor on the prompt) and psmux on Windows.
- [ ] **Step 5: Commit** `tmux: pin window sizes from 3.4, select tmux's current window on attach, stay attached when quit keeps jobs (iTerm2 0207cecb8 dd7219cb5 6229f3999)`.

### Task B2: tmux's count of scrolled lines; zoomed panes restored at tmux's size

Ports cc651f091, dcc098dbd, eaaae16e5, afa4db31c, eb8050926, 7eacc6e43.

**Files:** Create `src/tmux_scrolled.rs` (pure). Modify `src/screen.rs` (count on scroll for tmux panes; reset on ED 2 or ED 3 with written cells, clear-history, RIS, Clear Buffer), `src/tmux_state.rs` (`restore_bytes` at tmux's size), `src/tmux_windows.rs`, `src/tmux_controller.rs` (`open_window`, the attach formats), `src/app/tmux_tabs_ui.rs`. Test: same files.

**Interfaces:** Produces `tmux_scrolled::Tracker { known: Option<u64> }` with `on_scroll(n)`, `on_clear(screen_has_written_cell: bool)`, `on_resize(old, new, reflow)`, `cap_for_grow(&self) -> Option<u64>`, `from_attach(history_scrolled: Option<u64>, loaded_at_tmux_size: bool, alt: Option<(u16, u16)>, pane_size: (u16, u16)) -> Tracker`; `tmux_scrolled::cell_counts(cell, tmux_version: f64) -> bool` (tab filler counts from 3.6; DECDWL spacers never; image cells never, kitty Unicode placeholders yes).

- [ ] **Step 1: Write the failing tests** (from the commits' unit tests): `grow_restores_only_lines_tmux_restores`, `clear_with_written_cell_resets_the_count`, `clear_of_a_blank_screen_keeps_the_count`, `tab_cells_count_from_3_6`, `dwl_spacers_do_not_count`, `alternate_screen_is_not_counted`, `scroll_on_clear_option_is_read_before_pending_output`, `history_scrolled_from_attach_is_used_at_the_loaded_size`, `history_scrolled_unknown_without_the_format`, `alternate_saved_size_equal_keeps_the_count`, `zoomed_pane_restores_at_the_captured_size`, `zoomed_float_in_a_zoomed_window_opens_at_its_zoomed_size`, `unzoomed_window_fits_the_pane_to_its_cell`.
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test "tmux_scrolled grow_restores clear_with clear_of tab_cells dwl_spacers alternate_screen_is_not scroll_on_clear history_scrolled alternate_saved zoomed_"`. Expected: FAIL.
- [ ] **Step 3: Implement.** `#{history_scrolled}`, `#{alternate_saved_width}` and `#{alternate_saved_height}` are proposed tmux formats: a server that answers empty leaves the count unknown, as upstream.
- [ ] **Step 4: Run** on all three OSes and `scripts/draw-bench-linux`; live check upstream's end-to-end case on tmux 3.4, 3.5a and 3.8 (clear a tall pane, grow it: the rows match tmux).
- [ ] **Step 5: Commit** `tmux: restore only the lines tmux restores, zoomed panes at tmux's size (iTerm2 cc651f091 dcc098dbd eaaae16e5 afa4db31c eb8050926 7eacc6e43)`.

### Task B3: A zoomed tmux floating pane fills the tab

Ports 92f5f0269.

**Files:** Modify `src/tmux_controller.rs` (layout parser keeps tmux's active pane flag; a layout change that adds panes carries the zoom flag), `src/app/tmux_tabs_ui.rs`, `src/app/pane_title_ui.rs:162`, the Maximize Active Pane menu state. Test: same files.

- [ ] **Step 1: Write the failing tests.** `zoomed_float_draws_over_the_tiled_panes`, `zoomed_float_has_a_title_bar_only_if_tiled_panes_do`, `floats_kept_in_front_stay_in_front`, `maximize_with_a_float_in_front_unzooms_the_zoomed_pane`, `moving_to_another_tiled_pane_moves_the_zoom`, `moving_to_the_zoomed_pane_keeps_the_zoom`, `tab_follows_tmux_to_its_active_float_after_attach`, `layout_change_adding_panes_keeps_the_zoom_flag`, `maximize_menu_item_refreshes_after_each_layout`.
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test "zoomed_float floats_kept maximize_with moving_to tab_follows_tmux layout_change_adding maximize_menu_item"`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** on all three OSes; live check with a tmux that has floating panes.
- [ ] **Step 5: Commit** `tmux: a zoomed floating pane fills the tab (iTerm2 92f5f0269)`.

**Wave B checkpoint.**

# Wave C: kitty animation

### Task C1: Animation in the kitty graphics protocol

Ports 819d159f8. Consumes `src/kitty_anim.rs` from 1.1.23 Task 7.

**Files:** Modify `src/kitty.rs` (replace the `ANIMATION_NOT_SUPPORTED` answers and `RefusedFrameLoad` with `a=f`, `a=a`, `a=c`, `d=f`, `d=F`; the feature query bits), `src/images.rs` (an image holds an `Animation`; its bytes count in the store's budget), `src/render.rs` and `src/scene.rs` (draw the current frame; the image cache keys by image and frame id), the pane refresh cadence in `src/app/mod.rs`. Create `src/anim_refresh.rs` (pure). Test: `src/kitty.rs`, `src/anim_refresh.rs`, `src/scene.rs`.

**Interfaces:** Consumes `kitty_anim::Animation::{new, load, compose, control, delete_frame, advance, canvas, current, resolved_frame_number, bytes, next_due}`; `compose` takes `image_id` and `now`, and `delete_frame(r, byte_limit, now)` serves `d=f` and `d=F` (upstream deletes one frame by number). Produces `anim_refresh::Scheduler` with `should_stay_active(&mut self, until_next: Option<Duration>, active_period: Duration, can_schedule: bool) -> bool` (true when the next frame is due within one active period; otherwise one wake at the due time, never early, with 10% leeway capped at 1 s) and `wake_fired(&mut self)`.

- [ ] **Step 1: Write the failing tests** (from `KittyAnimationTests.swift`, `KittyFeatureQueryTests.swift`, `KittyGraphicsReplyTests.swift`, `AnimationRefreshSchedulerTests.swift`):
  - `frame_load_direct_chunked_file_and_temp` (file and temp frames pass through 1.1.23's `read_media` rules: `t=f` frames must be whole PNGs by absolute path); `shared_memory_frames_stay_refused`.
  - `compose_copies_a_rect_between_frames`, `control_starts_stops_and_loops`, `delete_frames_lowercase_keeps_data_uppercase_frees`.
  - `feature_query_reports_animation_actions` (reply bytes copied from the upstream test, such as `i=81,e=f,r=1;OK`).
  - `kitty_still_refuses_animation_until_wired` from 1.1.23 is replaced by `kitty_answers_animation` (the intended change).
  - `current_frame_is_drawn`, `hidden_animation_schedules_no_refresh`, `gapless_loop_never_runs_the_active_cadence`, `far_frame_schedules_one_wake`, `near_frame_keeps_the_active_cadence`, `animation_resumes_at_the_right_frame_when_shown`.
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test "kitty::tests:: anim_refresh current_frame hidden_animation gapless_loop far_frame near_frame animation_resumes"`. Expected: FAIL.
- [ ] **Step 3: Implement.** Animations run only while their image is drawn. From the 1.1.23 reviews:
  - Call `advance` and `next_due` only for drawn images: a hidden running image keeps a due time in the past. Redraw only when `advance` returns true.
  - `Animation::new` returns None both for no pixels and for no room; answer the two differently, as upstream does.
  - Keep control keys that arrive for an image with no animation yet (upstream `combined`). Append the newline to ENOENT texts, as upstream's controller does. Use a monotonic clock.
  - The image cache must not key on the frame id alone: ids are renumbered when the counter runs out.
  - Decide a cap on frames per image: 4.9 million 1x1 frames fit a 320 MiB budget, and one delete then takes about 0.1 s.
- [ ] **Step 4: Run** on all three OSes and all three draw-bench scripts (no regression with no animation on screen); hand check upstream's `tests/kitty-animation-demo.sh` on each OS (copy it to `tests/kitty-animation-demo.sh`).
- [ ] **Step 5: Commit** `kitty graphics animation: frames, composition, control, frame deletion (iTerm2 819d159f8)`.

# Wave D: tabs, windows and tools

### Task D1: Tab drags into and out of a sorted or grouped bar

Ports d1d2690bb, de5418311.

**Files:** Modify `src/app/tab_drag_ui.rs:27,46,279,620,645`, `src/tab_drag.rs:389` (`can_drag_selection`) and `exceeded`, `src/tab_bar_order.rs` (re-sorts deferred during a drag), `src/api_layout.rs` (`reorder_tabs` keeps out of the drop rules). Test: same files.

**Interfaces:** Produces `tab_drag::sorted_drop(target: &BarOrder, at: DropPoint) -> SortedDrop` with `SortedDrop::{Last, IntoGroup(GroupId), Refused}`; `tab_drag::exceeded_along(start, now, bar_edge) -> bool` (40 points past the window's edge along the bar unlocks a tear-off).

- [ ] **Step 1: Write the failing tests.** `drag_out_of_a_sorted_bar_to_another_window`, `drag_out_of_a_sorted_bar_to_a_new_window`, `drop_into_a_sorted_bar_goes_last_in_window_order`, `drop_into_a_sections_bar_joins_no_group`, `drop_inside_a_group_joins_it_when_not_grouping`, `dropped_group_nests`, `reorder_within_a_sorted_bar_is_still_refused`, `sorted_bar_keeps_its_display_order_during_a_drag`, `resort_runs_once_the_drag_ends`, `forty_points_past_the_edge_along_the_bar_unlocks`, `api_reorder_tabs_ignores_the_sorted_bar_rules`.
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test "tab_drag sorted_bar drag_out_of drop_into drop_inside dropped_group reorder_within resort_runs forty_points api_reorder_tabs"`. Expected: FAIL on the new tests; every existing tab drag test stays green.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** on all three OSes; hand check a drag between two windows with a sorted bar on each OS.
- [ ] **Step 5: Commit** `Tab drags into and out of a sorted bar; API reorder keeps its own rules (iTerm2 d1d2690bb de5418311)`.

### Task D2: Tab bar labels and bars: faded progress bars, three-way HTML titles

Ports a3adabc47, 72def3e62.

**Files:** Modify `src/scene.rs:4005` (`progress_bar`), `src/app/progress_ui.rs`, `src/tab_layout.rs:915,1117,1349`, `src/settings_keys.rs:4372`, `schema/global.toml` (add `TabTitleHTMLMode`), `src/tab_content.rs` (format choice "Same as Tab Titles"), the compact pinned tab and overflow menu text. Test: same files.

**Interfaces:** Produces `tab_layout::HtmlMode { PlainText = 0, Html = 1, AutoDetect = 2 }` and `fn html_mode(g: &Globals) -> HtmlMode` (an explicit `TabTitleHTMLMode` wins; else `HTMLTabTitles` true is `Html`; else `PlainText`; an out-of-range stored value is `PlainText`); `tab_layout::strip_tab_title_html(title: &str, mode: HtmlMode) -> String`.

- [ ] **Step 1: Write the failing tests.**
  - `flat_tab_progress_bar_fades_into_the_tab` (a 2-point solid band, then a fade over 6 more points, and no background behind a faded bar), `in_session_progress_bar_is_unchanged`.
  - From `TabTitleHTMLModeMigrationTests`: `default_is_plain_text`, `checked_html_titles_becomes_mode_html`, `unchecked_becomes_plain_text`, `mode_wins_over_checkbox`, `out_of_range_mode_is_plain_text`, `auto_detect_removes_only_wrapped_markup` (`a < b <html><b>c</b></html>` shows `a < b c`; `<b>c</b>` stays as written).
  - `each_span_parses_on_its_own` (an unclosed tag styles nothing after its span), `span_across_the_subtitle_break_is_reopened`, `rich_tab_content_follows_tab_titles_by_default`, `compact_pinned_tab_shows_visible_text`.
  - Settings row: label `HTML titles:`, choices `Never`, `Always`, `Only between <html> and </html>`, help `The following tags are recognized: <u>, <i>, and <b>. You can also use &lt; and &amp;.`
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test "progress_bar flat_tab in_session_progress default_is_plain checked_html unchecked_becomes mode_wins out_of_range_mode auto_detect each_span span_across rich_tab_content compact_pinned"`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** on all three OSes and all three draw-bench scripts.
- [ ] **Step 5: Commit** `Tab progress bars fade into their tab; tab titles read HTML never, always, or only inside <html> (iTerm2 a3adabc47 72def3e62)`.

### Task D3: Font round trips restore a split window exactly

Ports 3309d86b1; pins bf90260fb and 4675cb66f.

**Files:** Modify `src/app/fonts_ui.rs` (`resize_text`), `src/app/mod.rs` (`fit_window_to_grid`), `src/chrome.rs` (`font_fit`), the profile reload path (announces the font change before its status bar changes the layout). Test: same files.

**Interfaces:** Produces `TabLayoutMemory` (per tab): `remember(fonts: FontsKey, layout: TabLayout)`, `recall(fonts: &FontsKey) -> Option<TabLayout>`, `invalidate()` (any resize but a font change). `FontsKey` is the sorted list of each pane's face key.

- [ ] **Step 1: Write the failing tests.** `four_side_by_side_panes_survive_a_font_round_trip` (Ctrl-+ then Ctrl-minus in one pane: the window frame and every pane's grid equal the start, exactly), `profile_switch_round_trip_restores_the_layout`, `pane_clipped_by_the_screen_gets_its_rows_back`, `a_user_resize_between_drops_the_memory`, `split_round_trip_does_not_grow_the_window` (pins bf90260fb), `cells_snap_only_on_edge_drags` (pins 4675cb66f).
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test "font_round_trip four_side_by_side profile_switch_round pane_clipped a_user_resize split_round_trip cells_snap"`. Expected: the first four FAIL, the pins pass.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** on all three OSes; hand check the four-pane case on each OS.
- [ ] **Step 5: Commit** `Font round trips restore a split window exactly (iTerm2 3309d86b1)`.

### Task D4: Floating hotkey windows cover a bottom Dock (macOS)

Ports bcce1eac2.

**Files:** Modify `src/platform/macos/hotkey.rs:173` (`monitor_rects` gains the Dock area), `src/app/windows_ui.rs` (`apply_window_style` for floating hotkey windows), `src/frames.rs`, the vendored winit NSWindow (a `constrainFrameRect:toScreen:` override for floating hotkey windows, recorded in its patch list); `src/platform/windows/` and `src/platform/linux/` return `Unsupported`. Test: `src/frames.rs` (pure), `src/platform/macos/hotkey.rs`.

**Interfaces:** Produces `frames::edge_spanning_area(visible: Rect, full: Rect, floating: bool) -> Rect` (floating: visible plus the strip between visible's bottom and the screen's bottom where the Dock sits; otherwise visible); `platform::hotkey::covers_dock() -> Result<(), Unsupported>` (Windows: `the taskbar reserves its space; there is no Dock to cover`; Linux: `panels reserve their space; there is no Dock to cover`).

- [ ] **Step 1: Write the failing tests.** `floating_left_of_screen_reaches_the_bottom_over_the_dock`, `non_floating_stays_in_the_visible_frame`, `side_dock_is_not_covered`, `width_drag_keeps_the_height_percentage` (the height is never recomputed from a trimmed height), `covers_dock_is_unsupported_off_macos`.
- [ ] **Step 2: Run** `scripts/check-unix --mac-only --test "floating_left non_floating side_dock width_drag_keeps covers_dock"` and the Linux filter. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** on all three OSes; hand check on the work Mac (macOS 27) and the macOS VM (macOS 26) with the Dock at the bottom: the floating hotkey window reaches the screen's bottom on both.
- [ ] **Step 5: Commit** `macOS: floating hotkey windows cover a bottom Dock (iTerm2 bcce1eac2)`.

### Task D5: The Jobs tool opens its list in a resizable window

Ports 1f693a703.

**Files:** Modify `src/toolbelt_tools.rs` (`ToolId::Jobs` pop-out button), the toolbelt UI in `src/app/`, the child window helper already used for owned alerts (`src/platform/windows/`: owned window; `src/platform/macos/`: child NSWindow; Linux: top-level window that Termurion hides and shows with its terminal window). Test: `src/toolbelt_tools.rs`, the window helper's pure part.

- [ ] **Step 1: Write the failing tests.** `jobs_tool_has_an_open_in_window_button` (accessibility text `Open in Window`, tooltip `Show jobs in a resizable floating window`, window title `Jobs`), `jobs_window_follows_its_terminal_window` (hidden with it, as for a hotkey window hiding), `jobs_window_closes_with_its_window`.
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test "jobs_tool jobs_window"`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** on all three OSes; hand check on each OS (hotkey window hide included).
- [ ] **Step 5: Commit** `Jobs tool: open the job list in a resizable window (iTerm2 1f693a703)`.

**Wave D checkpoint.**

# Wave E: shell integration and SSH

### Task E1: Split SSH Integration sessions to their host after a title change; explain refusals

Ports 47098c584. Consumes 1.1.23's `Claim` (a connection is local only with bound arguments).

**Files:** Modify `src/app/pane_nav_ui.rs:45` (`split_from`), `src/app/ssh_framer_app.rs` (`ssh_split_profile`), `src/warnings.rs`, the Duplicate Session and workgroup member paths. Test: same files.

**Interfaces:** Changes `split_from(use_divorced: bool, is_copy: bool, has_conductor: bool) -> SplitFrom` so a conductor wins and the divorced profile is the base it adds ssh to; produces `ssh_framer_app::refusal_text(c: &Conductor) -> Option<&'static str>`.

**From the 1.1.23 reviews** (Windows, Git Bash panes; each needs a test): End Connection and `has_live_ssh_client` find `ssh` only through its parents, and Git Bash ends the process that started it. Use `platform::proc_table::console_host`, as `jobwatch::only_local_readers` does. Also pin that an `ssh` on another pane's console does not count.

- [ ] **Step 1: Write the failing tests.** `divorced_ssh_session_splits_to_its_host`, `divorced_local_session_splits_locally`. Refusal texts, title `Can’t Reconnect to This Host`, shown once per connection and only on user actions (split, duplicate, entering a workgroup, activating a peer), never during restore:
  - not local: `This session’s SSH Integration connection wasn’t made by an it2ssh on this computer, so a remote host may have chosen its ssh arguments. Termurion won’t run them here, so Split Pane, Duplicate Session and workgroup peers won’t connect to that host.\n\nTo open sessions on that host, connect to it with it2ssh on this computer.` ("this Mac" on macOS).
  - a valid token with no binding: `This session’s SSH Integration connection was probably made by an it2ssh from an earlier version of Termurion, or by one run inside tmux, so Termurion can’t confirm which ssh arguments it ran. Termurion won’t run them again, so Split Pane, Duplicate Session and workgroup peers won’t connect to that host.\n\nTo fix this, use the it2ssh that comes with Termurion instead of an older copy such as ~/.iterm2/it2ssh, then connect again. Choosing Termurion > Install Shell Integration and then Internet-Free Install updates that copy. In tmux, turn on allow-passthrough.` (Point the menu path at Termurion's own Install Shell Integration item; if it has no Internet-Free Install, say so in the report and use the item it has.)
  - tests: `refusal_explained_once_per_connection`, `no_explanation_during_restore`, `unbound_token_gets_the_update_advice`.
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test "divorced_ refusal_explained no_explanation_during unbound_token_gets"`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** on all three OSes; live check: run vim over SSH Integration (the title divorces the session), then Split Pane connects to the host.
- [ ] **Step 5: Commit** `SSH Integration: split to the host after a title change, explain refusals (iTerm2 47098c584)`.

### Task E2: Raw and asciicast logs from what the parser consumed

Ports a8c51ec32.

**Files:** Modify `src/pane.rs:1301-1327` (`pump_until`), `src/ssh_hook.rs` (hands back the decoded login-shell bytes), `src/session_log.rs`. Test: `src/pane.rs`, `src/session_log.rs`.

- [ ] **Step 1: Write the failing tests** (from `VT100ParserRawLogTests.swift`): `raw_log_leaves_out_the_hook_and_frames`, `raw_log_holds_the_login_shells_output`, `nested_connection_logs_innermost_output_once`, `asciicast_follows_the_same_bytes`, `rewritten_bytes_are_logged_as_they_arrived`, `clone_state_report_cut_across_framer_blocks_reaches_no_log`, `log_started_between_two_blocks_of_a_report_records_none_of_it`, `log_started_before_its_conductor_is_restored_records_no_report`, and keep 1.1.23's `clone_state` log filter tests green.
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test "raw_log nested_connection_logs asciicast_follows rewritten_bytes clone"`. Expected: FAIL on the new tests.
- [ ] **Step 3: Implement.** The filter then sees decoded bytes, so `Pane::attach_log` seeds only what the log source has already passed on; bytes the hooks and the decoder still hold reach the filter later and must not be fed twice. Also cover a log started while output is withheld from the screen. Remove the framer limit from the module comment in `src/session_log.rs`. Decide whether raw logs should also drop the `it2sshBind` string and the hook line: a token whose ssh never connected is still live in the log (iTerm2 logs them too).
- [ ] **Step 4: Run** on all three OSes and `scripts/draw-bench-linux`.
- [ ] **Step 5: Commit** `Raw and asciicast logs write what the parser consumed (iTerm2 a8c51ec32)`.

### Task E3: Shell integration scripts at upstream's versions

Ports 7ec5fa420, ab5800308, aa46e3391, d1a9430da, 6ced1cb28 (scripts and tcsh keys), b850708db, 93d8a9ff2, c5d721e8e (scripts only).

The new scripts also report Clone Session state, but only when `ITERM2_CLONE_TOKEN` is in their environment, which nothing sets until F2. They are safe to take whole.

**Files:** Replace `resources/ssh/shell_integration/iterm2_shell_integration.{bash,zsh,fish,tcsh,nu,xonsh}` and the loaders that changed (`.zshenv`, `bash-si-loader`, the fish loader) with upstream's at `d54edaaf6` (the submodule pin in `submodules/iTerm2-shell-integration`; read the files with `git show d54edaaf6:Resources/shell_integration/<name>`). Modify `src/shell_version.rs:7` (`LATEST`), the key map so Alt-Left and Alt-Right (Option on macOS) send `ESC [1;3D` and `ESC [1;3C` where they do not already. Test: `src/shell_version.rs`, a script check in `src/ssh_inject.rs` or the existing shell integration tests.

- [ ] **Step 1: Write the failing tests.** `bundled_versions_match_upstream` (bash 28, fish 30, nu 3, tcsh 14, xonsh 7, zsh 28), `latest_table_matches_upstream` (`iTermLatestVersionByShell.h` at `d54edaaf6`), `alt_arrows_send_word_moves`, `scripts_set_no_clone_state_without_a_token` (run bash and zsh with the scripts and no token: no `CloneState` OSC is printed).
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test "bundled_versions latest_table alt_arrows scripts_set_no_clone"`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** on all three OSes; live check in zsh and bash on macOS and Linux and in WSL bash on Windows: Option-Left (Alt-Left) moves by word; turning off command marks and key bindings with upstream's variables works; a zsh theme hook added later keeps prompts marked.
- [ ] **Step 5: Commit** `Shell integration scripts at upstream's versions: word moves, late theme hooks, marks and keys can be turned off (iTerm2 7ec5fa420 ab5800308 aa46e3391 d1a9430da 6ced1cb28)`.

**Wave E checkpoint.**

# Wave F: large items, each with a done-line

### Task F1: Edit > Copy Special

Ports 496fc6db8.

**Done-line:** Edit > Copy Special holds, in order, `Copy with Minimal Prompts`, `Copy with Minimal Prompts in Markdown Wrapper`, `Copy with Minimal Prompts in HTML`, a separator, `Copy with Styles`, `Copy as HTML`, `Copy with Control Sequences`, a separator, `Copy Commands Only`, `Copy Output Only`. Copy with Styles and Copy with Control Sequences move into it and keep their identifiers. The Auto Composer and Select Current Command fixes from the same commit are in.

**Files:** Create `src/command_transcript.rs` (pure: a selection split into prompt, command and output runs from prompt marks and excluded subranges). Modify `src/styled_copy.rs`, `src/seltext.rs`, `src/cmdsel.rs` (excluded subranges that end at a row's edge), `src/composer.rs` (a multi-line command keeps a multi-line range and its continuation-prompt exclusions), `schema/menus.toml` (then `scripts/gen-menus.py`), `src/api_proto.rs` (menu ids; old names still resolve). Test: same files.

**Interfaces:** Produces `command_transcript::Transcript::from_selection(screen: &Screen, sel: &Selection) -> Option<Transcript>` (None for box and column selections, a selection inside a prompt, and a session that never had a prompt mark), `Transcript::minimal_prompts(&self) -> String` (each prompt becomes `$ `; right prompts and continuation prompts removed), `markdown(&self) -> String`, `html(&self, styles: &Styles) -> (String, String)` (markup and rendered), `commands_only(&self) -> String`, `output_only(&self) -> String`.

- [ ] **Step 1: Write the failing tests** (from `CommandTranscriptTests.swift` and `CurrentCommandSubSelectionsTests.swift`): one per transcript form, plus `prompt_items_disabled_without_prompt_marks`, `prompt_items_disabled_for_box_selection`, `copied_command_is_the_cells_not_the_recorded_text`, `copy_as_html_keeps_prompts`, `html_copy_puts_markup_and_rendered_html`, `old_menu_ids_still_resolve`, `composer_multiline_command_keeps_its_range`, `excluded_range_at_row_edge_does_not_leak`, `menu_validation_reads_marks_lazily` (a 100,000-row selection validates in under 5 ms).
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test "command_transcript prompt_items copied_command copy_as_html html_copy old_menu_ids composer_multiline excluded_range menu_validation"`. Expected: FAIL.
- [ ] **Step 3: Implement.** HTML goes on the clipboard as Copy with Styles already does on each OS (CF_HTML, public.html, text/html).
- [ ] **Step 4: Run** on all three OSes; hand check each item on each OS, pasting into a Markdown editor and a rich text editor.
- [ ] **Step 5: Commit** `Edit > Copy Special: commands without prompts, Markdown, HTML, commands or output only (iTerm2 496fc6db8)`.

### Task F2: Session > Clone Session and `it2 clone`

Ports 9100bd28c, 6b9b510e9, 3d20a817c, 0f1aba2c0, 6a21b2b30, 996b840e3, 2bc6e5ffb, c4a26a009 (hint), e43adb458 (session host part), c5d721e8e (wiring). Consumes 1.1.23's `src/clone_state.rs`.

**Done-line:** with Track Shell State for Cloning on, Session > Clone Session (`In New Tab`, `In New Window`, `Split Vertically`, `Split Horizontally`, `In Floating Pane`) and `it2 clone [--tab|--window|--split-vertical|--split-horizontal]` open a session with the same profile, on the same host over SSH Integration, in the shell's directory, with the exported variables it changed. Shells outliving a Termurion restart keep reporting through the session host. Windows PowerShell and cmd sessions return `platform::Unsupported` with `Clone Session needs Shell Integration for bash, zsh, fish, tcsh, xonsh or nu; PowerShell and cmd do not report shell state yet`.

**Files:** Create `src/clone_session.rs` (pure: menu availability and the reason a session cannot clone). Modify `schema/global.toml` (`TrackShellStateForCloning`, default false, General tab, label `Clone Session:`, checkbox text `Let shells tell Termurion their environments, for Clone Session`), `src/osc1337.rs` and `src/marks.rs` (`CloneState=` goes to the registry, trusted or not: the token and key are the gate), `src/session_env.rs` (`ITERM2_CLONE_TOKEN` for the session's own shell only; never inherited by panes or jobs it starts, never saved), `src/conductor_framer.rs` (the token and the state go to the last jump's login shell once, as transient variables, not saved with the connection), `src/host_proto.rs` (a per-child kept string holding `Registry::saved_form`, never tokens), `schema/menus.toml`, `src/bin/it2.rs` (`clone`), the builtin function `iterm2.clone_session(state, session_id, placement, directory, remote)` (the Script Console hides `state`), `src/api_proto.rs` (menu ids from upstream's `mainmenu.py`), `src/tips*` (the tip). Test: same files.

**Interfaces:** Consumes `clone_state::{Registry, Issuer, Outcome, TOKEN_VAR, STATE_VAR, MAX_ENCODED_LEN}`. Produces `clone_session::why_not(s: &SessionFacts) -> Option<&'static str>` and `clone_session::placement_arg(p: Placement) -> &'static str` (`tab`, `window`, `vertical`, `horizontal`).

**Gate:** do not start until E2 has landed and its three `clone_state` log tests pass. Until then a large report over SSH Integration would be partly written to raw logs.

**Rules from the 1.1.23 reviews** (each needs a test):
- `src/osc.rs` drops an OSC 1337 over 64 KiB. `CloneState` needs a limit above `MAX_ENCODED_LEN` + 66, and a report over that limit must still clear the stored state.
- Take reports only from the local shell, or from channel -1 with a pid above 0. The registry cannot check this.
- Never put the token in a tmux session.
- Call `revoke_all` when the setting turns off, and save after the calls that change the registry.
- Coprocess input and the session host's replay buffer still see raw reports; decide each against upstream.
- `Registry::issue_token` panics when the system's random source fails. Return an error and start the shell without a token.

- [ ] **Step 1: Write the failing tests.**
  - Consent, first use: title `Turn on Clone Session?`, text `When enabled, your shells will tell Termurion their current directory and any changes to environment variables. Termurion keeps them only in memory.`, buttons `Turn On`, `Not Now`; `not_now_leaves_tracking_off`.
  - `why_not` texts, title `Can’t Clone Session`, with `Duplicate Session` offered where it can run: `Clone Session doesn’t work in tmux integration sessions.`; `Clone Session works in shells started from now on. This session’s shell started before, so it can’t be cloned.`; `This session’s shell hasn’t told Termurion its environment. A shell can if it started after Clone Session was turned on and has up-to-date Shell Integration. Over SSH, it must be connected with SSH Integration.`; `Termurion can’t open another SSH Integration connection to this session’s host, so it can’t clone it there.`; `Termurion couldn’t clone this session.`; plain ssh: `This session’s shell is on a host you reached with plain ssh, so Termurion can’t connect a clone to it. Connect with SSH Integration by running “it2ssh” in place of “ssh”, and Clone Session works there too.` with `Copy Command`.
  - `clone_opens_in_the_shells_directory`, `clone_gets_the_changed_exports`, `clone_over_ssh_integration_reaches_the_same_host` (only a local, bound connection; nested hops are not replayed, as 1.1.23 pins), `clone_of_a_closed_session_reports_it`, `clone_while_a_command_runs_uses_the_last_report`, `duplicate_session_unavailable_in_a_locked_layout`.
  - `it2 clone`: `it2_clone_outside_termurion_fails` (`it2 clone must run in a Termurion session.`), `it2_clone_too_big` (`This shell’s environment is too big to clone.`), `it2_clone_help_texts_match` (`Open a new session in this shell’s directory and environment.`, `Open it in a new tab (the default).`, `Open it in a new window.`, `Split this pane vertically.`, `Split this pane horizontally.`).
  - Secrecy wiring: `token_is_not_inherited_by_child_panes`, `token_never_reaches_an_arrangement`, `script_console_hides_the_state_argument`, `session_host_keeps_keys_not_tokens`, `turning_tracking_off_forgets_every_session`.
  - Hints (2bc6e5ffb), one per launch, never after Don't Show Again or once it2 clone was used: after Duplicate Session `Duplicate Session doesn’t bring a shell’s exported variables or Python virtual environment. To copy those too, run \`it2 clone\` in the session you want to copy.`; after a hand-made copy `Next time, run \`<command>\` in the pane you want to copy. It opens a pane in the same directory, with the same exported variables and Python virtual environment.`; buttons `Don’t Show Again`, `Learn More`.
  - `powershell_clone_is_unsupported_on_windows`.
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test "clone_ it2_clone token_is_not token_never script_console_hides session_host_keeps turning_tracking duplicate_session_unavailable powershell_clone not_now"`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** on all three OSes; live check each placement in zsh and bash on macOS and Linux, over SSH Integration to a Linux host, in WSL bash on Windows, and across a Termurion restart with the session host.
- [ ] **Step 5: Commit** `Session > Clone Session and it2 clone (iTerm2 9100bd28c 6b9b510e9 3d20a817c 0f1aba2c0 6a21b2b30 996b840e3 2bc6e5ffb c4a26a009 e43adb458 c5d721e8e)`.

### Task F3: Natural width moves to General > Experimental; vowel signs follow the host

Ports 4f01f69a4.

**Done-line:** `NaturalWidthComplexScripts` shows under General > Experimental with upstream's help and keeps its saved value; with it on, a spacing vowel sign joins its letter's cell for a local macOS shell and keeps its own cell for a local Linux or Windows shell and for SSH Integration to a host that is not a Mac; runs move left into blank cells before them; a run at the right edge tightens its last word by up to 20% before falling back to the grid. With it off, nothing changes.

**Files:** Modify `schema/global.toml:1662` (tab `General`, section `Experimental`; help from upstream's preferences.py line: `Draw words in Devanagari and similar scripts at their natural width instead of one letter cluster per cell? Vowel signs also stay in their letter's cell, as macOS programs expect, except over SSH integration to a host that isn't a Mac. Experimental.`, with "macOS programs" as written), `src/screen.rs:104` (`rule_width`), `crates/alacritty_terminal/src/term/mod.rs` (`WidthRule` gains `spacing_marks_join: bool`, recorded in its patch list), the session's host OS (local OS, or the conductor's reported remote OS), `src/natural_width.rs` (layout). Test: same files.

- [ ] **Step 1: Write the failing tests** (from `SpacingMarkCellAssignmentTests.swift` and `NaturalWidthLayoutTests.swift`): `natural_width_value_survives_the_move`, `spacing_mark_joins_on_a_mac_host`, `spacing_mark_keeps_its_cell_on_linux_and_windows`, `ssh_integration_to_linux_keeps_its_cell`, `setting_off_keeps_today_cells`, `run_moves_left_into_blank_cells`, `last_word_tightens_up_to_20_percent`, `past_20_percent_falls_back_to_the_grid`.
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test "natural_width spacing_mark ssh_integration_to_linux setting_off_keeps run_moves last_word past_20"`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** on all three OSes and all three draw-bench scripts with the setting off and on; hand check upstream's `tests/natural-width-demo.txt` on each OS.
- [ ] **Step 5: Commit** `Natural width under General > Experimental; vowel-sign cells follow the host; runs move left and tighten (iTerm2 4f01f69a4)`.

### Task F4: Complex scripts shape with ligatures off; shaped glyphs sit in their anchor's cell

Ports 689f9ab4b, d3d3ee714 (left open by 1.1.21 as R-F3a).

**Done-line:** with Non-ASCII Ligatures off and natural width off, a Devanagari conjunct, a Khmer coeng stack and Mongolian cursive joining form: the range of cells from the first to the last character of a cross-cell-shaping script on a row goes to the shaper as one piece (from the base of a leading spacing mark, over trailing spacing marks); every other row keeps the per-cell path, and a row of single code points below U+0900 is rejected with one comparison per cell. A shaped glyph is placed at its anchor character's draw cell, so `साकिनो` draws as written and `त्रि` keeps its pre-base vowel sign.

**Files:** Modify `src/scene.rs:2485-2590` (the piece builder: `group` also holds for a cross-cell range), `src/render.rs` (`cluster_fixes` and glyph placement report each glyph's anchor), `src/natural_width.rs` (`needs_cross_cell_shaping` already holds the table; add `cross_cell_range(cells) -> Option<Range<usize>>`). Test: `src/scene.rs`, `src/render.rs`.

- [ ] **Step 1: Write the failing tests** (from `ComplexShapingDetectorTests.swift` and `CoreTextGlyphAlignmentTests.swift`): `devanagari_conjunct_forms_with_ligatures_off`, `khmer_coeng_stack_forms`, `mongolian_joins`, `leading_spacing_mark_starts_at_its_base`, `trailing_spacing_marks_join_the_range`, `mark_is_drawn_once`, `ascii_row_is_rejected_in_one_pass` (a 300-column ASCII row does one comparison per cell), `vowel_sign_draws_in_its_base_cell`, `pre_base_vowel_sign_keeps_its_group`, and keep 1.1.21's `find_tags_and_note_boxes_follow_the_drawn_columns`, `find_cursor_centers_on_the_drawn_cell` and `redaction_rects_follow_the_drawn_columns` green.
- [ ] **Step 2: Run** `scripts/check-unix --linux-only --test "devanagari_conjunct khmer_coeng mongolian_joins leading_spacing trailing_spacing mark_is_drawn ascii_row_is_rejected vowel_sign_draws pre_base_vowel find_tags find_cursor redaction_rects"`. Expected: FAIL on the new tests.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** on all three OSes and all three draw-bench scripts (an all-ASCII screen: no regression; a Hindi screen: record the numbers in the report).
- [ ] **Step 5: Commit** `Complex scripts shape with ligatures off; shaped glyphs sit in their anchor's cell (iTerm2 689f9ab4b d3d3ee714)`.

**Wave F checkpoint:** hand checks recorded in `docs/port/unix-test-gaps.md`.

# Wave H: everything else still pending (added 2026-12-30, owner asked for it in this build)

Runs after Wave F and before G1. For a bug with an unknown cause: reproduce it, find the cause, then write the failing test. If it cannot be reproduced, report that; do not guess at a fix. For a parity item, read the current iTerm2 source in `target/iterm2-upstream` first and copy its behavior and wording. Each task runs its filters on all three OSes and ends in one commit per item.

### Task H1: Windows console: End Connection, and Ctrl+C while a shell starts

**Files:** `src/platform/windows/pty.rs` (`ignore_ctrl_c`, `taking_ctrl_c`), `src/ssh_live.rs:490`, the End Connection path, `reopen_app`.

- [ ] After End Connection in a PowerShell session the console keeps it2ssh's input mode, so Ctrl+C stops nothing there. Restore the mode the console had before it2ssh ran. Test: `end_connection_restores_the_console_mode`.
- [ ] Hold `CONSOLE.read()` while a shell starts, so a Ctrl+C at that moment cannot end the session host. Tests: `a_shell_start_holds_the_console_lock`, `host_ignores_ctrl_c_again_after_a_start`.
- [ ] Remove the Windows exception at `src/ssh_live.rs:490` if the first item makes it needless; start programs from `reopen_app` through the same helper.

### Task H2: Windows: it2ssh over Git Bash's ssh hangs, first key lost after `cls`

- [ ] `it2ssh` on a host reached with Git Bash's own `ssh` hangs the pane ("lost the remote's output"). Cause unknown.
- [ ] The first key typed after `cls` is lost in PowerShell and cmd. Cause unknown.

### Task H3: SSH sessions: small faults

- [ ] Split Pane of a plain ssh session connects to the resolved address, so a `Host` alias's settings are lost. Keep the words the person typed. Test: `split_of_plain_ssh_keeps_the_host_alias`.
- [ ] The sticky command line shows an ended ssh session's command. Test: `sticky_command_line_forgets_an_ended_ssh_command`.
- [ ] Disconnect names port 22 when the ssh config sets another. Test: `disconnect_names_the_configured_port`.
- [ ] Blank grey rows show under the ssh banner after a split.
- [ ] Each refused sequence writes one log line and can fill the 10 MB log. Limit it. Test: `refused_sequences_do_not_flood_the_log`.

### Task H4: Settings, help and focus: small faults

- [ ] "Remote host can control Termurion" looks enabled although its help says it is not available: draw it disabled.
- [ ] Settings > Advanced shows a `%APPDATA%` path on macOS and Linux: show the path of that OS.
- [ ] Help and the m14c checklist suggest `it2getvar session.columns`; only `columns` works. Check what iTerm2 accepts; fix the code or the text to match.
- [ ] Keys typed while a close or quit question is open run in the shell afterwards. They must not reach the shell.
- [ ] macOS: opening a file with `open` puts the terminal window over the Settings window. Compare with iTerm2 and match it.

### Task H5: The one macOS test failure in the 1.1.23 suite

`direct_bytes_reach_the_screen_once_with_the_thread` failed once on macOS and never again. The handover of a session between app and host may lose or repeat output.

- [ ] Read the handover for an ordering that can lose or repeat bytes, and force it in a test, as `src/app/parse_thread.rs` was fixed in 1.1.23. If no ordering can do it, show why and fix the test's own race.

### Task H6: Print inline images

**Files:** the print paths in `src/platform/{windows,macos,linux}/` and their shared row model.

- [ ] Print Screen, Selection and Buffer draw inline images (OSC 1337, sixel, kitty; the current frame of an animation) at their cells on all three OSes. Linux: images in the PDF. Tests: `print_rows_carry_their_images`, `an_image_cut_by_a_page_break_prints_on_both_pages`, `linux_pdf_holds_the_image`.

### Task H7: SGR-pixel mouse reports (mode 1016)

- [ ] `CSI ? 1016 h` reports the pointer in pixels with SGR framing, as iTerm2 does; DECRQM answers for 1016 (691f87977's mouse part); mode 1006 is unchanged; tmux and SSH panes follow iTerm2. Tests: `sgr_pixel_reports_pixels`, `decrqm_answers_1016`, `leaving_1016_restores_cell_reports`.

### Task H8: Cascade Windows in the real window order

- [ ] Stack windows in the real z-order (upstream `moveBehindCascade`), and keep a per-window minimum size for panes and the toolbelt. Wayland does not tell a program the order: keep the window-number order there and say so. Tests: `cascade_follows_the_z_order`, `cascade_keeps_the_minimum_size`.

### Task H9: Quick Look for local files

- [ ] A click bound to QuickLook, and hover where iTerm2 does it, shows a local file: `QLPreviewPanel` on macOS; on Windows and Linux the existing Quick Look popover for images, text and PDF, and today's default app for other kinds. Files on an SSH Integration host download first, as in iTerm2. All probes through `src/localfs.rs`. A previewed file never runs script and never loads the network. Tests: `quick_look_of_a_local_file_opens_a_preview`, `quick_look_never_runs_a_file`, `quick_look_probe_goes_through_the_judge`.

### Task H10: Browser leftovers

- [ ] Linux: check whether a key passed on by the tab switcher reaches the page since 1.1.22. If yes, correct `docs/parity/00-roadmap.md`; if no, carry the call through the web helper.
- [ ] macOS (R-B1c): the bridge script sends its own content-world mark with each notification post, so a click goes only to the document that posted. Test: `a_later_document_never_gets_the_click`.

**Wave H checkpoint:** full suites on all three OSes; the tmux hand check of `docs/TWEAKS.md` item 13 on each OS, recorded in `docs/port/unix-test-gaps.md`.

# Wave G: docs and release

### Task G1: Parity docs and the triage record

**Files:** `docs/parity/00-roadmap.md` (drop the R-F3a and 3d08ff7c9 paragraphs that this plan closed; add any new Unsupported rows), `docs/parity/01..03-*.md` rows these tasks closed, `src/parity_audit.rs`, `docs/help/` pages for Copy Special, Clone Session, kitty animation, tab titles and the Jobs window, `docs/port/iterm2-upstream-2026-12-29.md` (Termurion commits for each 1.1.24 item; sync point `d54edaaf6`).

- [ ] **Step 1:** Update the docs above.
- [ ] **Step 2:** Run `scripts/check-unix --linux-only --test parity_audit`. Expected: PASS with the new counts; update the 00 table to match.
- [ ] **Step 3: Commit** `Parity docs for 1.1.24 and upstream triage through d54edaaf6`.

### Task G2: Release 1.1.24 (controller)

- [ ] **Step 1:** Full suites on all three OSes (Linux split render and non-render), all three draw-bench scripts against 1.1.23, `scripts/cfg-audit`, `scripts/unix-gui-check`.
- [ ] **Step 2:** Bump to 1.1.24, update `docs/FIXES.md`, commit `release: v1.1.24`, tag `v1.1.24`, push, build and publish the Windows, macOS and Linux (AppImage) builds; verify every asset's SHA-256 after download.
- [ ] **Step 3: Install** on the four release hosts listed in `.superpowers/HANDOFF.md` section 0 (the Windows desktop, the work Mac, the macOS VM and the Linux laptop) and confirm `termurion --version` prints 1.1.24 on each. Do not drive apps on the work Mac.
- [ ] **Step 4: Mac look**: on the macOS VM, open Termurion, take a screenshot of the VM's screen and look at it: the window draws, Edit > Copy Special and Session > Clone Session show, a kitty animation plays, and the Jobs window opens and follows its window. Record the result and the release in `.superpowers/HANDOFF.md`.

---

## Not in this plan

| Item | Reason |
|---|---|
| Every 1.1.23 item (see Global Constraints) | Security plan 1.1.23 |
| The 3d08ff7c9 overlays parked as R-F3c (screenshot redaction, preview highlight, note bubble anchor, find-cursor spotlight) | Landed in 1.1.21 (`80e7b151`, `bfcf434f`); F4 keeps their tests green. Termurion has no find indicator to crop and no inline image drag |
| Per-language settings search stemming, CJK and Thai substrings (3d56c292f, 2ca9112bf, c60cd016f) | Termurion's UI is English only |
| "Resume SSH Integration?", "Connect to This Host Again?", "Connect to Nested Host Again?" | Termurion refuses those paths (stricter), pinned in 1.1.23 Task 4 |
| CSI 13 t | Not answered at all; pinned in 1.1.23 |
| Clone Session from PowerShell or cmd | `platform::Unsupported` (F2); needs a PowerShell state reporter first |
| Floating hotkey windows over a taskbar or panel | `platform::Unsupported` on Windows and Linux (D4) |
| Flathub and Snap Store packages | Separate project; a submission needs the owner's accounts and go-ahead |
| Live HDR checks | Need the owner's displays |
| kitty drops into a program on Wayland, owned alerts on Linux, Linux web notification limits | winit or WebKitGTK gives no way to do it yet (`docs/parity/00-roadmap.md`) |
| The SSH tier of OSC 72 | Large protocol item with its own trust design; needs its own plan |
