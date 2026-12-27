# Termurion parity roadmap

The target is every row in the three inventory files. Each milestone below names the inventory
sections it closes. A milestone ends when those rows read `have`, or carry a written reason why
Windows cannot support them. Each milestone gets its own plan in `docs/superpowers/plans/`.

| File | Rows | have | partial | missing | n/a |
|---|---|---|---|---|---|
| `01-profile-settings.md` | 324 | 321 | 1 | 0 | 2 |
| `02-global-settings.md` | 827 | 743 | 11 | 0 | 73 |
| `03-features-and-menus.md` | 792 | 763 | 15 | 1 | 13 |
| Total | 1,943 | 1,827 | 27 | 1 | 88 |

## 1.1.16 parity update (upstream `d47d14052`)

Termurion 1.1.16 ships Wave 0 (three upstream security hardening commits `c2a008e09`, `49356d906`, `95f2d15a9`/`baf749d79`/`9f9f82d70`, Tier 2A Unix backends for Python API IPC/`cc-status`/`it2`, `SystemGitRun`, `termurion-utils`/`ssh_secret`, `ProcessRunner`, `DynamicScanner`/`ScriptsScanner`, and four Tier 2B Unix items: Coprocesses, Trash/Open for Edit, macOS `DisableAppNap`, macOS `HotKey Window Dock Click Action`) and Wave 1 (Tasks 1 to 34, all Class A parity items through upstream `d47d14052`). API protocol stays `"1.20"` (`Session Note` API complete, plus `escape_html` and `move_session_beside` helpers). Termurion 1.1.17 is a stability hotfix for Windows UI-thread cross-process hangs (`pace_fx`, DX12 `WAIT_TIMEOUT`, and off-UI-thread UIA events). Termurion 1.1.18 (released 2026-12-09) ships Waves A to F of `docs/superpowers/specs/2026-12-03-iterm2-parity-1.1.18-design.md`: Wave 2 Class B features (Tasks 35 to 60, Floating Panes, Nested Tab Groups, SSH v2, tmux Workgroups, API `"1.25"`), 3.7.10beta2 tab features, Window 3 commits (`d47d14052..c9b64756b`), 1.1.16 leftovers, remaining Unix Tier 2B backends, HDR cursor, HDR text and Display P3 color management, bundled Password Manager adapters on Unix, `-suite` isolated instances, and online AI model catalog updates. Termurion 1.1.19 (Wave G) adds macOS (`WKWebView`) and Linux (`WebKitGTK` in the isolated `termurion-web-gtk` helper) Browser panes, tool views, popovers, Quick Look, and the SVG icon rasterizer.

Known 1.1.16 gaps and deviations:
- **Web menu items:** Open Location, Back, Forward, Reload, and History were ported in 1.1.18 (Wave A).
- **Web menu visibility:** the Web menu follows the focused session since 1.1.18 (Wave A).
- **FFM Including Subviews:** subview targets here are find bar and composer only (session note, chat, Clippings, and status-bar search are not pane subviews). The freeze/rebaseline after a layout change under a resting pointer is in `src/ffm.rs`.
- **Browser engine on macOS and Linux:** Implemented in 1.1.19 Wave G on macOS (`WKWebView`) and Linux (`WebKitGTK` 2.40+ in the isolated `termurion-web-gtk` helper); Linux reports `"Browser is not available on Linux yet"` when `termurion-web-gtk` is absent beside the binary. Engine deltas: Linux extensions notice (`"Browser extensions are not available on Linux yet"`), Linux IME preedit is not shown in the page, macOS extensions require macOS 15.4+, macOS browser proxy requires macOS 14+, and named `-suite` browser sessions before macOS 14 use a non-persistent store.
- **Lock Location on Wayland:** Reports not available on Wayland (`"Lock Location is not available on Linux under Wayland yet: Wayland does not let a program place its windows."`).
- **tmux and Wave 2 follow-ups:** `modifyOtherKeys` restore after detach, Wave 2 Class B features, Floating Panes, and 3.7.10beta2 tab features all shipped in 1.1.18; tmux 3.9 by-name keys / `pane_key_mode` and split-window attach pinning on tmux 3.8 remain future tmux items.

## 1.1.21 parity update (upstream `e91d51295`)

Termurion 1.1.21 closes the upstream window `c9b64756b..e91d51295` (triage in `docs/port/iterm2-upstream-2026-12-15.md`) and the platform gaps of the 2026-12-15 inventory check. Kitty graphics (delete and reply rules, feature queries, indexed formats, geometry, z-index, placeholders, images that follow the screen) and drag and drop (offers, drags out, directory handles); XTSAVE/XTRESTORE, overline, DECSCA/SPA/EPA, DECCARA/DECRARA/DECSACE, sixel display mode, marks after a scrollback clear; multi-tab selection, Group By and Sort By, Cascade Windows, Global Search over workgroup peers, several API sub-selections; "Open in Termurion?" with Copy URL and Open With; natural-width complex scripts behind upstream's setting; on macOS and Linux Secure Keyboard Entry (macOS), status bar meters, URL scheme registration, see-through windows and blur, screen readers, Services and gestures (macOS), double-tap hotkeys, and Run Command through the shell.

Behavior to know:
- **Soft reset and screens:** DECSTR resets what iTerm2's softReset resets (mouse and paste modes are kept). In tmux mode only the main screen's saved cursor is used. An OSC 1337 block end with `render=1` keeps the block in the list, and an open block spans the alternate screen. `CSI 3 J` on the alternate screen and DEC modes 47, 1047, 1048 and 1049 act as in iTerm2.
- **Hotkey fade:** the hotkey window fades as a whole (title bar and menu row included) over about 0.25 s; on Windows it shows its last frame during the fade. The X11 and macOS fades go through window opacity and have not been seen on a desktop.
- **Tab switcher on Windows:** Escape cannot cancel it (Windows takes Ctrl+Esc); focus loss cancels with the tab unchanged.
- **Windows crash dumps:** a helper process writes them (the crashed process writes its own before the helper is up, or after it ended); `host.log` names the path.
- **URL schemes:** an AppImage renamed without its `.AppImage` suffix, or run with `--appimage-extract-and-run`, does not repoint an existing registration (fail-safe).

Done: milestone 0 (ConPTY and mouse probe), milestone 1 (terminal basics: tabs, splits,
renderer, keys, selection, copy and paste), and milestone 2 (profiles: every profile setting is
saved and editable in the settings window; colors, fonts, spacing, cursor, scrollback, window size,
command, and directory take effect; iTerm2 import; the Profiles window), and milestone 3 (3a:
iTerm2's menu bar and right-click menu, about 60 commands, Win as Cmd; 3b: global and profile key
bindings with all 77 action codes, the Leader, presets, pointer bindings with all 32 actions,
modifier remapping, number shortcuts, and the profile Keys options). Actions and settings that
need a later feature are stored and name their milestone. Milestone 4a: shell integration (OSC 133, OSC 7,
the 1337 shell keys, a PowerShell script, iTerm2's installer for bash and zsh), prompt, manual,
and named marks on their rows (a small alacritty_terminal patch), the mark commands and alerts,
mark indicators, and Reuse previous session's directory. Milestone 4b: the find bar (five modes,
search as you type, match highlights, the count), Find Globally, Filter, Zoom In on Selection, Find
URLs and the other labeled results, Smart Selection (rules, precision, quadruple click, actions),
Semantic History (Win-click on files and URLs, all seven actions but coprocesses), OSC 8 links, Open
Selection, and the Smart Selection and Semantic History editors. Milestone 4c: Copy Mode (and key
actions 45 to 48 and 73), Replace Selection, Clear to Start of Selection, soft boundaries, folds,
annotations (and OSC 1337 AddAnnotation), the session note, per-line timestamps, the cursor
guide, Find Cursor, and the Named Marks menu (two more alacritty_terminal patches: row time,
fold, and note slots, and Grid::splice). Milestone 5a: inline images (OSC 1337 File and
multipart files with iTerm2's sizing, downloads to the Downloads folder after asking, sixel, the
kitty graphics protocol, animated GIFs), drawn by a textured-quad pipeline from image tiles kept
in the grid cells (alacritty_terminal patches 7 and 8). Milestone 5b: the keyboard protocols (modifyOtherKeys
1 and 2, CSI u, raw key reporting, the kitty keyboard protocol with all five flags and key
releases), the Session > Terminal State key modes, Literal Controls, and Emulation Level, the
profile's two key reporting settings, and the reports iTerm2 answers (DA1 to DA3 by level,
XTVERSION, `CSI 1337 n`, DECRQSS, XTGETTCAP, synchronized output, the dark-mode query and mode
2031; alacritty_terminal patch 9 and patch 8 revised). Milestone 5c: the clipboard sequences (OSC 52
write and read with iTerm2's policy, OSC 1337 Copy and CopyToClipboard), the escape-sequence
trust gate, iTerm2's announcement bar in the pane, the small OSC 1337 keys (CursorShape,
ClearScrollback, HighlightCursorLine, RequestAttention, the cell size and window and screen
frames, UnicodeVersion, SetColors, Capabilities, key labels, StealFocus), OSC 133 E to H, OSC
21337 tab status, Copy with Styles, Copy with Control Sequences, and Buffer Input. Milestone 5d:
session-local profiles (iTerm2's divorced sessions), profile background images (the four modes,
Blend, folder rotation, per-pane or shared), the OSC 1337 keys that ask first (SetProfile,
SetProfileProperty, SetBackgroundImageFile, OpenURL, ReportVariable, RequestUpload), and Print and
Page Setup. Milestone 5e: Make Screenshot (a frozen copy of the pane, the panel with minimap,
line range, Redact and Highlight, blur or solid redaction, Copy, Save, Save As, 30000 px parts),
and OSC 1337 Block, UpdateBlock, and Button (alacritty_terminal patches 10 and 11). Milestone 5f
closed milestone 5: portholes (a document shown rendered in place of grid rows: markdown with
pulldown-cmark, JSON with key order kept, code highlighted by syntect in iTerm2's theme classes;
made by Block `render=1`, File= text documents, and Render Selection Natively; close, the language
list, Wide, selection and copy inside, Find marks, link clicks that ask; alacritty_terminal patch
12). Milestone 6 is split in three. Milestone 6a: triggers (the profile's list in iTerm2's stored form,
checked on each finished logical line and every 0.5 s for Instant triggers, plain and interpolated
parameters, every action iTerm2 lists with the later-milestone ones marked, the Triggers editor,
and Session > Triggers; alacritty_terminal patch 13). Milestone 6b: the bell settings and the
offer to silence a busy bell, Windows notifications with iTerm2's texts and filters (a click
reveals the session), OSC 9 and OSC 1337 Notification, idle and new-output tracking with tab
indicators, Notify on Status Change, the idle code, event triggers, and badges. Milestone 6c
closed milestone 6: the foreground job (the deepest console program under the shell, from the
process tree), the Job title components, Job Started and Job Ended triggers and the trigger Job
field, Prompt Before Closing with Jobs to Ignore, coprocesses (Session > Run Coprocess and Stop
Coprocess, the triggers, key action, Smart Selection, Semantic History, and file-drop starts,
silent coprocesses, the indicator, the stderr banner), and Automatic Profile Switching (rules,
scores, the profile stack, the rule editor, and a debug log). Milestone 7 is split in six (7a
many windows, 7b closing and startup, 7c arrangements, 7d restoration, 7e hotkey windows, 7f
broadcast input). Milestone 7a: many windows (numbers, New Window and New Window with Current
Profile, the Profiles menu list, switching by number and Next/Previous Window, Move Tab and Move
Session to a new window, Merge All Windows, Duplicate Window), every window style with iTerm2's
frame rules, new-window placement, the Screen setting, Lock Size and Lock Layout, Resize Window,
Edit Window and Tab Title, and Dim background windows. Milestone 7b: the session, tab, and
window close questions and the quit question with iTerm2's rules and texts, Undo Close, the
Closing and Startup settings. Milestone 7c: window arrangements (save, restore as windows or
tabs, files in iTerm2's plist form with a trust question for downloaded ones, the Settings
Arrangements page, Change Profile in Arrangement, the default arrangement at startup, and
Duplicate Window rebuilt from a snapshot). Milestone 9g: the status bar framework (the profile's Status Bar
Layout in iTerm2's dictionary form, one bar per window or per pane at the top or bottom, the
Stable and Tightly Packed layout algorithms, component bands, separators, the edge separator,
auto-rainbow, the placeholder, the Spring and the Fixed-size Spacer, the bar's right-click menu)
and iTerm2's setup window (the component menu, Active Components with drag, drop, reorder, and
delete, Configure Component for every knob type, Auto-Rainbow, Advanced, live apply with Cancel
restoring the layout); the content components come in milestone 9h. Milestone 9h: the status bar's
content components (Clock with TR 35 and localized formats, Host Name, User Name, Job Name, Current
Directory with its click menu, Interpolated String, Custom Action, the Actions, Snippets and Triggers
menus, Search Tool and Filter Tool bound to find and Filter, the Progress Indicator for slow pastes,
Call Script Function and the Composer as stubs until milestone 11 and the Composer milestone), each
text component shorter by iTerm2's width variants as the bar narrows, the temporary search, filter
and progress components, the tmux status bar (status-left and status-right on the 8f option
monitors), and Save lines to scrollback with status bar present (alacritty_terminal patch 14).
Milestone 9i: the four graph components (Battery Level, CPU Utilization, Memory
Utilization, Network Throughput) with Windows samplers (GetSystemPowerStatus, GetSystemTimes,
GlobalMemoryStatusEx, GetIfTable2) behind iTerm2's math, a 60-sample sparkline drawn as pixel-column
quads with the animation knob, and iTerm2's kept quirks (Battery's charging-icon reserve, CPU's
since-boot first sample, Network's unclamped rates); and the git state component, polled off the
UI thread with the git CLI standing in for libgit2 (porcelain v2 status, rev-parse for the
repo-operation files), hardened against hostile repo config and UNC paths anywhere on the way, with
the timeout warning, iTerm2's click menu (Commit, Add & Commit, Stash, Log, Push, Pull, Check out,
Show Debug Info) run through single-use windows and a small tandem-git.exe wrapper, a Log popover,
and the user.git* session variables for a remote host. Milestone 9j: the toolbelt, a native sidebar
panel (quads and text, no egui) drawn at the right of each window, taken from the window's own room
before the panes and the tmux size report, with iTerm2's geometry (width clamp, growth and shrink at
the screen edge, Default Toolbelt Width, Set Default Width), split view (collapse, expand, divider
drag, saved per-window proportions), the hamburger tool picker, View > Toolbelt (Show Toolbelt,
Set Default Width), window arrangements, toolbeltFont/toolbeltFontSize, and the Open Toolbelt profile
setting; and the seven tools iTerm2 ships (Actions, Command History, Named Marks, Paste History,
Profiles, Recent Directories, Snippets) with their rows, search fields, buttons, click and
double-click rules, modifiers, context menus, alerts, and undo, each keeping iTerm2's own small bugs
(the Snippets reorder index, Command History's unescaped Option-cd, the proportions prefix match, the
close glyph hiding the toolbelt everywhere). Milestone 9k: the last five built-in tools (Captured
Output, Session Status, Jobs, Notes, Codecierge) with iTerm2's rows, buttons, menus, alerts and
minimum heights; the Capture Output trigger feeding Captured Output; and View > Open Quickly
(Shift+Win+O and an optional global hotkey) as iTerm2's palette over sessions, windows, profiles,
arrangements, actions, snippets, named marks and menu items, with its minimum-subsequence scoring,
commands, preview and activation, keeping iTerm2's own bugs (Jobs' plural "processes" for one, Open
Quickly's x button closing instead of clearing, tips scoring below matches, the reversed
color-preset quotes, the double modifier symbol for a double-tap hotkey). Codecierge shows only its
onboarding panel (EnableAI stays off until milestone 12). Scripts and function invocations closed
in milestone 11c; a dynamic web tool's own drawing and color presets wait for milestone 13. Browser bookmarks stay
missing with no target milestone: Termurion has no browser profiles to read them from. Milestone 9l
closed milestone 9 (9a through 9l): the Composer, a native multi-line command editor drawn in the
pane like the find bar and the Notes editor (multiple carets, iTerm2's syntax highlighting and
colors, command history search, Tab completion of files and PATH commands, send, send each,
enqueue, Send to Advanced Paste, Copy with Styles and Copy with Control Sequences forwarding to
the pane), reachable from View > Show Composer (a floating dropdown), View > Auto Composer (which
replaces the shell prompt itself once shell integration reports one), the status bar Composer
component (a live field with a chevron history menu and an expand button, coexisting with the
dropdown), and key action 64 (Open Composer); autocomplete stays partial, since AI-sourced
suggestions wait for milestone 12. Milestone 9 is now complete. Milestone 10a closed Instant
Replay (03): a per-pane, memory-capped DVR recorder (key and diff frames, iTerm2's cadence and
byte-ring rules), Edit > Clear Instant Replay and View > Start Instant Replay (Win+Alt+K,
Win+Alt+B, key action 15), the floating scrub panel (slider, ticks, Left/Right/Shift stepping,
Export/Set Start/Set End), and Session > Log > Import Recording and Export Recording, each
keeping iTerm2's own kept bugs (the second-newest first frame, a stranded Clear during replay, a
restamped range export, tick marks fixed at panel-open time, and more, listed in
`docs/acceptance/m10a-checklist.md`). Milestone 10b closed milestone 10: the password manager (03),
opened by Win+Alt+F, a trigger, an automatic rising-edge detection of a password prompt, or a
click on the key-cursor glyph, one window per terminal window; Windows Credential Manager as the
built-in store, 1Password and LastPass through their CLIs, and an adapter protocol for KeePassXC,
Bitwarden and Keeper whose bundled adapter executables are not yet ported; the echo probe and
broadcast-safe entry, OTP/2FA autofill, and a Windows Hello (falling back to the Windows
credential prompt) re-authentication gate with its own Settings > Advanced > Password Manager
override rows; the profile's Open Password Manager Automatically and Open Password Manager
trigger action (01); and echoProbeDuration, disablePasswordManagerAnimations,
detectPasswordInput, detectPasswordInputDebounce, lastpassGroups, onePasswordAccount, and the
three Require Authentication globals (02), each keeping iTerm2's own quirks, listed in
`docs/acceptance/m10b-checklist.md` and ruled on in `docs/superpowers/rulings/m10b-rulings.txt`.
Milestone 10 is now complete. Milestone 11a closed the Python API server's core (03): a
loopback WebSocket server (127.0.0.1 and [::1], port 1912, iTerm2's protobuf-over-websocket
protocol 1.19) that starts only after a forced "Enable Python API?" warning (the Settings
checkbox, Import from iTerm2, and the Toggle Setting key action all reach it) and a consent
marker; the peer check (matching the connecting process's Windows user SID and elevation, in
place of macOS's euid check); authorization (a per-session or allow-all cookie, the allow-all
file at the same path and magic the `iterm2` pip package reads, and the "Allow Python API
Usage?" prompt); the session environment (ITERM2_COOKIE, ITERM_SESSION_ID, TERM_SESSION_ID,
ITERM_PROFILE) reaching new, split, restored and tandem-host sessions (host protocol version 3);
transactions that freeze the UI thread until they end or the owner disconnects; subscriptions
and notifications for new session, terminate session, layout change, focus change, and broadcast
change; the variable store (session, tab, window and app scopes with `user.*` values); and
ListSessions, Focus, and GetBroadcastDomains matching iTerm2's shapes, so the stock `iterm2` pip
package connects unmodified and lists Termurion's real windows, tabs and sessions; Enable Python
API, Require "Automation" permission for Python API, and setCookie (02) are done. Session/window/
tab control beyond ListSessions, setting the broadcast domain, and the variables API's own get/
set/monitor requests were built next, in milestone 11b. Every kept quirk of 11a is listed in
`docs/acceptance/m11a-checklist.md` and ruled on in `docs/superpowers/rulings/m11a-rulings.txt`.
Milestone 11b closed the rest of the Python API's request surface (03): SendText, Inject, Activate
and Close (each following iTerm2's checks, confirmations and Lock Layout rules); CreateTab and
SplitPane with custom profile properties applied to a session copy, never the saved profile;
GetBuffer, GetPrompt, ListPrompts and Screenshot (styles, code points, and the prompt's command
range while typing); the variables API's own get, set and VARIABLE_CHANGE monitoring; GetProperty
and SetProperty for window frame, fullscreen, session grid_size and buried, kept as iTerm2 reports
them (grid_size minus one, session "all" sets only the first); GetProfileProperty,
SetProfileProperty, ListProfiles and Preferences, with a fixed list of stored consents and program
paths refused for Windows safety; SavedArrangement, RestartSession, SetTabLayout and ReorderTabs;
MenuItem by XIB identifier; Selection, SetBroadcastDomains, tmux integration control (list, send,
hide/show, create), and ColorPreset (empty until milestone 13); and per-session notifications for
keystrokes (with a filter), screen updates, prompts and custom escape sequences. Every kept quirk
is listed in `docs/acceptance/m11b-checklist.md` and ruled on in
`docs/superpowers/rulings/m11b-rulings.txt`.
Milestone 11c closed the Python API's scripting layer (03): the full iTerm2 expression language,
ported to a hand-written tokenizer and precedence parser (arithmetic, comparisons, `x?` and `expr
?`, indexing, `&path` references, interpolated strings gated by `laxNilPolicyInInterpolatedStrings`,
with `??` kept as a Termurion extension); server-originated RPC registration and dispatch (namespaces,
signatures, timeouts, defaults resolved from scope, results and exceptions decoded with iTerm2's
texts); InvokeFunctionRequest for the app, a tab, a window, a session, or a method receiver; the
built-ins iTerm2 ships ported (`count`, `urlEncode`, `with_alpha`, `alert`, `get_string`, `focus`,
`paste`, the clippings functions, `get_profile_property`, `set_status`, the unread-count setter,
`move_tab_to_window`, and the session/tab/window methods, including `run_tmux_command` and
`run_coprocess`), the rest answering as unregistered functions until ported; every caller iTerm2
wires a function call into (a key or pointer binding's Invoke Script Function, a trigger's Invoke
Script Function with `matches` and the capture variables, the Call Script Function status bar
button, Open Quickly invocations, and `iterm2.async_invoke_function` itself) with iTerm2's scopes,
origins and timeouts, and a silenceable, mergeable Function Call Failed alert on error; a script
status bar component (knobs, cadence, click handler, an unread-count badge, an error ladybug and
alert, `async_open_popover` as a text popover); a Title Function provider chosen in Settings >
Profiles > General > Title; a context menu provider item; and RegisterTool, which answers iTerm2's
statuses and lists a dynamic tool in the Toolbelt menu, though it draws nothing (web views wait for
milestone 13, which hosts WebView2, flagged to the owner). A per-pane title bar menu adding context menu
provider items, the Title Function popup's title preview, and a tmux Custom title's prefix are
documented gaps for milestone 13. Every kept quirk is listed in
`docs/acceptance/m11c-checklist.md` and ruled on in `docs/superpowers/rulings/m11c-rulings.txt`.
Milestone 11d closed the Scripts menu (03) and the scripting settings (02): the Scripts folder
(`%APPDATA%\Tandem\Scripts`, or the Custom Python API Scripts Folder when it exists, has no spaces
and is not a network path) scanned into the menu, rescanned on change, with iTerm2's slow-scan
question; Python from Termurion's own uv (a pinned GitHub release checked by SHA-256) or an installed
Python 3, every download asked first with its source named (github.com/astral-sh/uv,
python-build-standalone, pypi.org) and never from AutoLaunch; Install Python Runtime and Check for
Updated Runtime; per-script environments built aside and swapped in; scripts launched hidden in a
Job Object with a single-use cookie and key, a check mark while a basic script runs, Alt to reveal,
and "Script Failed" on an abnormal end; the Script Console (logs, calls, filter, Terminate,
Restart, Clear Terminated) and the Scripting Inspector, reached from the notification, a function
error's "Reveal in Script Console" and the status bar's Launch Script recovery; AutoLaunch while the
API is on; New Python Script with iTerm2's templates; Open Python REPL; Import (unsigned zips
checked before extraction, Replace with a backup) and Export (iTerm2's unsigned zip); Manage
Dependencies; and Open Quickly's script items. The Automatic Profile Switching debug log moved into
the Script Console. pythonRuntimeUsesUV, the three runtime manifest URLs and setIT2AppPath are stored
and inert (no macOS runtime, no AppleScript target); signed `.its` archives install after their signature and certificate chain verify and the person confirms (export signing is a recorded gap). Every kept
quirk is listed in `docs/acceptance/m11d-checklist.md` and ruled on in
`docs/superpowers/rulings/m11d-rulings.txt`.
Milestone 11e closed the utilities (03, 02): one console program, `tandem-utils.exe`, holds
Windows builds of imgcat, imgls, it2cat, it2dl, it2ul, it2copy, it2setcolor, it2check,
it2attention, it2universion, it2getvar, it2profile, it2setkeylabel, it2git, it2tip and it2api,
each writing the bytes, texts and exit codes of iTerm2's script (tmux and screen wrapping exactly
where each script wraps, macOS `base64`), with replies read from the console in raw or cbreak mode
and every console mode restored on exit, Ctrl+C and panic. Termurion makes `utilities\` beside
tandem.exe at every start (16 hard links plus iTerm2's own `it2api.py`, refreshed when stale,
failures shown in a banner) and appends it to each new session's PATH (`addUtilitiesToPATH`);
sessions get iTerm2's variables (`TERM_PROGRAM=iTerm.app`, `TERM_PROGRAM_VERSION`, `COLORTERM`,
`TERM_FEATURES`, and `LC_TERMINAL=iTerm2` under `shouldSetLCTerminal`); `CSI 1337 n` answers
`ITERM2 3.7.0`, so Termurion's it2check passes; RequestUpload takes files or folders (a Files/Folders bar
first) at iTerm2's pace (`accelerateUploads`, else the quick-paste settings); and Install Shell
Integration offers iTerm2 Utilities for bash-family shells. iTerm2's bash scripts still work in
WSL, Git Bash and over ssh, except it2check: ConPTY takes its reply's leading `ESC [ I` for a
focus report and drops it, so the script's check fails there (measured in WSL and Git Bash, inferred over ssh.exe from
the same ConPTY input, a kept ConPTY limitation; the native it2check restores the prefix). it2setcolor's presets wait for milestone 13 and it2ssh for milestone
14; the Swift `it2` CLI is not ported. Every kept quirk is listed in
`docs/acceptance/m11e-checklist.md` and ruled on in `docs/superpowers/rulings/m11e-rulings.txt`.
Milestone 12a opened milestone 12 (AI features) with its settings (02: AI, AI > Prompts, AI >
Features, and the Advanced AI rows): Settings > General > AI with iTerm2's General, Prompts and
Features sub-tabs; "Enable generative AI features" and "Offer AI command suggestion" as ordinary
settings that Import from iTerm2 never brings across; one API key per vendor in Windows Credential
Manager under `TandemAI/`, which the password manager never lists; the AI Model popup over iTerm2's
bundled model catalog (never updated online, a documented gap) and Manage AI Models… with iTerm2's
presets, per-model custom headers and the one-time migration of the legacy global headers; every
prompt with iTerm2's default text, Reset, the missing-variable warning and the help; the eight
default chat permissions; and the gate every AI entry point asks first (the administrator's switch,
Enable, then a one-time consent per host that replaces iTerm2's plugin), wired into the Composer
and Codecierge, whose AI answers still wait for 12b to 12f. Apple Intelligence and AI tab titles
are n/a on Windows. Every kept quirk is listed in `docs/acceptance/m12a-checklist.md` and ruled on in
`docs/superpowers/rulings/m12a-rulings.txt`.
Milestone 12b brought the AI providers (03: Multi-provider support, Streaming responses, the wire
half of Custom API headers and the request-time half of Withheld-key advice; 02: the model, URL, API,
token, timeout and zero data retention settings as request inputs, and the Advanced `aiProxy`,
`ollamaNumCtx`, `ollamaKeepAlive` and AI logging rows): OpenAI Responses and Chat Completions (with
Early O1 and legacy Completions), Anthropic, Gemini, DeepSeek and Ollama's native API, each built as
iTerm2 builds its request, sent over WinHTTP with the system proxy and TLS (no curl, no new crate),
and streamed as the bytes arrive, with iTerm2's error texts and token arithmetic. A localhost or
private host never gets the vendor key, the placeholder key "placeholder" contacts nothing, redirects
are followed only to the host consent was given for, every answer is capped at 64 MiB, and the raw
wire log replaces every key and every header value but known non-secret ones with a fingerprint.
Ollama discovery fills the Regular and Budget pickers and expands auto-discover entries in the AI
Model popup; Manage AI Models… gains Fetch Models, Refresh Models and Test Connection. OpenAI file
uploads and vector stores are built for 12c, only for models at api.openai.com. The chat itself,
which is the first to send a conversation, comes with 12c, so Streaming responses and the two AI
logging rows read partial until then (12c made them have). Every kept quirk is listed in
`docs/acceptance/m12b-checklist.md` and ruled on in `docs/superpowers/rulings/m12b-rulings.txt`.
Milestone 12c built the chat engine (03: Command safety checker, Terminal hard rules, Agentic
tool calling, Chat history persistence's storage half, and Streaming responses; 02: AISafetyCheck,
the eight AI permissions and the chat prompts as the agent uses them, and the two AI logging rows,
which now have a writer). It has no window of its own: the chat window is 12d, so its checklist is
run with 12d's. Chats and messages live in `%APPDATA%\Tandem\chatdb.sqlite` in iTerm2's schema (an
iTerm2 database copied there opens and migrates; a second Termurion shows the database error), and a
chat linked to a session reads it (state, screen, history, output), types into it, runs commands in
cmd, PowerShell or a POSIX shell with the output found by the prompt marks or a per-shell marker,
sets the clipboard, creates a file shown in Explorer and restarts the session, each only through
the permission a person chose (Ask parks, Always runs, Never refuses, the grant kept per chat and
session). The optional safety check flags a dangerous command, which then parks even at Always
Allow; iTerm2's hard rules are ported byte for byte with a Windows set beside them (a floor the
classifier backs up). Every request the engine sends passes 12a's AI gate for its own host, and
turning the gate off cancels what is running. Where Termurion closes a hole iTerm2 leaves (a line
typed in pieces is checked whole, the typing tools refuse line breaks and control keys, every
model-written field in a request is escaped) it is ruled and listed. The five browser tools wait
for milestone 13. Every kept quirk is listed in `docs/acceptance/m12c-checklist.md` and ruled on
in `docs/superpowers/rulings/m12c-rulings.txt`.
Milestone 12d built the chat window and the inline chat (03: View > Show Inline Chat, Session > Open
AI Chat..., Window > AI Chats, AI Chats window and In-chat find, 5 rows to have; Chat history
persistence's browsing half, already have). Window > AI Chats (Shift+Win+Y) opens one egui window with
the chat list (rename, delete, a search across every chat whose quote bug is fixed with bound
parameters, minted titles) and a conversation (markdown, a copy for each code block, Edit, Fork and
Delete on a message, attachments, drops and drafts), a toolbar of provider, model, effort, tier,
thinking and web search, and the Chat Info menu. The four request buttons, Select a Session (a
"Link this session to AI chat?" button on every pane), linking, per-category permissions and
Send Commands & Output to AI Automatically answer through 12c's one gate; a linked pane shows a
link glyph and a streaming glyph. Win+F finds in a conversation. View > Show Inline Chat
(Shift+Win+,) draws a per-pane panel from the same models at the pane's right, beside Clippings,
refused in tmux panes and kept by arrangements and restoration. A chat binds a terminal only through
the pane's own session id, never its number, so a relaunch never gives an old grant to a new pane,
and every file a model names goes through one helper that refuses Explorer-parsed types and marks
the file. Orchestration buttons show disabled until 12f; "Link Browser Session" until milestone 13.
Every kept quirk is listed in `docs/acceptance/m12d-checklist.md` and ruled on in
`docs/superpowers/rulings/m12d-rulings.txt`. 12c's checklist is run with this window.
Milestone 12e built the inline AI features (02: the three codecierge rows to have, AICompletion,
the Engage AI prompt and the chat icon prompt noted, logAITabTitleCorpus and aiGeneratedTabTitles
to n/a; 03: Edit > Engage Artificial Intelligence, Edit > Explain Output with AI, AI features >
Explain this output, the Codecierge tool and Composer autocomplete to have, AI-generated tab titles
to n/a; 01: Title components noted). Win+Y asks for a plain-English request (prefilled from the
selection or the typed command, with a skip checkbox) and puts the model's command in the large
Composer; Win+Alt+Y opens an AI chat that explains the selection or the last command and marks the
output with hidden notes, each reachable from a bullet link in the answer; with AI Completion on the
Composer offers model replacements in its popup (never as ghost text; a tmux pane never asks); and
Codecierge works through goal, suggestion and auto-run views, with iTerm2's Danger! and Privacy
warnings (auto-run only after Danger! is answered OK), a usage warning after 10 commands, and a
`write` tool that types `cat >` for a POSIX shell and refuses in cmd and PowerShell, local or remote
(final review ruling). An explanation request's "attached terminal content" link selects the
explained text, as iTerm2. Every request passes 12a's gate for its own host right before it is sent, and Codecierge
stops for real when the gate closes, on End Task, or when its pane closes. AI tab titles are not
available on Windows (ruling 7): the 4096 bit draws nothing. The chat icon waits for milestone 13's
SVG rasterizing (ruling 11). The tables count have, partial and missing rows; n/a rows (02: 3, 03: 1)
are left out of them. Every kept quirk is listed in `docs/acceptance/m12e-checklist.md` and ruled on
in `docs/superpowers/rulings/m12e-rulings.txt`; 12c's and 12d's checklists are run with this window.
Milestone 12f built the Cockpit and the Claude Code integration, and gave AI chats orchestration mode
(03: Install, Reinstall and Uninstall Claude Code Integration, Window > Cockpit and the Orchestration
mode row, 5 rows to have; OSC 21337, Toolbelt > Session Status and Window > Notify on Status Change
noted; 02: the orchestration prompt noted). Window > Cockpit (Alt+Win+Shift+C) is one always-on-top
egui panel, hidden while another app is in front, that lists every session of every window and the
buried ones by Status or by Window (Workgroup stays empty until milestone 13), with a filter bar,
search, a bell on a session or a window, and a command bar that types once into the selected rows or
`@` chips (Shift+Enter; `@all`, `@working`, `@waiting`, `@idle`; it types into buried sessions as
iTerm2 does). Sessions carry lasting stable ids (`ptys_...`, restored only at launch restoration).
`cc-status.exe`, a console program beside tandem.exe, turns Claude Code's ten hook events into the
session's tab status (working orange, waiting blue, idle green) through the Python API with the
session's cookie, and `set_status` keeps `background_tasks`. The setup writes the hooks into
`settings.json` without touching other settings (an unparsable or unreadable file is refused, a backup
is kept, the write is atomic); setCookie turns on only when the person answers its own question;
npm and WSL Claude Code sessions are not detected. In an AI chat the model can ask to switch
orchestration on (only the person's press does it), then drives sessions through 14 of iTerm2's 16
tools and 23 `session_*` mirrors: a session needs a claim (an `@` pick in the chat input grants one),
every keystroke goes through one typed-text gate that classifies a staged or split command as one
line, typing reaches only live, visible, non-secret panes, the safety check always runs, and watchers
and timers die with the chat's turn and with the launch. notify and request_notification_permission
are n/a (iPhone companion). Milestone 13's Workgroups sub-part
(`docs/superpowers/plans/2026-10-15-m13y1-workgroups.md`) owns start_code_review, the Workgroup
grouping, workgroup peers, role prefixes, the setup's workgroup and trigger steps, the browser
mirrors, `ai.default_code_review_prompt` and `ai.saved_prompt_names`. Nothing of 12f was checked on
screen during the build. Every kept quirk is listed in `docs/acceptance/m12f-checklist.md` and ruled on
in `docs/superpowers/rulings/m12f-rulings.txt`.
Milestone 13a built Settings > Advanced as iTerm2's pane (02): the rows under iTerm2's 19
categories in Finder order with bold, pinned headers; a search that matches every typed word in a
row's description or category; "Show only non-default values", which keeps the row being edited
until editing ends; and each kind edited as iTerm2 does (No/Yes, Unspecified/No/Yes where
Unspecified removes the key, a list storing the index, integers and floats read as iTerm2's
`integerValue` and `doubleValue`, text as typed). Twenty keys that are not iTerm2 Advanced
settings moved to a "Stored" tab no pane draws, and the Advanced texts are iTerm2's descriptions
with Termurion's Windows wording where it behaves differently. "Show indicators for non-default
values" (a menu at the right of the Settings page bar) marks changed controls with iTerm2's bar,
including its per-control rules; General > Experimental holds the right-to-left and ssh: URL
checkboxes; a plist import consumes the legacy Control and single-hotkey-window keys. General >
Settings loads settings from a custom folder (one `termurion-settings.toml`; network folders
refused) or an `http(s)` URL (fetched with `curl.exe`), with Save Now, the Save changes popup and
iTerm2's load, overwrite and quit questions; snippets, notes and icons do not sync. Export All
writes `Termurion State.termurionexport` (a gzip tar of the Python runtimes list, the settings, the
`%APPDATA%\Tandem` files and the scripts as unsigned zips; the Python API consent never leaves),
Import All stages an export and applies it at one restart, and Erase All empties Termurion's folders
and quits, or logs a dry run to the debug output. PreferredBaseDir and
noSyncNeverRemindPrefsChangesLostForUrl are stored and inert. Every kept quirk is listed in
`docs/acceptance/m13a-checklist.md` and ruled on in `docs/superpowers/rulings/m13a-rulings.txt`.
Milestone 14a opened milestone 14 (SSH integration) with the transport, the SSH profile and the
handshake (01, 03; 01: no row to have, 03: 2 rows to have and 4 to partial). A probe against a
loopback sshd in WSL measured the transports; the owner chose the shipped ConPTY in passthrough mode
(ruling 1), which carries iTerm2's protocol byte for byte except that invalid UTF-8 arrives as
U+FFFD. The Command type SSH runs `ssh <command>`, or with SSH Integration on Termurion's own
`it2ssh` (a `tandem-utils` command following iTerm2's script, with the origin secret from a
per-user pipe); Configure… holds iTerm2's four settings (SSH Integration, variables and files to
copy, Path to SSH), partial until milestone 14b makes them act; OSC 1337 `Env` (report=all), `it2ssh`, `SendConductor` and `EndSSH` are read
as iTerm2 reads them, with its version and end banners, the hop chain, and `\x03\n` releasing
it2ssh's local read loop; the session host speaks protocol 4 so an SSH session can be hosted.
Until milestone 14b's conductor hook existed (`CONDUCTOR_READY` false), it2ssh and SSH profiles
ran plain ssh with a one-line notice and no typing was ever held. The Shell > ssh menu items and
seven SSH settings in 02 (sshSchemePath, alternateSSHIntegrationScript, unameCommand,
validCharactersInSSHUserNames, sshURLsSupportPath, restoreKeyModeAutomaticallyOnHostChange,
channelsEnabled) belong to milestone 14 (ruling 6). Every kept quirk is listed in
`docs/acceptance/m14a-checklist.md` and ruled on in `docs/superpowers/rulings/m14a-rulings.txt`.
Milestone 13c built iTerm2's tab bar (02: Appearance > Tabs and the Advanced tab rows; 01:
Subtitle): 24 points tall (`defaultTabBarHeight`; Termurion's old 1.6 cells is gone) and hidden with
one tab (`HideTab`); iTerm2's width rules (equal tabs stretched to fill in whole device pixels, 175
points with stretching off, uneven widths only when every tab fits, a minimum of 75 points or 60
with tab numbers hidden); a bar whose tabs do not fit scrolls at 120 points with Shift+wheel or a
horizontal wheel and keeps the selected tab in view (`ScrollableSideTabBar`, which the horizontal
bar reads too), else an overflow menu lists the hidden tabs. Inside a tab: a close button on the
left shown on hover (or always), the title centered in Segoe UI at 11 points (or the custom size)
and cut at its start or end by iTerm2's smart truncation, basic HTML (`<b>`, `<i>`, `<u>`), the
profile's Subtitle on a second line at 28 points or more with the session status joined to it,
the icon, the spinner of a background tab that is printing, and the tab's shortcut ("Win+1" to
"Win+8", "Win+9" on the last tab). A plain press selects (or the release, with `selectsTabsOnMouseDown` off, read as a window opens), the close
button and a middle click close through Close Tab, a double click on a tab opens Edit Tab Title and
on the empty bar opens a tab, "+" opens a tab (a tmux tab in a tmux window; the current profile
with `addTabButtonUsesCurrentProfile`), and a tooltip shows the tab's name, profile and command.
Each window keeps its own scroll offset, hover and press. The Tab Color picker (Default, swatches
from `tabColorMenuOptions`, Choose Color... with Windows' color dialog) is built; it opens from
milestone 13d's tab menu, so `tabColorMenuOptions` stays partial until then, and the side tab bar
is 13d's. `drawBottomLineForHorizontalTabBar` is stored and inert (no iTerm2 style reads it). The
eight number and text Advanced > Tabs rows are edited in Settings > Advanced > Tabs with milestone
13a's controls.
Every kept quirk is listed in `docs/acceptance/m13c-checklist.md` and ruled on in
`docs/superpowers/rulings/m13c-rulings.txt`.
Milestone 13b put every question Termurion remembers an answer to on iTerm2's warning model (02:
the Warnings rows, 03: Suppressed Alerts): one checkbox rule ("Suppress this message
permanently" for one button that may be remembered, "Remember my choice" for several, with the
ten-minute and 30-day forms), Cancel and the do-not-remember buttons never remembered, a
persistent warning never silenced, and each button answering to Alt plus its letter (underlined
with "Buttons in modal alerts indicate keyboard shortcuts"). Every answer given automatically is
listed in Termurion > Suppressed Alerts, whose menu title counts them with the newest one's age;
Un-suppress asks again, and "Always show alerts with remembered selections" shows them with the
saved answer and "Permanently Forget Saved Selection". The paste and tmux close questions moved
from pane bars to alert windows, the broadcast input warning got its checkbox, and Clear and
Reset with broadcast ask iTerm2's three-button warning (a stored No no longer answers "current
only"). New: iTerm2's Restart Session, download and inline display (with the 1 GiB follow-up),
annotation removal, Meta and key override confirmations; the offers to turn focus reporting,
mouse reporting and paste bracketing off after a host change (Always and Never write the
Advanced pane's Unspecified/No/Yes rows); the offer to disable mouse reporting after a drag then
Copy; the arrangement announcements (a missing profile restores from the arrangement's own copy
with no banner, a broken copy offers Assign Profile, a missing folder starts in home with iTerm2's
banner or, for an SSH profile, offers Repair); and the out-of-date shell integration notice, read
from iTerm2's version tables (Termurion's PowerShell script is in none).
noSyncSuppressMissingProfileInArrangementWarning and noSyncNeverAskAboutDEC2048Frustration are
stored and shown with nothing reading them; the Replace Profile warning waits for 13t's Copy to
Profile and DEC mode 2048 (a new 03 row) for 13o. Every kept quirk is listed in
`docs/acceptance/m13b-checklist.md` and ruled on in `docs/superpowers/rulings/m13b-rulings.txt`.
Milestone 13d built tab dragging, pinned tabs, tab groups and tab icons (01: 2 rows to have;
02: 16 rows to have; 03: 5 rows to have, 2 rows added as have, and the Duplicate Tab row
corrected). A tab drags to reorder in its bar (inside the pinned or unpinned zone), into another
window's bar, or out onto the desktop into a new window at the drop point, after
`minimumTabDragDistance`; Lock Layout refuses; the "+" button drags the window. The bar goes on
any edge (`TabViewType`: Top, Bottom, Left, Right); a side bar is rows `LeftTabBarWidth` wide,
resized by its inner edge, scrolling with the wheel or, with `ScrollableSideTabBar` off, sending
the rest to an overflow button. In full screen the bar hides unless Show tab bar in fullscreen
(View > Show Tabs in Fullscreen, Win+Shift+U), and with Flash tab bar on it shows for a second on
a tab switch, kept while Win is held. The window grows by the bar as it appears and shrinks back
as it hides, unless Preserve window size (R3). Pinned tabs sit first, 64 points wide with the pin
glyph, always ask before closing and are named in a window or quit question ("Tab #N is
pinned."). Groups (the Window > Tab items, the tab menu's Add Tab to Group, and a right-click
menu on the group's chip) carry a name and a palette color on a chip before their tabs, collapse
by a click on the chip, take a tab dropped onto a collapsed chip, move whole by a drag of the
chip, and are kept with pins in arrangements; Select Next and Previous Tab Group and Move Tab
Left and Right follow iTerm2's group rules. The tab's right-click menu is iTerm2's, with Tab
Color and Group Color opening 13c's picker. The profile icon shows iTerm2's MIT icon set for the
job or its ancestors (merged with the user's `graphic_icons.json`, `graphic_colors.json` and
`graphic_<name>.png` in `%APPDATA%\Tandem`, read at launch), a first-letter circle, or a custom
image. Duplicate Tab copies every pane next to the original. Nothing of 13d was checked on
screen during the build. Every kept quirk is listed in `docs/acceptance/m13d-checklist.md` and
ruled on in `docs/superpowers/rulings/m13d-rulings.txt`.
Milestone 13g built transparency and desktops (01: Space to have and one row added; 02: 7 rows to have; 03: the
dock click row to have; eight rows stay partial until the person confirms checklist line 1). A profile's Transparency
draws its default background and margins at 1 - Transparency over the desktop (per-pixel alpha through a
DirectComposition swapchain on a second Direct3D 12 renderer instance used only by see-through windows; opaque
windows keep the original path; the tab bar, status bars, toolbelt, dividers, popups and cursor stay opaque;
background images stay opaque). Keep background colors opaque keeps colored cells and the selection solid, Win+U
and View > Disable Transparency for Active Window work per window, and full screen drops it by iTerm2's state
machine (this also closes 13f's "transparent pane forces the border"). Blur is Windows 11 22H2 acrylic (none on
older Windows; the radius is stored and shown, with the warning above 26). A window that needs alpha later is
recreated once with its tabs, panes, position, full screen and topmost state. Space maps to Windows virtual
desktops (Desktop 1 to 9 in Task View order, All Desktops follows within a second, a missing desktop notifies once),
and Restore windows to same desktops moves restored windows back. Display changes (WM_DISPLAYCHANGE, work-area
changes) refit top-of-screen, maximized and full screen windows after UpdateScreenParamsDelay, and
ChaseAnchoredScreen moves a window back to its profile's screen. Exclude from taskbar and Alt+Tab (with its hotkey
only variant and HotkeyWindowsExcludedFromCycling) uses tool-window styles and a notification-area icon whose menu
lists every window, opens Settings, lists buried sessions and quits; the dock click is a left click on that icon.
The rows that need the person: 01:179 to 01:181, the new rendering row, 02:209, 02:262, 03:157 and 03:158 are partial
until checklist line 1 (a DirectComposition and an HWND swapchain in one process on the desktop GPU) passes, and
blur (01:182, checklist line 9) stays partial until acrylic is seen behind the visual swapchain, and Blur Radius (01:183) stays partial because it has no effect; if the line fails they stay partial
("stored and shown; no see-through rendering on this path"); if it passes they read have (1,199 have, 224 partial in total).
StatusBarIcon alone decides the icon (iTerm2's rule); with it off, starting Termurion again acts as the dock click. Nothing of 13g was
checked on screen during the build. Every kept quirk is listed in `docs/acceptance/m13g-checklist.md` and ruled on
in `docs/superpowers/rulings/m13g-rulings.txt`.
Milestone 13f built the window chrome, titles and sizing (01: 13 rows to have; 02: 15 rows to
have and the window number row's note corrected). Titles follow iTerm2's rules: "Allow title setting" off ignores programs' titles, "Each
tab may have its own window title" off copies a program's title to every session of its window,
and with the tab bar hidden and showWindowTitleWhenTabBarInvisible off the caption shows the
session's title. A profile's custom window and tab titles apply when its window or tab opens and,
like Edit Window Title and Edit Tab Title, are interpolated strings. A titled window shows its
switch shortcut after its title ("vim    Alt+Win+1", R11) and the Window menu lists every
window with its shortcut. "Heavy border around windows in light mode" (UseBorder) colors the
window's DWM border on Windows 11, with iTerm2's focused and unfocused colors; SquareWindowCorners
squares a new window's corners. Full screen hides the window's menu bar by default, and a
one-point line shows under the title bar when no tab bar is at the top (both on by default as in
iTerm2). Windows snap to whole cells while an edge is dragged (R3; Ctrl alone, or
DisableWindowSizeSnap, resizes smoothly), AllowLiveResize off stops edge resizing, and "Terminal
may resize window when not focused" off refuses SetWindowFrame from an unfocused pane. Make Text
Bigger, Smaller and Normal Size resize the window to keep its grid (R3), Window > Zoom maximizes
vertically only with MaxVertically, Window Type 4 opens full screen and 14 as a topmost window
without a taskbar button, and the profile's Window style popup has iTerm2's ten entries with
units popups sizing Normal, No Title Bar, Centered and edge windows in cells or percent of the
screen. SizeChangesAffectProfile stays missing for milestone 13n. The Compact and Minimal
caption label came with 13e, and a transparent pane forcing the border waits for 13g. Nothing of 13f
was checked on screen during the build. Every kept quirk is listed in
`docs/acceptance/m13f-checklist.md` and ruled on in `docs/superpowers/rulings/m13f-rulings.txt`.
Milestone 13e built the tab themes (01: 1 row to have and the compact Window Types 13, 16 and 18 rewritten; 02: 20 rows to have, 19 from
missing and 1 from partial). Settings > Appearance > General > Theme (the real key is
TabStyleWithAutomaticOption, default Regular) has iTerm2's seven entries: Regular follows Windows' light and dark
mode and its high contrast setting; Light, Dark, Light (High Contrast) and Dark (High Contrast) force the mode
on the title bar, the menu bar and Termurion's own windows (Profiles > Colors shows iTerm2's warning under its mode
line); Minimal and Compact leave the mode to Windows. Each theme draws the tab bar with iTerm2's pre-Tahoe
palette (PSMYosemite, Dark, the two High Contrast styles and PSMMinimal, with the fills, outlines, notch and
underline of colored tabs) and the split pane divider follows the theme. Under Minimal and Compact a window's
tabs move into the caption area with Termurion's own minimize, maximize and close buttons at the right (snap layouts
work on hover), a shortcut label ("Alt+Win+1") before them, and the window title when one tab hides the bar; the
menu bar cannot sit under that strip, so a menu button at its left, Alt or F10, and a right click on empty bar
space open the whole menu. A press in the top strip, on empty bar space, on a solitary tab, or Alt held on any bar
point moves the window; a double click on the empty strip maximizes. The window name shows beside the tabs (Never,
When a custom name is set, Always) and a double click on it edits the title. The nineteen Advanced rows for tab
darkness, minimal knobs, drag strips, bar height and caption room are edited in Settings > Advanced. Nothing of 13e was checked on screen
during the build. Context and popup menus still follow the system mode under a forced theme. Every kept quirk is
listed in `docs/acceptance/m13e-checklist.md` and ruled on in `docs/superpowers/rulings/m13e-rulings.txt`.
Milestone 13h built the pane title bars (02: 13 rows to have, 7 of them from partial; 03: 1 row to have, Move Session to
Split Pane). Every pane of a split tab shows iTerm2's title bar (Show per-pane title bars, on by default; "even if there is
only one pane" is enabled with it): a close button at the left, the pane's job or title, and a menu button at the right, in
the tab theme's colors, tinted by the pane's tab color and dimmed in an unfocused pane (paneTitleBarBackgroundColor and
paneTitleBarTextColor override them). With Shortcut to choose a split pane set, the title starts with its shortcut
("Alt+1   vim"). A pane's own status bar sits in its title bar when the bars are separate and at the top. The bar takes
its room from the pane, tmux sizes included. A click on the bar focuses the pane, a double click maximizes it, the close
button closes it, and the menu button or a right click opens the pane's context menu (a script's context menu items reach
only that pane, and no command of it acts on another pane). Session > Move Session > Move Session to Split Pane, Swap With
Session, the Move Pane pointer action and the Move to Split Pane key action start iTerm2's pick: a destination pane and a
side, in any window, with the six split pane colors. Dragging a title bar does the same with the pointer: onto another
pane's half, onto another window's pane or tab bar, or onto the desktop for a new window; a lone pane's bar drags the window,
and RequireOptionToDragSplitPaneTitleBar asks for Alt. Lock Layout refuses (a beep). tmux panes are moved and swapped by tmux.
The documented gap of 11c (a per-pane title bar menu adding context menu provider items) is closed. Nothing of 13h was
checked on screen during the build. Every kept quirk is listed in `docs/acceptance/m13h-checklist.md` and ruled on in
`docs/superpowers/rulings/m13h-rulings.txt`.
Milestone 13i built pane navigation (01: 3 rows to have, all from partial; 02: 8 rows to have, 3 from partial, 5 from
missing; 03: 1 row to have from missing, Lock Split Pane Width). Next Pane, Previous Pane, the pane number shortcut, the title bar
numbers and the Status tool follow one order: reading order by default (NavigatePanesInReadingOrder), the order last used
when it is off, with the ninth shortcut always the last pane (the Status tool reads the same numbers as the title bars). Select Pane by direction goes to the neighbor used last and
wraps at the edge (WrapFocus). A new split keeps focus off when it should (FocusNewSplitPaneWithFocusFollowsMouse, and a
split of a pane that is not active never takes focus) and uses the session's own profile (UseDivorcedProfileToSplit).
SplitPaneDividerWidth and SplitPaneColor set the dividers, scaled to the screen. Inactive panes dim toward gray by the
Dimming amount (0.01 to 0.6), with Dim inactive split panes, Dim only text and Dim background windows in a Dimming section
of Appearance, and the active pane gets its border. Lock Pane (context menu, title bar mark, Default Pane Locked, saved
arrangements) makes closing ask and moving refuse; Lock Split Pane Width caps a pane's width through window resizes.
Nothing of 13i was checked on screen during the build. Every kept quirk is listed in
`docs/acceptance/m13i-checklist.md` and ruled on in `docs/superpowers/rulings/m13i-rulings.txt`.
Milestone 13j built the mouse and the scroll wheel (01: 7 rows to have, all from partial; 02: 20 rows to have, 10 from missing
and 10 from partial, StealKeyFocus from missing to partial, one row added: NoSyncNeverAskAboutSettingAlternateMouseScroll; 03: one row added, OSC 22, missing).
iTerm2's defaults now hold, each a change users will see: in the alternate screen the wheel scrolls Termurion's history and
sends arrow keys only when the app set DECSET 1007 (which starts off), the profile's Automatically enable alternate mouse
scroll or the Advanced switch AlternateMouseScroll asks for them; one report and one arrow per wheel notch; horizontal
sensitivity 0.1; the click that activates a window is not reported (and never selects, copies or moves the cursor); new
profiles report the mouse (Mouse Reporting defaults on). Scrolling uses iTerm2's accumulators per pane, with a touchpad's
small deltas accumulated before rounding so a laptop does not over-scroll, acceleration, fast trackpad, proportional
reporting, double reports and natural scrolling. Report Mouse Wheel Events, Report Mouse Clicks and Drags and Restrict mouse
reporting to alternate screen work. A pane that echoes the mouse reports it was sent offers to turn reporting off for that
pane. Focus follows mouse gains steal and aggressive modes and makes another Termurion window key under the pointer; Ctrl+wheel
(a touchpad pinch) changes the font size. The pointer is the system I-beam over text (or one Termurion draws), a circled I-beam
under a mouse-reporting program, an arrow over an image, a pointing hand over a Win-hovered link, a crosshair with Ctrl+Alt
and resize arrows on dividers; Next Window, Previous Window and New Window With Profile pointer actions run. Every Termurion
overlay inside the terminal (info bars, pills, pickers, the find bar, the completion list, the composer, toasts, banners and
the pane move pick) holds clicks, hover and the wheel from a mouse-reporting program. Open URL in background and QuickLook
stay partial (final, ruling R7). StealKeyFocus stays partial: Windows may refuse the foreground. The program-set pointer
(OSC 22, a new 03 row marked missing) is owned by 13y2 (gaps sweep). Nothing of 13j was checked on screen during the build. Every kept quirk is listed in
`docs/acceptance/m13j-checklist.md` and ruled on in `docs/superpowers/rulings/m13j-rulings.txt`.
Milestone 13k built the cursor (01: 16 rows from partial to have and one from missing, Smooth blink presets, plus a new row, IME
composition; 02: 12 rows from missing to have; HDR Cursor stays partial, Termurion renders sRGB; 1,779 rows, 1,247 have, 203 partial,
329 missing on its branch; 1,781, 1,275, 187 and 319 once merged with 13j). The block cursor is spacing-free and
centered, the bar is VerticalBarCursorWidth and the underline UnderlineCursorHeight points, FullHeightCursor fills the line.
The blink is TimeBetweenBlinks (0.5 s), solid for half a second after the cursor moves, only in the focused pane, and programs
change it only with Allow Change Cursor Blink (alacritty_terminal patch 17); Hide cursor when unfocused, Smooth blink with its
six timings and five presets, Smart Cursor Color, Cursor Boost (it mutes text, backgrounds, selection and find matches),
Cursor shadow, DrawOutlineAroundCursor, Smooth slide and Animate large movements (a smear) follow iTerm2's source, and the
Windows IME composes at the cursor. Nothing of 13k was checked on screen during the build. Every kept quirk is listed in
`docs/acceptance/m13k-checklist.md` and ruled on in `docs/superpowers/rulings/m13k-rulings.txt`.
Milestone 13l built frames and underlines (01: 3 rows from partial to have: Use custom underline color, Underline Color, Reduce Flicker;
02: 17 rows to have (12 from missing, 5 from partial): Side and Top/bottom margins, disableAppNap, the adaptive-rate
and cadence keys, underlineHyperlinks, solidUnderlines, showMetalFPSmeter, metalRedrawPeriod, extendBackgroundColorIntoMargins; the
disable-GPU row (02:151) goes from missing to partial because Termurion has no CPU renderer; 03: Copy Performance Stats and GPU Renderer Availability to
have, plus two new rows, SGR underline styles with SGR 58 and Strikethrough; 1,783 rows, 1,299 have, 180 partial, 304 missing on its
branch). iTerm2's defaults now hold, each a change users will see: output draws on iTerm2's update cadence (30 fps over 10,000 bytes
a second, 60 below, the alternate screen at ActiveUpdateCadence, 1 s when idle, the Windows battery saver caps at 30) instead of every
vsync, with typed echoes and the cursor drawn at once; a visible window redraws every 0.5 s even idle (MetalRedrawPeriod); the integrated
GPU is preferred on a machine with two (after a restart); margins are 5 points at the sides and 2 at the top and bottom; OSC 8 links
use a 4-on, 3-off dash at the underline position. Underlines draw single, double, curly, dotted and dashed with SGR 58 colors, gaps
at descenders, strikethrough, and every Termurion surface over a pane (toast, banner, find bar, popups) cuts them. The alternate screen's
margins take its edge color, Reduce Flicker holds the picture while the cursor is hidden, and Copy Performance Stats and the FPS meter
show Termurion's own renderer timings. The two Disable GPU settings, UseAdaptiveFrameRate, DisableAdaptiveFrameRateInInteractiveApps,
UseLowPowerGPUWhenUnplugged and UseMultiPassUnderlineRenderer are stored and inert. Nothing of 13l was checked on screen during the
build. Every kept quirk is listed in `docs/acceptance/m13l-checklist.md` and ruled on in `docs/superpowers/rulings/m13l-rulings.txt`.
Milestone 13m built contrast and bidi (01: 7 rows to have, 5 of them from partial: Minimum Contrast, Harmonize 256 Colors, Use Theme Mark
Colors, Allow blinking text, Timestamps Style; 2 from missing: Excessive contrast warning, Use background image; 02: 8 rows from
missing to have: Bidi, rightJustifyRTLLines, detectParagraphDirection, disableBidiInAlternateScreen, HideScrollbar,
alwaysUseLineStyleMarks, showLocationsInScrollbar, showMarksInScrollbar; p3 and allowHDR from missing to partial, Termurion renders sRGB
and has no HDR swap chain; 03: Show Timestamps, Exit-code coloring and Mark rendering in scrollbar to have; 1,783 rows, 1,316 have,
175 partial, 292 missing). Minimum Contrast follows iTerm2's perceived-brightness rule on each cell's raw text color before Cursor
Boost and Dim Only Text, with a Black & White Text Only warning at 0.97; Harmonize 256 Colors rebuilds the cube in Lab; Use Theme
Mark Colors and line-style marks (Auto Composer or alwaysUseLineStyleMarks) follow iTerm2; SGR 5 text blinks with Blink Allowed
(alacritty_terminal patch 18). Right-to-left rows reorder through UAX 9 with mirrored characters and joined Arabic; the pointer,
a visual drag selection (patch 19), copy (logical), cursor, IME, links, notes and underlines follow the display order, mouse
reports carry the visual column, and explicit bidi controls are stripped so a program cannot flip text outside its line. Every
pane has iTerm2's scrollbar (legacy or thin overlay by Windows' "Always show scrollbars", HideScrollbar) with prompt, annotation
and Find ticks, and Adjacent timestamps get their own column through one per-pane text rectangle that tmux sizing shares. Deferred:
Highlights.selections (13s), the selected-command-region skip for line marks, OSC 12 and OSC 112 cursor colors. Nothing of 13m was
checked on screen during the build. Every kept quirk is listed in `docs/acceptance/m13m-checklist.md` and ruled on in
`docs/superpowers/rulings/m13m-rulings.txt`.
Milestone 13n built fonts (01: 9 rows from partial to have: Special Font Config, Use Bold Font, Use Italic Font, Thin Strokes, both
Anti Aliased switches, both Ligatures switches, Draw Powerline Glyphs; 02: 11 rows to have, 2 from partial and 9 from missing:
disableCustomBoxDrawing, minimumWeightDifferenceForBoldFont, preferSpeedToFullLigatureSupport, enableContextualAlternates,
forceAntialiasingOnRetina, makeSomePowerlineSymbolsWide, supportPowerlineExtendedSymbols, fontsForGenerousRounding, SizeChangesAffectProfile,
and from partial preserveFontSizeOnAutomaticProfileSwitch and fontChangeAffectsBroadcastingSessions; 03: Make Text Bigger, Make Text Smaller
from partial and Size Changes Update Profile from missing to have; 1,783 rows, 1,339 have, 162 partial, 282 missing). Every pane draws
with its own profile's fonts through renderer faces, and window chrome keeps the default profile's face. Line height comes from the font's
ascent, descent and leading (R3, was 1.2 times the size), with iTerm2's generous rounding for Consolas; bold and italic faces follow iTerm2's
weight rule with a one pixel double strike when no face is heavy enough; ligatures form only when the profile asks (R3), through OpenType
features and one buffer row per ligature level; ASCII and Non-ASCII Anti Aliased and Thin Strokes filter the glyph mask in a vendored
glyphon (crates/glyphon, patch 1); box drawing, block elements and every Powerline shape are drawn by Termurion as custom glyphs with zeno
(Powerline hand-drawn from geometry, nothing converted from iTerm2's images; the shades U+2591 to U+2593 stay with the font, as in iTerm2);
Make Text Bigger and Smaller change the focused pane, its broadcast group (FontChangeAffectsBroadcastingSessions) or, with Size Changes
Update Profile, the saved profile (R3, was every pane); an Automatic Profile Switch keeps the zoom; Special Font Config has iTerm2's
Special Exceptions window with Import and Export. Deferred: the Nerd Font bundle download (not offered), Restore Text and Session Size
restoring Columns and Rows (13f's window sizing), a "Font not installed" banner for a non-default profile. Nothing of 13n was checked on
screen during the build. Every kept quirk is listed in `docs/acceptance/m13n-checklist.md` and ruled on in
`docs/superpowers/rulings/m13n-rulings.txt`.
On the m13o branch, main (13n) merged into 13o's Tasks 1-7 (2026-10-05): 13o changes no parity row before its docs task, so
the union is 13n's (01: 316 rows, 238 have, 66 partial, 12 missing; 02: 820, 540, 53, 227; 03: 647, 561, 43, 43; 1,783 rows,
1,339 have, 162 partial, 282 missing). Seams wired at the merge: a cell 13o makes wide never joins a Non-ASCII ligature group, a U+200B
cell draws as a space, and the DEC 2048 report's pixel size uses each pane's own cell.
Milestone 13o built emulation (01: 10 rows from partial to have: Ambiguous Double Width, Unicode Normalization, Unicode Version,
Scrollback in Alternate Screen, Character Encoding, Terminal Type, Answerback String, Allow Title Reporting, Disable Printing, Disable
Smcup Rmcup; 02: 17 rows to have, 1 from partial and 16 from missing: preventEscapeSequenceFromClearingHistory (partial), focusReportingEnabled,
acceptOSC7, defaultTabStopWidth, xtermVersion, oscColorReport16Bits, zeroWidthSpaceAdvancesCursor, tabsWrapAround, maxURLLength,
disableDECRQCRA, saveScrollBufferWhenClearing, saveScrollbackWhenCursorMovesAbovePrompt, supportREPCode, resetSGROnPrompt, vs16Supported,
vs16SupportedInPrimaryScreen, fullWidthFlags, plus bufferDepth and aggressiveBaseCharacterDetection from missing to partial (stored, shown, inert, R2);
03: DEC mode 2048 from missing to have and the kitty drag-and-drop protocol from missing to partial; 1,783 rows, 1,367 have, 154 partial,
262 missing). R3 fixes of defaults: CSI 3 J asks before clearing history, the alternate screen keeps scrollback, U+200B advances the cursor,
emoji plus VS16 widen in the primary screen, lone regional indicators take two cells, and the stock profile uses Unicode 9 widths. The held-sequence
scanner runs the same (vendored) vte parser as the screen, so no padded or spelled-differently sequence slips past a gate; DECRQCRA, title reports,
ENQ answerbacks, the print guard, OSC 72 and 2048 reports are trusted-only where iTerm2 has no check, bounded and built rather than echoed.
Character Encoding uses Windows code pages (ISO 2022-JP is not streamed); typed text and the answerback are encoded, replies leave raw.
Deferred: DECRQCRA's origin mode and default-0 rectangles, DOCS (ESC % G), directory handles, offers, drags out and the SSH tier of OSC 72,
AggressiveBaseCharacterDetection off, BufferDepth. Nothing of 13o was checked on screen during the build. Every kept quirk is listed in
`docs/acceptance/m13o-checklist.md` and ruled on in `docs/superpowers/rulings/m13o-rulings.txt`.
On the m13p branch, main (13o) merged into 13p's Tasks 1-6 (2026-10-05): 13p changes no parity row before its docs task, so
the union is 13o's (01: 316 rows, 248 have, 56 partial, 12 missing; 02: 820, 557, 54, 209; 03: 647, 562, 44, 41; 1,783 rows,
1,367 have, 154 partial, 262 missing). Seams wired at the merge: 13o's TERM (the profile's Terminal Type) reaches a WSL session
through WSLENV (P17), every 13o Character Encoding choice has a locale name for 13p's locale guess (P18: GB18030, Big5, eucKR,
KOI8-R), Initial Text is typed through 13o's session encoder, and the offscreen command line reads only the displayed grid (no band
over 13o's alternate-screen history) and draws in the profile's Unicode Normalization form.
Milestone 13p built session start (01: 13 rows from partial to have: Send text at start, Initial working directory, the three Advanced
working directory rows, Set Locale Variables, Change Locale, Show Offscreen Command Line and its current-command key, Prevent Sleep, Enable
Progress Bars, Progress Bar Height and Progress Bar Color Scheme; Load shell integration automatically stays partial, PowerShell only; 02: 8 rows
to have, 6 from missing and 2 from partial: doNotSetCtype (stored, inert, R2), useColorfgbgFallback, shouldSetTerminfoDirs, preventSleepOnBatteryToo,
jiggleTTYSizeOnClearBuffer, fallbackLCCType, plus idleTimeSeconds and fastForegroundJobUpdates; 03: OSC 9;4 from partial to have; 1,783 rows, 1,389
have, 138 partial, 256 missing). WSL and MSYS2 programs get LANG or LC_CTYPE and COLORFGBG (WSL through WSLENV), WSL also Termurion's extended terminfo;
Initial Text, Advanced working directories, the offscreen command line, OSC 9;4 progress bars (inline and in tab cells, no taskbar button, as
iTerm2), Prevent Sleep, Clear Buffer's jiggle, the idle time and event-driven job updates are built. Security fixes found by the reviews: Initial Text
is never typed into an SSH password or host-key prompt and is blanked for git, orchestration, the script REPL and ssh: launches; a NUL in a profile value
cannot add an environment variable; an expanded working directory must be a local drive path; one network-path filter (UNC, device and file://host forms)
runs at every non-Settings ingress for the twelve path-valued profile keys (arrangements, imports, remote prefs, the API); the PowerShell injection
doubles every PowerShell quote character. Deferred: bash, zsh and fish injection in WSL or MSYS2 (milestone 14). Nothing of 13p was checked on
screen during the build. Every kept quirk is listed in `docs/acceptance/m13p-checklist.md` and ruled on in
`docs/superpowers/rulings/m13p-rulings.txt`.
On the m13q branch, main (13p) merged into 13q's Tasks 1-6 (2026-10-05): 13q changes no parity row before its docs task, so
the union is 13p's (01: 316 rows, 261 have, 43 partial, 12 missing; 02: 820, 565, 52, 203; 03: 647, 563, 43, 41; 1,783 rows,
1,389 have, 138 partial, 256 missing). Seams wired at the merge: a restart starts in the pane's own start folder (P13), drops the
old start's late Initial Text and types the new shell's own once (P14; an SSH profile still waits for its login), reads the
session start values again (idle time), and clears the dead program's progress bar; an exited shell leaves the job watcher when
its exit is first seen (no dead handle in the wait set); Prevent Sleep stops counting an exited shell.
Milestone 13q built session end, logging and archives (01: 8 rows to have, 7 from partial and 1 from missing: Close or restart session on end,
Warn about short-lived sessions, Automatically Log, Log Directory, Log Filename Format, Logging style, Archive On Closure, Archive Directory;
02: 15 rows, 14 to have and 1 to partial: suppressRestartAnnouncement, autoLogFormat, autologAppends, logTimestampFormat,
logTimestampsWithPlainText, sessionEndMessageText, sessionEndMessageDividerCharacter, sessionRestartedMessageText, sessionFinishedMessageText,
shortLivedSessionDuration and killSessionsOnLogout from missing, tmuxWindowsShouldCloseAfterDetach and smartLoggingWithAutoComposer from
partial, multiserver from missing to have and useNewContentFormat from missing to partial (both stored and shown, inert, R5); 03: Save Archive of
Current Session, Restore Archive and Log to File from missing to have; 1,783 rows, 1,414 have, 130 partial, 239 missing). A pane whose
shell ends now follows "After a session ends" (R3: it was always closed): No Action keeps the pane with a blue divider and a restart offer,
Close closes (with a warning under three seconds), Restart restarts in the same pane with its history kept, git windows stay with "Finished", and a
detached tmux window asks whether to close. Sessions log in four styles (raw, plain text, HTML, asciinema), automatically or from the Session
menu, and archive on closure or by Shell > Archives; Restore Archive opens a saved window read-only and Restart makes it live. Security fixes
found by the reviews: a pane never ends a program its shell left running without asking (close, every restart route including the API and AI tool),
log names and folders cannot be steered by a program's title, a downloaded archive asks before it opens and is bounded (512 MB, 64 windows,
10,000,000 lines a pane), and logs and archives are written out before Termurion exits (and at logoff), a Restart session answer is only for the shell it was asked about, an archived pane never revives as a live shell at launch, and every automatic log name ends in .log. Deferred: the minors listed in
`docs/superpowers/rulings/m13q-rulings.txt`. Nothing of 13q was checked on screen during the build. Every kept quirk is listed in
`docs/acceptance/m13q-checklist.md` and ruled on in that file.
On the m13r branch, main (13q) merged into 13r's Tasks 1-6 (2026-10-05): 13r changes no parity row before its docs task, so
the union is 13q's (01: 316 rows, 269 have, 36 partial, 11 missing; 02: 820, 579, 51, 190; 03: 647, 566, 43, 38; 1,783 rows,
1,414 have, 130 partial, 239 missing). Seams wired at the merge: a Run Command in Window pane is a single-use window that
follows the default profile's "After a session ends" and is never restarted; every restart route refuses a pane with nothing
of its own to start before it asks anything (no "Restart session?" whose OK does nothing); Send Text and Run Coprocess on an
ended pane say "The session has ended."; the log and archive network check is the one network rule; 13q added no command
line or open, so the one cmd.exe builder and guard_open still cover every route.
Milestone 13r built semantic history (01: 3 rows to have, all from partial: Click on a path in a shell prompt to open Navigator (renamed from
Cmd-click on path opens navigator), Smart Selection actions use interpolated strings, Run Command in Window; 02: 19 rows from missing to have and
showButtonsForSelectedCommand from missing to partial (the buttons wait for 13s's selecting click):
cmdClickWhenInactiveInvokesSemanticHistory, enableUnderlineSemanticHistoryOnCmdHover, enableCmdClickPromptForShowCommandInfo,
showURLPreviewForSemanticHistory, ignoreHardNewlinesInURLs, URLCharacterSet, URLCharacterSetExclusions,
filenameCharacterSet, maxSemanticHistoryPrefixOrSuffix, pathsToIgnore, showYellowMarkForJobStoppedBySignal, conservativeURLGuessing,
trailingPunctuationMarks, defaultURLScheme, urlHandlerCommand, restrictSemanticHistoryPrefixAndSuffixToLogicalWindow,
enableSemanticHistoryOnNetworkMounts, prioritizeSmartSelectionActions, disableSmartSelectionActionsOnClick; 03 unchanged; 01: 316 rows, 272 have,
33 partial, 11 missing; 02: 820, 598, 52, 170 (other 4); 03: 647, 566, 43, 38 (other 3); 1,783 rows, 1,436 have, 128 partial, 219 missing).
A Win-click now follows iTerm2's phase order (prompt, link, file, Smart Selection action, raw command, URL-like text) and works in a background
window only as the inactive-click key says; URL text follows iTerm2's character sets, trailing punctuation, conservative guessing and default scheme;
text around the click respects hard newlines, soft boundaries and tmux or vim dividers; ignored folders and mapped network drives are not probed;
Win-click on a prompt opens Command Info, a click on a path in the prompt opens a folder navigator, and a selected command shows six buttons (the
click that selects one is 13s's). Security fixes found by four rounds of review: every command line Termurion builds from program text (Semantic History,
Smart Selection, triggers, Capture Output, coprocesses, the file-drop coprocess, the URL handler, Explorer reveals) goes through one cmd.exe builder
that refuses cmd metacharacters, quote lookalikes and controls in any substituted value (so a value such as C:\Program Files (x86)\x is refused); a
Smart Selection openFile or openUrl action never reaches ShellExecute with a protocol, a share or a program; one network rule (scripts::is_network_path,
plus ancestor links) covers every probe, hover included, and a remote pane probes nothing; the URL handler takes a literal program token and one
argument per variable and refuses shells and forwarders; Command Info and the navigator never type a control character, a path some shell would read as
syntax, or anything into a password prompt or an ended pane. Rulings and deferred minors are in `docs/superpowers/rulings/m13r-rulings.txt`; what a
person must see on screen is in `docs/acceptance/m13r-checklist.md`. Nothing of 13r was checked on screen during the build. Open: ssh:// text underlines
and then the guard refuses (milestone 14e's handler owns it), and 13s's command-selection click must call the path-mark check first.
On the m13s branch, main (13r) merged into 13s's Tasks 1-8 (2026-10-05): 13s changes no parity row before its docs task, so the union is
13r's (01: 316 rows, 272 have, 33 partial, 11 missing; 02: 820, 598, 52, 170; 03: 647, 566, 43, 38; 1,783 rows, 1,436 have, 128 partial,
219 missing). Seams wired at the merge: 13r's URL guess is the one copy (13s's slash rule and colon strings run through it, and
RequireSlashInURLGuess sits in 13r's Semantic History section); Smart Selection reads SmartSelectionRadius lines each way; Semantic History's
soft-boundary window is word selection's; the command region (buffer rows) is defined once over 13r's grid-line helper for 13s Task 9 to
select commands with (showButtonsForSelectedCommand stays partial until then, and that click calls the path-mark check first); dropped file
names typed into the shell pass 13r's one guard for terminal writes (control characters, the union refusal, the network rule) and are quoted
for the reported shell; 13r adds no runtime DLL load, so 13s's DLL hardening covers it.
13s Task 9 (clicking a command selects it, 2026-10-05): 02: ClickToSelectCommand from missing to have and showButtonsForSelectedCommand from partial to have (02: 820, 600, 51, 169; 1,783 rows, 1,438 have, 127 partial, 218 missing). The click asks 13r's path-mark check first; Find, Filter and Select All work inside the selected command and the shade and outline follow iTerm2.
Milestone 14b added iTerm2's conductor, SSH integration level 1 (01, 03; no row changes status: the
Configure SSH, Load shell integration automatically, it2ssh and handshake rows stay partial until
milestone 14c's framer gives level 2). The `DCS 2000p` hook takes the remote's output while iTerm2's
unmodified conductor.sh sets up, and Termurion writes it the bytes iTerm2 writes, pinned against
recordings of the real script: getshell, the environment variables to copy, Files to Copy and
iTerm2's shell integration files as gzip tarballs, the injection for zsh, fish and xonsh (bash only
at level 2, as iTerm2), the profile's remote directory, the Python check and the login shell.
Typing, pastes, terminal reports and coprocess output made during setup reach the remote once, in
order, after it; the conductor's own writes are never held. Python 3.7 or later also gets level 1
until milestone 14c. Every setup step has a 30-second limit (a Files to Copy write gets more with
its size, since conductor.sh reads it in time that grows with the square of its size), and a failure
shows iTerm2's error text, lets output show again and never leaves typing held (typing made during a
failed or ended setup is dropped, as in iTerm2); EndSSH pops the conductor chain and restores each
hop's saved state. The iTerm2 bugs met (B1 to B17) are kept or fixed one by one. Every kept quirk is
listed in `docs/acceptance/m14b-checklist.md` and ruled on in
`docs/superpowers/rulings/m14b-rulings.txt`.
Milestone 14c added level 2 of SSH integration, iTerm2's framer (03: Shell > ssh > Disconnect to
have; 02: unameCommand to have, alternateSSHIntegrationScript to n/a as a DEBUG-only setting, ruling
8; the Clock's two SSH knobs act; the it2ssh, SendConductor, Configure SSH and shell-integration
rows stay partial for 14d and 14e). framer.py ships byte for byte and runs through `runpython`;
Termurion frames every write to the remote, pipelines commands, keeps the remote job list (autopoll)
for the Job Name, the close question and the CPU graph, shows server time with a Segoe Fluent globe,
fills the `sshIntegrationLevel`, `homeDirectory`, `shell` and `uname` variables, and Shell > ssh >
Disconnect ends the hop. Nested ssh hops frame (it2ssh run on the host above); Duplicate Session,
Duplicate Tab and arrangements reconnect through the hops Termurion's origin token vouched for (the
first hop; a nested hop is text the host above printed, so it is never jumped through, ruling); a
split of a session whose innermost hop is vouched opens ssh to that host directly, else the saved
profile (iTerm2 splits to the innermost host; splits never use the jump chain); and a session survives quitting Termurion (tandem-host keeps it) and recovers after a crash
("Recovering ssh connection\u{2026}"). Beyond iTerm2, for safety: a local command line is built
only from a chain Termurion's own token vouched for, hops pass one validator (no option that runs a
command or loads a configuration, every argument `%q`-quoted), in-band recovery turns on only after
such a hook and ends with the last hop, a restored conductor is never vouched, hook nesting is capped at 8, and every remote size is
capped. Every kept quirk is listed in `docs/acceptance/m14c-checklist.md` and ruled on in
`docs/superpowers/rulings/m14c-rulings.txt`.
Milestone 14d added SSH file transfer over the framer (03: Shell > ssh > Download Files... to have; no
other row changes status: the it2ssh, SendConductor and shell-integration rows stay partial for 14e).
Shell > ssh > Download Files... opens Termurion's remote file panel on the focused pane's host
(Connected Hosts, history, Go to Folder with completions, hidden files, sortable columns, search that
streams results); the picked items download into a fresh `%TEMP%` batch folder and Explorer shows them
selected. A Win-click on a file name in an ssh pane downloads it into Downloads (a folder arrives as
`<name>.zip`), asking Keep Both or Replace on a name clash; dropping files or a folder on an ssh pane
with Alt held asks, then uploads them over the conductor (a folder as `<name>.tgz`); the Composer's Tab
completes remote file and command names. Beyond iTerm2, for safety: every name from the remote passes
the one inert-file rule before the first byte is fetched and every file is marked with the Mark of the
Web (a drive that cannot hold the mark fails the download); a remote folder zip is checked by Termurion's
own parser and extracted by that same parser from the same bytes (never tar.exe since 13y1, each
file exactly its claimed size, the claimed total checked against the free space first), and moved into place by a walk that never follows a link; a remote that sends more than it
claimed fails the download; in a pane with a framing conductor, only web and mail links open (user-written
triggers are exempt, G2); other text is never opened, run or revealed on this PC (Win-click, the
context menu, Open Selection, porthole links, the status bar folder menu), it can only be downloaded, and the pane's remote folder is never saved into an arrangement; a closed
upload alert is Cancel. Deferred: the transfers lists, Stop, the "Download using SSH Integration"
right-click item, Favorites and an in-app browser. Nothing of 14d was checked on screen during the
build. Every kept quirk is listed in `docs/acceptance/m14d-checklist.md` and ruled on in
`docs/superpowers/rulings/m14d-rulings.txt`.
Milestone 14e added ssh: URLs and closed milestone 14 (14a to 14e all built; 14d landed first). A profile's
General tab has "URL schemes:" with "Select URL Schemes..." and `ssh`; ticking it asks, naming the
current handler and every `HKCU` entry OK replaces (or "There is currently no handler."), then writes
only `HKCU` keys (never `HKLM`, never a protected user choice, which is reported and left for Default
apps). An `ssh://user@host:port/path` link from a browser or Run starts `tandem.exe --url`, which
hands the URL to the running Termurion over a per-user pipe and exits (with none running it starts and
opens the tab); a Win-click on an `ssh:` link opens a tab only in a local pane with a bound profile.
The tab runs ssh with iTerm2's `-l`, `-p`, `-t` and `cd <path>; exec $SHELL -l`, through SSH
integration when "Use SSH integration for ssh: URLs" is on; a user name outside iTerm2's set (and
14c's grammar) shows "Illegal Username". Leaving an ssh session restores the keyboard mode and offers
to restore the title (a per-pane host stack, iTerm2's). Rows: 02 `SshIntegrationForURLs`, sshSchemePath,
sshURLsSupportPath and restoreKeyModeAutomaticallyOnHostChange to have, and
validCharactersInSSHUserNames to partial (iTerm2's default accepts characters Termurion refuses);
01 URL schemes handled to partial (`ssh` only); 03 Remote host can control iTerm2, OSC 1337 wrap and
02 channelsEnabled are n/a (rulings 3 and 4; they leave the counts, as in 12e and 14d), and the menu
item shows unavailable with no milestone (`Status::NotApplicable`). Beyond iTerm2, for safety: the
URL command line is accepted only as exactly `tandem.exe --url <one ssh URL>` and anything else is
refused; a URL's words pass iTerm2's check and 14c's grammar, a host-less URL opens nothing, a URL
path is a remote folder, sent only as iTerm2's cd word, and never touches this PC's file system (a `//` or `\\` path drops the cd part),
at most 4 external links open per 10 s, and each shows a banner naming `user@host:port`; the key
mode and title restored are the ones in effect at the host report. Deferred: other URL schemes
(ftp, telnet and the rest of iTerm2's 14), `$$` substitutions in a bound profile's command, a
window-style click and a
local mode set in the same output chunk as the restore. Nothing of 14e was checked on screen during the
build. Every kept quirk is listed in `docs/acceptance/m14e-checklist.md` and ruled on in
`docs/superpowers/rulings/m14e-rulings.txt`.

Milestone 13s parity close (2026-10-05): 28 existing rows to have and one new row: 02 CopySelection (already have; the key is CopySelection, the row named SelectionCopiesText), CopyLastNewline, WordSelectionMode, WordCharacters, WordSelectionRegexPattern, TripleClickSelectsFullWrappedLines, WrapDroppedFilenamesInQuotesWhenPasting, fractionOfCharacterSelectingNextNeighbor, useDoubleClickDelayForCommandSelection, findUrlsRegex, findURLsRespectsSoftBoundaries, requireCmdForDraggingText, findDelaySeconds, swapFindNextPrevious, synchronizeQueryWithFindPasteboard, smartSelectionRadius, alphaForDeselectedCommandShade, requireSlashInURLGuess, trimWhitespaceOnCopy, copyWithStylesByDefault, copyBackgroundColor, disallowCopyEmptyString, typingClearsSelection, excludeBackgroundColorsFromCopiedStyle and autoSearch; 01 Drag to Scroll in Alternate Screen Mode Disabled; 03 Selection Respects Soft Boundaries, Select Matches (two rows), and the new row Multiple selections. Per file: 01 316 rows, 273 have, 32 partial, 11 missing; 02 820, 624, 41, 155; 03 648, 570, 40, 38; total 1,784 rows, 1,467 have, 113 partial, 204 missing. Task 10 (d436ac2, colored Filter and Zoom, chunked filter, progress line) then moved 03 Filter, Filter mode and Zoom In on Selection from partial to have and Filter progress indicator from missing to have: 03 648 rows, 574 have, 37 partial, 37 missing; total 1,784 rows, 1,471 have, 110 partial, 203 missing. The commands filter: and zoomOnSelection: stay partial in the command registry. Termurion's security work in this milestone: every runtime DLL load names a search path (src/dll.rs), every program restricts the process's DLL search first thing, the C runtime is linked statically and every import loads from System32 only (build.rs keeps both), copied HTML links are web or mailto only, and dropped names pass 13r's one guard. The rulings are docs/superpowers/rulings/m13s-rulings.txt and the checklist docs/acceptance/m13s-checklist.md.

Milestone 13t merge of main (13r semantic history, 13s selection and find; 2026-10-05): 13t Tasks 1-6 changed no parity row yet, so the union is main's rows. Recounted: 01 316 rows, 273 have, 32 partial, 11 missing; 02 820, 624, 41, 155; 03 648, 574, 37, 37; total 1,784 rows, 1,471 have, 110 partial, 203 missing. 13t's color presets, bindings and profile list run under main's security rules unchanged: no runtime DLL load, no new process start (the color gallery page and an exported preset's reveal are already listed in 13r's sink sweep), no command-valued profile key touched, and the GPU tests use the one shared test device.

Milestone 13t built profiles and presets (01: 11 rows to have, 2 from partial (Profile shortcut, Tags) and 9 from missing (the Light/Dark editing selector, Color Presets menu, Import, Export, Save as, Delete, Visit Online Gallery, Edit/remove color binding, Hue/Chroma wheel); 02: 5 rows to have, 4 from missing (Add Bonjour hosts to Profiles, Load Color Preset, pinEditSession, autoLockSessionNameOnEdit) and noSyncReplaceProfileWarning from partial; 03: 9 rows to have, 7 from missing (the Profiles window's seven rows, the stale "Termurion has no profiles concept" text removed) and 2 from partial (Open Quickly: Search color presets, Python API: Color presets)). Per file: 01 316 rows, 284 have, 30 partial, 2 missing; 02 820, 629, 40, 151; 03 648, 583, 35, 30; total 1,784 rows, 1,496 have, 105 partial, 183 missing (counted with parity-count.py). The OSC SetColors and it2setcolor rows stay partial for their other reasons; their preset text now says presets load. Security: a .itermcolors and the stored Custom Color Presets are untrusted and sanitized at one point (1 MiB, 256 presets, finite components, XML only); a profile's Bindings and Tags are cleaned at the one write point with caps; an escape-code preset flood keeps fixed-size pending state; Bonjour hosts are untrusted network input (names cleaned, addresses re-formatted, in memory only, nothing connects until picked, never in Export All or profiles.toml); the Profiles menu tree is capped at 1024 items. The rulings are docs/superpowers/rulings/m13t-rulings.txt and the checklist docs/acceptance/m13t-checklist.md.

Milestone 13u merge of main (13t profiles and presets; 2026-10-06): the union of 13t's rows and 13u's two (01 Session hotkey, 03 tmux Window/pane hotkeys, both to have; 13u Task 11 updates the rest). Recounted with parity-count.py: 01 316 rows, 285 have, 29 partial, 2 missing; 02 820, 629, 40, 151; 03 648, 584, 35, 29; total 1,784 rows, 1,498 have, 104 partial, 182 missing. Seams wired at the merge: Edit Session is 13t's `point_edit_session` and the Session Hotkey row follows it (opened, followed, closed); profile shortcuts read 13u's one shell-chord list, so Ctrl+Win+Q, N, S, V and 1-9 join D, F, B and C as never claimed; the Ctrl+Win chord order is one chain (global hotkey, remap, key mapping, menu command, profile shortcut, Windows); a binding never names a hotkey. 13r and 13s security rules hold unchanged and the GPU tests use the one shared test device. Rulings: m13u-rulings.txt, merge section.
Milestone 13u built keys and hotkeys (2026-10-06; 01: 6 rows to have, all from partial: Left and Right Option Key Changeable, Left and Right Control Key, Left and Right Command Key (Win), with Session hotkey already counted at the merge; 02: 13 rows to have, 4 from partial (Open tmux windows as tabs in the attaching window, Open unrecognized tmux windows in, both Remap modifiers globally rows) and 9 from missing (Force keyboard, once per session, Keyboard locale, Respect shortcuts, Undo, ShowPinnedIndicator, UseBlackFillerColorForTmuxInFullScreen, TmuxWindowsOpenInBackground, SupportDecsetMetaSendsEscape); 03: tmux Window/pane hotkeys counted at the merge). HotKey Window Animates (01) and Animated show/hide (03) stay partial: the fade is built for see-through windows (renderer pass) and for opaque windows (a layered window, hotkey_motion::FADE_LAYERED, shipped false) but neither has been seen on a desktop; they become have after the m13u checklist rows on Intel and NVIDIA. `02:1116` (host change title offer) is not 13u's: milestone 14e owns it (Task 7 removed). tmux integration (03) stays partial for its older 8x reasons. Recounted with parity-count.py: 01 316 rows, 291 have, 23 partial, 2 missing; 02 820, 642, 36, 142; 03 648, 584, 35, 29; total 1,784 rows, 1,517 have, 94 partial, 173 missing. Rulings and decisions: docs/superpowers/rulings/m13u-rulings.txt; checklist: docs/acceptance/m13u-checklist.md.

Milestone 13v2 built updates, tips and accessibility (2026-10-06; 01: no change; 02: 11 rows from missing to have: Check for updates automatically, Update to Beta test releases, numberOfLinesForAccessibility, showHintsInSplitPaneMenuItems, dynamicProfilesPath, dynamicProfilesNotificationLatency, addDynamicTagToDynamicProfiles, screenshotMaxPixelHeight, menuTipDelay, noSyncTipsDisabled, timeBetweenTips; 03: 4 rows from missing to have (Show Tip of the Day, Check for Updates..., Help > Copy Mode Shortcuts, Help > Open Source Licenses) and 2 new rows, both have: Accessibility > Screen reader support and Dynamic Profiles > Live Dynamic Profiles folder). Windows: updates are notify only (Termurion reads its GitHub releases through System32 curl over HTTPS with caps and shows a window with Learn More; it never downloads or installs; a private repository answers 404, which is silent); iTerm2's tips without two macOS-only ones; Dynamic Profiles in `%APPDATA%\Tandem\DynamicProfiles` with owner, link, network and download-mark gates; UI Automation for Narrator, NVDA and JAWS. Recounted with parity-count.py: 01 316 rows, 291 have, 23 partial, 2 missing; 02 820, 653, 36, 131; 03 650, 590, 35, 25; total 1,786 rows, 1,534 have, 94 partial, 158 missing. The screen reader rows, the tip card, the menu tips and the update window were never seen on a desktop: they are rows of docs/acceptance/m13v2-checklist.md. Rulings and decisions: docs/superpowers/rulings/m13v2-rulings.txt.
Milestone 13v1 merge of main (13u keys and hotkeys; 2026-10-06): 13v1 Tasks 1-4 changed no parity row yet, so the union is main's rows. Recounted with parity-count.py: 01 316 rows, 291 have, 23 partial, 2 missing; 02 820, 642, 36, 142; 03 648, 584, 35, 29; total 1,784 rows, 1,517 have, 94 partial, 173 missing. Seams wired at the merge: a second Termurion (one that forwards its request over the launch pipe, or loses the pipe) ends before the event loop, so it never installs the keyboard hook, the global remap, hotkeys, the forced layout or the tray icon (13u's startup lives only in the first window's install_menus); every 13v1 exit is covered by 13u's one teardown_process (a forwarding process has nothing to undo; the event loop's end and WM_ENDSESSION run it); a session hotkey with no session picks nothing; 13u added no path probe, so the one path judge (netpath::judge, localfs, its source guard) and the one device-name rule cover it unchanged. The resident seams (hotkeys while resident, the resident hide and hotkey windows, the shared write_out_state) are wired when 13v1 Task 7 builds the resident state.
Milestone 13v2 merge of main (13v1 app integration; 2026-10-06): union of both milestones' rows (no row changed by both). Recounted with parity-count.py: 01 316 rows, 291 have, 23 partial, 2 missing; 02 821, 668, 29, 124; 03 651, 594, 35, 22; total 1,788, 1,553, 87, 148. Seams wired: every 13v2 path probe goes through 13v1's one path judge (netpath::judge, LocalPath); no tip or update notice opens and the update timer arms nothing while resident; a hidden resident window has no screen reader provider and gets it back when it wakes; the one process teardown also ends the update check, the Dynamic Profiles watch and the screen reader providers.
Milestone 13w merge of main (13v2 updates, tips and accessibility; 2026-10-06): 13w Tasks 1-4 changed no parity row yet, so the union is main's rows. Recounted with parity-count.py: 01 316 rows, 291 have, 23 partial, 2 missing; 02 821, 668, 29, 124; 03 651, 594, 35, 22; total 1,788, 1,553, 87, 148. Seams wired: the Toggle Debug Logging menu tip names 13w's real debug log file (%TEMP%\debuglog.txt, or %LOCALAPPDATA%\Tandem\Logs when %TEMP% is not a local folder); menu tips and the tips' quoted menu paths read the one hidden_in_menu filter (menus::shown_items); 13w's Globals bounds apply before 13v2's kept-when-default rule; a flood of bells (or any output that changes no text, cursor or first line) raises no screen reader event. The bell coalescing and flash limiter (Task 5), the taskbar subclass on the shared window hooks (Task 6) and triggers::clean in Profile::from_values beside strip_internal (Task 7) are wired when those tasks build them.
Milestone 13w built logging, the bell and triggers (2026-10-06; 01: no change; 02: 29 rows to have, 19 from missing and 10 from partial: startDebugLoggingAutomatically, appendToExistingDebugLog, logDrawingPerformance, logRestorableStateSize, logToSyslog, logForegroundJobAncestryDiagnostics, debugShowPromptMarkRangesInLegacyRenderer, fakeFullyQualifiedDomainName, fakeBootSessionUUID, bounceOnInactiveBell, traditionalVisualBell, indicatorFlashInitialAlpha, indicateBellsInDockBadgeLabel, successSound, errorSound, triggerRadius, allowIdempotentTriggers, idempotentTriggerModeRateLimit and maximumNumberOfTriggerCommands from missing; bellRateLimit, clearBellIconAggressively, alertTriggerRateLimit, userNotificationTriggerRateLimit and the six badge keys from partial; 03: Toggle Debug Logging, Save Retrospective Debug Logs and Capture GPU Frame (debug builds only) to have, Check Settings Control Truncation to n/a (R5), and one new row, Import and export triggers (.it2triggers), to have). Debug log: Toggle Debug Logging with a bug icon, the header and footer, automatic start, an owner-only file in %TEMP% (or Local AppData) and a log that takes only log-safe types, so no typed text or secret reaches it; a retrospective ring; drawing timers, state sizes and prompt ranges. Bell: a centered bell icon (R3), iTerm2's flash, one app-wide limiter (3 flashes per second, WCAG 2.3.1), the taskbar overlay badge and flash, mark sounds judged by one resolver. Triggers: radius, idempotent mode, a bounded command pool, two regex engines under a 20 ms budget, machine identity (R3) and its two fakes, the Advanced badge keys, and .it2triggers import and export with machine-acting triggers imported disabled. Rulings and costs are in docs/superpowers/rulings/m13w-rulings.txt; the on-screen and security checks are docs/acceptance/m13w-checklist.md. Recounted with parity-count.py: 01 316 rows, 291 have, 23 partial, 2 missing; 02 821, 697, 19, 105; 03 651, 598, 35, 18; total 1,788 rows, 1,586 have, 77 partial, 125 missing.
Milestone 13x merge of main (13w logging, the bell and triggers; 2026-10-06): 13x Tasks 1-6 changed no parity row yet, so the union is main's rows. Recounted with parity-count.py: 01 316 rows, 291 have, 23 partial, 2 missing; 02 821, 697, 19, 105; 03 651, 598, 35, 18; total 1,788 rows, 1,586 have, 77 partial, 125 missing. Seams wired: every web view log line is a 13w dlog!/rlog! with log-safe arguments (a page's console is its origin and length only, through dlog::origin; COM failure text is never logged); every page or program text the browser shows goes through the one display sanitizer (inert_files::display_text, whose set now includes the browser's); the toolbar menu reads the one hidden_in_menu filter; a browser pane has no directory and no browser code judges locality on its own; the browser's text settings are in the one Globals bounds table; the focus table classifies 13w's bell reset and focus log; web views close in the one process teardown before the Dev Null folder goes; COM is never initialized on the UI thread and every window hook is one subclass chain; a browser pane's flash draws on its toolbar, its triggers never run and its views are placed before the draw timers.
Milestone 13x built the WebView2 host and the browser (2026-10-06; 01: 8 rows to have, 5 from partial (Profile type, Command type, Initial URL, Width in Points, Height in Points) and 3 new (Dev Null Mode, Browser Zoom, Instant Replay for a Browser profile); 02: 13 rows from missing to have: searchCommand, searchSuggestURL, webUserAgent, noSyncOpenLinksInApp, noSyncBrowserUpsell, webKitAdblockEnabled, adblockListURL, browserProxyEnabled, browserProxyHost, browserProxyPort, webInstantReplayFrameRate, browserPluginPathHint and browserProfiles, with QuickLook and Chat list icon prompt notes updated (QuickLook stays partial); 03: Dynamic web tools from partial and Open Quickly bookmarks from missing to have, five new rows (Status bar HTML popover, Open Quickly visited sites and typed URLs, Browser sessions, Browser link actions, Instant Replay browser pane replay; Browser sessions is partial), and the Python API status bar components and AI Chats window notes updated for HTML popovers and chat icons). Per file: 01 319 rows, 299 have, 18 partial, 2 missing; 02 821, 710, 19, 92; 03 656, 604, 35, 17; total 1,796 rows, 1,613 have, 72 partial, 111 missing (counted with parity-count.py). The Browser sessions row stays partial and names what each follow-up plan builds (13x2 page scripts, the page context menu and overlays; 13x3 find on page and copy mode; 13x4 reader mode, view source, page saver, print; 13x5 named marks and browser triggers; 13x6 permissions, notifications, geolocation; 13x7 password autofill; 13x8 the settings page, the SSH page, extensions; the AI browser tools plan). Windows: the browser is the system WebView2 Runtime (Evergreen, or a fixed-version folder named by BrowserPluginPathHint after owner, access list and Microsoft signature checks); tandem.exe links the loader statically and ships no WebView2Loader.dll; the runtime missing gives a banner and the upsell, never a failed launch. Closed gaps: section 4 item 1 (HTML popovers and Quick Look) and the 12d chat icon (m12 ruling 11). Rulings: docs/superpowers/rulings/m13x-rulings.txt; checklist: docs/acceptance/m13x-checklist.md.
Milestone 13x2 built the browser foundations (2026-10-07; page scripts in a Termurion isolated world, the page context menu, selection helpers and Smart Selection actions, hovered link URLs, key and pointer bindings, broadcast between browser panes, arrangements and Duplicate Session; 01: no row changed to have, the Smart Selection rule list gains "pages too"; 02: Smart Selection and Smart Selection Ignoring Newlines pointer actions, the Global key binding table and Open Context Menu gain browser notes, no status change; 03: the Browser sessions row stays partial and is narrowed to what 13x3 to 13x9 and the AI plan still build, Broadcast input rows gain the browser note, and one new partial row records the terminal context menu's missing selection helpers, owned by 13y2). Per file: 01 319 rows, 299 have, 18 partial, 2 missing; 02 821, 710, 19, 92; 03 657, 604, 36, 17; total 1,797 rows, 1,613 have, 73 partial, 111 missing (counted with parity-count.py). Probe: PENDING. The isolated-world probe (scripts/probe-desktop.ps1, the only desktop command) has not run, so the 13x2 parts that need the isolated world are recorded partial in the Browser sessions row until it passes (copy on selection in pages, hovered link URLs, the editing rule for key bindings, pointer bindings and Smart Selection in pages, broadcast between browser panes, and the Client-world rows of 13x3, 13x4, 13x5, 13x7 and the AI browser tools); the per-view run-time check (browser_world::Setup and world_usable, failing closed) alone decides whether Client scripts are injected. Closed gaps: the 13x browser bar cut its toolbar strip twice from the pane rectangle and never drew announcement bars for browser panes (fixed on m13x2; 13y1 lands second and keeps its full-rect toolbar). Rulings: docs/superpowers/rulings/m13x2-rulings.txt; checklist: docs/acceptance/m13x2-checklist.md.
Milestone 13x3 built find on a page and copy mode for browser panes (2026-10-09; iTerm2's page find engine and frame graph in Termurion's isolated world with its four modes, matches inside iframes, a find bar in a strip above the page, Find Next, Find Previous, Clear Find, Jump to Selection, Find URLs bubbles, Find Globally over browser panes, one copy-mode Action table, iTerm2's page cursor with the same keys copying through Termurion's clipboard, key action 73 on a page, and load-time guards for a forged iframe click and untrusted find-nav keys; 01: no change; 02: no change; 03: the Browser sessions row stays partial and drops find on page and copy mode from its missing list, the Find and Copy Mode rows gain the browser note, no status change). Per file: 01 319 rows, 299 have, 18 partial, 2 missing; 02 821, 710, 19, 92; 03 657, 604, 36, 17; total 1,797 rows, 1,613 have, 73 partial, 111 missing (counted with parity-count.py, the same as before). Probe: PASS, 23 of 23 on the Windows test machine on 2026-10-09 (the first run failed 7: two product bugs fixed, Find URLs bubbles never showing and copy mode forward word on Windows, and four probe defects; m13x3-rulings.txt). Residuals: Filter and Find Cursor are not greyed on a browser pane; Alt+F4 and F10 now pass through copy mode and a lost world clears it (final wave), both still to be seen on a GUI run. Rulings: docs/superpowers/rulings/m13x3-rulings.txt; checklist: docs/acceptance/m13x3-checklist.md.
Milestone 13y1 built workgroups (2026-10-09; 01: no change; 02: 2 rows from missing to have: Workgroups (its description corrected: user-configured session groups with peers, splits and tabs, toolbars, Diff and Code Review modes, edited in Settings > Arrangements > Workgroups; the old "team layout sharing" text was wrong) and workgroupAutoSendSubmitDelay, with the AIPromptAIChatOrchestration and Code review prompt notes updated; 03: 4 rows from missing to have: Exit Workgroup, Previous Peer, Next Peer and the Enter/Exit Workgroup trigger, with the Install, Reinstall and Uninstall Claude Code Integration rows, the Cockpit, Orchestration mode and Session Status tool rows losing their "wait for milestone 13" notes; the browser workgroup triggers stay 13x5's; 1,797 rows, 1,619 have, 73 partial, 105 missing on its own base, unchanged after the 13x3 merge, recounted with parity-count.py). The workgroup editor, entry and exit, peers with the toolbar, Diff and Code Review modes, auto-send and auto-request, restoration, the Claude Code installer's workgroup and triggers, and the Cockpit and orchestration workgroup support are built. Security rulings beyond iTerm2 (sealed launch-state approvals under a DPAPI per-install key, named arrangements always ask, Import All refuses aliased names, launched git refuses program-running repo config, auto-send only to a known coding agent) and two accepted residuals are flagged in the rulings file. Rulings: docs/superpowers/rulings/m13y1-rulings.txt; checklist: docs/acceptance/m13y1-checklist.md.
Milestone 13x4 built the browser reader, source and saver (2026-10-10; Reader Mode, Remove Distractions and Remove Element running Readability, the reader and turndown in Termurion's isolated world (iTerm2's own never run at 64791fc, fixed), the page's plain text and markdown for the AI tools with a navigation epoch, View Source of the page's own loaded copy on iterm2-about:source under a nonce CSP, and Save Page As to a new local folder with Mark of the Web on every file; 01: no change; 02: no change; 03: the Browser sessions row stays partial (13x5 to 13x8 remain) and drops reader mode, view source and the page saver from its missing list, and three rows are new: Browser Reader Mode (have), Browser View Source (have), Browser Save Page As (partial: local folders only, SSH destinations wait for milestone 14). Per file: 01 319 rows, 299 have, 18 partial, 2 missing; 02 821, 712, 19, 90; 03 660, 610, 37, 13; total 1,800 rows, 1,621 have, 74 partial, 105 missing (counted with parity-count.py). Behavior changes on main flagged for the owner in the rulings: risky inline downloads save as x.exe.download, PATHEXT types are renamed on save and revealed on open, a stream-name link (a.exe::$DATA) is revealed never opened, COM0 and LPT0 are device names, Save Page As refuses FAT and exFAT, and one shared dangerous-type list. Probe: PASS, 34 of 34 on the Windows test machine on 2026-10-10 (run c; the first run failed 7: one product bug fixed, a second forward word extension on Windows staying at the space, five probe defects, and one copy-mode double report that did not recur; m13x4-rulings.txt). Rulings: docs/superpowers/rulings/m13x4-rulings.txt; checklist: docs/acceptance/m13x4-checklist.md.
Milestone 13x5 built browser named marks and browser triggers (2026-10-10; named marks on pages: add from the Edit menu, the page context menu and the Named Marks tool, an `iterm-mark:` URL with XPath and text fragment in iTerm2's database schema, annotations on the page, reveal with smooth scroll and outline, rename and delete in Termurion windows, Edit > Named Marks, the Named Marks tool and Open Quickly; the eight browser triggers (Enter Reader Mode, Highlight Text, Make Hyperlink, Inject Javascript on URL and on content, Reload After Delay, Enter and Exit Workgroup) with a browser-mode Triggers editor, the sanitizer and import classification; Marks scripts and the trigger engine run in Termurion's isolated world, iTerm2's `.defaultClient`; 01: 1 row notes the browser actions (Trigger list), no status change; 02: no change; 03: 8 rows new, all have (Browser named mark annotations, and the browser triggers Enter Reader Mode, Highlight Text, Make Hyperlink, Inject Javascript x2, Reload After Delay, Enter/Exit Workgroup), 6 rows gain a browser note (Set Named Mark, Named Marks, the Named Marks tool, Named mark, Open Quickly named marks, Enter/Exit Workgroup trigger); the Browser sessions row stays partial (13x6 to 13x8 remain) and drops named marks and browser triggers from its missing list. Per file: 01 319 rows, 299 have, 18 partial, 2 missing; 02 821, 712, 19, 90; 03 668, 618, 37, 13; total 1,808 rows, 1,629 have, 74 partial, 105 missing (counted with parity-count.py). Behavior beyond iTerm2 flagged for the owner in the rulings (FLAGS FOR OWNER): rename and delete of an annotation happen in a Termurion window, not the page; Inject Javascript gets its captures as data, not spliced into the script; Make Hyperlink makes only http and https links; imported Inject Javascript, Reload After Delay, Enter Reader Mode and the workgroup actions arrive off; page text is capped per text node. Probe: PASS, 41 of 41 on the Windows test machine, 2026-10-10 (the 13x5 tests in webhost_win::probe:: and webhost_win::tests::document_method_is_reported; the first run found the annotation name readable by window.find and select-all, fixed, R13x5-43; m13x5-rulings.txt), so the eight new rows stay have. Rulings: docs/superpowers/rulings/m13x5-rulings.txt; checklist: docs/acceptance/m13x5-checklist.md.
Milestone 13x6 built browser permissions and notifications (2026-10-10; WebView2's native permission, notification and mute support instead of iTerm2's polyfills; the BrowserPermissions table in the browser database with iTerm2's schema; a Termurion alert with a 1 s input guard for camera, microphone, location and notifications; Allow for notifications and location mirrored into the profile through one ordered write queue, a start-up sync, and a navigation gate that holds every page blank until the store is synced; revoke and reset with immediate effect; web notifications through the one balloon, labelled with the real domain end; audio muted until the site is allowed, with the four-button bar; the toolbar's site permission items and Unmute; iterm2-about:permissions; and one indicator list shared by the terminal corner and the browser toolbar; 01: no change; 02: no change; 03: the Browser sessions row stays partial (13x7 and 13x8 remain) and drops permissions, notifications, geolocation, camera and microphone, audio muting, the permissions page and toolbar indicators). Recounted with parity-count.py: 01 319 rows, 299 have, 18 partial, 2 missing; 02 821, 712, 19, 90; 03 668, 618, 37, 13; total 1,808 rows, 1,629 have, 74 partial, 105 missing (no count changed; counted after 13x5 landed). Behavior changes flagged for the owner in the rulings: clipboard read and repeat automatic downloads are always denied, Reset reloads granted media and location pages, a web page can open iterm2-about:permissions, audio is muted until allowed, WebView2 stores no decision of its own, service workers never run. Probe: PENDING (15 new probe tests not yet run). Rulings: docs/superpowers/rulings/m13x6-rulings.txt; checklist: docs/acceptance/m13x6-checklist.md.
Milestone 13x7 built browser autofill and passwords (2026-10-10; form autofill from Termurion's own contact card (a DPAPI-protected file in LOCALAPPDATA, never exported) with iTerm2's detector buttons in a closed shadow root that only REQUEST and a native confirm that names the site and each field type (click or tap only, 1 s guard, https and main frame only, bound to the origin and navigation); Fill All from Session > Open Autocomplete; the password button in pages opening a separate browser password manager (own worker, source choice and authentication, Credential Manager targets under Termurion-Browser/) that lists only accounts for the exact https origin and types a password only after a pick; and HTTP authentication through WebView2's BasicAuthenticationRequested with a native sign-in prompt (real origin or proxy, realm labelled untrusted, cleartext warning, saved passwords only prefill (the engine reuses a typed sign-in for the same site until Termurion exits, as Chrome and iTerm2 do), one open and four queued, a 60 s shared cooldown, only the shown pane); the scripts run in Termurion's isolated world; 01: no change; 02: no change; 03: 4 rows new, all have (Browser form autofill, Browser password manager button, Browser password manager (separate store), HTTP authentication), 7 password manager rows gain a browser-scope note and Session > Open Autocomplete gains the browser note; the Browser sessions row stays partial (13x8 remains) and drops autofill and passwords). Per file: 01 319 rows, 299 have, 18 partial, 2 missing; 02 821, 712, 19, 90; 03 672, 622, 37, 13; total 1,812 rows, 1,633 have, 74 partial, 105 missing (counted with parity-count.py). Windows: Basic from the page's own https server is the only scheme remembered; NTLM, Negotiate and proxy challenges are prompted each time and integrated Windows sign-in is never sent automatically to a site, while a proxy that asks for it (system, WPAD or Termurion's own) gets it, as in Edge (R13x710-1); while a proxy is configured nothing is looked up or remembered. Behavior beyond iTerm2 flagged for the owner in the rulings (FLAGS FOR OWNER): no silent saved-password fill, http sites never get saved passwords, intranet single sign-on prompts or fails, no saved proxy passwords, a page-opened manager has no keyboard pick, iframe and cross-origin fills refused. Probe: run 2026-10-11 (run d, the full set, 64/64; the autofill and key-button probes press with trusted clicks through DevTools input). Rulings: docs/superpowers/rulings/m13x7-rulings.txt; checklist: docs/acceptance/m13x7-checklist.md.
Milestone 13x8 built browser pages and extensions (2026-10-11; the error page (WebView2 failures mapped to iTerm2's cases, a server's own 4xx/5xx page shown as sent, certificate errors cancel the load, Try Again on a trusted click); file pages (`file:` becomes `iterm2-file:` with folder listings, `..`, text, images and sandboxed HTML; a file with a Mark of the Web runs no script); onboarding (intro, features, profile, setup, welcome redirect, Create Browser Profile); the settings page (Clear Cookies, Clear All Data with a native confirm, search engine, ad blocking with statistics and Update Now, proxy, link opening, saved passwords, site permissions); downloads into Downloads (cleaned and numbered names, dangerous types renamed `.download`, Mark of the Web, nothing replaced, progress and notifications); bookmark tags with a native Edit Bookmark window and a tag filter on the bookmarks page; the ssh page (`iterm2-ssh:`) and View in Download or View File?; and extensions through WebView2's own extension support, loaded only after the person chose the folder and approved its permissions); 01: 2 rows new, both have (Browser Extensions Root, Browser Extension Active IDs); 02: no change; 03: 10 rows new, 9 have (Browser error pages, Browser file pages, Browser onboarding, Browser settings page, Browser downloads, Browser bookmark tags and Edit Bookmark, Browser ssh page, Browser extensions, Download or View File?) and 1 n/a (Browser Demos and developer pages); the Browser sessions row stays partial (the AI browser tools plan is not built, Filter greying on a browser pane and the Open in Termurion ask remain) and drops the settings page, ssh page and extensions. Per file: 01 321 rows, 301 have, 18 partial, 2 missing; 02 821, 712, 19, 90; 03 681, 631, 37, 13; total 1,823 rows, 1,644 have, 74 partial, 105 missing (counted with parity-count.py). Windows notes: web pages can never open local, ssh or settings pages; history steps never land on power pages (Termurion loads them fresh); downloads in a Dev Null pane are refused; the extensions section of the settings page is hidden as in iTerm2's release build, so no UI path to choose an extensions folder exists yet; a WebView2 runtime without ICoreWebView2_14 gets no browser view. Differences are listed in m13x8-rulings.txt (FLAGS FOR OWNER). Probe: PENDING (six probes written, none run). Rulings: docs/superpowers/rulings/m13x8-rulings.txt; checklist: docs/acceptance/m13x8-checklist.md.
Milestone 13x AI browser tools built the five AI tools on a browser pane (2026-10-11; find on the page, read a section, current URL, load URL and web search, declared only for a chat linked to a browser session and asked like the other tools through Act in Web Browser, per chat and browser session; m12 ruling 8 lifted). Linking: Chat Info > Link Browser Session, a picker button Termurion draws in the browser pane's toolbar strip, the offer button and Session > Open AI Chat in a browser tab ("Chat about <title>"), with Reveal, Unlink and Put Chat; Ask AI in the browser toolbar menu opens a chat with `<title>.txt` attached; orchestration chats get the browser `session_*` mirrors. 01: no change; 02: 7 rows reworded, none changed status (AIPermissionActInWebBrowser and the six browser chat prompts, all have); 03: 1 row new, have (Browser Ask AI), and the rows Agentic tool calling, AI Chats window, Orchestration mode and Browser Reader Mode reworded (the Link Browser Session gap and the browser mirror gap closed). The Browser sessions row stays partial: the AI browser tools were not its last missing piece, because Filter greying on a browser pane and the "Open in Termurion" ask for a clicked local HTML or PDF path are still not built. Per file: 01 321 rows, 301 have, 18 partial, 2 missing; 02 821, 712, 19, 90; 03 682, 632, 37, 13; total 1,824 rows, 1,645 have, 74 partial, 105 missing (counted with parity-count.py). Windows notes: page text reaches the model only inside a fence with a random name per block and is capped at 64 KiB; Dev Null panes and Termurion or local pages are never offered or read; every call is bound to its pane and page, so a changed page answers "page changed"; `load_url` takes only http and https and goes through the guarded navigation; at most 4 calls a second and 30 per person turn per chat; a closed tab, an unlink or a relink answers the waiting calls; mirrors act on the session the model names after the person's claim. Differences are listed in m13x-ai-browser-tools-rulings.txt (FLAGS FOR OWNER: the per-turn cap of 30, Ask AI sends the whole page, the mirrors' session rule, residuals). Probe: PENDING (one probe test written, `ai_browser_tools_run_on_a_page`, not run). Rulings: docs/superpowers/rulings/m13x-ai-browser-tools-rulings.txt; checklist: docs/acceptance/m13x-ai-browser-tools-checklist.md.

Milestone 13 closed (2026-10-11, with 13y2: the gaps sweep). What the sub-parts built, one sentence each: 13a the Advanced pane and the settings folder; 13b every remembered question on iTerm2's warning model; 13c the tab bar; 13d tab dragging, pinned tabs, tab groups and icons; 13e the tab themes; 13f window chrome, titles and sizing; 13g transparency and desktops; 13h pane title bars; 13i pane navigation; 13j the mouse and the scroll wheel; 13k the cursor; 13l frames and underlines; 13m contrast and bidi; 13n fonts; 13o emulation; 13p session start; 13q session end, logging and archives; 13r semantic history; 13s selection and find; 13t profiles and presets; 13u keys and hotkeys; 13v1 app integration and 13v2 updates, tips and accessibility; 13w logging, the bell and triggers; 13x the WebView2 host and browser, with 13x2 to 13x8 and the AI browser tools finishing the browser; 13y1 workgroups. Milestone 13y2 built the gaps sweep (2026-10-11): every picture drawn undimmed; the Title Function popup previewing the built-in title; the tmux title prefix on a tmux pane's built-in title; signed `.its` script archives verified with CryptoAPI (issuer shown, offline chain first, an explicit AutoLaunch choice, revocation failure refuses); LastPass re-authentication in the middle of a command; the Bitwarden, KeePassXC and Keeper adapter executables; named marks that add a "Named Mark" note; iTerm2's old-style find view (DPI-scaled, working buttons) behind UseOldStyleDropDownViews; snippets, notes and icon customizations synced through `<folder>\Data`; the 83 Advanced keys renamed to iTerm2's capitalized spelling with old values moved at load; Edit Session editing the session's own copy with Copy Current Settings to Selected Profile; focus reports for every active-pane change; the `$$NAME$$` session parameter prompt; a Jump List that survives Windows' recent-items setting being off; the parity audit (`src/parity_audit.rs`, tests over these three files and the code stubs). 01: no row changed to a lower status; 02: UseOldStyleDropDownViews to have and the Advanced key cells; 03: the four password manager rows to have (LastPass re-authentication, the three adapters) and the picture rows. Rows moved to milestone 14 (R1): the four SSH Advanced rows (`02:865`, `02:959`, `02:1078`, `02:1122`) plus section 1's list; milestone 14 is closed and they read as built there (validCharactersInSSHUserNames stays partial with its reason). Rows owned by 11 (52 rows, 11d and 11e) and 12 (77 rows) stayed with them and read as built there. Documented gaps with their rulings: every "partial" row names what is missing and why (Windows reasons for transparency proof, HDR and P3; kept limits for the Python API selection (closed in 1.1.21), sixel and kitty details); the four "missing" rows are the `-suite` instances (not planned, m13v1 ruling), it2cli (m11e ruling), block and button marks (not planned) and OSC 22 (docs/TWEAKS.md item 3); the terminal context menu's selection helpers and Save Page As to an SSH destination are in docs/TWEAKS.md item 7. Parity counts at the close of milestone 13: 01: 321 have, 1 partial, 0 missing, 2 n/a; 02: 743 have, 11 partial, 0 missing, 73 n/a; 03: 763 have, 15 partial, 1 missing, 13 n/a.
(Updated through 1.1.16 Wave 0 + Wave 1 from the milestone 13 close baseline of 01: 305/12/0/4, 02: 719/16/1/90, 03: 738/27/2/18.) Rulings: docs/superpowers/rulings/m13y2-rulings.txt (owner review flags at its end); checklist: docs/acceptance/m13y2-checklist.md.


## Pending after 1.1.21

- Quick Look: web links open a preview, but local files open in their default app. iTerm2 shows
  them (and images and SCP files) in a Quick Look panel, which is not ported.
- Printing inline images: they print on no OS yet, since the Windows, macOS and Linux print paths
  all take text rows only. The macOS and Linux paths could draw them.
- Linux browser panes: passing a key to a web page (the tab switcher's pass-on) is not available on
  Linux yet; the web helper does not carry out that call.
- Cascade Windows: the real window z-order (upstream `moveBehindCascade`) and a per-window minimum
  size for panes and the toolbelt are not ported; windows stack in window-number order (D3).
- kitty drag and drop: on Wayland a drop into a program is not available on Linux yet (winit has no
  Wayland drag and drop; drags out work, R-F2c). The SSH tier of OSC 72 is not ported.
- Cursor effects in tmux (R-T13a): over ssh or mosh, or with an unknown foreground job, a bare
  full-width rule drawn by a program on the alternate screen can still bound the effects.
- Unix Run Command (R-E7c): a value piped into an `xargs` that runs a command name expanded at run
  time is never checked; this is outside the template threat model.
- Alerts as sheets on Linux: a question a window raises (such as "Open in Termurion?") opens over
  that window on Windows (an owned window) and macOS (a child window), placed as a sheet. On Linux
  it is a plain top-level window: winit 0.30 gives no X11 transient-for or Wayland parent, so a
  click on the terminal can raise the terminal over it. Owned alerts are not available on Linux yet.
- Natural-width complex scripts (`NaturalWidthComplexScripts`): upstream `689f9ab4b` and `d3d3ee714`
  are not ported yet; they change how rows draw with the setting off, so they get a task of their
  own (R-F3a).
- Natural-width complex scripts, the rest of `3d08ff7c9`: Termurion has no find indicator and no
  inline image drag, so those parts have nothing to follow (find tags, note boxes, Find Cursor
  and screenshot boxes follow the drawn columns since 1.1.21).
- Linux web notifications (R-D7b): a dedicated worker in a frame of another origin can still call
  `new Notification`. WebKitGTK 2.40 names no origin on a shown notification, and a worker's scope
  cannot be scripted from the page. The banner shows under the top site's name and grants nothing;
  it needs two of the person's own Allows: the top site's, and one for the frame's origin saved at
  any time (since 1.1.21 the saved answers reach every new web process, R-D7a).
- macOS web notifications (R-D7c): a click or close is checked for the posting origin in
  Termurion's content world, then delivered by a second call guarded by `location.origin`, and
  the note is checked again in between. WebKit cannot read the origin and call the page's handler
  in one script. A note from an http or https document is refused in any document of another
  URL origin that the frame holds by then, opaque ones included. What remains: a note posted
  from an opaque child of its origin (about:blank or srcdoc) can still be delivered to another
  opaque document (about:blank, srcdoc or a data: URL) that the frame's parent page loads into
  the frame in that gap. The parent can navigate the frame whenever it likes, and the click
  reveals the session, which tells it when.
- macOS web notifications (R-B1c): the posting document's mark (`DOC_MARK`) is read just after
  the post, so a frame that posts and at once loads another document of the same origin can
  have that later document marked instead, and a later click goes to it. It needs the frame's
  own origin, so it gives no cross-origin access. A full fix has the bridge script send its own
  content-world mark with the post.
- Linux web notifications (R-D7a): WebKitGTK hands saved answers only to web processes it starts
  after them, so a revoke leaves `Notification.permission` reading `granted` in a page whose
  process is already running until a new process takes it; Termurion still refuses its banners.

## Order

The order follows dependencies first. Almost everything reads a profile setting, runs through
the command system, or shows up in a menu, so those come first.

| # | Milestone | Closes (inventory sections) | Depends on |
|---|---|---|---|
| 2 | Profiles and the settings window | 01: all tabs (the data model and the settings that change drawing, text, cursor, window, terminal, session). 02: Appearance, Profiles window, Settings sub-tab. iTerm2 plist and Dynamic Profiles import. | 1 |
| 3 | Commands, menus, key and pointer bindings | 03 section 1 (every menu command). 02: Keys (Key Bindings, Navigation Shortcuts, Remap Modifiers, all 75 action types), Pointer (all 32 actions). A menu bar and a right-click menu. | 2 |
| 4 | Find, marks, and shell integration | 03: find, captured output, annotations, marks and navigation, shell integration. 01: Smart Selection, Semantic History. OSC 133, 1337 (CurrentDir, SetMark, SetUserVar, RemoteHost), OSC 7, OSC 8 links. | 3 |
| 5 | Inline images and the remaining escape codes | 03 section 2: OSC 1337 File, sixel, the kitty graphics and keyboard protocols, OSC 52, synchronized updates, every other listed sequence. | 4 |
| 6 | Triggers, badges, notifications, automatic profile switching | 01: Triggers (every action), Session (bell, alerts), badge settings. 03: triggers subsystem. | 4 |
| 7 | Windows, hotkey windows, arrangements, restoration, broadcast input | 02: Hotkey, Arrangements, Window, Closing, Startup. 03: hotkey windows, arrangements, session restoration, broadcast input modes. | 3 |
| 8 | tmux integration | 03: tmux integration. 02: General > tmux, Advanced > Tmux Integration. | 3, 7 |
| 9 | Status bar, toolbelt, Composer, paste tools, open quickly, snippets | 03: status bar (every component), toolbelt (every tool), Composer, paste special and paste history, open quickly. | 3, 4 |
| 10 | Instant Replay and the password manager | 03: Instant Replay, password manager (Windows Credential Manager behind it). | 3 |
| 11 | Python API and utilities | 03: Python API (the same protobuf API over a local socket), utilities scripts (Windows builds of imgcat, it2dl, it2copy and the rest). 02: Magic, Advanced > Scripting. | most of the above |
| 12 | AI features | 02: AI, AI > Prompts, AI > Features. 03: AI and chat features. | 3, 9 |
| 13 | Advanced settings sweep and parity audit (closed 2026-10-11 with 13y2) | 02: every Advanced row not closed earlier. A final pass over all three files. | all |
| 14 | SSH integration (closed with 14e) | 03: iTerm2's SSH integration (it2ssh, the conductor and its remote scripts, file download), Shell > ssh; OSC 1337 it2ssh, SendConductor, EndSSH, wrap, and Env's use. | 5 |

## Windows notes that apply everywhere

- Cmd is the Win key and Option is Alt (spec 3.4, the owner's choice in milestone 3a). A keyboard
  hook takes Win chords while Termurion is in front; chords Termurion does not use stay with Windows.
- macOS-only rows (Touch Bar, Services menu, Spaces, Secure Keyboard Entry, Sparkle updates) get a
  Windows equivalent where one exists, or a written reason in the inventory.
- Each milestone updates the status column of the rows it closes, so the table above stays true.

Milestone 13v1 Task 7 built staying resident (2026-10-06; 02: 3 rows to have, 2 from missing (minRunningTime, openUntitledFile) and QuitWhenAllWindowsClosed from partial): closing the last window keeps Termurion running with its notification area icon unless the key is on (R3), and a launch that plans no window starts resident (R3). Per file: 02 820 rows, 645 have, 35 partial, 140 missing; total 1,784 rows, 1,520 have, 93 partial, 171 missing (counted as the change from the 13u union). Rulings: docs/superpowers/rulings/m13v1-rulings.txt; checklist rows 23 to 29 of docs/acceptance/m13v1-checklist.md.

Milestone 13v1 Task 8 built the Windows shutdown question and the Downloads folder (2026-10-06; 02: NeverBlockSystemShutdown from partial and downloadsDirectory from missing to have, showSuiteNameInDockIcon from missing to partial): one end-of-session subclass, shutdown asks as a quit would, `DownloadsDirectory` joins Windows' Downloads folder under the path judge.

Milestone 13v1 closed (Task 9, 2026-10-06; app integration, 13v1 of 13v): a second `tandem.exe` hands its request to the running Termurion over 14e's launch pipe; opening a script (after "OK to run"), a folder or an iTerm2 document type, telnet: and ftp: links (14e built ssh:), the default terminal (Windows Terminal's console host paired with Termurion's own terminal class), the taskbar Jump List as iTerm2's dock menu with its recent profiles, staying resident with the notification area icon, and the Windows shutdown question. 02: 7 rows to have (openFileOverridesSendText, pathToFTP, pathToTelnet, openFileInNewWindows, openFileInSplitPanes, openFileInVerticalSplitPane from partial or missing, newInstanceOpenStyle from partial) and one row added, "-suite isolated instances" (missing, owner 13y); 03: one row added, the dock menu (have). 01:35 stays partial (14e: three schemes of 14, the other ten are not registered until a Browser profile exists, P8). Recounted with parity-count.py: 01 316 rows, 291 have, 23 partial, 2 missing; 02 821, 655, 31, 135; 03 649, 588, 35, 26; total 1,786 rows, 1,534 have, 89 partial, 163 missing. Rulings: docs/superpowers/rulings/m13v1-rulings.txt; checklist: docs/acceptance/m13v1-checklist.md.

Milestone 13v1 final review fix wave (2026-10-06): the shutdown question is one app-wide state on its own thread and a forced shutdown writes out within Windows' 5 s, a resident wake opens one window with its tabs, the six round 5 residuals and eight minors. 02: openNewWindowAtStartup and "Always open at least one terminal window at startup" from partial to have (stale notes fixed). Recounted with parity-count.py: 01 316 rows, 291 have, 23 partial, 2 missing; 02 821, 657, 29, 135; 03 649, 588, 35, 26; total 1,786 rows, 1,536 have, 87 partial, 163 missing. Rulings: the "Final review fix wave" section of docs/superpowers/rulings/m13v1-rulings.txt; checklist rows 54 to 61.
