# iTerm2 parity audit and 1.1.16 design

Date: 2026-11-30. Status: design, waiting for the owner's rulings. Target release: 1.1.16 on Windows, macOS, and Linux.

## Intent

Audit every remaining parity gap between Termurion 1.1.15 (`76d45dcb`) and upstream iTerm2 through `d47d14052` (2026-11-30), reconcile the 2026-11-24 parity plan (`docs/superpowers/plans/2026-11-24-iterm2-upstream-parity.md`) with the architectural changes shipped in 1.1.12 through 1.1.15, and define a safe, testable design for 1.1.16 across Windows, macOS, and Linux.

## Audit summary

Parity has three distinct tracks:

1. **Upstream iTerm2 delta since the fork (`64791fc` on 2026-09-23 to `d47d14052` on 2026-11-30, 1,289 commits):**
   - **Window 1 (`64791fc..a81a54b7`, through 2026-11-23, 1,136 commits):** Triaged in `docs/port/iterm2-upstream-2026-11-23.md` and planned in `docs/superpowers/plans/2026-11-24-iterm2-upstream-parity.md` (Tasks 1 to 60).
     - All 3 security fixes from that triage **already shipped in 1.1.12**: Instant Replay drawing-key allowlist (`a58cf0c5`, `0da1966b`, `409a0fbf`, `73ffe4a3`, `34bf5045`), `SetWindowFrame` validation and visible-frame clamping on all three OSes (`60eb50ac` through `12ee35ce`), and kitty `t=f` system-folder denylist with uniform `EBADF:Failed to read image file` (`615b5cc9` through `a8509d23`).
     - Shared menu chord ordering (FIXES 20) **shipped in 1.1.14** (`0c061744`).
     - Tasks 1 to 60 (34 Class A tasks in Phase 1 and 26 Class B tasks covering 12 features in Phase 2) remain unimplemented.
   - **Window 2 (`a81a54b7..d47d14052`, 2026-11-23 to 2026-11-30, 153 new commits including 3.7.10beta2):** Adds 3 security hardening fixes, 22 Class A behavior/API/catalog updates (including AI catalog v7, protocol 1.25, Python library 2.33, and one direct reversal of a Task 2 edge case), and 5 Class B feature/setting additions.
2. **Cross-OS port parity (`src/platform/unix/`):**
   - Termurion 1.1.15 already has portable Rust implementations for the Python API server, `it2`, `cc-status`, `git_state`, terminal utilities, SSH origin secrets, password manager CLI adapters, and Dynamic Profiles, but their `src/platform/unix/` backends still return `<feature> is not available on <OS> yet` from P0.
   - Five of those Unix stubs directly block Tasks 12, 13, 24, 25, 26, 28, 29, 31, 36, 37, 52 to 57 in the upstream parity plan on macOS and Linux.
3. **Fork-point parity inventory (`docs/parity/01..03`, 1,927 tracked rows):**
   - Current table counts: `01-profile-settings.md` has 304 `have`, 12 `partial`, 0 `missing`, 4 `n/a`; `02-global-settings.md` has 717 `have`, 16 `partial`, 1 `missing`, 90 `n/a`; `03-features-and-menus.md` has 736 `have`, 27 `partial`, 2 `missing`, 18 `n/a` (total: 1,757 `have`, 55 `partial`, 3 `missing`, 112 `n/a`).
   - 10 `partial` rows are stale in documentation only (already implemented in code), 1 `missing` row (`it2cli`) is superseded by `src/it2_session.rs` plus Tasks 26, 29, and 54, 7 `partial` rows are upgraded by the upstream parity tasks, and the remaining `partial`/`missing` rows are intentional security or SDR hardware rulings.

---

## Track 1: Upstream iTerm2 delta (`64791fc..d47d14052`)

### 1A. Security and protocol hardening (`a81a54b7..d47d14052`, port first)

The 3 security items from 2026-11-23 are already in `main`. Three new upstream hardening commits landed after `a81a54b7` and must land first in 1.1.16:

| Upstream commit | Issue | Termurion 1.1.15 status | Fix in 1.1.16 |
|---|---|---|---|
| `c2a008e09` | `CSI 20 t` / `CSI 21 t` title report shell injection (`x && rm file` echoed at prompt) | **Vulnerable** when title reporting is enabled: `emu::safe_title` (`src/emu.rs:139-144`) strips only `\|`, `;`, controls, and line separators, leaving `&`, `$`, quotes, backticks, parentheses, and redirects intact | Match `c2a008e09` in `emu::safe_title`: replace shell metacharacters (`&`, `$`, `` ` ``, `'`, `"`, `\`, `(`, `)`, `<`, `>`, etc., unioned with existing control/separator rules) with spaces |
| `49356d906` | Kitty image and kitty drag-and-drop replies echoing untrusted request or error text | Partially hardened (`bad_file()` uses fixed text), check all error/chunk/DnD reply paths in `src/kitty.rs` and `src/kitty_dnd.rs` | Audit every `\x1b_G` and `\x1b]72` reply path so no payload bytes, file names, or parser inputs ever echo into terminal input |
| `95f2d15a9`, `baf749d79`, `9f9f82d70` | Scripting API WebSocket bad 64-bit frame length crash/hang, multi-frame message disconnect, and long socket client path | `src/api_server.rs` uses `tungstenite` with `CHUNK` limits; verify frame size cap (`max_frame_size` / `max_message_size`), fragmented binary message assembly, and Unix `sun_path` bounds | Pin explicit `WebSocketConfig` frame and message caps in `src/api_server.rs`, assemble fragmented WebSocket messages, and test malformed 64-bit length frames and overlong socket paths |

### 1B. Window 2 (`a81a54b7..d47d14052`) Class A updates to fold into Phase 1 tasks

Every applicable Class A change from `a81a54b7..d47d14052` maps cleanly onto an existing Phase 1 task in `2026-11-24-iterm2-upstream-parity.md`:

| Phase 1 task | Upstream commits (`a81a54b7..d47d14052`) | Required update to the 2026-11-24 plan |
|---|---|---|
| **Task 2** (Rectangle ops & DCH) | `86296f248` | **Reverses a Nov 24 Task 2 test case:** DCH (`CSI P`), ICH (`CSI @`), and ECH (`CSI X`) right after printing in the last column (pending wrap set) now clear pending wrap and act on the last column, matching xterm. Also check protected-mode EL/ED on last column and cursor cell (3.7.10beta2 notes). |
| **Task 3** (Bidi BDSM & SCP) | `40ba99714`, `e88bebb39` | Keep bidi line metadata across grid copies so `?2026` synchronized updates do not flash unreordered RTL text; map mouse-reported columns through the bidi visual-to-logical table in `src/mouse.rs` / `src/bidi.rs`. |
| **Task 4** (Inline & kitty images) | `7a12f69d5`, `d083d026e`, `0401348b1`, `df0b25301`, `701a31261`, `312060454` | Kitty images addressed by number (`I=`) display and reply; chunked `a=T` on every chunk displays and replies once; chunked replies carry the first chunk's image ID and `q=` quiet mode; inline images survive scrolling into history until evicted from scrollback; placeholders refresh when image info arrives; big-download check triggers only when crossing the size threshold. |
| **Task 5 / Emulation** (Cells & SGR) | `7074fd584` | Keep dual-mode light/dark background colors (`SGR 48:12` / `48:13`) on erased, scrolled-in, and resize-added cells. |
| **Task 9** (HDR settings) | `e06eb4229` | Add profile keys `HDR Text` (bool, `light_dark = true`, default `false`, label `"HDR text in focused pane"`) and `HDR Text Brightness` (float, `light_dark = true`, default `3.0`, range `1.5..=16.0`), with the same SDR `Unsupported` help note as `HDR Cursor Brightness` so profiles round-trip cleanly with iTerm2 3.7.10. |
| **Task 15** (Shell integration) | `4eb90f351`, 3.7.10beta2 installer fix, script updates | Update embedded shell integration scripts (`.bash`, `.fish`, `.zsh`, `.tcsh`, `.xonsh`, and Task 38 `.nu`) to `d47d14052`; Cancel during Internet-Free dotfile install returns to the user's shell, and restarting the installer stops an earlier in-progress install first. |
| **Task 17** (Captured Output) | 3.7.10beta2 notes | Preserve Captured Output checkmarks across window restoration; fix double-clicking a Captured Output line when its trigger command uses session variables. |
| **Task 19** (tmux Integration) | `0d9b291e5`, `6b74bfbbb` | `run_tmux_command` fails immediately if detached or if the connection ends before tmux replies, and stops after reporting `"not a tmux session"`. |
| **Task 20** (Tabs & HTML titles) | `3c658db0b` (HTML `<font color=#rrggbb>` & entities), `a016587a1` | Support `<font color=#rrggbb>` plus `&gt;`, `&quot;`, and `&#39;` in lightweight HTML tab/pane/status-bar text; session notification clicks resolve the session by ID after tab moves/closes and never focus an unrelated session when untied. |
| **Task 25** (API RPC & built-ins) | `adc5b788e`, `3c658db0b`, `327d5f8c1`, `92b1b5656`, `0466d672d`, `7837941a9`, `bf72e84bd` | Add `iterm2.escape_html(string:)` and `iterm2.move_session_beside(session:, destination:, side:)` (protocol `"1.25"` row in `api_proto::FEATURES`; keep `move_session` backwards-compatible); return `"No such tab"` from `move_tab_to_window` on unknown ID; reject negative unread counts in `set_status_bar_component_unread_count`; create Script Console entries on connection accept; update exposed setting metadata to Python module 2.33. |
| **Task 27** (AI catalog) | `365abe3e0` | Ship `OtherResources/ai-models.json` at **catalog version 7** (`d47d14052`), which includes Grok (v6) plus `GPT-6.2 Astra` (recommended OpenAI), `GPT-6.2 Sol`, `Gemini 4 Neon` (recommended Gemini), `Gemini 4 Carbon`, `Gemini 4 Hydrogen`, and `Claude Fable 5.2`. |
| **Task 29** (Claude Code & agent hooks) | `2825b1da4`, `797018cec` | Remote Claude Code status hook exits silently (status 0) when outside iTerm2/Termurion SSH Integration; local agent hooks connect without a cookie when `Allow all apps` is enabled. |
| **Task 30** (Browser sessions) | `67396d14f`, `cf5ac4e6e` | Browser session updates zoom, triggers, and Instant Replay when switching profiles, and handles deletion of its active profile without crashing. |
| **Task 31** (Triggers) | `e5b20cc63`, trigger highlight contrast fix | Keep event-based triggers (`Job Started`, etc.) out of the per-line regex scan list so TUI output never pays regex cost or trips slow-trigger warnings for event triggers; fix Add Trigger highlight contrast on colorful backgrounds; fix slow-trigger offer Help button. |
| **Task 32** (Session lifecycle, colors, arrangements) | `3e8113c81`, `289ba7d43`, `61c2ca3c1`, `4cb83604f`, `994e807bd`, `d6b55e7a6`, `3d86c8d51` | Dynamic OSC color overrides track profile switches and profile edits cleanly on reset; `XTPUSHCOLORS` / SSH color restore tolerates missing optional profile colors; suppressing the session-restart offer no longer shifts ended session text down; damaged-profile `Assign Profile` offer shows only for saved arrangements. |
| **Task 34** (Smaller UI & semantic history) | `355cb5ebf`, `01f2f5cf3`, `7030fb6f0`, `dfda4d3aa` | Disabled `Select Menu Item` binding never falls back to another item with the same title; path/URL click scanner strips trailing CJK full-width punctuation; Zed editor opens at line number with case-insensitive bundle ID match; L\*a\*b\* color conversion green/blue swap fixed. |
| **Task 55 / Workgroups** | `44d968681` | Stop polling `git status` unconditionally every 2 seconds in workgroups: pause when off-screen; poll every 2 s while agent works, every 5 s while Diff waits, and otherwise on Return, turn end, and every 30 s. |

Note on `dcdcb3f21` (`metalKeepWarmWithoutRedrawing`): Upstream added an advanced setting to avoid periodic idle GPU redraws. Termurion already skips idle redraws completely (`1.1.6` kept-scene cache and `1.1.15` 0.29% to 0.6% idle CPU across all three OSes), so like `useTaskIOMonitors`, `metalKeepWarmWithoutRedrawing` is not needed for rendering (can be omitted or listed in `Not ported` alongside legacy renderer settings).

### 1C. Window 2 (`a81a54b7..d47d14052`) Class B features

Five new Class B items landed in upstream between 2026-11-23 and 2026-11-30:

1. **Shift-click multi-tab selection and grouping (`3ce64fdd0`, size S/M):** Shift-click selects the tab range from active to clicked with a light tint; context menu offers `Add Tabs to Group` (`New Group...` or existing) and `Remove Tabs from Group`. Pairs naturally with Nested Tab Groups (Tasks 45 and 46).
2. **Tab Snooze and collapsed group attention indicator (`3c658db0b` part, size S):** Tab context menu `Snooze` (shared with the Session Status tool: dims status and suppresses attention until status changes) and attention icon on collapsed tab group chips (status dot, bell, or new output).
3. **Vertical tab bar search and sort order (`3c658db0b` search part, `fb962c884`, `cf8da29d3`, `2ee0b8dbd`, `955bfdcd4`, `f8832b2e3`, `968515251`, size M):** Search filter field at the top of the vertical tab bar plus segmented order control (`Manual`, `Status`, `Directory` with folder section chips), holding order steady while the pointer is inside the bar.
4. **Rich tab content (`3c658db0b`, `34a7c7e23`, `45b579dfa`, `01aad9fa5`, size L):** Per-window profile settings (`Show Rich Tab Content`, `Tab Content Layout`, `Tab Content Maximum Lines`, `Tab Content Lines`) and live `Rich Tab Content...` editor sheet for multi-line interpolated/HTML tab rows.
5. **Spaces in arrangements and `RestoreWindowsToSameSpaces` default flip (`f93b9bf80`, `73b4492f1`, size M):** Save desktop/Space index in arrangements (`"Reopen windows on the desktops they're on now"`) and upstream's default change of `RestoreWindowsToSameSpaces` from `false` to `true` with a one-time notice (requires owner ruling; see Open Decisions).

---

## Track 2: Cross-OS (macOS & Linux) Unix parity audit

Auditing `src/platform/unix/` and `src/bin/` against `v1.1.15` revealed two tiers of Unix `Unsupported` stubs.

### Tier 2A: Unix backends required by the upstream parity plan

Without these five Unix backends, Tasks 12, 13, 24, 25, 26, 28, 29, 31, 36, 37, and 52 to 57 compile on Unix in unit tests with fakes, but **fail at runtime on macOS and Linux** with `<feature> is not available on <OS> yet`:

| Subsystem | Current Unix stub in 1.1.15 | Blocked parity features | 1.1.16 Unix design |
|---|---|---|---|
| **1. Python API / `it2` / `cc-status` IPC & peer auth** | `src/platform/unix/ipc.rs:800` (`check_peer` -> `Err(Unsupported)`), `src/bin/cc-status.rs:12` (`#[cfg(not(windows))]` -> `Unsupported`), no standalone `it2` binary | Claude Code status hook, `OfferToResumeAgentConversations` (Task 29), `it2` local & SSH commands (Tasks 26, 37, 54), Session Note / Floating Pane / Tab Group APIs (Tasks 24, 25, 50, 51) | Listen on Termurion's private Unix domain socket (`0700` dir, `0600` socket: `~/Library/Application Support/Termurion/private/socket` on macOS, `$XDG_RUNTIME_DIR/termurion/api.sock` with data-dir fallback on Linux) using `SO_PEERCRED` (Linux) and `LOCAL_PEERPID` + `getpeereid` (macOS) to verify `uid == geteuid()` and obtain `peer_pid`; also support loopback TCP peer UID/PID lookup via `/proc/net/tcp*` + `/proc/<pid>/fd` on Linux and `proc_pidfdinfo` socket scan on macOS. Enable `src/bin/cc-status.rs` on all 3 OSes and add `src/bin/it2.rs` (shipped in all 3 release packages). |
| **2. Local `git` runner** | `src/platform/unix/gitrun.rs:13` (`SystemGitRun` -> `Unsupported("Running git")`) | Git status bar component, Workgroup local git status / Diff / Code Review, Task 55 local-vs-remote git parity | Implement `platform::unix::gitrun::SystemGitRun`: judge repo directory via `localfs`, resolve `/usr/bin/git` / `/opt/homebrew/bin/git` / local `PATH` entry (never current dir or network mount), spawn in a detached process group (`process_group(0)`, `GIT_TERMINAL_PROMPT=0`, `GIT_OPTIONAL_LOCKS=0`), enforce timeout (`killpg` on expiry) and output byte cap. |
| **3. Command-line utilities & SSH origin secret** | `src/platform/unix/utilities.rs:8`, `src/bin/termurion-utils.rs:14`, `src/platform/unix/ssh_secret.rs:11` -> all `Unsupported` | SSH profile `it2ssh` launch, `Configure SSH` env/file injection, `imgcat` Markdown (Task 36), `it2dl`/`it2ul`/`it2check`/`it2git`, Tasks 52 to 57 | Implement `termurion-utils` on Unix using `/dev/tty` with `libc::tcgetattr`/`tcsetattr` raw-mode guard instead of Win32 console handles; implement `platform::unix::utilities::ensure` creating symlinks (`imgcat`, `it2ssh`, `it2`, `it2dl`, `it2ul`, `it2check`, `it2copy`, `it2getvar`, `it2git`, `it2attention`, `it2profile`, `it2setcolor`, `it2tip`, etc.) in the app support utilities dir; implement `platform::unix::ssh_secret` over `runtime_dir()/ssh-secret.sock` (`0600`, `getpeereid`/`SO_PEERCRED` check). Include `termurion-utils`, `cc-status`, `it2`, and password adapters in `scripts/mac-bundle` and `scripts/linux-appimage`. |
| **4. Password Manager CLI runner** | `src/platform/unix/proc.rs:272` (`ProcessRunner` -> `Unsupported`) | 1Password (`op`), LastPass (`lpass`), Bitwarden (`bw`), KeePassXC, Keeper, and Task 28 (`adapters_find_tools_on_the_shell_path`) on macOS & Linux | Implement `ProcessRunner` in `src/platform/unix/proc.rs`: resolve binary via login-shell `PATH` + standard Unix locations (`/opt/homebrew/bin`, `/usr/local/bin`, `/usr/bin`), judge executable via `localfs`, pipe stdin/stdout/stderr with bounded buffers and timeout + `killpg`. |
| **5. Folder watcher (`DynamicScanner` & `ScriptsScanner`)** | `src/platform/unix/watch.rs:20` (`Dynamic Profiles is not available on <OS> yet`) | Dynamic Profiles (Task 31) and live Scripts menu updates on macOS & Linux | Implement `DynamicScanner` and `ScriptsScanner` in `src/platform/unix/watch.rs` using bounded background polling/kqueue/inotify (matching `localfs` symlink and local-filesystem rules), turning those 8 Unix test gaps green. |

### Tier 2B: Independent Cross-OS Unix parity gaps (owner scope choice)

These remaining `src/platform/unix/` stubs do not block the upstream parity tasks, and can either join 1.1.16 or ship in a dedicated cross-OS follow-up release:

| Feature | Current Unix state | Complexity | Notes |
|---|---|---|---|
| **Coprocesses** (`src/platform/unix/coproc.rs`) | `Unsupported` | S | Pipe-backed child process (`sh -c` in own process group, non-blocking read/write threads, bounded ring buffer). Closes 2 Unix test gaps. |
| **Python API script launcher & `uv` runtime** (`src/platform/unix/proc.rs:220`, `provision.rs`) | `Unsupported` | M | POSIX `ScriptProcess` (`process_group(0)` + `killpg` replacing Win32 Job Objects) + Unix venv layout (`bin/python` instead of `Scripts\python.exe`). Unlocks `Scripts > Manage` on macOS and Linux. |
| **Move to Trash & Open for Edit** (`shellfs.rs`, `files.rs:151`) | `Unsupported` | S | macOS `NSFileManager::trashItemAtURL` / `NSWorkspace::openURLs`, Linux XDG `~/.local/share/Trash` (`gio trash` or spec write) / `xdg-open`. |
| **`DisableAppNap`** (`shell_extras.rs:25`) | `Unsupported` | XS | macOS `NSProcessInfo::beginActivityWithOptions(NSActivityUserInitiatedAllowingIdleSystemSleep)`; no-op / `n/a` on Linux. |
| **`HotKey Window Dock Click Action`** (`01-profile-settings.md` L306) | Disabled in UI (from Windows M7e) | XS | Enable on macOS where `applicationShouldHandleReopen` already fires on Dock click (`src/platform/macos/`). |
| **Printing** (`src/platform/unix/print.rs`) | `Unsupported` | M | Render text rows to HTML/PDF and invoke macOS `NSPrintOperation` or Linux `lp` / print portal. |
| **Virtual desktops / Spaces** (`src/platform/unix/desktops.rs`) | `Unsupported` | M | X11 `_NET_WM_DESKTOP` / `_NET_CURRENT_DESKTOP`; Wayland has no protocol (explicit Wayland `Unsupported` reason); macOS `CGWindow` Space query (public APIs cannot move windows across Spaces without private SkyLight symbols). |
| **Bonjour discovery** (`src/platform/unix/mdns.rs`) | `Unsupported` | M | macOS `dns_sd.h` (`DNSServiceBrowse` in `libSystem`), Linux Avahi D-Bus (`zbus` already in tree). |
| **Browser pane** (`src/platform/unix/browser.rs`) | `Unsupported` (WebView2 is Windows-only) | XL | Kept as `Browser is not available on <OS> yet` on macOS and Linux per `2026-11-24` plan constraint (adding `WKWebView` + `WebKitGTK` parity across 8 browser milestones would be a standalone multi-release project). |

---

## Track 3: Reconciling with Termurion 1.1.12 through 1.1.15 architecture

Four architectural changes landed between 1.1.12 and 1.1.15 after the 2026-11-24 plan was written. Every 1.1.16 task must obey these invariants:

### 3.1 Single persistent parse thread (`1.1.13`, `src/app/parse_thread.rs`) vs Task 44

The 2026-11-24 plan's Task 44 assumed Termurion parsed each session on its own thread. In 1.1.13 (`9a949d86`), Termurion moved to **one persistent background parse thread** rotating across adopted plain panes (`ScreenCell` locked for one `PARSE_SLICE` at a time), achieving 122 MB/s flood throughput on macOS and 224 MB/s on Windows with zero multi-parser lock contention.

**1.1.16 design for Task 44:**
- **Do not spawn multiple concurrent parser threads.** Keep the single `parse_thread` architecture so 1.1.13 flood throughput and `ScreenCell` lock rules never regress.
- Implement `exec_permits` as a **weighted slice scheduler** shared by `parse_thread` and `App::pump_panes`:
  - `LimitSessionsProcessingOutput` (Advanced > Experimental, bool, default `true`): when `true` and more than one session has pending unread output, visible sessions receive `VisibleSessionExecutionWeight` (default `4`) slices of `TokenExecutionTimeSlice` (default `0.005` s = 5 ms) per `1` slice for hidden background sessions. When only one session has unread output, it runs unbilled with no extra lock or wakeup overhead.
  - Store and display `MaximumConcurrentTokenExecutions` (int, default `0`) and `MaximumConcurrentTokenExecutionsAutomatic` in General > Magic for full settings and Python API compatibility, with help text noting that Termurion's dedicated parser thread processes output in weighted time slices.

### 3.2 Watched-root subtree `jobwatch` (`1.1.15`, `src/jobwatch.rs`) vs Task 60

In 1.1.15 (`18752076`), `jobwatch::snapshot_trees` switched from scanning every OS process to `proc_table::rows_under(roots)` on Linux and macOS, cutting `jobwatch` CPU by 58x to 87x. A local `tmux -CC` server's pane shells are children of the `tmux` server daemon PID, **not** descendants of the `tmux -CC` gateway client shell PID.

**1.1.16 design for Task 60:**
- When `tmux -CC` attaches to a local tmux server, include each open tmux pane's reported `#{pane_pid}` in the `roots` slice passed to `jobwatch` (`Watcher` / `proc_table::rows_under(roots)`).
- That gives `Jobs` toolbelt, tab job titles, and workgroup job tracking full visibility into local tmux pane subtrees while keeping `rows_under`'s `<0.1%` CPU cost intact.

### 3.3 Native Metal on macOS (`1.1.12`) and kept-scene cache (`1.1.6` / `1.1.15`)

- Since 1.1.12, Windows and Linux render through `src/render_wgpu.rs` while macOS renders through native Metal (`src/render_metal.rs`, `IOSurface` + `CALayer`).
- Every new terminal visual feature (Task 4 cropped image placeholders, Task 8 smooth block cursor and cursor-over-ligature split, Task 16 styled fold summary, Task 36 `md_render` inline documents, Task 43 Control-Tab switcher thumbnail, Task 45 Minimal nested tab group chips, Task 47 Floating Panes over splits) **must emit into the shared `Frame` / CPU draw-list (`src/scene.rs`, `src/render.rs`) or `egui` overlay** so `render_wgpu` and `render_metal` stay pixel-identical without duplicating backend shader logic.
- Any overlay state change (`tab_switcher`, `floating` panes, `note_ui`, `quick_look_hover`, `flow_monitor`) must call `gpu.scene.invalidate()` (enforced by the source-scan test `effects_menus_and_shows_invalidate_the_kept_frame` in `src/app/mod.rs:9984`).
- Every new per-window field on `App` (`lock_location`, `tab_switcher`, multi-tab selection range, etc.) must be listed in `App::swap_live`.

### 3.4 Mandatory repository gates (`localfs`, `cfg-audit`, `ui_labels`, public-repo scan)

1. **`localfs` path judge (`src/localfs.rs`):** Every new filesystem touch (`bell_sound` folder scan, `sigarchive` password export/import, `claude_code` symlink-preserving `settings.json` edit, `unix::gitrun`, `unix::watch`, `unix::utilities`) must go through `localfs` (never raw `std::fs` outside `localfs::OWN`, enforced by `every_path_probe_goes_through_the_judge`).
2. **`scripts/cfg-audit`:** Zero `#[cfg(windows)]` or `#[cfg(not(windows))]` outside `src/platform/`, `src/lib.rs`, `src/bin/`, `build.rs`, `Cargo.toml`, and `*_win.rs`. Use `crate::platform` traits/constants in shared modules.
3. **Exact iTerm2 wording:** Copy every label, menu title, tooltip, and error string verbatim from `target/iterm2-upstream` at `d47d14052` (`xcstrings/Localizable.xcstrings`, `.xib` / `.xcstrings` catalogs, `iTermAdvancedSettingsModel.m`), substituting `"Termurion"` for user-facing `"iTerm2"` per project convention.
4. **Performance gate (`scripts/draw-bench*`):** Re-run flood and idle benchmarks on macOS, Linux, and Windows after touching `screen.rs`, `scene.rs`, `parse_thread.rs`, or `jobwatch.rs` to verify zero regression from 1.1.15 numbers.

---

## Track 4: Fork-point parity inventory (`docs/parity/01..03`) cleanup

As part of 1.1.16 documentation, update `docs/parity/00-roadmap.md` and `01..03` to reflect reality across all three OSes:

1. **Promote 10 stale `partial` rows and 1 `missing` row to `have`:**
   - `03-features-and-menus.md` L471 & L869 (`it2setcolor`): badge color support landed in TWEAKS 4 (`62f70f5`).
   - `01-profile-settings.md` L184-189, `02-global-settings.md` L209 & L262, `03-features-and-menus.md` L160-161 (window transparency and blur): verified across DirectComposition on Windows, Metal on macOS, and premultiplied alpha on Linux (`Blur Radius` keeps its OS note on Windows acrylic).
   - `03-features-and-menus.md` L481 (`it2cli` -> `have` once `src/bin/it2.rs` + Tasks 26, 29, 54 land).
2. **Update 7 `partial` rows expanded by 1.1.16:**
   - `01` L41 (`Configure SSH`), `01` L42 (`Load shell integration automatically` with `tcsh` + `nu` + Unix local shells), `02` L491 (`QuickLook` hover + engine), `03` L419 (`Kitty graphics`), `03` L425 (`Kitty drag-and-drop`), `03` L478 & L871 (`it2ssh` v2 framer + flow control).
3. **Keep documented rulings explicit on remaining `partial` / `missing` rows:**
   - `-suite` isolated instances (not planned, ruling m13v1), online `AIModelUpdatesEnabled` / `AiModelCatalogURL` (bundled catalog only, ruling m12a-6), `HDR Cursor` / `HDR Text` / `AllowHDR` / `P3` (SDR surface, round-trip keys kept), `Block mark / Button mark` (dedicated Composer/AI UI, ruling m13y2-10), `StealFocus` (always prompts), `OpenURL` (web/mail schemes only).

---

## Execution waves

The work organizes into cleanly ordered waves so every commit leaves `main` green and releasable:

- **Wave 0: Security hardening & Tier 2A Unix foundations (8 tasks)**
  1. Title report shell-metacharacter stripping (`c2a008e09`), kitty/DnD reply audit (`49356d906`), and API WebSocket frame/path hardening (`95f2d15a9`, `baf749d79`, `9f9f82d70`).
  2. Unix Python API socket + peer auth (`platform::unix::ipc`), `cc-status` on Unix, and standalone `it2` binary on all 3 OSes.
  3. Unix `SystemGitRun` (`platform::unix::gitrun`) with process-group timeout and `localfs` check.
  4. Unix `termurion-utils` (`/dev/tty` reader), `utilities::ensure` symlinks, `ssh_secret` Unix socket, and macOS/Linux bundle packaging updates.
  5. Unix `ProcessRunner` (`platform::unix::proc`) for password manager CLIs and Unix `DynamicScanner`/`ScriptsScanner` (`platform::unix::watch`).
- **Wave 1: Upstream Class A parity (`64791fc..d47d14052`, Tasks 1 to 34 updated)**
  - Emulation, rectangle ops (`86296f248` DCH/ICH/ECH fix), Bidi BDSM/SCP + mouse/sync-update fixes, inline/kitty image sizing & chunk/history fixes, skin-tone emoji cells, leftover mode 2031/key-reporting offers, input/IME/pointer fixes, cursor animation input window & ligature split, `HDR Cursor Brightness` + `HDR Text` / `HDR Text Brightness`, profile `Bell Sound`, OSC 9;4 progress timeout & paused spinner, Session Status (`Show status on tabs`, `done`/`error`, user colors, `OSC 7501` Program Status Protocol), Shell Integration (`tcsh`, right-prompt marks, `d47d14052` scripts), Find/folds/Command Info, tmux protocol & session fixes, Tabs (`Rename Tab...`, batch close prompts, `<font color>` HTML titles), `Window > Lock Location`, `Show Clippings` chord + `Set Character Encoding` action 78, Focus Follows Mouse rework, Session Note API, API RPCs (`browser_eval_js`, context submenus, `escape_html`, `move_session_beside`), `it2 session list --format` & `delete-clipping`, AI catalog v7 with Grok/GPT-6.2/Gemini 4/Fable 5.2 & key choices, Password Manager `.iterm2passwords` AES-256-GCM export/import, Claude Code conversation resume & `handle-agent-hook`, Browser `Show Toolbar` & profile-switch fixes (Windows), Triggers (`e5b20cc63` event-trigger separation) & Dynamic Profiles, Session lifecycle/archive/color-reset fixes, AI Chat/Cockpit/Codecierge fixes, and smaller UI/semantic-history fixes.
- **Wave 2: Upstream Class B features (`64791fc..d47d14052`, Tasks 35 to 60 + 3.7.10beta2 tab features)**
  - Small/Medium: Code Review model picker, `imgcat` Markdown rendering, Workgroup variable browser, Nushell integration + `HoldScreenDuringPromptRepaint`, `workingSessionCount`/`waitingSessionCount` + Menu bar item, Quick Look on hover (+ WebView2 engine on Windows), Control-Tab switcher, Output-fairness weighted slices on `parse_thread`, Nested tab groups (1 level deep), Shift-click multi-tab selection & grouping, Tab Snooze & collapsed group attention icon, Vertical tab bar search & sort order, Rich tab content.
  - Large: Floating Panes (model, mouse/docking, menus/key action 77, tmux & API), SSH Integration v2 (`framer.py` credit flow control, flow monitor, remote `it2` + per-host permissions, remote git/jobs/Claude Code/workgroup peers, pipelined 4 KiB transfers + `Include`/`Match`, `it2ssh` exit/restore), and tmux Workgroups (server `@iterm2_*` persistence, peer switching/detach, `jobwatch` tmux pane root PID registration, protocol `"1.25"`).
- **Wave 3 (optional, per owner ruling): Tier 2B Unix desktop completions & parity docs refresh**
  - Coprocesses, Python API script launcher + `uv` venv, Move to Trash / Open for Edit, `DisableAppNap` / `HotKey Window Dock Click Action` on macOS, Printing, Spaces/desktops, Bonjour, plus updating `docs/parity/00..03`, `docs/port/unix-test-gaps.md`, `docs/FIXES.md`, and `docs/ROADMAP.md`.

---

## Verification plan

1. **Automated test suites on all three OSes:**
   - Linux: `scripts/check-unix --linux-only --test` (zero new failures beyond baseline; Dynamic Profiles and updated Unix modules reduce baseline failure count).
   - macOS: `scripts/check-unix --mac-only --test` on the macOS build VM.
   - Windows: `scripts/win-check` (0 errors) and `scripts/xt test --lib -- --test-threads=1`.
2. **Repository & security invariants:**
   - `scripts/cfg-audit` exits 0.
   - `localfs::tests::every_path_probe_goes_through_the_judge` passes on all 3 OSes.
   - `api_proto::tests::advertised_version_has_every_feature` verifies no protocol version is advertised ahead of its features.
   - `sigarchive` decrypts upstream `ModernTests/SIGArchiveEncryptionTests.swift` `.iterm2passwords` test vectors byte-for-byte.
3. **Live GUI & integration checks:**
   - `scripts/unix-gui-check` all scenarios on Linux (Xvfb + Wayland weston).
   - Live `it2`, `cc-status`, `imgcat` Markdown, `it2ssh` flow control + `Ctrl+C` under `yes` flood, and `tmux -CC` zoomed attach + workgroup detach/reattach across Linux, macOS, and Windows.
4. **Performance regression check:**
   - Run `scripts/draw-bench` (macOS), `scripts/draw-bench-linux`, and `scripts/draw-bench-win.ps1` (`idle`, `claude`, `flood`, plain and Lightning) before cutting the release to verify 1.1.15 CPU and throughput numbers hold.

---

## Open decisions for the owner

Every item below changes scope or visible app behavior and waits for the owner's call before code starts:

1. **Release slicing (phased vs single 1.1.16 release):**
   - **Option A (Recommended, matches the two Release Checkpoints in the 2026-11-24 plan):** Ship **1.1.16** with Wave 0 (security + Tier 2A Unix parity foundations so API, `it2`, `cc-status`, `git`, utilities, `it2ssh`, password CLIs, and Dynamic Profiles work on macOS and Linux) + Wave 1 (all Class A upstream parity through 2026-11-30, AI catalog v7, Password Manager export/import, OSC 7501, Bell Sound, Lock Location, Claude Code resume, API 1.20 + `escape_html` + `move_session_beside`). Then ship **1.1.17** with Wave 2 (the Class B features: Floating Panes, SSH Integration 2.0 flow control, tmux Workgroups, Nested Tab Groups, Control-Tab switcher, Quick Look hover, Menu bar item, Rich Tab Content, Vertical Tab Search/Sort, API 1.25).
   - **Option B:** Hold the release until Waves 0, 1, and 2 are all complete, and ship everything together as one large **1.1.16**.
2. **New 3.7.10beta2 Class B tab features (2026-11-24 to 2026-11-30):**
   - Should the three new tab features added upstream this past week (**Shift-click multi-tab grouping**, **Vertical tab bar search + Status/Directory sort**, and **Rich tab content + Tab Snooze**) be included in Wave 2 alongside Nested Tab Groups and Control-Tab Switcher?
3. **`RestoreWindowsToSameSpaces` default flip (`73b4492f1`):**
   - Upstream changed `"Restore windows to same Spaces"` from default `off` to default `on` on 2026-11-26 (with a one-time notice when a restored window lands on another desktop). Because this changes startup behavior on Windows (and Unix desktops once wired), should Termurion flip the default to `on` with upstream's notice, or keep default `off`?
4. **Unix cross-OS parity scope (Tier 2A + Tier 2B):**
   - Confirm **Tier 2A** (Unix Python API/`it2`/`cc-status`, local `git` runner, `termurion-utils`/`it2ssh`/origin-secret, password CLI runner, Dynamic Profiles watcher) is in scope so macOS and Linux have real parity on those features instead of `Unsupported` stubs.
   - Which **Tier 2B** Unix items, if any, do you also want pulled in now: **Coprocesses**, **Python API script launching (`uv` venv)**, **Move to Trash / Open for Edit**, **`DisableAppNap` + `HotKey Window Dock Click Action` on macOS**, **Printing**, **Spaces/Virtual Desktops**, **Bonjour**? (Browser pane stays Windows WebView2 only unless you say otherwise.)
5. **Output-fairness design on 1.1.13's parse thread (Task 44):**
   - Confirm keeping 1.1.13's single persistent `parse_thread` (so flood speed stays at 122 to 224 MB/s with zero lock contention) and implementing `LimitSessionsProcessingOutput`, `VisibleSessionExecutionWeight` (4x), and `TokenExecutionTimeSlice` (5 ms) as weighted time-slice scheduling on that thread rather than spawning a multi-thread parser pool.
