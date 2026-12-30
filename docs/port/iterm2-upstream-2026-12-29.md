# iTerm2 upstream since 2026-12-15 (triage, 2026-12-29)

Window: `e91d51295..d54edaaf6`, 291 commits (2026-12-15 to 2026-12-28, through the CVE-2026-160198 and CVE-2026-160199 fixes and the Companion 1.7 bump). Sync point: `d54edaaf6`. Prior record: `docs/port/iterm2-upstream-2026-12-15.md`; none of its "checked and not needed" calls comes back here. 1.1.23 takes the security and privacy items (`docs/superpowers/plans/2026-12-29-iterm2-security-parity-1.1.23.md`); 1.1.24 takes the rest (`docs/superpowers/plans/2026-12-29-iterm2-feature-parity-1.1.24.md`).

Working notes: `.superpowers/sdd/2026-12-29-iterm2-triage/triage-1.md` (items H1-*) and `triage-2.md` (items H2-*). Every lacking or partly present item below was checked again against `git show <sha>` and Termurion's source before it was planned; the corrections are listed at the end.

## Classes

The first half is entries 1 to 145 (2026-12-15 to 2026-12-19, `24d1b2bec` to `63e965ce8`), the second entries 146 to 291 (2026-12-19 to 2026-12-28, `6641c2e58` to `d54edaaf6`). Most of the window is upstream's Swift migration.

| Class | First half | Second half | Total |
|---|---|---|---|
| A, port or check | 23 | 56 | 79 |
| B, new feature or setting | 4 | 18 | 22 |
| C, not relevant (Swift ports, dossiers, characterization tests, nullability, ARC moves, new Settings window, Buddy and Companion apps, localization, build) | 118 | 72 | 190 |
| Total | 145 | 146 | 291 |

The 101 A and B commits group into 51 items: 25 lacking, 11 partly present, 9 present, 6 not needed. Two items left open by 1.1.21 are carried as R-F3a.

## Security fixes in 1.1.23

| Item | Upstream | Change | Termurion commits |
|---|---|---|---|
| H2-1 | c95a6f23f, 101705bd9, cb639f98e, 408823f1f | SSH Integration, its hook, framer recovery, ReportWindowFrame and CSI 14 t are refused when untrusted | 69eba7f0, 1495fa8f |
| H2-1 | b8d060070, 80a472864 | an it2ssh that SSH Integration cannot serve is explained and can be ended | 4b79adc8, 4d7484c9, ea402ea0 |
| H2-2 | 254b69486, e9fc6f267 | the hook needs the nonce of the bootstrap; Ctrl-C Ctrl-U before every line; it2ssh binds its arguments with a local key that no log shows | 3062c8df, a394687b, 6bf2b959, edfe9081 |
| H2-2 | 254b69486, 00c48fba5 | recovery and replay only for hops Termurion can vouch for | 173fc53f, 4ab453e0 |
| H2-5 | 0ba18b4ac, aff305c48 | kitty file transmissions read only whole PNG files by absolute path, never for a remote session | bb639fcb, 903fccef |
| H1-3 | 819d159f8 | animation frame intake with kitty's budget and bounds; wired in 1.1.24 | 0a473eba, a47813fd |
| H2-19 | c5d721e8e, e43adb458, 93d8a9ff2 | the shell state registry and its log filter; wired in 1.1.24 | a8547ae2, 770302bd, b470c420, c08791e7 |
| (before the window) | ad80b196b | the end of a framed shell and Disconnect send the framer's own quit | fbf3b712, 30e258a4 |
| (Termurion only) | none | a printed it2ssh pair types nothing where only the local shell reads; timed reads of /dev/tty on macOS | a3585265, 31193aa3, 30e258a4, 7eb4184a |

## Items

Status: L lacking, P partly present, Y present, N not needed. Plan: S = security plan 1.1.23 (task), F = feature plan 1.1.24 (task).

| Id | Upstream | Change (iTerm2's words) | Status | Plan |
|---|---|---|---|---|
| H1-1 | 24d1b2bec, 147861379 | "Skip saved actions whose values have the wrong types"; "Skip saved snippets whose values have the wrong types" | P | F A1 |
| H1-2 | a4b8c52ba | "Make Control-D in copy mode move down half a screen" | Y | |
| H1-3 | 819d159f8 | "Support animation in the kitty graphics protocol" | L | S 7 (frame intake and limits), F C1 (protocol, drawing, refresh) |
| H1-4 | bcce1eac2 | "Let floating hotkey windows cover a Dock at the bottom of the screen" | L | F D4 |
| H1-5 | 1718e2712 | "Add a button to switch a release or beta build to nightly builds" | N | |
| H1-6 | ee379a7bf, 2791ca26d | "drop the URL store values saved by iTerm2 3.4 before loading them" | N | |
| H1-7 | 6fddd900c | "Log why no profiles were loaded at launch" | Y | |
| H1-8 | d1d2690bb, de5418311 | "Allow dragging tabs between windows when the tab bar is sorted"; "Keep the API's tab reorder out of the sorted-bar drop rules" | L | F D1 |
| H1-9 | 8d6de11ab | "Don't count websocket monitors as Claude Code background tasks" | L | F A1 |
| H1-10 | 77595afd0 | "Keep the hover cue's underline on a Cmd-click so the link opens once" | Y | |
| H1-11 | bf90260fb, 4675cb66f | "Keep split windows from growing with each font size round trip"; "Snap window size to cells only while the user drags" | Y (the growth); the rounding loss is H2-26 | F D3 |
| H1-12 | e1adbdf8d | "Don't crash opening a status bar popover for a component not on screen" (NOT_VISIBLE) | P | F A4 |
| H1-13 | c94fc0594 | "Reduce main-thread load from tabs that retitle often" | Y | |
| H1-14 | 4f01f69a4 | "Move natural width to Experimental and match vowel-sign cells to the host" | P | F F3 |
| H1-15 | a3adabc47 | "Fade tab progress bars into their tab so they read as part of it" | L | F D2 |
| H1-16 | 0217b3032 | "Don't crash on a poly-modal alert with a wrong-typed element" | N | |
| H1-17 | 9d7c7c4cd | "Make clicks on an HTML status bar component from a script work" | Y | |
| H1-18 | c223303e1 | "Add GPT-6.3 Astra and drop retired models from the AI model catalog" | L | F A1 |
| H1-19 | 3d56c292f, efbae542e, 2ca9112bf, c60cd016f | "Fold more letter variants when normalizing settings search words" (the other three are for non-English UIs) | P | F A1 |
| H1-20 | e60e8ccc8 | "Skip storing Disable Printing when the print guard's profile is gone" | Y | |
| H2-1 | c95a6f23f, 101705bd9, cb639f98e, 408823f1f, b8d060070, 80a472864 | "Refuse SSH integration, framer recovery and ReportWindowFrame when untrusted"; "Refuse the SSH conductor hook when untrusted"; "Refuse CSI 13 t and CSI 14 t when untrusted"; "Explain and end it2ssh connections that SSH Integration can't serve" | L | S 1, S 5 |
| H2-2 | 254b69486, 00c48fba5, e9fc6f267 | "Harden SSH Integration against forged control sequences"; "Confirm nested SSH Integration hops before replaying them"; "Keep the bind key socket path out of the retrospective log" (CVE-2026-160198, CVE-2026-160199) | P | S 2, S 3, S 4, S 5 |
| H2-3 | 47098c584 | "Split SSH Integration sessions to their host after a title change, and explain refusals" | L | F E1 |
| H2-4 | 6481023cd | "Run the nested SSH Integration jump script with bash on dash hosts" | L | F A3 |
| H2-5 | 0ba18b4ac, aff305c48 | "Read only whole PNG files for kitty file transmissions"; "Require an absolute path for a kitty file transmission" | L | S 6 |
| H2-6 | c7f29ab63 | "Keep non-ASCII bytes in a DCS payload" | L | F A2 |
| H2-7 | 691f87977, 4fe44e455, 96ce7d5eb | "Fix several SGR parsing and DECRQM/DECRQSS reporting bugs" | P (lacking only: 4:6 and up is ignored) | F A2 |
| H2-8 | 753be4a4e | "Report FILE as Fi in the feature report" | L | F A2 |
| H2-9 | 0207cecb8 | "Pin tmux window sizes on attach from tmux 3.4, not just 3.8" | L | F B1 |
| H2-10 | cc651f091, dcc098dbd, eaaae16e5, afa4db31c, eb8050926 | "Restore only the lines tmux restores when a tmux pane is resized"; "Use tmux's count of scrolled lines after attaching" | L | F B2 |
| H2-11 | 7eacc6e43 | "Restore a zoomed tmux pane at the size tmux captured it at" | P | F B2 |
| H2-12 | 92f5f0269, 43dd9ee3b | "Show a zoomed tmux floating pane filling the tab" (43dd9ee3b is NSTabView focus: not needed) | P | F B3 |
| H2-13 | dd7219cb5 | "Select tmux's current window when attaching" | L | F B1 |
| H2-14 | 6229f3999 | "Keep tmux integration attached when quit leaves sessions running" | L | F B1 |
| H2-15 | a8c51ec32 | "Write raw and asciicast logs from what the parser consumed" | L | F E2 |
| H2-16 | 7ec5fa420, ab5800308, aa46e3391, d1a9430da, 6ced1cb28 (tcsh keys) | "Make Option-Left and Option-Right move by word in zsh and bash"; "Keep zsh prompts marked when a theme hook is added later"; "Let zsh and bash users turn off command marks and key bindings" | L | F E3 |
| H2-17 | c4a26a009 (it2ssh part), 4d7d64a41 | "fix it2ssh misreading combined ssh options before the host, such as -AX or -p2222" | L | F A3 |
| H2-18 | 6ced1cb28 (login shell part) | SSH profiles ran it2ssh through the login shell as a quoted path, which nushell and xonsh take as a string | L | F A3 |
| H2-19 | 9100bd28c, 437cbb912, 6b9b510e9, 6ced1cb28, b850708db, 2bc6e5ffb, 93d8a9ff2, 5f692479c, c4a26a009 (hint), c5d721e8e, e43adb458, 3d20a817c, 6dc9c64b1, 0f1aba2c0, 6a21b2b30, 996b840e3 | "Add Session > Clone Session"; "Add it2 clone to open a session where the shell is"; "Collect shell state for Clone Session" | L | S 8 (state registry and secrecy), F F2 (menu, it2 clone, launch) |
| H2-20 | 496fc6db8 | "Add Copy Special for copying commands without their prompts" | L | F F1 |
| H2-21 | 1f693a703 | "Let the Jobs tool open its job list in a resizable window" | L | F D5 |
| H2-22 | 72def3e62 | "Let tab titles read HTML only between <html> and </html>" | P | F D2 |
| H2-23 | 1696fb138 | "Refuse workgroup browser URLs the browser would ignore" | L | F A4 |
| H2-24 | 9c495bbcc | "Say how to add a workgroup in the Enter Workgroup trigger's empty menu" | L | F A4 |
| H2-25 | 8377af62b | "Apply a changed left tab bar width setting to open windows" | P | F A4 |
| H2-26 | 3309d86b1 | "Restore the window after a font round trip in a split window" | P | F D3 |
| H2-27 | 56db42ebe, 1eda844a4 | "Count the unpause request when opening tmux windows"; "Restore tmux's saved cursor when leaving the alternate screen after attaching" | Y | |
| H2-28 | 1051dcebc, 7f6cdd9bb, 5b672f178, 156c65f7c, f4fa6b035 | "Handle color escape sequences without pausing token execution"; "Log HTML with the colors in effect when the text arrived" | N (f4fa6b035 Y) | |
| H2-29 | b3d49c4c7, 615f58474 | "Fix a hang when unfolding a fold with many marks" | N | |
| H2-30 | 5ae8de2de, 6cc9fa8a9, b22329a3c, 38e9788f4, 1feed87e7 | Right-click crash, Select Menu Item picking the wrong Actions item, kitty images restored at point size, orphaned workgroup duplicates | N | |
| H2-31 | 0c5c28602, 26316e74d | "Discard status bar component edits on Cancel"; "Fix Minimal's outline beside a selected last tab and on right tab bars" | Y | |
| R-F3a | 689f9ab4b, d3d3ee714 (from the 2026-12-15 window) | "Shape complex scripts on the GPU renderer with ligatures off"; "Draw shaped GPU glyphs in their anchor's cell" | L | F F4 |

### Where each item stands in Termurion

- **H1-1.** `UserAction::from_json` and `Snippet::from_json` never panic; a wrong-typed value reads as 0 or "" and the entry is kept. Lacking: skip an entry whose `applyMode`, `escaping`, title, parameter, value, guid or tags have the wrong type, read numeric strings for `action` and `version` as `-intValue` does, report such an import as malformed.
- **H1-3.** `src/kitty.rs` answers every animation action with `"EINVAL:Animation is not supported"` and drops chunked `a=f` loads (`RefusedFrameLoad`). Frames come from program output, so the frame intake is a security item.
- **H1-4.** `platform::macos::hotkey::monitor_rects` returns `visibleFrame`, so a floating Left or Right of Screen hotkey window stops above a bottom Dock.
- **H1-8.** A press on a tab in a sorted bar is a window drag only (`tab_drag_press`); `own_bar_drop_multi`, `own_bar_group_drop` and `tab_drag::can_drag_selection` refuse a sorted bar; `tab_drag::exceeded` measures only across the bar.
- **H1-9.** `cc_status::background_count` counts every unfinished entry.
- **H1-12.** `api_status_bar_component` answers OK for a hidden component and `open_html_popover` anchors at the window's top center. Upstream adds `NOT_VISIBLE = 4` to `StatusBarComponentResponse.Status`.
- **H1-14.** The setting is under Advanced > Experimental Features; upstream moved it to General > Experimental. `rule_width` gives a spacing mark its own cell always (glibc's rule); runs do not move left into blank cells and the last word is never tightened.
- **H1-15.** `scene::progress_bar` draws a flat band at the tab cell's top.
- **H1-18.** `resources/ai/ai-models.json` is catalog version 7, without `gpt-6.3-astra` and with gpt-5, gpt-5-mini, gpt-5-nano, o3, o3-pro and claude-sonnet-4-5.
- **H1-19.** `settings_search::words` lowercases and stems but folds no accents, `ß` or widths.
- **H2-1.** `marks.rs` takes OSC 1337 `it2ssh`, `SendConductor` and `ReportWindowFrame` whatever the trust; `ssh_hook.rs` takes `ESC P 2000 p` and OSC 134 recovery with no trust input; CSI 14 t is answered by `alacritty_terminal::Term::text_area_size_pixels` whatever the trust. CSI 13 t is not implemented. The setting's help text in `schema/global.toml` still has the list from before this window too (no ReportWindowFrame, ReportScreenFrames, it2ssh, SendConductor, OSC 134).
- **H2-2.** Present: one-shot origin tokens (`ssh_secret.rs`, checked in `app/ssh_app.rs`), only vouched hops replay (`Conductor::reconnect_hops`), the ssh word allowlist (`ssh_jumps::safe_hops`), quoted hop words. Lacking: `^C^U` before conductor lines, the SendConductor nonce, the it2ssh argument binding with a bind key, recovery only under a framing conductor, the bind key kept out of logs. Termurion never replays nested hops and never replays a connection saved without an origin: stricter than upstream's "Connect to Nested Host Again?" and "Connect to This Host Again?", kept.
- **H2-3.** `split_from` returns `SplitFrom::Divorced` before it looks at the conductor, so a divorced SSH session splits to a local shell; refusals say nothing.
- **H2-4.** `ssh_jumps::jump_script` writes `#!/usr/bin/env bash` and bash code that the framer runs with /bin/sh.
- **H2-5.** `kitty::read_media` reads any format, offset and size for `t=f`, checks no PNG signature, resolves a relative name against Termurion's working folder, and does not refuse remote sessions.
- **H2-6.** `osc.rs` keeps only bytes up to 0x7E in a DCS, and vendored vte's `advance_dcs_passthrough` drops 0x80 and up and unhooks on 0x9C.
- **H2-7.** Only `4:6` and up is lacking (vte `[4, ..] => Underline`). DECRQM 1016 needs SGR-pixel mouse mode, which Termurion lacks (older gap, outside this window).
- **H2-8.** `osc1337::capabilities` ends with `F` for files.
- **H2-9.** `TmuxController::can_pin_window_sizes` needs 3.8.
- **H2-10, H2-11.** No scrolled-lines count; a growing tmux pane brings back as many lines as fit; a kept zoom restores the capture at the layout cell's size.
- **H2-12.** A zoomed float is reported; not checked: Maximize with a float in front of a zoomed pane, moving between tiled panes, the zoom flag on a layout change that adds panes.
- **H2-13.** Initial windows open with `background: false`, so the last one is selected.
- **H2-14.** `save_state_for_quit` always detaches tmux.
- **H2-15.** `Pane::pump_until` calls `log_raw` before `hook_output`.
- **H2-16.** Bundled scripts are bash 25, fish 29, nu 2, tcsh 13, xonsh 6, zsh 23; upstream at `d54edaaf6` is bash 28, fish 30, nu 3, tcsh 14, xonsh 7, zsh 28. `shell_version::LATEST` is bash 22, fish 25, nu 1, tcsh 9, xonsh 4, zsh 19.
- **H2-17.** The bug is in two places: `src/util_it2ssh.rs::parse` (`expect_value = !boolean.contains(&a[1..])`, the first hop) and `resources/ssh/it2ssh` line 171 (nested hops, embedded by `ssh_jumps::IT2SSH`).
- **H2-18.** `profile::command_line` always writes `"\"{exe}\""`.
- **H2-19.** No clone, no `OSC 1337;CloneState`, no `ITERM2_CLONE_TOKEN`.
- **H2-20.** Copy with Styles and Copy with Control Sequences exist (`styled_copy.rs`); no Copy Special submenu.
- **H2-21.** The Jobs tool has no pop-out.
- **H2-22.** `HTMLTabTitles` is a bool.
- **H2-23.** `WorkgroupInstance::set_member_variable` reports success for a URL the browser ignores.
- **H2-24.** `settings_triggers::workgroup_choices` gives an empty list.
- **H2-25.** Open windows read `LeftTabBarWidth` only at creation; the drag already starts from the drawn width.
- **H2-26.** `resize_text` fits the window to the focused pane's grid, which loses rows and columns to rounding in split windows.
- **R-F3a.** With Non-ASCII Ligatures off, `scene.rs` gives every non-ASCII cell its own piece (`group = draw.ligatures.non_ascii`), so a Devanagari conjunct never forms with natural width off; a spacing vowel sign is drawn at its own cell, not its base's.

## OS parity matrix

How each lacking or partly present item lands. "Native" uses the OS's own facility, "in-window" is drawn or handled inside Termurion's window the same way on every OS, "Unsupported" is `platform::Unsupported` with the reason shown. macOS cells hold for macOS 26 and macOS 27 unless they say otherwise.

| Id | Windows 10/11 | macOS 26 and 27 | Linux X11 | Linux Wayland |
|---|---|---|---|---|
| H1-1 | in-window (model) | in-window (model) | in-window (model) | in-window (model) |
| H1-3 | in-window (frames drawn by Termurion's renderer); `t=s` refused as today | in-window; `t=s` refused | in-window; `t=s` refused | in-window; `t=s` refused |
| H1-4 | Unsupported: "the taskbar reserves its space; there is no Dock to cover" | native: floating hotkey windows lay out in `visibleFrame` plus the Dock area and keep that frame against AppKit's constraint; same on 26 and 27 (hand check on both) | Unsupported: "panels reserve their space; there is no Dock to cover" | Unsupported: same reason as X11 |
| H1-8 | in-window (own tab bar) | in-window | in-window | in-window |
| H1-9 | in-window (hook payload) | in-window | in-window | in-window |
| H1-12 | in-window (API answer) | in-window | in-window | in-window |
| H1-14 | in-window; a local shell's spacing mark keeps its own cell (ConPTY and WSL glibc); SSH Integration follows the remote OS | in-window; a local shell's spacing mark joins its letter's cell (macOS wcwidth); SSH Integration to a host that is not a Mac gives it its own cell | in-window; local shell: own cell (glibc); SSH Integration follows the remote OS | same as X11 |
| H1-15 | in-window | in-window | in-window | in-window |
| H1-18 | in-window (bundled data) | in-window | in-window | in-window |
| H1-19 | in-window | in-window | in-window | in-window |
| H2-1 | in-window (parser gates); End Connection ends it2ssh.exe and its ssh children deepest first with process-tree terminate through `platform` | in-window; End Connection sends SIGTERM deepest first | in-window; SIGTERM deepest first | in-window; SIGTERM deepest first |
| H2-2 | native: the bind key pipe is a second named pipe through `platform::ipc`, owner-only | native: a second Unix socket beside the secret socket, mode 0600 | native: Unix socket, 0600 | native: Unix socket, 0600 |
| H2-3 | in-window | in-window | in-window | in-window |
| H2-4 | remote side only (the hop host runs /bin/sh) | remote side only | remote side only | remote side only |
| H2-5 | in-window; "absolute" is a drive-letter path (`C:\...`); UNC is already refused by `LocalPath::judge` | in-window; absolute is `/...` | in-window; `/...` | in-window; `/...` |
| H2-6 | in-window (vte patch) | in-window | in-window | in-window |
| H2-7 | in-window (vte patch) | in-window | in-window | in-window |
| H2-8 | in-window | in-window | in-window | in-window |
| H2-9 | in-window; psmux keeps the old attach path unless it accepts `refresh-client -C @W:WxH` (checked live) | in-window | in-window | in-window |
| H2-10 | in-window | in-window | in-window | in-window |
| H2-11 | in-window | in-window | in-window | in-window |
| H2-12 | in-window (needs a tmux with floating panes) | in-window | in-window | in-window |
| H2-13 | in-window | in-window | in-window | in-window |
| H2-14 | in-window (session host on every OS) | in-window | in-window | in-window |
| H2-15 | in-window | in-window | in-window | in-window |
| H2-16 | WSL and remote shells get the new scripts; Alt-Left and Alt-Right send `ESC [1;3D` and `ESC [1;3C`; PowerShell integration unchanged | native shells (zsh, bash, fish, tcsh, nu, xonsh); Option-Left and Option-Right send `ESC [1;3D` and `ESC [1;3C` | native shells; Alt-Left and Alt-Right | native shells; Alt-Left and Alt-Right |
| H2-17 | Rust it2ssh (first hop) and the bundled bash it2ssh (nested hops) | same | same | same |
| H2-18 | nothing to change: no login-shell wrap; the path keeps its quotes for CreateProcess | native: quote the it2ssh path only when it needs quotes | same as macOS | same as macOS |
| H2-19 | WSL shells and SSH Integration shells clone; PowerShell and cmd: Unsupported, "Clone Session needs Shell Integration for bash, zsh, fish, tcsh, xonsh or nu; PowerShell and cmd do not report shell state yet" | native (all six shells) | native | native |
| H2-20 | native clipboard: CF_HTML plus text, as Copy with Styles does | native: public.html plus text | native: text/html plus text | native: text/html plus text |
| H2-21 | native: an owned top-level window that follows the terminal window | native: a child NSWindow | a top-level window (winit 0.30 gives no transient-for); hides and shows with its terminal window by Termurion | same as X11 (no Wayland parent in winit 0.30) |
| H2-22 | in-window | in-window | in-window | in-window |
| H2-23 | in-window (where a browser pane runs; elsewhere browser members already fall back with a reason) | in-window | in-window | in-window |
| H2-24 | in-window | in-window | in-window | in-window |
| H2-25 | in-window | in-window | in-window | in-window |
| H2-26 | in-window | in-window | in-window | in-window |
| R-F3a | in-window (Termurion's renderer) | in-window | in-window | in-window |

## Checked and not needed

| Upstream | Why |
|---|---|
| 1718e2712 | Termurion has no nightly builds; its feed is GitHub releases with the prerelease switch |
| ee379a7bf, 2791ca26d | iTerm2 3.4's `restorable-state.sqlite`, which Termurion never reads |
| 0217b3032 | Termurion has no `get_poly_modal_alert`; `alert_buttons` already drops non-string buttons |
| 1051dcebc, 7f6cdd9bb, 5b672f178, 156c65f7c | iTerm2's mutation-thread pause; OSC colors apply inside Termurion's parse |
| b3d49c4c7, 615f58474 | Folds keep rows on the rows themselves; no per-object placement walk |
| 5ae8de2de | A Swift non-optional parameter; Rust's `Option` cannot crash there |
| 6cc9fa8a9, b22329a3c | Select Menu Item resolves from the static menu table, which has no Edit > Actions entries |
| 38e9788f4 | `KittyStore::restore_store` restores by saved pixels, never by DPI |
| 1feed87e7 | tmux workgroup adoption never untags a waiting member |
| 43dd9ee3b | NSTabView first-responder restore |
| 3d56c292f, 2ca9112bf, c60cd016f | Per-language stemming and CJK and Thai substrings: Termurion's UI is English only |
| a4b8c52ba, 6fddd900c, 77595afd0, c94fc0594, 9d7c7c4cd, e60e8ccc8, 56db42ebe, 1eda844a4, f4fa6b035, 0c5c28602, 26316e74d | Already present (H1-2, H1-7, H1-10, H1-13, H1-17, H1-20, H2-27, H2-28, H2-31) |
| bf90260fb, 4675cb66f | Present: the window fits the tab's grid measured before the change, and cells snap only on edge drags. The test that pins the round trip lands with H2-26 |
| 3d08ff7c9 overlay parts carried as R-F3c | Landed in 1.1.21: screenshot Redact and Highlight boxes, the preview and the blur follow the drawn columns (`80e7b151`); the note bubble anchor and the Find Cursor center follow them (`bfcf434f`). Termurion has no find indicator to crop and no inline image drag |
| 13 t (cb639f98e first half) | Termurion does not answer CSI 13 t at all, so there is nothing to gate; a test pins that it stays unanswered |

## Corrections to the working triage

- H2-16: upstream's latest versions at `d54edaaf6` are bash 28 and zsh 28 (not bash 27), with fish 30, nu 3, tcsh 14 and xonsh 7 (`iTermLatestVersionByShell.h`). Termurion's bundled fish, nu, tcsh and xonsh scripts are one version behind too, and `shell_version::LATEST` lags every shell.
- H2-17: Termurion's first hop runs its own Rust it2ssh (`src/util_it2ssh.rs::parse`), which has the same combined-option bug; `resources/ssh/it2ssh` serves only nested hops. Both get the fix.
- H2-2: the binding cannot go in `resources/ssh/it2ssh` alone, because the first hop's token comes from the Rust it2ssh through `platform::ssh_secret::fetch`; the bind key fetch and the `it2sshBind` OSC go in `src/util_it2ssh.rs`. The bash script takes upstream's lines to stay in step with it, though a nested hop never reaches a bind key. The token is checked in `app/ssh_app.rs`, which becomes a claim with arguments.
- H2-1: the setting's help text lacked the earlier list too; 1.1.23 takes upstream's text after both 408823f1f and cb639f98e.
- H1-3: its frames come from program output, so the frame intake, budget and composition bounds are a security task (1.1.23); playing and drawing are the feature task (1.1.24).
- H2-19: the shell-state registry is a whole environment, so its rules (token, key, memory only, kept out of logs, arguments and arrangements) are a security task in 1.1.23; the menu, `it2 clone` and the launch are 1.1.24.
- R-F3c (the 1.1.21 parked overlays): already landed, see the table above; only R-F3a (689f9ab4b, d3d3ee714) is carried.
- H1-11 and H2-26 are one area: the growth is fixed, the rounding loss is not.
