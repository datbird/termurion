# Fixes and tweaks

Things found while using Termurion after 0.0.1-beta1. Add new items at the end of Open. Each
item says what is wrong, what it should do, and where it was seen. Move an item to Done with its
commit. The list from before the beta is in [`TWEAKS.md`](TWEAKS.md).

## Open

(none)

## In progress

(none)

## Done

78. **On Windows, Ctrl+C did not stop a program running in a PowerShell or cmd session, such as `ping -t`.** Seen in the live checks of 1.1.23 and in 1.1.22. Git Bash and programs on a remote host were not affected. Done in 1.1.23: the session host ignores Ctrl+C to protect its sessions, and Windows passed that on to every shell it started. It now starts each shell with Ctrl+C on, and goes on ignoring it itself. Tests: `a_signal_goes_through_the_host` (a sent signal and the typed key) and `ctrl_c_ends_a_flood_while_it_is_read`; their programs used to switch Ctrl+C on by themselves, which hid this. Commits: 0a765b1c. Sessions kept from an earlier version need a new session host first: quit Termurion and end those sessions once.

77. **Termurion could hang as it quit while a session was printing.** Found as a rare hang of a test; earlier versions have it too. Done in 1.1.23: the parse thread unlocks its queue while it tells the main thread about new output, and it missed a stop that came in that moment, so the quit waited for a thread that nothing woke. It now looks for the stop again after each such message. Tests: `a_stop_during_a_post_ends_the_thread`. Commits: c3b9c079.

76. **`exit` or Disconnect in an SSH Integration session could leave the connection open, `it2ssh`, `it2check` and `it2getvar` did not wait for Termurion's replies on macOS, and keys typed for a nested host could reach the outer host when its reconnection failed.** Found while the security work below was reviewed and tested; all three are in earlier versions. Done in 1.1.23: the end of the login shell and Shell > ssh > Disconnect now send the framer its own quit command, once, so `ssh` ends and the shell before it returns; timed reads of the terminal on macOS use `select()`, because Darwin's `poll()` refuses `/dev/tty`; keys held for a nested host are dropped when that host does not come back in time or refuses. A restarted shell keeps no `it2ssh` state. Tests: `the_framer_ends_at_the_quit_it_is_sent`, `a_nested_shells_end_quits_the_nested_framer`, `the_controlling_terminal_is_read_with_and_without_a_timeout`, `the_utilities_get_their_replies_through_a_pty`, `recovery_needs_the_nested_hop_for_the_keys_typed_for_it`, `program_ended_forgets_the_it2ssh_handshake`, and the live test `exit_and_disconnect_end_the_connection` on all three systems. Commits: 7eb4184a, 4d7484c9, ea402ea0, fbf3b712, 30e258a4.

75. **Showing a file or a log that holds `it2ssh`'s own sequences made Termurion type its SSH bootstrap into the local shell and hold the keyboard.** Found in review; it is in earlier versions, and iTerm2 does the same. Done in 1.1.23: a request with no token of ours is refused, and nothing is typed or held, where only the local shell reads: no `ssh`, `it2ssh` or `wsl` in front of it (on Windows also none on the pane's own console, which covers Git Bash). A WSL shell, a tmux integration session and a host reached by plain `ssh` still answer such a request, as in iTerm2, so its `it2ssh` script goes on working there. A script `it2ssh` on a host reached by something other than `ssh` (mosh, telnet, `docker exec`) no longer gets SSH Integration. Tests: `printed_it2ssh_pair_types_nothing_into_a_local_shell`, `printed_bare_it2ssh_holds_no_keys_in_a_local_shell`, `many_printed_it2ssh_pairs_look_at_the_processes_seldom`, `send_conductor_from_a_host_that_hung_up_types_nothing`, `an_ssh_that_git_bash_runs_is_in_front`, and `a_printed_it2ssh_pair_leaves_a_real_shell_usable` with a real shell. Commits: a3585265, 31193aa3, 30e258a4.

74. **A kitty graphics program could have Termurion open any file, by a relative name, at any offset, in any format, and also from a remote session.** iTerm2's fixes 0ba18b4ac and aff305c48. Done in 1.1.23: a file transmission loads only a whole PNG file named by its absolute path, the PNG signature is checked first, and a session known to be on another computer can name no file or temporary file; that knowledge covers a framer's pane peers and a shell taken back after Termurion was closed, and ends when the shell is restarted. Images sent directly work as before. Tests: `relative_file_name_is_refused_before_any_probe`, `non_png_file_is_refused_whatever_its_size`, `whole_png_file_still_loads`, `remote_session_refuses_file_and_temp_media`, `the_remote_verdict_travels_with_a_hosted_session`, `a_restarted_pane_is_local_again`. Commits: bb639fcb, 903fccef.

73. **An `it2ssh` or SSH profile started while "Disable potentially insecure escape sequences" was on left a session that took no typing and did not say why.** iTerm2's b8d060070 and 80a472864. Done in 1.1.23: a bar in the session explains it, and its End Connection button ends that `it2ssh` and its `ssh`, deepest first, and never the shell, also when `ssh` was only just starting. Tests: `end_connection_ends_a_real_it2ssh_and_leaves_its_shell`, `end_connection_ends_an_ssh_that_was_just_starting`, `end_connection_never_signals_the_shell`, `end_connection_terminates_only_the_process_it_saw`. Commits: 4b79adc8, 4d7484c9, ea402ea0.

72. **Forged SSH Integration sequences could start a conductor or a recovery, or add a hop that a reconnection then followed (CVE-2026-160198 and CVE-2026-160199 in iTerm2).** iTerm2's 254b69486, 00c48fba5 and e9fc6f267. Done in 1.1.23: the hook must carry the one-time value that Termurion put in the bootstrap it typed; every line Termurion types to a conductor or framer begins with Ctrl-C and Ctrl-U; `it2ssh` binds its own arguments to its token through a private local key, so output from a host cannot replace them; recovery starts only where a framing conductor runs at that depth; Split Pane, Duplicate Session and reconnection start only hops Termurion can vouch for. A connection dropped at a nested host still brings that host back. Tests: `replayed_hook_from_a_log_is_refused_when_trusted`, `server_binding_without_a_key_is_refused`, `server_binding_after_it2sshs_does_not_replace_it`, `nested_hop_is_never_replayed`, `recovery_needs_a_framing_conductor_at_that_depth`, `line_safety_every_framer_command_and_its_continuations`, `bind_key_path_never_reaches_the_ring`. Commits: 3062c8df, a394687b, 6bf2b959, edfe9081, 173fc53f, 4ab453e0.

71. **"Disable potentially insecure escape sequences" did not cover SSH Integration, its recovery, the window frame report or the text area size report.** iTerm2's c95a6f23f, 101705bd9, cb639f98e and 408823f1f. Done in 1.1.23: with the setting on, Termurion refuses `it2ssh`, `SendConductor`, the SSH hook, framer recovery, `ReportWindowFrame` and CSI 14 t, and the setting's help lists them. What already runs when the setting goes on is not cut off. This release also carries the frame store for kitty animations and the private store for shell state, both with limits against hostile input; no program can reach either one before 1.1.24. Tests: `untrusted_send_conductor_types_nothing`, `untrusted_osc134_starts_no_recovery`, `untrusted_init_line_of_a_begun_hook_is_refused`, `untrusted_csi_14t_answers_nothing`, `insecure_setting_help_names_every_refused_sequence`, `frames_count_against_the_shared_budget`, `every_log_starts_through_attach_log`. Commits: 69eba7f0, 1495fa8f, 0a473eba, a47813fd, a8547ae2, 770302bd, b470c420, c08791e7.

70. **Quit Termurion picked from the menu bar icon's menu could crash Termurion on macOS 27 as it quit ("Termurion quit unexpectedly"), when every window had been closed to the menu bar.** Seen twice on macOS 27.2.1 in 1.1.21; the same steps are in earlier versions. Done in 1.1.22: the icon's menu runs its own loop inside the event loop's callback, and the Quit ended the app in that same callback, where the event loop closed every window of the process; the close released AppKit's own menu window, which crashed when the callback ended. The event loop now closes only Termurion's own windows when the app ends (and at launch fronts only its own), the Dock icon coming back makes only a Termurion window key, never a menu or the color panel, and a pick from the icon's menu or any other pop-up menu (a pane's context menu too) runs right after the menu's callback has ended, so nothing a pick does (Quit, New Window, Close) runs while AppKit is still taking its menu down. Nothing else changes: the menu, its items and what each one does are as before. Tests: `a_menu_pick_runs_in_the_pass_after_its_menu`, `walks_of_every_macos_window_touch_only_winit_windows`, and the macOS live probe `tray_quit_probe` (`scripts/check-unix --mac-only --probe trayquit`), which opens the status item's menu from inside the event loop's callback, picks Quit in it and checks that the exit closes Termurion's window and leaves a window it did not make alone. Commits: d0b6f02f, e915b328, b1f8836c.

69. **Linux browser panes could all fail with "web view stopped working", Linux pages never got a key's release, a shortcut that moved the keyboard could type its own key into the new target (Ctrl+L left an "l" in the address field on Windows), a key passed on by the tab switcher to a page whose address field had the keyboard could be lost, and the page could get the committing key's release twice.** Seen on a GNOME desktop (Xwayland), under Xvfb and in hand runs on Windows. Done in 1.1.22: the Linux web helper gets the audited set of variables GTK and WebKitGTK need on X11, Wayland and desktops without systemd (the display and its X cookie `XAUTHORITY`, the session bus, the user's folders, desktop names, the named locale categories and time zone, and WebKitGTK's documented graphics switches), and never one that loads code or may hold a secret; it uses the app's own window system, so an app on X11 gets an X11 helper (on a system whose GTK 3 lacks the X11 backend, an app on XWayland now gets no helper instead of a Wayland one, said once in the log and by the pane's banner); a helper that still cannot open the display says so, and the app logs the cause once, naming the helper's display variables and backend; a page that has the keyboard on Linux gets every key's release, while Caps Lock is still tracked and a terminal program still gets the release of a press it got; a key already held when a window gets the keyboard is never a keystroke there, so Ctrl+L, Alt+D or a shortcut that raises another window no longer types its key into the field or window it moved to (Windows and X11); a key that ends a tab switch onto a page whose address field has the keyboard commits the switch and is typed into the field on every system, as iTerm2 hands it to the first responder; on Linux the page gets the committing key's real release exactly once, whenever it comes, and none for a press that was dropped. Tests: `helper_reaches_a_display_that_needs_a_cookie`, `keys_reach_the_page_down_and_up`, `helper_env_is_scrubbed`, `the_no_display_cause_names_variables_not_values`, `a_page_gets_the_release_of_every_key_it_got`, `a_key_held_across_a_focus_move_types_nothing_in_the_new_target`, `a_passed_on_key_reaches_the_tab_switched_to`, `a_passed_on_key_types_into_the_address_field_that_has_the_keyboard`, `the_committing_keys_release_goes_exactly_once`, `keys_typed_while_a_key_is_held_wait_behind_it`. Commits: ca55d436, 2427e099, a26473a0, 9418f07f, 8fe9ed03, 0b4e54ec, b226f46a, 53c39f54, 32f1f43f.

68. **A key passed on by the tab switcher could miss the page, and the Linux hotkey window could hide as it opened.** Seen on Linux under X11. Done in 1.1.21: the key that ends a tab switch reaches the page switched to on every system, after that page is shown and focused, and keys typed right after it follow it in order; a page that does not come up within 1 s drops them with one log line; the hotkey window hides on a focus loss only after it has had focus since its show, as iTerm2 does, so a late focus loss no longer hides it as it opens. Tests: `a_held_key_goes_only_once_the_page_is_up`, `keys_typed_while_a_key_is_held_wait_behind_it`, `a_passed_on_key_waits_for_the_page_focus`, `a_loss_before_the_first_focus_does_not_hide`. Commits: c639f848, 6ccf4ddb, 310b4483, 040fb8ea, 76afd0f2.

67. **Some terminal modes saved or cleared the wrong state.** Found while matching iTerm2 for 1.1.21. Done in 1.1.21: DEC 47 and 1047 keep each screen's own saved cursor and bring back its colors and character sets, 1049 saves, clears and homes; DECSC also saves the origin and wraparound modes; CSI 3 J on the alternate screen clears the shared history, as iTerm2 does; DECSTR resets what iTerm2's soft reset resets and leaves mouse and paste modes alone; a tmux pane keeps only the main screen's saved cursor, as tmux does; a mouse drag past the end of a line extends over its trailing blanks. Tests: `dec_47_keeps_the_main_screens_saved_cursor`, `dec_1049_saves_clears_and_homes`, `clear_scrollback_on_the_alternate_screen_clears_the_shared_history`, `decstr_resets_what_iterm2s_soft_reset_resets`, `a_tmux_pane_uses_only_the_main_screens_saved_cursor`, `a_drag_extends_past_trailing_blanks`. Commits: 6c99c8b1, f87a176d, c5454ea8, b50f2de8, ffda3612, 77112fba, c04007de.

66. **Windows: the in-window menu bar could open under a web page, and F10 did not reach the session.** Seen on Windows with a browser pane and with see-through windows. Done in 1.1.21: the bar's menus never open under a page, Alt or F10 pops the menu as the caption's key menu does, F10 goes to the session in every window type, any key press ends an Alt tap, pages come back after a menu choice, and a see-through window shows the desktop behind it and draws its own menu bar. Tests: `an_open_bar_menu_is_never_under_a_page`, `a_key_menu_f10_started_is_dropped`, `a_see_through_windows_window_draws_its_own_bar`. Commits: 87ae931d, ef0ff876, 9992f904, 46193e67, 64fcf763.

65. **Linux: a minimized Wayland window stopped the app, and the link handler and AppImage registration were wrong.** Seen on Linux. Done in 1.1.21: every present tells the window first, so a minimized Wayland window no longer blocks the main thread until it is restored; the link handler's desktop entry quotes the program path only when the desktop entry rules need it, and an entry 1.1.20 wrote quoted is rewritten at startup; a run with `--appimage-extract-and-run` registers the AppImage, not its temporary extraction; a charger or battery plugged in later shows in the status bar meters; an X11 window that starts see-through is shown. Tests: `every_present_is_announced_to_the_window`, `a_quoted_1_1_20_link_entry_for_this_program_is_rewritten`. Commits: 17fbbb64, f8561f52, 7a37721d, 16ebb5e0, 58bb1f39, 7a9d1159.

64. **A click on the terminal could bury a question the window had asked, and long bar text ran under the buttons.** Seen on Windows and macOS. Done in 1.1.21: questions and alerts are owned by the window that raised them and open as sheets over it on macOS, so they stay on top; announcement bars wrap long text by cells, so wide characters never run under the buttons; a remembered 1.1.20 "Use System Browser" answer off Windows keeps its meaning; a browser tab's title no longer loses page facts held back while the page was set up. Tests: `alerts_are_owned_by_the_window_that_raised_them`, `long_text_wraps_instead_of_running_under_the_buttons`, `a_remembered_1_1_20_system_browser_answer_is_kept`, `page_facts_during_a_setup_are_replayed_when_no_load_follows`. Commits: 0b12bf9a, 2c93d775, 44034256, dabf0aa3, b8840f8e, 055e2a4b, 5667e7d5.

63. **The hotkey window fade stuttered on every other show or hide.** Seen on Windows with Intel graphics: a present could wait up to 440 ms for its drawable and hold back the fade's steps. Done in 1.1.21: the whole window (title bar and menu row too) fades through its own opacity on a thread of its own and presents nothing until the fade ends, a show first draws a frame at the window's size, and a show moved to another monitor resizes before its first frame. Recorded on the desktop: 32 of 32 show and hide recordings even over about 250 ms, Intel and NVIDIA. Tests: `a_layered_fade_presents_nothing_and_steps_off_thread`, `a_show_holds_only_a_frame_it_has`. Commits: 59226c8f, d490b74a, b48d8f69, 9607efb4, f8ebfe89, e688b7a5, a3214d64, c482f248, ac9800ae.

62. **A quit by signal skipped Quit's write-out.** Seen on macOS and Linux when the app was ended by a signal (a log out or `kill`): the session was not saved, and the session host treated it as a crash and reopened it. Done in 1.1.21: a signal runs what a confirmed Quit does, asking nothing, a write-out that has started gets 20 s to finish, and the jobs are kept or ended as set; the session host treats it as a quit; restored browser pages take their tab's mute. Tests: `a_signal_quits_through_quits_write_out`, `a_started_write_out_longer_than_the_ack_limit_completes`, `a_signalled_quit_is_not_reopened_and_a_kill_is`. Commits: f66bdea9, d65c6eaf, b1d45e3d, 0baeca21.

61. **A crash could hang instead of ending.** Seen on Windows: the crash dump was written from inside the crashed process, and a thread it had paused could hold a lock the dump needed, so the crash never reached Windows Error Reporting. Done in 1.1.21: a crash helper process, started with the app, writes the dump from outside; a crash before it is up starts one; every wait of the crashed thread has an end. The dump folder and the `crash:` line in host.log are as before. Tests: `crashdump::tests::win::a_crash_helper_writes_the_dump_and_prunes_the_folder`, `crashdump::tests::win::every_crash_wait_is_bounded`, `crashdump::tests::win::a_crash_with_no_helper_up_is_dumped_from_outside`. Commits: 75987f57, 4a230b20, 2a23757b, 91084ae4, 27557f69.

60. **Final review fixes for the 1.1.20 security work.** Found by the whole-branch review and its re-reviews (`908a4250..c95f8f83`). Done in 1.1.20: clearing freed image tiles now marks the rows so the screen redraws; the tmux quoting maps the whole newline set to one space each, evaluates a folder template in the pane's session scope with escaped values, and sends no `-c` when the expression fails; a tab muted before a page returns from the back-forward cache is muted again, the audio scripts bind `postMessage` at install, and late mute copies carry a one-shot secret; ESC and C0 bytes inside an APC string stay out of the emulator and out of a copy capture; short direct kitty data answers `ENODATA` and a zero file id is refused; the log scan counts ancestry in the clear. Tests: `screen::tests::raw_grid_writes_mark_the_rows`, `tmux_quote::tests::every_newline_character_is_one_space`, `webkit_probe::unmute_reaches_a_page_back_from_the_cache`, plus the matching kitty and log tests. Commits: 908a4250, 76db3945, 76aa00ef, 0a0a6a6a, 9b6014f0, 107e7c71, 99fc66cb, b1e02d42, bc96e30a, 48274579, 108615c8, 7d868447, c95f8f83.

59. **The retrospective log wrote private values.** Done in 1.1.20 (wave S4, iTerm2 `d482a3091` and five more): the log ring now keeps values marked private out of its lines, shows a `<private, N chars>` marker instead, and treats a value as private when anything it came from was. Test: the privacy tests in `src/dlog.rs`. Commits: 7546e99b, 56cb55b0.

58. **kitty graphics could be fed without limits.** Done in 1.1.20 (wave S3, iTerm2 `1a5c95f58`, `7ae95b41a`, `bf47a10db`, `40a45b3ec`): an APC string is read as kitty reads it with a 1 MiB cap, and its bytes never reach the emulator; a file or temp-file image is re-checked after it is opened (a swapped file, directory, FIFO or junction is refused) and answered with kitty's reply texts; parent chains are bounded, and replaced or unplaced images are freed so the bookkeeping stays small. Tests: the kitty file race and lifetime tests in `src/kitty.rs`, the APC scanner tests in `src/osc.rs`. Commits: b47e7038, 2034bdca, 7667fa4e, efa7d8b5, 90b7f839, 142eda5d, b55345d5.

57. **A hostile web page could reach the browser bridge secrets.** Done in 1.1.20 (wave S2, iTerm2 `0ca3b2fe7`, `96165d13b`, `90fa1579c`): the bridge scripts keep their secrets out of reach of page code, make unasked calls only where Termurion's own script installed, and drop stale calls after a main-frame commit; tab mute keeps working with browser permissions off. Tests: `browser_js` source checks and the live `webkit_probe` cases with `tests/pages/bridge-hostile.html`. Commits: b6f88ecc, 8e7962a6, c52d9f92, 7704019a.

56. **tmux names, folders and formats could inject commands.** Done in 1.1.20 (wave S1, iTerm2 `c9f1ca0f0`, `df2fd8a6c`): text from a tab name, a folder or a format is quoted as one argument, so a name with quotes, semicolons or newlines stays text; workgroups follow a tmux session by subscription only on tmux 3.7 and later. Tests: `src/tmux_quote.rs` (including a real tmux run), and tests that pin that untrusted text never calls functions. Commits: 0929bfbe, f59f5350, 0ae860c3, 2c397ee6.

55. **Linux browser panes stayed white because permission sync never completed.** Found during the live Linux Xvfb browser check before 1.1.19: `src/platform/linux/browser/mod.rs` forwarded `read_permission_states` and `set_permission_state` to `termurion-web-gtk`, where both fell into the unimplemented arm and emitted no reply, leaving `perm_synced(pane)` false forever and blocking `page_may_load` from navigating. Done in 1.1.19: Linux now completes `read_permission_states` and `set_permission_state` locally (matching macOS for `native_permission_store: false`), guarded by `platform::linux::browser::tests::permission_sync_and_write_complete_without_native_store`.

54. **Browser panes and hosted web views never attached on macOS and Linux.** Found during the live macOS VM browser check before 1.1.19: opening a Browser profile showed the toolbar and Web menu but a black pane because `place_browser_views`, `sync_tool_views`, `browser_find_take_keyboard`, `pane_focus_tick`, `web_focus_recheck`, `web_view_dropped`, `window_focus`, `go_resident`, `drop_current_window`, `merge_all_windows`, and `recreate_window_for_alpha` read the Win32-only `self.hwnd()` / `self.window_hwnd()` (which returns `None` on macOS and Linux) instead of the cross-OS `self.view()` / `self.window_view()` / `platform::window::view_of()` handle (`HWND` on Windows, `NSView*` on macOS, X11 window id or Wayland token on Linux). Done in 1.1.19: switched all hosted-view placement, focus, and window lifecycle hooks to `view()` / `window_view()` / `view_of()`, guarded by `app::webhost_app::tests::hosted_views_use_cross_os_window_view_handles`.

53. **WebKitGTK 2.52 stalled camera and microphone requests inside `GtkOffscreenWindow`.** Found during Wave G Task 18 (`58e0f310`, `3b2106cc`): `WebKitWebViewBase` clears `ActivityState::IsInWindow` when its toplevel is a `GtkOffscreenWindow`, stalling `navigator.mediaDevices.getUserMedia` before `permission-request` fires. Done in 1.1.19: on X11, `termurion-web-gtk` hosts each view in an off-screen override-redirect `GtkWindow` at `(-10000, -10000)` painted via `connect_draw` into a `cairo::ImageSurface` (keeping `IsInWindow` true while invisible); on Wayland, it uses `GtkOffscreenWindow` so no helper window maps on the desktop.

52. **The browser world-hello script was not registered in the bundled script table.** Found during Wave G Task 11 (`47918b03`): `resources/browser/world-hello.js` existed on disk but was missing from `src/browser_js.rs`, so `browser_js::tests::every_resource_file_is_listed` caught it once macOS wired the script table. Done in 1.1.19: registered `world-hello.js` in `src/browser_js.rs`.

51. **A refused command line skipped Termurion's one teardown.** Found by the exit-path scan test (`every_exit_path_runs_the_one_teardown`) in the 1.1.18 release run: the new `usage_error` ended the process with exit code 2 without calling `teardown_process`. Done in 1.1.18: it calls the teardown first (nothing has started, so it undoes nothing), and the scan test passes on macOS.

50. **Windows UI-thread freeze (`AppHangXProcB1`) that 1.1.17 did not fully close, and a tray wake that reopened the wrong host.** Seen on Windows with 1.1.17 and Lightning windows on DX12: the window still froze on a path that waits for the swap chain. Done in 1.1.18: the vendored `wgpu-hal` DX12 backend bounds its idle wait to 2000 ms, presents with `DXGI_PRESENT_DO_NOT_WAIT` and reconfigures on an `Outdated` surface; the Jump List is built on its own STA worker thread instead of the UI thread; a wake from the tray reopens a window on a clean host instead of reusing a stale one; and a 4 s UI watchdog (`src/ui_watchdog.rs`) records a stalled UI thread.

49. **The vertical tab bar's sort icon drew as a missing glyph.** Found in 1.1.18: the icon is U+E8CB, and the bundled symbols face (`resources/fonts/TermurionSymbols.ttf`) did not contain it, so the vertical bar showed a blank box. Done in 1.1.18: `scripts/build-symbols-font.py` now includes the glyph and the face is rebuilt.

48. **`termurion.exe --version` started Termurion on Windows.** Seen 2026-12-09 over ssh: no flag printed and ended, so `--version` was a refused command line, and a refused command line always opened the usage dialog, which nobody over ssh could answer. Done in 1.1.18: `--version`/`-v` and `--help`/`-h`/`-?` print and end before anything else starts (no window, no hand-over to a running Termurion, no desktop entry, no suite), and `termurion-host` does the same instead of starting a session host. The text goes to whoever started the program: an inherited handle, else (the Windows GUI build has no console) the caller's console, attached. A refused command line now prints its usage there too, and opens the dialog only when no caller can read it (a start from the desktop).

47. **Two hardening fixes found in review: the Explorer drive-root repair ran on Unix, and a peer could queue fds without limit.** Done in 1.1.18: `launch::parse` rewrote an argument `D:"` into a drive root `D:\` on every OS; the repair is Explorer's quirk and now runs only on Windows, so elsewhere such an argument is refused. The session host client (`host_client::read_loop`) kept every received fd that no `Handover` had claimed yet with no limit; past 32 waiting fds it now logs and drops the connection (the queue closes them). A `Handover` that arrives without its fd was already handled without a panic (it is let go with a logged reason); the one that did panic was only a test helper in `host.rs`, now bounded too.

46. **The URL handler ignored the pane's folder on macOS and Linux.** Found by running its test on Unix: `work_dir` (`src/app/url_handler_ui.rs`) accepted only a path that starts with a drive letter, so off Windows the handler always started in the Termurion process's own folder. Done in 1.1.18: off Windows a rooted, non-network folder counts, and the test covers both a `//host/share` and a `\\host\share` folder staying refused.

45. **A peer that sends too many descriptors closed the host's standard input.** Found while making the macOS lib suite green: on macOS four pipe-runner tests failed at random with "Bad file descriptor" on the child's stdin, only in a full run. A hook on `close` showed `platform::unix::ipc::tests::more_fds_than_fit_name_the_truncation` dropping an `OwnedFd` whose number was 0. `Pipe::read_with_fds` (`src/platform/unix/ipc.rs`) counted the received descriptors from the control message's own length; when more fds arrive than the buffer holds (`MSG_CTRUNC`) macOS still reports the full length, so the extra "descriptors" were read past the buffer as zeros and each took ownership of fd 0, closing the process's stdin when dropped. A client or host that sent more than four fds in one message could do this to the other side. Done in 1.1.18: only the bytes inside the control data actually received are read, and the test now checks that no received fd is a standard stream. Hardened afterward: the read buffer takes up to 16 descriptors (`MAX_FDS_PER_READ`), far more than any message of ours carries (one), because XNU installs every descriptor a message passes before it cuts the control data, so on macOS a peer that sends more than 16 fds leaves the cut ones open where this code cannot see them (a peer gone wrong; nothing of ours does it, and the Linux kernel closes what it cuts).

44. **Windows UI-thread self-deadlock while a screen reader is attached.** Seen on Windows with 1.1.17 and a UI Automation client listening: the window froze (`Not Responding`) once output moved a pane's cursor down a line. A hang dump showed the window thread waiting on a pane lock it already held. Done in 1.1.18: the accessibility settle (`App::access_settle`) passed `settle` a cursor read from one guard of the pane's screen while `settle`'s line closure took the same lock again, and the Select and ScrollIntoView requests took it twice in one expression. `settle_pane` and `grid_base` (`src/app/access_app.rs`) now read under one short guard each, dropped before anything locks again. The class is closed in two ways: the guard scan (`screen_cell::guard_scan`) now treats a function that returns a guard (`access_screen`) as a lock on its argument, so a double take through a wrapper fails `no_statement_locks_the_screen_twice` and `no_guard_is_held_over_a_second_lock`, and `every_guard_returning_function_is_a_producer` fails when a new wrapper is not listed; the debug held checker now names the pane's cell in its panic. Tests: `access_app::tests::settle_does_not_take_the_screen_twice`, `access_app::tests::the_base_line_takes_one_guard`, `screen_cell::guard_scan::tests::a_guard_returning_function_is_a_lock`.

    The same class swept across every other lock in `src` (every `Mutex`, `RwLock`, `RefCell` and lazy init): eight places held a guard over a call that could take it again. A `for` over a locked list kept the lock through its body while that body could queue onto the same list (closed picker challenges in `pwm_app`, dropped basic-auth coordinators) or wake a pane while holding the session map (`host_client`, twice), and three callbacks ran under the lock that stores them (the SSH flow ledger's waker, the Linux activation-token sink, the Linux global hotkey sink). Each now copies what it needs, drops the guard, then calls. The class is guarded three ways: `lock_order::tests` fails on any statement, `let` or loop head that takes one lock twice and on any loop whose head holds a guard; `lock_order` names one global order for the locks that nest; and the locks that must call out while held (a hosted session's slot, an API connection's mail, the pty budget, the launch sink, the AI key cache, the Windows keyboard hook's remapper, the Dynamic Profiles watch list, and the update check's running curl, whose lock must span its end so a cancel never signals a reaped group) are `lock_check::CheckedMutex`, which panics in debug and test builds on a second take, a take out of order, or two of one kind nested and is a plain `Mutex` in release. The screen guard scan now reads a whole signature, so a wrapped one cannot hide a guard-returning wrapper.

43. **Windows UI-thread cross-process hang (`AppHangXProcB1`) with multiple Lightning windows.** Seen 2026-12-04 on Windows with 1.1.16: opening a second window with Lightning enabled and pressing Enter could freeze the UI thread (`Not Responding`) while `termurion-host` stayed alive. Done in 1.1.17: (1) vendored `wgpu-hal` 30.0.1 (`crates/wgpu-hal/TERMURION-PATCHES.md`) so DX12 `Surface::acquire_texture` returns `SurfaceError::Timeout` when `SwapChain::wait` returns `Ok(false)` (`WAIT_TIMEOUT`) instead of discarding the boolean and falling through into a blocking `Present(1, 0)`; (2) removed synchronous `redraw_fx()` inside `Gpu::pace_fx` (`src/app/mod.rs`) so slow effect frames wait for `App::fx_frame_tick` in `about_to_wait` instead of queueing `RDW_INTERNALPAINT` inside `WM_PAINT`; (3) offloaded `uia_win` `Host::raise` and `Host::raise_focus` onto a dedicated bounded MTA worker thread (`termurion-uia`, `try_send`) so a stalled UI Automation client never blocks the window thread. Tests: `gpu_window::tests::dx12_acquire_texture_returns_timeout_on_wait_timeout`, `app::scene_cache::tests::pace_fx_never_requests_redraw_inside_paint`, `uia_win::tests::raise_methods_queue_nonblocking_off_ui_thread`.

42. **iTerm2 parity Wave 0 + Wave 1, Unix backends, and dismissible self-clearing red error banners.** Done in 1.1.16 (2026-12-03): ported iTerm2 upstream Class A changes through `d47d14052` (Tasks 1 to 34: DECRQCRA/DECCRA/DECFRA/DECERA, Bidi BDSM/SCP, inline/kitty images, skin-toned emoji, DEC 2031, smooth block cursor/ligatures, HDR Cursor and HDR Text, per-profile bell sound, OSC 9;4 progress timeout/spinner, Session Status and Program Status Protocol OSC 7501, Zellij/agent integration, shell integration/folds/command selection, tmux `-CC` zoomed attach and sizing, tab drag/HTML styling, Lock Location display observers on all three OSes, FFM Including Subviews, session notes, `browser_eval_js` with CSP and origin guards, View Source and Show Toolbar, AI catalog v7, Password Manager encrypted archive import/export and shell PATH via `setsid()`, `cc-status` and `it2` hooks, event triggers and `tab.*` variable watchers, archive undo-close, and warnings/suppressed alerts). Added Tier 2A and Tier 2B Unix backends on macOS and Linux (Python API Unix IPC/peer auth, `SystemGitRun`, `termurion-utils`/`it2ssh`/`ssh_secret`, password CLI runner, event-driven `inotify`/`kqueue` Dynamic Profiles and Scripts watchers, Unix Coprocesses with process-group teardown, Trash/Open for Edit, macOS `DisableAppNap` and HotKey Dock Click Action). Added a close `x` box and explicit clear/resolve rules to every red error banner on all three OSes (`Banners::set`, `set_clearing`, `set_standing`), and fixed `Show Clippings` (`Alt+Shift+,`) and `Bury Session` (`Shift+Alt+'`) to avoid Linux desktop shortcut grabs. Verified zero performance regression against 1.1.15 across macOS, Linux, and Windows.

41. **Linux effect cost and job watcher CPU on every OS.** Seen 2026-11-29 in 1.1.14: Lightning idled at 10.4% of a core on Linux against Ghostty's 1.6%, and the job watcher cost about 1.9% of a core on Windows and 1.7% on Linux while a window had focus. Done in 1.1.15: the job watcher walks only the watched shells' subtrees on Linux (`/proc/<pid>/task/*/children`) and macOS (`proc_listchildpids`) and uses `NtQuerySystemInformation` class 252 (`SystemBasicProcessInformation`) with per-sequence metadata caching on Windows (`src/platform/*/proc_table.rs`, `src/jobwatch.rs`). On Linux the closed in-window menu bar caches its uploaded egui buffers and draws in the same render pass and submit as the terminal (`src/app/menu_bar_ui.rs`, `src/gpu_window.rs`). The effect chain replaces OpenGL `ENCODE` `pow()` with a 256-entry LUT, replaces `DECODE` with `copy_texture_to_texture`, uses `LoadOp::DontCare` on full-screen overwrites, and records uniform uploads into the frame's single command encoder (`src/render_fx_gpu.rs`, `crates/glyphon/src/upload.rs`). Measured in [`PERFORMANCE.md`](PERFORMANCE.md): Linux plain idle 2.8% to 0.5%, Lightning idle 10.4% to 5.1% at 36.0 frames/s (1.42 ms/frame vs Ghostty's 4.7 ms/frame at 3.4 frames/s), Lightning claude 9.2% to 6.6%; Windows idle 2.59% to 0.29% and claude 3.38% to 2.05% by cycles; macOS idle 0.9% to 0.6% and claude 6.9% to 6.2%.

40. **The usage message names `termurion.exe` on macOS and Linux.** Seen 2026-11-29 on Linux with 1.1.14: `termurion --version` showed an error dialog that read "Usage: termurion.exe [--url URL | ...]". Done in 1.1.15: `launch::PROGRAM` and `launch::USAGE` select `termurion.exe` on Windows and `termurion` on macOS and Linux via `platform::IS_WINDOWS` (test `launch::tests::usage_names_the_os_program`).

38. **On Linux a leftover session host makes the next launch exit silently.** Seen 2026-11-27 on the bench machine: a `termurion-host` from an earlier session kept running after its window closed, and the next `termurion` launch exited with no window and no message. It should open a new window through that host, or replace the stale host and start fresh. Done in 1.1.14: two ways a launch could end with nothing on screen are closed. A host that listens but never answers hello (stuck, or left over) made the launch retry every older protocol for 10 s each and then run without it; now the launch reads it as unresponsive, stops that host process (it runs as this user: SIGTERM, then SIGKILL after 3 s) and starts a new one, and a host that cannot be stopped is a banner as before (`host_client::connect_or_replace`, test `a_stale_host_that_never_answers_is_replaced`; Windows keeps the old banner). And a start that a running Termurion left unanswered used to end with a line in host.log only; it now says so in a message box (`AfterHand::Refuse` in `app::run`). The exact bench failure could not be reproduced on the build machine: a host left by a killed or closed Termurion, with or without a live shell, gave a window every time.

39. **A flood of output read slower than in Ghostty.** Seen 2026-11-27 on macOS with 1.1.12: 84 MB/s at 3.1 points of CPU per MB/s against Ghostty's 115 to 127 at 2.0 to 2.2, and 61 MB/s on Linux. Done in 1.1.13: a new line of a row resets in bulk instead of cell by cell; plain ASCII is parsed in runs and an OSC string is skipped without building it; on macOS and Linux the app reads the pty itself instead of through termurion-host (Settings > Advanced > Session, on by default there; Windows keeps the relay, where the console sets the speed, and the switch is hidden); output parses on its own thread that keeps running while a frame is drawn, and a frame copies the visible rows under the hold and builds after releasing it, so the thread waits about 0.6 ms a frame instead of 2.4; the reader spins 50 us before it sleeps and hands out chunks from a pool; frame buffers and the shaped-word cache key are reused (allocations per flood frame 14,457 to 2,123, and the cache's byte bound holds again); the Windows ConPTY output pipe is 1 MiB; x86-64 prefetches the recycled row. The Windows bench also counts CPU cycles now, because its tick-based CPU swung 1.5 points per run. Measured in [`PERFORMANCE.md`](PERFORMANCE.md): macOS direct 122.8 MB/s at 1.56 CPU per MB/s (1.1.12: 87.3 at 2.95; Ghostty: 121.6 at 2.03); Linux direct 75.9 MB/s at 2.86 (1.1.12: 61.1 at 3.44); Windows relay 221.9 MB/s at 0.987 (1.1.12: 217.2 at 1.060; Windows Terminal: 213.7 at 1.243). Claude Code streaming on Windows costs the same as in 1.1.12 by CPU cycles (4.16% against 4.06%).

37. **An effect cost too much to leave on.** Seen 2026-11-23 on macOS with 1.1.11: every one of the 13 effects used 8.4 to 9.6% of a core at an idle prompt while drawing about 28 frames a second, against 5.5% for Ghostty running the same Lightning shader at 60. The shader was not the cost: each animation frame spent about 3.2 ms of CPU in wgpu's submit work, copy passes and `App::render` bookkeeping (Ghostty about 0.9 ms). Done in 1.1.12: macOS draws with native Metal only (text, cells, effects, the egui windows, screenshots and capture; wgpu left the macOS build), into its own surfaces on a plain layer, paced by a display link, so the main thread no longer waits for a drawable. Metal output equals the old wgpu output byte for byte on every effect and on plain text (frame hashes in `tests/fixtures/metal`). On every OS a wake that only moves the effect skips the `App::render` bookkeeping, and effect uniforms pack into one reused buffer, with only the clock bytes written on an animation frame and the palette filled once per color change. On the same macOS bench an effect at idle now uses 3.3 to 4.0% of a core at 60 frames a second (Ghostty 4.3 to 4.4% at 60), about 0.6 ms per frame. On Windows, like for like at Balanced against 1.1.11 at Balanced in one session: plain 2.0% (2.1%), Lightning 4.2% (4.8%), Cyber 4.4% (5.2%), Aurora 4.8% (4.8%). The default Effects animation is now Smooth: up to 60 frames a second, twice 1.1.11's Balanced default, so on Windows an effect at the default costs more than in 1.1.11 (Smooth: Lightning 4.7%, Cyber 6.7%, Aurora 8.2%). On Linux, like for like at Balanced against 1.1.11: plain 1.6% (2.6%), Lightning 8.0% (8.9%), and every effect 6.9 to 8.4% (7.2 to 10.3%); at Smooth the bench machine reached 37 to 42 frames a second for 7.2 to 9.9%. Ghostty's effect idles at 1.4% there, so Linux does not match Ghostty yet. Balanced keeps the old rate of 30 frames a second. A Windows bench also found Claude Code style streaming 4 points of a core dearer than before: a text buffer kept between frames was freed and grown again every frame once a frame passed 8 MiB. Every such buffer now keeps the size recent frames needed and gives memory back after 300 lighter frames (`glyphon::HighWater`), which won back 3.2 of the 4 points (plain claude 21.2% against 20.4% before the slowdown). Numbers and method: [`PERFORMANCE.md`](PERFORMANCE.md).

36. **A flood of output used up to a gigabyte of memory and drew half as fast as Ghostty.** Seen 2026-11-20 on macOS with 1.1.10: `cat` of a big file grew Termurion to 970 MB, drew 26 frames a second and took 64 to 69 MB/s, against Ghostty's 59 frames and 110 MB/s. The reader queued all output without a limit, the parser walked each plain character on its own, and the host pty reader read 1 KiB at a time. Done in 1.1.11: output has flow control (a pane reads at most 1 MiB ahead of the parser and the host waits for acks), plain ASCII parses in runs, the host relays in 16 KiB chunks from a non-blocking reader, shaped words are cached (Advanced > Drawing > Cache shaped words), output parses while a frame is drawn (Advanced > Drawing > Parse output while a frame is drawn), and frames follow the display (Advanced > Drawing > Match the display refresh rate); all three are on by default. On the macOS VM benchmark a flood now stays at 175 MB, draws 55 frames a second and takes 97 MB/s, at 2.4 points of CPU per MB/s (3.7 before). Claude Code streaming went from 8.6% to 7.5% of a core (Ghostty 6.5% on the same run).

35. **Claude Code streaming cost more CPU than in Ghostty.** Seen 2026-11-19 on macOS with 1.1.9: plain Termurion used 10.8% of a core while Claude Code streamed, against Ghostty's 7.0%. Done in 1.1.10: GPU uploads reuse one staging belt, so steady streaming makes no new GPU buffers; Instant Replay compares only damaged rows, skips panes that are not due, and keeps captured rows without a second copy; the stock palette is built only when no pane has one. Plain Claude streaming now uses 8.6% (Ghostty 7.1% on the same run), and 11.8% with Lightning (13.4% before).

34. **A flood of output froze the window.** Seen 2026-11-18 on macOS with 1.1.8: `cat` of a big file drew 0.1 frames a second until it ended, because the reader parsed all queued output before any frame drew. Done in 1.1.9: output parses in 4 ms slices between frames (`Pane::pump_until`), wakes from the pty reader merge while output is owed, a pane that exits under a flood still closes after 200 ms of draining, and on Windows a window drag keeps parsing in its paint. A 1 MB flood now draws about 25 frames a second at the same 69 MB/s.

33. **Claude Code streaming with an effect on still cost too much CPU.** Seen 2026-11-17 on macOS with 1.1.8: about half a core in a big Retina window with Lightning on. Done in 1.1.9: a frame equal to the last one is not drawn again, animation frames keep their bind groups and shade only where the effect draws (a region key per effect), unchanged rows keep their prepared glyphs on the GPU (glyphon use counts keep held glyphs in the atlas), quads and images live in persistent buffers, and frame building reuses its buffers and skips rows alacritty did not touch. On the macOS VM benchmark (220 columns, Monaco 12) Claude Code streaming went from 15.2 to 10.8% CPU without an effect and 17.4 to 13.4% with Lightning; 20 lines a second went from 19.9 to 14.9% and 21.2 to 17.4%.

32. **Termurion still used about a quarter of a core while Claude streamed.** Seen 2026-11-17 on macOS with 1.1.7: 18 to 27% CPU. A profile put most of `build_frame` in hashing each row's cells with Rust's default SipHash to look it up in the row cache, and every cursor blink changed the key of every row, so each blink built the whole pane again. Done in 1.1.8: the row, highlight and shaping hashes use FxHash (`rustc-hash`), the cache still compares the cells in full after a hash match, and only a row with blinking text hashes the blink phase (`a_blink_edge_keeps_rows_without_blinking_text`, `blinking_text_follows_the_phase_through_the_cache`).

31. **The announcement bar hid the whole row it partly covered.** Seen 2026-11-17 on macOS: after `clear`, the "clear scrollback" bar sat over the first row and the top few pixels of the second, and the prompt on that second row vanished while its cursor still drew. A key press dismissed the bar and the prompt came back. Since 2026-09-24 (1.1.6 too). Done in 1.1.7: a row that reaches below the bar keeps the part below it, and a row wholly under the bar stays hidden (`info_bar_keeps_the_row_it_only_partly_covers`).

30. **The debug log has no folder on macOS and Linux.** Seen 2026-11-17 on macOS: Toggle Debug Logging and Start Debug Logging Automatically run, but `platform/unix/log_store.rs` has no log folder, so the log is never saved. It should save as it does on Windows, in a per-user folder (`~/Library/Logs/Termurion` on macOS, the XDG state folder on Linux). Done in 1.1.14: macOS and Linux save the log like Windows does: an owner-only `debuglog.txt` that is never written through a link, with its size cap and `.old` generation, in `~/Library/Logs/Termurion` on macOS and `$XDG_STATE_HOME/termurion` (else `~/.local/state/termurion`) on Linux (`platform/unix/log_store.rs`; tests `the_log_folder_follows_the_os_rules`, `a_save_writes_an_owner_only_file_and_appends`, `a_link_at_the_log_name_is_never_written_through`, `a_full_file_becomes_the_old_generation`).

29. **Every screen change rebuilt the whole picture.** Seen 2026-11-17 on macOS: with an effect paused and only a tmux status bar and an idle Claude Code on screen, Termurion used 3 to 30% of a core, and 27 to 37% while Claude streamed. Each change (one status bar cell, one spinner) ran `build_frame` over every cell of every pane and shaped every row again. Ghostty rebuilds only the rows a change marked dirty. Done in 1.1.7: each pane keeps the rows it built, found by their cells, highlights and the fraction of their pixel top (`scene_rows::RowCache`), and builds only rows that changed; the renderer finds shaped text by the row's content, so a scrolled row is not shaped again (`scrolled_rows_are_not_shaped_again`). Every pane builds in full at least every 0.5 s. Advanced > Drawing > Redraw only the rows that changed (on by default) turns it off. Reused frames equal full ones exactly (`both_ways` tests and the recorded pane frames in `tests/fixtures/pane-frames`).

28. **An animated effect used a third of a core while nothing changed.** Seen 2026-11-17 on macOS with Lightning (30 to 45% CPU at an idle prompt) and on the Linux laptop, where Light pacing was the workaround. An `always` effect draws 30 frames a second, and each one rebuilt the whole scene (`build_frame`, three quarters of the frame time) and redrew the terminal before the shader ran. Ghostty draws its animation frames from the cells it already has. Done in 1.1.6: each window keeps the frame it built last (`scene_cache`), and a frame that only the animation asked for draws it again and runs only the shader passes over the picture already in the chain (`Renderer::draw_fx_for`, `Chain::frame_kept`). Any other request (`Gpu::redraw`), any window event, a new size, or a kept frame 0.5 s old builds anew (tests in `app::scene_cache` and `same_scene_frames_keep_the_window_picture`).

27. **Text on Windows and Linux was a quarter smaller than the same font in the system's own terminal.** Seen 2026-11-15 on Windows (Cascadia Mono 12 beside Windows Terminal) and measured the same on Linux (DejaVu Sans Mono 12 beside Ptyxis). Fix 26 made a point one pixel on every system, but only macOS counts type that way. Windows and Linux (GTK, Qt, fontconfig) count 96 pixels to the inch, so a point is 4/3 of a pixel there, and Windows Terminal and Ptyxis draw 12 points at 16 pixels. Done in 1.1.5: a point is one pixel on macOS and 4/3 of a pixel on Windows and Linux (`profile::PX_PER_PT`, test `face_key_follows_profile`). macOS is unchanged.

26. **Text was a third larger than the same font in iTerm2.** Seen 2026-11-14 on macOS. The default font is iTerm2's (Monaco 12 on macOS), but the app drew each point as 1.33 pixels, so 12 points came out at 16. Done in 1.1.3: a point is one pixel at scale 1, as in iTerm2 (`profile::text_px`, test `face_key_follows_profile`). 1.1.3 made the change on every system, which was wrong for Windows and Linux; fix 27 put them back.

25. **Holding the Shortcut Key over a link moved the link away.** Seen 2026-11-14 on macOS; every system did it. The URL preview used the error bar, which takes a row from the window, so every pane lost a row, the text moved up and the click missed the link. Done in 1.1.2: the URL shows in a small box in a corner of the pane, the bottom left unless the link is there, as in iTerm2 (`scene::url_preview_rect`, tests `url_preview_leaves_the_link_under_the_pointer_alone` and `the_url_preview_takes_no_room_from_the_window`). The box takes no room, so the text stays where it is.

24. **A copy failed now and then on macOS with "NSPasteboard#writeObjects: returned false".** Seen 2026-11-11 after the Mac was left locked. The pasteboard refused one write, and the clipboard handle made at launch had no second try. Done in 1.0.3: a refused write tries once more on a fresh handle (`platform::unix::clipboard::again`, tests `a_refused_write_goes_through_on_a_fresh_handle` and three more). Copy with styles and password copies get the same retry.

23. **Restored text with tabs came back with its columns spread out.** Seen 2026-11-10 on the macOS port. A saved row held each tab and the blanks it skipped, so replay moved the cursor twice. Done in 1.0.2: text that keeps every cell writes the tab's first cell as a blank (`styled_copy::cell_char`, test `a_restored_tab_row_keeps_its_columns`). Rows saved before 1.0.2 stay spread out until they leave the history.

21. **Settings text ran past the window and the pages did not fill it.** Seen 2026-11-10 on macOS. Long rows were cut off in a narrow window, and pages stayed narrow in a wide window. Done in 1.0.1: pages fill the window and rows, the tab bar and profile tabs wrap.

22. **Columns from `ls` drew on top of each other.** Seen 2026-11-10 on macOS. BSD `ls` lines up columns with tabs, and the renderer shaped the tab cell at the tab's own width. Done in 1.0.1: a tab cell draws as a blank (`scene.rs`, test `a_tab_draws_as_a_blank_cell`). Copy still reads the tab.

20. **Two pairs of menu items share a key.** Seen 2026-11-03 in the macOS port's final review; the pairs come straight from iTerm2's main menu and ship on Windows too. Decrease Height and Select Pane Above are both Cmd+Opt+Up (Increase Height and Select Pane Below both Cmd+Opt+Down), and Show Clippings (Cmd+Shift+=) is the same key press as Make Text Bigger (Cmd++) on a US layout. Only one item of each pair can run. On macOS it can even be a different one by window: a terminal window resolves the chord through `command_for_chord`, while Settings and other windows get AppKit's first match in menu order. It should pick iTerm2's winner for each pair and use it on every OS, with the loser's shortcut dropped or shown as taken. Done in 1.1.14: iTerm2's xib really gives both items of each pair the same chord, and AppKit runs the first one in menu order, so that item wins on every OS: Select Pane Above and Select Pane Below (Window menu) over Decrease Height and Increase Height, and Show Clippings (View menu) over Make Text Bigger. The later item of a shared chord has no shortcut (`Item::chord`, which the menus, the key router and `command_for_chord` all read, so the macOS menu and a terminal window agree); Make Text Bigger keeps its extra Cmd+= chord. Menu text is unchanged. Tests `no_two_menu_items_share_a_chord` and `the_first_item_in_menu_order_keeps_a_shared_chord`. iTerm2 itself may pass the chord on to Decrease Height or Increase Height while a tab has a single pane and Select Pane is disabled; Termurion does not.

19. **Ctrl+V did not paste.** Seen 2026-10-30 on the desktop. Cause: only the Shortcut Key's
    Paste (iTerm2's Cmd+V, Ctrl+Shift+V by default) pasted; a plain Ctrl+V went to the program
    as a raw ^V. Done 2026-10-30 (1cf1e621, released in 0.0.1-beta7): Ctrl+V pastes in every
    Shortcut Key mode, as in Windows Terminal, unless a key mapping claims it or the pane is in
    Copy Mode (`shortcut_key::ctrl_v_pastes`, `App::paste_key`, test
    `ctrl_v_pastes_only_alone_and_unclaimed`). The Edit menu shows Ctrl+V beside the chord.

18. **Stuck mouse reporting over a slow ssh link took a screen of junk to notice.** Seen
    2026-10-19: an ssh session through a tunnel dropped while an app had mouse reporting on.
    After a new ssh to the same host, every mouse move typed reports into the shell, and the
    "mouse reporting was left on" bar came up only after many lines. Cause: iTerm2's check
    looks for the newest 32 bytes of reports echoed within 100 ms. Over the tunnel the echo
    came back later, and while the mouse kept moving the newest bytes were always ahead of
    it. That host also had no shell integration, so no host change fired either. Done
    2026-10-19: beside iTerm2's check, any 16 bytes of the reports sent in the last second
    count, with the shell's control bytes skipped (`stuck_mouse::SLOW_DEADLINE`, tests
    `a_slow_echo_is_found_while_the_mouse_keeps_moving`,
    `a_slow_echo_needs_two_reports_and_a_recent_one`). The host now has iTerm2's shell
    integration too.

17. **Settings > Advanced: the pinned heading sat left of the rows.** Seen 2026-10-17: after
    scrolling the Advanced pane, the "Debugging" heading stood about 8 px left of the rows.
    Cause: the heading that floats at the top (NSTableView's pinned group row) was laid out from
    the scroll area's clip rectangle, which reaches a margin past the content on the left, while
    the rows and the in-place headings start at the content's edge. Done 2026-10-17: the fill
    still spans the visible width, but the text starts at the content's left edge
    (`pinned_rects`, test `the_pinned_heading_aligns_with_the_rows`).

16. **Shell > tmux > Detach on a psmux session left a raw control-mode tab.** Seen 2026-10-17:
    after New psmux Session and Detach, the "psmux" tab stayed open and filled with
    `%output %4 ...` text, and `psmux ls` still showed the session as attached. Cause (proven
    by the live test `psmux_ctrl_c_and_enter_leave_the_client`): psmux's control client does
    not leave on `detach`, so Termurion lets go of the gateway and ends the client. For a
    client run by the session host that end was Ctrl+C plus a blank line, which psmux's client
    ignores (still running and attached after 4 s). Unhooked, its `%output` then went to the
    screen as text. Done 2026-10-17: a hosted client is ended with the host's kill, the pane
    reads as exited at once and closes like any program that ended, and the hook is sealed
    after the end so nothing the client still writes reaches a screen (`Hook::seal`, test
    `a_sealed_hook_drops_everything`). The live suite now checks the server's view: the
    session is attached before the detach and not attached after, and still exists
    (psmux and WSL tmux pass).

15. **The renderer drew through Vulkan, on the Intel GPU, by accident.** Seen 2026-10-17: host.log
    said `renderer: Vulkan on Intel(R) UHD Graphics 770` on a computer with an RTX 4080 SUPER.
    Cause: the first window used wgpu's default instance, which lists Vulkan first, while the
    see-through windows already used DirectX 12; and with "Prefer integrated to discrete GPU" off
    the request was "no preference", which leaves the pick to the enumeration order. Done
    2026-10-17: every window uses DirectX 12 (`gpu_pick.rs`), falling back to Vulkan and then OpenGL
    only when DirectX 12 makes no adapter, surface or device; host.log names the API used, every
    adapter (once), why a fallback happened, and whether the GPU setting was honored. The GPU
    follows iTerm2's `preferIntegratedGPU` (default on, so the Intel GPU stays the default; the row
    is live only with both kinds of GPU): on asks for the low-power GPU, off asks for the
    high-performance one (it was "no preference"). A lost device (driver
    update or reset, timeout, GPU removed, laptop switching GPUs) is now recovered, not only
    logged: every terminal window gets a new adapter, device, surface and renderer resources
    (pipelines, glyph atlas, image textures; fonts and settings are kept) through the same API
    order and GPU preference as start-up, and redraws (`gpu_recovery_ui.rs`, state machine
    `gpu_pick::Recovery`). Up to 3 tries per API with a 0.5 s to 4 s backoff, then the next API;
    a loss within a minute of a recovery moves to the next API too, and when none is left a banner
    says to restart. host.log: `renderer: device lost`, `renderer: recovered on <API> <GPU>` or
    `renderer: recovery on <API> failed`. Settings and prompt windows keep the device they were
    opened on, so they are closed and reopened after a loss. Set
    `TERMURION_RENDERER` to `dx12`, `vulkan` or `gl` to try one first. Measured headless (test
    `each_api_honors_the_gpu_preference_and_draws`, 1200 x 800, 40 text rows, with readback):
    DirectX 12 3.38 ms on the Intel GPU and 3.79 ms on the RTX; Vulkan 3.64 ms and 3.93 ms. OpenGL
    cannot make the renderer's offscreen target (no view formats), so it is the last resort only.
    Help: `help/gpu-renderer.md`.

14. **Window flag decisions built: the Alt key offer, Save Contents timestamps, the horizontal scroll note, and the paste view animation (FLAG W8, W14).**
   Done 2026-10-17. The three items iTerm2 has and ui-w left for a Windows design call are built
   (decisions in `docs/superpowers/rulings/ui-sweep-w-rulings.txt`, FLAG W8). The Alt key offer
   (`meta_frustration.rs`) is iTerm2's detector and bar (Alt and a letter, Backspace, Esc), offered
   for a side set to Meta because Normal already sends Esc+ on Windows. Save Contents and Save
   Selected Text (`save_panel.rs`) use the common item dialog's custom controls for iTerm2's
   "Include timestamps" check box (remembered) and, for Save Contents, a Rich Text format. The
   horizontal scroll note (`swipe_tabs.rs`) is iTerm2's announcement, and a horizontal swipe no
   program takes now switches tabs so the note is true. FLAG W14's leftovers are closed: the paste
   view slides down and fades in over 0.25 s and fades out, and the hint has its drop shadow and a
   text that fades with the box. The other flags of the A, B, S and W rulings were reviewed:
   baselines for relative timestamps are saved with arrangements, Alt held on opening the lock menu
   shows Unlock All Panes in Tab as iTerm2's Option does, and the rest are marked Accepted with a
   reason. Tests: `meta_frustration`, `app::meta_frustration_ui`, `save_panel`, `swipe_tabs`,
   `app::swipe_ui`, `paste_view`, `scene` (paste view and hint), `styled_copy`
   (`selection_line_times`), `ctx_menu` (lock rows), `app::arrange_ui` (baseline). The common item
   dialog itself needs a person to drive it and was not run.

13. **No shortcut uses the Win key.** Ruled 2026-10-16: no shortcut can use the Win key, a Windows
    limitation (Windows keeps most Win chords, and they are lost over remote desktop, a KVM or a
    keyboard sharing tool). Item 12 left 34 chords (Cmd+Option+Shift, Cmd+Ctrl+Shift, four
    modifiers), the workgroup peers and a profile's new-window shortcut on the Win key. Done
    2026-10-16 on branch `nowin`:
    - Every default has a press without Win in both Shortcut Key modes. The chords with no free pair
      of Ctrl, Shift and Alt are moved by an explicit table (`EXTRAS` in `src/shortcut_key.rs`),
      the same keys in both modes. iTerm2's Cmd chord stays the stored identity (key mappings,
      import and export); the menus, Settings > Keys, tooltips and help show the pressed keys.
    - The Shortcut Key setting offers Ctrl+Shift and Ctrl+Alt. A saved Win (1) reads as Ctrl+Shift
      and is dropped when the settings load.
    - The keyboard hook no longer takes Win chords for Termurion (`Gate`, the Win-chord decision,
      the password manager, AI Chat and Cockpit registrations, the chord event to the app, Respect
      shortcuts from Windows keyboard shortcuts for Termurion's own chords). It stays for the
      modifier remap and the system-wide hotkeys. The password manager, AI Chat and Cockpit read
      their chords from their own key events (`WindowKeys`).
    - The Settings key recorder refuses a Win press and shows "Windows keeps the Win key for itself, so a shortcut cannot use it. Use Ctrl, Shift or Alt."
      (key bindings, Leader and hotkeys). The pointer binding editor's Win check box is named after
      the shortcut key.
    - A press resolves to the chords it can be: the table first, then the pair, then a profile's
      new-window shortcut; the first one something is bound to runs. Ctrl+Shift+Alt+key is also
      Cmd+Shift+key, so a key Cmd+Shift already uses keeps its command, and that profile opens in a
      tab. Free for a window: Q, R, X and 1 to 9.
    - Windows Terminal conventions used: Alt+Shift+- and Alt+Shift+= split a pane. Ctrl+Shift+PgUp and
      PgDn are not free (Cmd+PgUp and Cmd+PgDn scroll a page in the shipped key map), so Move Tab
      takes Alt+Shift+PgUp and PgDn. No letter or digit is used with Ctrl+Alt or Shift+Alt: a
      profile's shortcut (Cmd+Ctrl+key) uses all of them.
    - The hotkey window's double-tap key offers Control, Shift and Alt (iTerm2's stored 0 to 2 keep
      their meaning); a saved 3 (Command, the Win key) reads as Control. The Navigation Shortcuts
      choices read "Shortcut key+Number" and "Shortcut key+Alt+Number" instead of Win. The remap
      targets "Left Win" and "Right Win" stay: they remap the physical key, they are not shortcuts.
    - Test `every_default_has_a_chord_without_win_and_no_two_collide` walks every menu item, shipped
      key mapping, preset, number shortcut, workgroup peer, profile shortcut and the password manager,
      AI Chat and Cockpit chords in both modes: no chord uses Win, every default has one, no two
      collide in a scope. Test `a_saved_win_value_becomes_ctrl_shift` covers the migration.

    The chords that moved (the same in both modes; "Now" is the pressed keys):

    | Command | iTerm2 | Before (Win) | Now |
    |---|---|---|---|
    | Shell > New Window with Current Profile | Cmd+Option+Shift+N | Win+Alt+Shift+N | Ctrl+Shift+Alt+N |
    | Shell > New Tab with Current Profile | Cmd+Option+Shift+T | Win+Alt+Shift+T | Ctrl+Shift+F11 |
    | Shell > Split Horizontally... | Cmd+Option+Shift+H | Win+Alt+Shift+H | Alt+Shift+- |
    | Shell > Split Vertically... | Cmd+Option+Shift+V | Win+Alt+Shift+V | Alt+Shift+= |
    | Shell > Print > Buffer | Cmd+Option+Shift+P | Win+Alt+Shift+P | Ctrl+Shift+F10 |
    | Shell > Broadcast Input > Send Input to Current Session Only | Cmd+Option+Shift+I | Win+Alt+Shift+I | Alt+Shift+F1 |
    | Shell > Broadcast Input > Toggle Broadcast Input to Current Session | Cmd+Ctrl+Option+Shift+I | Win+Ctrl+Alt+Shift+I | Alt+Shift+F2 |
    | Termurion > Make Termurion Default Term | Cmd+Ctrl+Shift+\ | Win+Ctrl+Shift+\ | Ctrl+Shift+Alt+F10 |
    | Termurion > Make Terminal Default Term | Cmd+Ctrl+Option+Shift+\ | Win+Ctrl+Alt+Shift+\ | Ctrl+Shift+Alt+F11 |
    | Shell > tmux > Detach | Cmd+Ctrl+Shift+D | Win+Ctrl+Shift+D | Ctrl+Alt+F1 |
    | Shell > tmux > New Tmux Window | Cmd+Ctrl+Shift+N | Win+Ctrl+Shift+N | Ctrl+Alt+F2 |
    | Shell > tmux > New Tmux Tab | Cmd+Ctrl+Shift+T | Win+Ctrl+Shift+T | Ctrl+Alt+F3 |
    | Shell > tmux > Pause Pane | Cmd+Ctrl+Shift+P | Win+Ctrl+Shift+P | Ctrl+Alt+F4 |
    | Shell > tmux > Dashboard | Cmd+Ctrl+Shift+Enter | Win+Ctrl+Shift+Enter | Ctrl+Alt+F5 |
    | Edit > Selection Respects Soft Boundaries | Cmd+Option+Shift+A | Win+Alt+Shift+A | Ctrl+Shift+F5 |
    | Edit > Find > Clear Find | Cmd+Option+Shift+E | Win+Alt+Shift+E | Ctrl+Shift+F2 |
    | Edit > Find > Find All Smart Selection Matches | Cmd+Option+Shift+U | Win+Alt+Shift+U | Ctrl+Shift+F3 |
    | Edit > Find > Pick Result to Open | Cmd+Option+Shift+O | Win+Alt+Shift+O | Ctrl+Shift+F4 |
    | Edit > Find > Filter | Cmd+Option+Shift+F | Win+Alt+Shift+F | Ctrl+Shift+F1 |
    | Edit > Marks and Annotations > Next Annotation | Cmd+Option+Shift+Down | Win+Alt+Shift+Down | Ctrl+Shift+F7 |
    | Edit > Marks and Annotations > Previous Annotation | Cmd+Option+Shift+Up | Win+Alt+Shift+Up | Ctrl+Shift+F8 |
    | Edit > Set Named Mark | Cmd+Option+Shift+M | Win+Alt+Shift+M | Ctrl+Shift+F6 |
    | Edit > Fold All | Cmd+Option+Shift+L | Win+Alt+Shift+L | Ctrl+Shift+F9 |
    | View > Auto Command Completion | Cmd+Option+Shift+Y | Win+Alt+Shift+Y | Alt+Shift+F3 |
    | View > Auto Composer | Cmd+Option+Shift+. | Win+Alt+Shift+. | Alt+Shift+F4 |
    | Session > Stop Coprocess | Cmd+Option+Shift+R | Win+Alt+Shift+R | Alt+Shift+F5 |
    | Session > Bury Session | Cmd+Option+Shift+B | Win+Alt+Shift+B | Alt+Shift+F6 |
    | Session > Open AI Chat... | Cmd+Ctrl+Shift+Y | Win+Ctrl+Shift+Y | Alt+Shift+F7 |
    | Window > Cockpit | Cmd+Option+Shift+C | Win+Alt+Shift+C | Alt+Shift+F8 |
    | Window > Arrangements > Save Current Window as Arrangement | Cmd+Option+Shift+S | Win+Alt+Shift+S | Alt+Shift+F9 |
    | Window > Select Tab > Select Next Tab Group | Cmd+Ctrl+Shift+] | Win+Ctrl+Shift+] | Ctrl+Shift+Alt+PgDn |
    | Window > Select Tab > Select Previous Tab Group | Cmd+Ctrl+Shift+[ | Win+Ctrl+Shift+[ | Ctrl+Shift+Alt+PgUp |
    | Window > Move Tab > Move Tab Left | Cmd+Option+Shift+[ | Win+Alt+Shift+[ | Alt+Shift+PgUp |
    | Window > Move Tab > Move Tab Right | Cmd+Option+Shift+] | Win+Alt+Shift+] | Alt+Shift+PgDn |
    | Debug build only: Capture GPU Frame | Cmd+Ctrl+Option+Shift+G | Win+Ctrl+Alt+Shift+G | Ctrl+Shift+Alt+F12 |
    | Workgroup peer 1 to 9 | Cmd+Option+Shift+1 to 9 | Alt+Shift+Win+1 to 9 | Ctrl+Shift+Alt+F1 to F9 |
    | A profile's new-window shortcut | Cmd+Ctrl+Option+key | Ctrl+Win+Alt+key | Ctrl+Shift+Alt+key |

11. **After a program left the alternate screen, the prompt drew far from where the shell wrote.**
    Seen 2026-10-16 in PowerShell: ssh to a Linux box, tmux (alternate screen), the window
    resized many times (272x70, 80x23, 272x70 and drag steps), tmux detached, ssh exited, and the
    prompt drew on row 6 while PSReadLine echoed `exit` on row 19. Cause: while the alternate
    screen was up, every resize also resized the main screen behind it. A shrink pushed main rows
    into history, and the next growth pulled none back (a pty-backed grid keeps its rows, item 9),
    so the main screen, and the saved cursor the program restores on leaving, sat on other rows
    than ConPTY's. conhost leaves the main buffer alone while the alternate one is up and resizes
    it once, to the final size, when the program leaves (`_handleDeferredResize`). Done
    2026-10-16: alacritty_terminal patch 35 does the same. New live tests in
    `src/resize_live.rs`: a PowerShell stand-in for tmux (alternate screen, status line, scroll
    region, redraw on resize) resized in steps, in a fast drag and as it leaves, real tmux in WSL
    (skipped when absent), and seeded walks that enter and leave the alternate screen among
    resizes. With ConPTY 1.25 and no fix the first stand-in test failed (the grid's prompt on row 13,
    ConPTY's on row 69); with the fix the stand-in, drag, leave-resize and tmux tests pass and the
    idle and in-flight walks still show 0 problems over 6 seeds. Alternate-screen walks (6 seeds): 0 problems when resizes come once the program is up; 2 over 6 seeds when a resize also lands while the program is still starting (the shell's in-flight case, same bound as item 9).

9. **After a resize, typed text lands mid-screen, not at the prompt.** Seen 2026-10-15 in
   PowerShell: a long `dir`, then a window resize, then typing; the echo appeared about 15 rows
   above the prompt. Cause: after a resize the grid pulled scrollback down and moved the prompt
   to the bottom row, while ConPTY keeps the top of its screen in place and adds blank rows under
   the cursor, so the shell drew at ConPTY's row. Fixed for a resize at a quiet prompt in
   3f57288f (alacritty_terminal patch 34: on a pty-backed screen, growth adds rows below the
   cursor and pulls nothing from history), with live ConPTY tests in `src/resize_live.rs` and a
   `pty: resize` line in host.log. A resize while output is printing: 19444cd0 ships ConPTY
   1.25.260930003, which asks the terminal for its cursor after a resize and takes the answer
   (microsoft/terminal PR 19535), so the grid is the authority. Seeded live walks: 0 mismatches at
   an idle prompt over 6 seeds, 0 to 1 with output in flight (only a key typed during a size
   change; Windows Terminal has no sync for that case either).

10. **The menu bar flashed on a Minimal window during a resize.** Seen 2026-10-15. Cause: the
    app kept a note that the bar was hidden, and paths that attach a bar (a menu rebuild, a
    window made again for transparency) did not check it, so a bar stayed attached under the
    client area and showed each time a resize redrew the frame. A probe confirmed a menu on the
    live Minimal window. Done 2026-10-16 in 977bc21a: the app asks the window (`GetMenu`) each
    frame and on each resize, and a bar built for a hidden window is detached as it attaches.

12. **Full screen could not be left: its hotkey needed the Win key.** Seen 2026-10-16. View >
    Toggle Full Screen is iTerm2's Cmd+Ctrl+F, and with the default Shortcut Key (Ctrl+Shift) a
    Cmd chord that no pair of Ctrl, Shift and Alt covered stayed on the Win key. Windows keeps many
    Win chords, and a Win chord is also lost over remote desktop, a KVM or a keyboard sharing
    tool. The menu bar is hidden in full screen, so with the chord lost there was no way out.
    The hook's own decision for Win+Ctrl+F was checked and is right (test
    `the_full_screen_chord_is_taken_by_the_hook_in_win_mode_only`: the Win mode takes the press and
    its key-up), so the fault was the design, not one bug in the hook. Done 2026-10-16: no default
    shortcut needs the Win key now. Cmd+Ctrl is the free pair, Ctrl+Alt in Ctrl+Shift mode (so
    Toggle Full Screen is Ctrl+Alt+F and Move Divider is Ctrl+Alt+arrows) and Shift+Alt in Ctrl+Alt
    mode; an AltGr press that types a character is still left to typing. F11 toggles full screen
    in every mode unless a key mapping claims F11, and the menu shows both. In full screen,
    pressing and releasing Alt alone, or moving the pointer to the top edge of the window, brings
    the menu bar back (`menu_peek.rs`); a second Alt tap or any menu command sends it away.
    Chords that ask for three of iTerm2's modifiers (Cmd+Option+Shift, Cmd+Ctrl+Shift) have no pair
    left in either mode (34 menu items in a release build; nearly all would collide with a
    Cmd+Shift chord on the same key): they have no shortcut outside the Win mode, the menu does not show one, and the Win form
    still works where Windows lets the hook have it. Test
    `every_default_chord_without_win_is_reachable_and_no_two_collide` walks every menu item, shipped
    key mapping and preset. Item 13 supersedes the Win form: those chords have keys of their own now.

8. **Settings drop-downs flashed, closed, or opened slowly.** Seen 2026-10-15 in Settings >
   General. Cause: the egui windows ignored egui's request for another frame, so a popup's
   sizing pass and fade-in were drawn only at the next input. Done 2026-10-15 in 12608761 (draw
   the frames egui asks for now) and 722822b5 (delayed repaint requests wake the loop on time).

7. **Copy Base64-Decoded did not show for a selected word.** Seen 2026-10-15. Cause: the port
   required base64 padding, which iTerm2's decoder does not. Done 2026-10-15 in 96aba6aa: APR's
   lenient decoder, as iTerm2 links it (strip line breaks, decode the leading run of alphabet
   characters, try the URL-safe alphabet only when the standard one gives nothing).

6. **Selecting text crashed Termurion.** Seen 2026-10-15 (access violation, call to address 0
   from word selection). Cause: with edition 2024 precise capture, the ICU word-break session
   closure captured only copies of `guard.it` and `guard.api`, so the guard dropped when
   `session()` returned: the break iterator was closed and its text freed before every lookup
   (since 516b981a, 2026-10-05). Done 2026-10-15 in 5cff44a9: the closure calls a method on the
   whole guard; test `the_icu_session_keeps_its_iterator_open_until_dropped` fails on the old
   code. A sweep of the other Drop guards in move closures found no other case.

5. **The right-click menu, and other UI, was short-copied from iTerm2.** Seen 2026-10-14: the
   terminal right-click menu lacks about a dozen of iTerm2's items (Restart, Bury, Terminal
   State, Annotate Selection, Save Selection as Snippet, Add Trigger, Send Selection, Send Email,
   Download with scp, Save, the New Window, New Tab and Select submenus), in a different order
   and with different labels. Cause: it was hand-copied from a short summary, and the parity
   inventory checks settings keys, not what each menu and window shows. Audits found the same in
   10 code-built menus, 11 Settings panes (plus labels that paraphrase iTerm2) and 21 windows and
   alerts (`superpowers/audits/2026-10-14-ui-*.md`). Fix: every menu, window, Settings control
   and label as iTerm2 has it, in iTerm2's exact wording, with guard tests. Plan:
   `superpowers/plans/2026-10-14-ui-parity-sweep.md`.
   Done 2026-10-15. Four packages, each held to iTerm2's source by guard tests: the terminal
   right-click menu and the timestamp margin menu (`ctx_menu.rs`, merge e6206d6a); the Downloads
   and Uploads menus, transfer alerts, per-trigger items and Current Tab Color (b6bdfbf5); the
   windows, bars and alerts, with about 40 texts guarded in `win_texts.rs` (18c94170); and the
   Settings window, 344 controls checked against the xibs by `ui_labels.rs` (b50ec2c2). Review
   fixes in 6eaf134f. Rulings and the choices that differ from iTerm2:
   `superpowers/rulings/ui-sweep-{a,b,s,w}-rulings.txt`.


2. **The session host outlives the app and blocks installs.** Seen 2026-10-14: no Termurion window
   or tray icon, but `termurion-host.exe` (started 22:18 the day before) still held one PowerShell
   session, so `scripts/install-windows.ps1` refused ("Still running: termurion-host"). host.log
   shows the app logged `tray: remove ok` with no `quit:` line, so the app went away without the
   quit path that ends host jobs. Find why the app exited that way (crash, or a close path that
   skips quit), and decide what a host with no app should do: keep the sessions for the next
   launch to reattach (crash recovery, as designed), but show it somewhere. The setup.exe
   installer is not blocked (Restart Manager closes the host).
   Done 2026-10-14. Cause: termurion.exe crashed (access violation in Windows' icu.dll,
   collation code, reached from a shell component; no dump existed), so the quit path never ran.
   Now: both exes write a minidump to %LOCALAPPDATA%\Termurion\crashes and log a `crash:` line
   (`crashdump.rs`); the app says goodbye on a clean quit (protocol 5; SIGTERM, SIGINT and SIGHUP
   count as a quit, which saves and keeps or ends the shells as Quit does, asking nothing (the app has 5 s to start on it and 20 s more to finish); SIGKILL
   and crashes do not), and a host whose app
   vanished reopens termurion.exe after 3 s (at most once per 5 minutes) and ends the sessions
   after 1 h with no app (`host_watch.rs`); ended sessions alone keep the host at most 1 h.


1. **Session > Move Session > Move Session to Window does nothing.** Seen 2026-10-14 with two
   windows open. Cause: the item moves the focused session into a NEW window, as iTerm2's does
   (`PseudoTerminal.m` `moveSessionToWindow:`). When the window holds only one session there is
   nothing to split off, so Termurion returns silently. iTerm2 greys the item out in that case
   (`validateMenuItem`: enabled only when the window has more than one session, and never for a
   locked session). Termurion leaves it enabled. Done 2026-10-14: both items now grey out by iTerm2's rule, per window
   (`menu::move_session_enabled`, test `move_session_items_follow_iterm2`).

3. **tmux on Windows: psmux for native tmux, and WSL tmux, tested live.** Done 2026-10-14: native
   Windows tmux support is now tested against psmux 3.3.8 and WSL support against tmux 3.4, with a
   live suite that drives real servers (`docs/probe/2026-10-14-psmux-wsl-tmux-results.md`).
   Termurion detects psmux and gates what it lacks (Move Session to Split Pane, tab reorder,
   Dashboard attach and new session, user variables), and ends the gateway when the session ends.
   Shell > tmux has New psmux Session and New tmux Session in WSL. Commits: f8731c6e (psmux
   transcripts), c5e566d8 (fixture tests), 4a57f672 (gating and gateway end), 4088828c (live suite
   and results), 4f978e69 (menu items). Docs: README, `help/tmux-integration.md`.

4. **The close question opened behind its window.** Seen 2026-10-14 (0.0.1-beta2): closing a
   window with running sessions showed "Close Window #1?" behind the Termurion window. The box
   disables its window, so every click on the window only played the Windows error sound, and
   Alt+Tab did not bring the box up. After about a minute of moving the window the box showed.
   Cause (proven): the box runs its own message loop inside a winit event handler, and winit
   0.30.13 answers each WM_PAINT in that state by asking for another (`RDW_INTERNALPAINT`,
   `event_loop.rs` WM_PAINT arm). Termurion always has a redraw pending, so the window paints
   in a loop for as long as the box is open, the thread spins, and the box can wait a long time
   for its first paint. Same loop as winit issue 4708 (window drags); Slint discussion 4102 saw
   the same hidden, dinging dialog after its winit 0.29 update. Measured on the desktop (test
   `winit_paint_loop_and_the_guard`): 860 ms of CPU per second with a box open, 0 ms with the
   guard. Done 2026-10-14: every message box goes through one door (`app/msgbox.rs`, test
   `no_message_box_bypasses_the_door`). While a box is open, a paint guard makes this thread's
   windows answer WM_PAINT with the default handler (no new request); closing the box removes
   it and repaints. Each box also asks to come to the front, and a watcher logs `dialog:` lines
   to host.log and shows and raises a box that is hidden or behind its window. host.log also
   names the renderer (`renderer:`).
