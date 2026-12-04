# Termurion 1.1.18 scope and parity design

Date: 2026-12-03. Status: scope and design saved; implementation held until owner says go. Base release: Termurion 1.1.17 (Windows UI hang hotfix on top of 1.1.16 `4eaa332b`, upstream iTerm2 parity through `d47d14052`). Target platforms: Windows, macOS, and Linux.

## Intent

Close every remaining functional, cross-OS, and upstream iTerm2 parity deficit in one structured, wave-based design for Termurion 1.1.18:

1. Upstream Wave 2 Class B features (Tasks 35 to 60 from the 2026-11-24 parity plan plus the 3.7.10beta2 tab features, raising the Python API protocol from `"1.20"` to `"1.25"`).
2. Post-`d47d14052` Window 3 upstream iTerm2 changes (`d47d14052..c9b64756b`) plus the minor leftovers from 1.1.16.
3. Remaining Unix Tier 2B platform backends (shared Unix HTTP, Python/`uv` script runtime and launcher, Printing, Spaces/Virtual Desktops, Bonjour discovery, Unix Conductor path-judge fixes, and Unix text normalization/code pages).
4. Native browser panes on macOS (`WKWebView`) and Linux (`WebKitGTK`) alongside Windows (`WebView2`).
5. True HDR and Display P3 wide-gamut rendering across `render_metal` (macOS) and `render_wgpu` (Windows and Linux).
6. Bundled password manager adapters (`KeePassXC`, `Bitwarden`, `Keeper`) on macOS and Linux alongside Windows.
7. Long-standing parity exclusions: `-suite` isolated instances and live online AI model catalog updates (`AIModelUpdatesEnabled` / `AiModelCatalogURL`).

## Goals, non-goals, and anti-goals

### Goals
- Reach full cross-OS feature parity across Windows, macOS, and Linux for all Wave 2 features, Browser panes, Python scripts, Printing, Bonjour, Password Manager adapters, HDR/P3, `-suite`, and online AI catalog updates.
- Keep `main` green and releasable after every wave, with automated tests on all three OSes.
- Match iTerm2 wording, defaults, and protocol versions (`"1.25"`) faithfully unless a documented security rule overrides them.

### Non-goals
- Re-implementing iTerm2's `Block mark` / `Button mark` inline grid widgets (Termurion intentionally renders AI chat and Composer actions in its own UI, ruling m13y2-10).
- Bypassing Termurion's security boundaries (`StealFocus` always prompts; `OpenURL` allows web/mail schemes only; `localfs` refuses unjudged network/UNC probes; untrusted escape sequences stay gated).
- Supporting Wayland client-driven window-to-workspace moves or monitor-change events where no Wayland protocol exists (report explicit Wayland unavailability rather than guessing).

### Anti-goals
- **No performance regression:** Never degrade 1.1.16 idle CPU, streaming CPU, or flood throughput on any OS (`parse_thread`, `ReadSessionOutputInApp`, subtree `jobwatch`, native Metal, kept-scene cache, effect pacing). When HDR/P3 is disabled, keep the zero-overhead SDR surface path intact.
- **No GTK lock-in on the main Linux binary:** Do not link GTK directly into the main `termurion` Linux binary or run a GTK main loop inside winit. Linux WebKitGTK runs through an isolated helper process (`termurion-web-gtk`) so systems without WebKitGTK still launch cleanly and AppImage dependencies stay minimal.
- **No raw Chromium CDP leakage across engines:** Do not emulate CDP JSON over WKWebView or WebKitGTK. Refactor `browser_world.rs` and `browser_scripts_app.rs` onto semantic `WebView` operations first.

## Standing constraints

1. **`localfs` path judge (`src/localfs.rs`):** Every filesystem access goes through `localfs` (enforced by `every_path_probe_goes_through_the_judge`).
2. **`scripts/cfg-audit`:** Zero `#[cfg(windows)]` or `#[cfg(not(windows))]` outside `src/platform/`, `src/lib.rs`, `src/bin/`, `build.rs`, `Cargo.toml`, and `*_win.rs`.
3. **Exact iTerm2 wording:** Copy labels, menu titles, tooltips, and errors from `target/iterm2-upstream` (substituting `"Termurion"` for `"iTerm2"`).
4. **Shared scene draw list:** Visual features emit into `src/scene.rs` / `src/render.rs` or `egui` overlays so `render_wgpu` and `render_metal` stay consistent. New overlays call `gpu.scene.invalidate()`, and new per-window `App` fields are listed in `App::swap_live`.
5. **Performance gate:** Run `scripts/draw-bench` (macOS), `scripts/draw-bench-linux`, and `scripts/draw-bench-win.ps1` after touching rendering, parsing, or process watchers.
6. **Public-repo hygiene:** No private hostnames, personal usernames, or AI attribution trailers in code, docs, or commits.

---

## Track 1: Upstream Wave 2 Class B features (Tasks 35 to 60 + 3.7.10beta2)

Carries forward the approved Wave 2 scope from `docs/superpowers/specs/2026-11-30-iterm2-parity-1.1.16-design.md` and `docs/superpowers/plans/2026-11-24-iterm2-upstream-parity.md`:

- **Small and medium Class B features (Tasks 35 to 44):**
  - Task 35: Code Review model picker.
  - Task 36: `imgcat` Markdown rendering.
  - Task 37: Workgroup variable browser (works across all 3 OSes once Track 4 lands).
  - Task 38: Nushell (`nu`) shell integration + `HoldScreenDuringPromptRepaint` + local Unix auto-injection parity.
  - Task 39 & 40: `workingSessionCount` / `waitingSessionCount` variables and Menu bar item.
  - Task 41 & 42: Quick Look on hover (all OSes) + browser-engine Quick Look popover (all OSes once Track 4 lands).
  - Task 43: Control-Tab switcher with thumbnail preview.
  - Task 44: Output-fairness weighted slices on the existing single persistent `parse_thread` (`LimitSessionsProcessingOutput`, `VisibleSessionExecutionWeight` 4:1 over 5 ms `TokenExecutionTimeSlice`; unbilled single-session fast path; store `MaximumConcurrentTokenExecutions*` for settings/API parity).
- **Tab bar and switcher suite (Tasks 45, 46 + 3.7.10beta2 + `99efdd29c`):**
  - Nested tab groups (1 level deep: model, drawing, menus, drag/drop, API `1.24`).
  - Shift-click multi-tab selection and grouping (`3ce64fdd0`).
  - Tab Snooze (indefinite plus timed snooze from Window 3 commit `99efdd29c`: 15m, 30m, 1h, 2h, 4h, custom duration, persisted with arrangement) and collapsed group attention indicator.
  - Vertical tab bar search field and segmented sort order (`Manual`, `Status`, `Directory`, frozen while pointer is inside the bar).
  - Rich multi-line tab content settings and live editor sheet.
- **Floating Panes (Tasks 47 to 51):**
  - Floating pane model, layout over splits, mouse move/resize/docking, menus, key action 77, pointer action, tmux 3.8 split-window attach pinning, and Python API RPCs (`1.21` to `1.23`).
- **SSH Integration v2 (Tasks 52 to 57):**
  - `framer.py` credit flow control, flow control monitor UI, remote `it2` with per-host permissions, remote git/jobs/Claude Code/workgroup peers (including throttled workgroup `git status` polling `44d968681`), pipelined 4 KiB transfers + `Include`/`Match` SSH config support, and `it2ssh` exit/restore.
- **tmux Workgroups & API 1.25 (Tasks 58 to 60):**
  - Server `@iterm2_*` persistence, peer switching/detach/close, registering local tmux pane `#{pane_pid}` roots into `jobwatch::Watcher` (`proc_table::rows_under(roots)`), and advancing `api_proto` advertised version from `"1.20"` to `"1.25"` once every feature in `1.21..=1.25` is verified.

---

## Track 2: Window 3 upstream changes (`d47d14052..c9b64756b`) and 1.1.16 leftovers

### 2A. Window 3 upstream commits to port

Triage of the 81 commits in `d47d14052..origin/master` excludes 35 ObjC-to-Swift migrations, 3 iOS companion commits, and 13 internal Xcode/QA harness commits, leaving:

1. **Timed Tab Snooze (`99efdd29c`):** Fold directly into Track 1 Tab Snooze.
2. **Terminal emulation and graphics fixes:**
   - `4732bf5a9` and `82cae22e5`: Kitty graphics placement errors, chunks, `q=` values, and transmit/put replies.
   - `d7bb3e289`: Pending-wrap alignment with kitty for `IL`, `DL`, `SU 0`, and `ED 0`.
   - `b3e5c69d8` (superseding `a4638c79e`): Pending wrap across `EL`/`ED`/`DECSED`. Re-check `target/iterm2-upstream` at implementation start because upstream flipped this behavior twice on 2026-11-30; match whatever upstream settled on.
   - `2045e2c1f`: Clamp cursor to last column when positioned past the right edge (`CUP`/`HVP`/`CHA`/`HPA`).
   - `3464634bd`: Treat count `0` as `1` in counted CSI sequences (except `CSI 0 T`).
3. **UI, scripting, composer, and browser fixes:**
   - `0384a031f`: Expression completion inside `\(` within a function-call string argument.
   - `1e8de9559`: Keep Auto Composer unsent text when the shell redraws its prompt.
   - `660b04a08`: `IntRange` subtraction overlap fix (affects tmux layout height math).
   - `e9b01d0c3`: Flush WebSocket close frame and shut down socket so scripting API clients receive EOF on server close.
   - `a4358d281`: Fix duplicate `"as"` typo in Annotate trigger description.
   - `70eda5ff7` and `5e52f2098`: Compare browser zoom exactly with `< 0.0005` tolerance in font-table equality.
   - `3f8800ded`: Browser onboarding profile switch follows the new profile (`setProfile:preservingName:`).
   - `3174c15e3`: Highlight matched characters on the original string in Open Quickly when lowercasing changes string length (such as `U+0130`).
   - `23fca5ebe`: Open `file:` links carrying GitHub-style line fragments (`#L10`, `#L10-L20`, `#L10:5`, `#L10C5`) at that line and column.
4. **Rendering performance evaluations (benchmark before adopting):**
   - `37887e791`: Batch contiguous aligned Kitty Unicode placeholders into merged textured quads in `src/scene.rs` (benefits both Metal and wgpu).
   - `92ff4591a` and `a3b073c5f`: Audit tab-bar layout caching and zero-copy visible-row scans in `src/scene.rs`; adopt only changes that measurably improve `draw-bench`. (`6d42c607b` legacy view teardown is macOS ObjC-only and does not apply.)

### 2B. 1.1.16 leftover gaps and parked cleanups

- **Web menu parity:** Port the 5 missing Web menu commands (`Open Location`, `Back`, `Forward`, `Reload`, `History`) and toggle Web menu visibility dynamically per focused session (matching upstream `MainMenuMangler`) instead of keeping it visible on terminal panes.
- **FFM Including Subviews:** Add upstream freeze/rebaseline after a layout change under a resting pointer so resizes/splits do not steal focus unexpectedly.
- **tmux detach polish:** Restore `modifyOtherKeys` cleanly on tmux `-CC` detach. (tmux 3.9 by-name keys / `pane_key_mode` stay deferred until tmux 3.9 exists upstream.)
- **Parked 1.1.16 cleanups:** Regenerate `schema/ui_labels.toml` against the pinned upstream xib (`m6`), call `inotify_rm_watch` on `IN_MOVE_SELF` in `src/platform/unix/watch.rs`, and run the locality check before opening the wake pipe in `WakeState::new()`.

---

## Track 3: Unix Tier 2B completions and test-gap closure

### 3.1 Shared Unix HTTP client (`src/platform/unix/http.rs`)

Three tracks depend on a real Unix HTTP/HTTPS backend (`uv` downloads in Track 3.2, `iterm2-keeper-adapter` in Track 6, and online AI model catalog updates in Track 7.2). Today `src/platform/unix/http.rs` is an `Unsupported` stub while Windows uses WinHTTP (`src/platform/windows/http.rs`).

- **Design (builder call):** Implement `src/platform/unix/http.rs` using a minimal pure-Rust or native-TLS HTTP client (`ureq` with OS certificate verification via `rustls-platform-verifier` or `native-tls`, supporting blocking GET/POST, streaming responses, timeouts, proxy env vars, redirect caps, response byte caps, and HTTPS-only enforcement where required). Keep zero background async runtime overhead.
- Reuse this backend for `RealRunner::download`, `pwm_keeper::Http`, and `ai_catalog` updates on macOS and Linux.

### 3.2 Python API script launcher and `uv` provisioning on macOS and Linux

- **`src/script_runtime.rs` & `src/script_provision.rs`:** Replace hardcoded Windows paths with `crate::platform` layout helpers:
  - `uv` executable: `bin/uv.exe` (Windows) vs `bin/uv` (Unix).
  - Venv Python: `Scripts/python.exe` (Windows) vs `bin/python` (Unix).
  - `certifi` path: `Lib/site-packages/certifi/cacert.pem` (Windows) vs `lib/pythonX.Y/site-packages/certifi/cacert.pem` (resolved dynamically under `venv/lib/` on Unix).
  - Pin official Astral `uv` release URLs and SHA-256 checksums for `aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-unknown-linux-gnu` (or musl), and `aarch64-unknown-linux-gnu` (`.tar.gz` extracted via existing `tar` + `flate2` crates instead of shelling out to `tar.exe`).
- **`src/platform/unix/provision.rs` & `src/platform/unix/proc.rs`:**
  - Implement `RealRunner` (`run`, `download`, `sha256`, `extract` via `flate2`+`tar` with symlink/traversal refusal, atomic `rename`, `write`, `list_dirs`, and `system_tool` resolving `/usr/bin/tar` or in-process `tar` crate).
  - Implement `Provisioner` background worker thread on Unix matching Windows state transitions.
  - Implement `ScriptProcess` + `KillJob` in `src/platform/unix/proc.rs` using `process_group(0)` (`setsid`/`setpgid`) + `kill(-pgid, SIGTERM/SIGKILL)` on drop (matching the `waitid(WNOWAIT)` pattern established in `unix/coproc.rs`).
- **`src/platform/unix/trust.rs`:** Verify iTerm2 `SIGArchive` X.509 DER chains and RSA-SHA256 signatures (matching `src/sigarchive.rs`) against the OS trust store (`Security.framework` `SecTrustEvaluateWithError` on macOS, `rustls-webpki`/OpenSSL + system CAs on Linux), rejecting unsigned or untrusted `.its` archives identically to Windows in `verify_its_file` (`src/app/scripts_app.rs:790-793`).
- **Expected test impact:** Unblocks the 33 Unix test gaps in `scripts`, `script_provision`, `script_runtime`, `script_archive`, `script_launch`, `settings_export_ui`, and `extract`.

### 3.3 Printing (`src/platform/unix/print.rs`)

- Preserve `src/print.rs` pure layout engine (`What`, `Layout`, `rows`, `text_rows`, `black_and_white`).
- **macOS:** Implement `Setup` wrapping `NSPrintInfo`, `page_setup` opening `NSPageLayout`, and `print` rendering the laid-out styled rows into an offscreen/attributed view passed to `NSPrintOperation`.
- **Linux:** Render the laid-out rows to a clean monochrome or color PDF (small pure-Rust PDF page writer over embedded text/paths, zero GTK dependency), and submit via XDG Desktop Portal `org.freedesktop.portal.Print` over existing `zbus` (showing the desktop print dialog) with fallback to `/usr/bin/lp` when no portal is available. Store `Setup` paper/margin/orientation fields in memory and persist them cleanly.

### 3.4 Spaces / Virtual Desktops (`src/platform/unix/desktops.rs`)

- **Model (`src/desktops.rs`):** Keep `DesktopId` backward-compatible with Windows `u128` GUIDs in existing saved arrangements, while supporting integer desktop indices on X11 and macOS Space IDs (mapped deterministically into `DesktopId` or a tagged enum serialized cleanly under `STATE_KEY` / `RESTORE_KEY`).
- **Linux X11:** Implement `Manager` via existing `x11rb` using EWMH `_NET_NUMBER_OF_DESKTOPS`, `_NET_CURRENT_DESKTOP`, `_NET_WM_DESKTOP`, and `_NET_DESKTOP_NAMES`, sending `_NET_WM_DESKTOP` client messages for `move_window`.
- **Linux Wayland:** Return an explicit Wayland refusal (`"Virtual desktop placement is not available on Wayland"`) when running under Wayland, since no standard Wayland client protocol exposes workspace moves.
- **macOS (owner ruling):** Use public AppKit APIs only (never link private SkyLight/CGS symbols). Support `on_current` via `NSWindow::isOnActiveSpace` and `All Spaces` window pinning via `NSWindowCollectionBehavior` (`MoveToActiveSpace` / `CanJoinAllSpaces`). Keep per-Space ID restore (`RestoreWindowsToSameSpaces` to a specific saved Space) marked unsupported on macOS with an explicit notice in `src/desktops.rs` / `src/app/desktops_ui.rs`.

### 3.5 Bonjour discovery (`src/platform/unix/mdns.rs`)

- Reuse `src/bonjour.rs` sanitization, `SERVICES`, `Event`, and `profile_for`.
- **macOS:** Call system `dns_sd.h` (`DNSServiceBrowse`, `DNSServiceResolve`, `DNSServiceProcessResult`, `DNSServiceRefDeallocate`) dynamically from `libSystem.B.dylib` on a dedicated worker thread using `poll()` + wake pipe, matching `Browser::start(Notify)` and `try_event()`.
- **Linux:** Talk to Avahi over the system D-Bus (`org.freedesktop.Avahi.Server2`, `ServiceBrowser`, `ServiceResolver`) using existing `zbus`. When `avahi-daemon` is not running, report a clean, specific unavailable error without stalling startup.

### 3.6 Unix Conductor / Files to Copy & text encoding / normalization

- **Conductor & `ssh_inject` (4 Unix test gaps):**
  - Update `src/prompted.rs:135-138` (`local_path_ok`) to delegate absolute-local-path syntax to `crate::platform::paths` (drive letter on Windows, leading `/` on Unix, refusing NULs and network mounts via `localfs`).
  - Update `src/netpath.rs:467-469` (`local_chain`) so Unix paths walk from `/` without indexing byte 0 as a Windows drive letter.
- **Unicode normalization & code pages (10 Unix test gaps):**
  - Implement `normalize_system` on Unix in `src/encoding.rs:503` using the already-bundled `unicode-normalization` crate (`nfc()` / `nfd()`), closing all 6 normalization tests.
  - Replace `NoCodePage` on Unix (`src/encoding.rs:419-447`) with a real `CodePage` implementation (via `encoding_rs` or compact lookup tables covering iTerm2's supported legacy encodings: ISO-8859-*, Windows-125x, Shift_JIS, EUC-JP, EUC-KR, GB18030, Big5, KOI8-R, MacRoman), closing the 4 code-page tests and making `Set Character Encoding` work identically on macOS and Linux.

---

## Track 4: Cross-OS Browser panes (macOS `WKWebView` + Linux `WebKitGTK`)

This is the largest single track in 1.1.18 and is staged in three independent sub-phases so Windows never regresses while macOS and Linux come online.

### Phase 4A: Semantic `WebView` bridge (engine-neutral refactor)

Today `src/browser_world.rs` and `src/app/browser_scripts_app.rs` issue raw Chromium DevTools Protocol (CDP) JSON through `WebView::devtools_call` / `devtools_call_for_session` / `devtools_subscribe`. Neither `WKWebView` nor `WebKitGTK` speaks CDP.

Refactor `src/webhost.rs`, `src/browser_world.rs`, and `src/app/browser_scripts_app.rs` so all engine-facing operations go through explicit semantic methods on `WebView`:
- **Isolated world lifecycle:** `install_world_script(world, source, all_frames)`, `eval_in_world(world, frame_id, script, reply_id)`, `post_world_message` -> unified `webhost::Event::WorldMessage`.
- **Frame enumeration & resource reads:** `list_frames()`, `read_frame_resource(frame_id, url)` (for `Save Page As` and `View Source`). On `WKWebView`, back subresource reads with `WKWebView::createWebArchiveData` plus isolated-world same-origin `fetch()`; on `WebKitGTK`, use `WebKitWebView::save` / `WebKitWebResource` plus same-origin `fetch()`.
- **Synthetic input & navigation history:** `insert_text(text)`, `dispatch_key(key_event)`, `dispatch_mouse(mouse_event)`, `reset_navigation_history()`. On `WKWebView` and `WebKitGTK`, dispatch synthetic input through native `NSView` / GTK events (falling back to isolated-world DOM dispatch only where needed), and implement `reset_navigation_history()` by recreating the backing view cleanly on `about:blank` isolation (or enforcing a software back-stop guard when recreation is unnecessary).
- **Windows WebView2 (`src/webhost_win.rs`):** Implements every semantic method by translating to its existing CDP calls. Run the full Windows suite + live WebView2 probes (`view_source_highlights_attribute_values`, `browser_eval_js_runs_on_strict_csp_page`, plus m13x probes) to confirm zero regression before starting 4B/4C.

### Phase 4B: macOS `WKWebView` backend (`src/platform/macos/browser.rs`)

- Add `objc2-web-kit = "0.3"` (matching `objc2` 0.6 and `objc2-app-kit` 0.3 already in `Cargo.toml`).
- **Hosting & geometry:** Attach `WKWebView` as a child `NSView` of the Termurion window content view, clipped and positioned to the pane's `web_rect`, toggling visibility on tab switches and splits.
- **Stores & custom schemes:** Map `Store::Browser` to a persistent `WKWebsiteDataStore` (isolated per `-suite` when Track 7 lands), `Store::BrowserDevNull` and Quick Look to `WKWebsiteDataStore::nonPersistentDataStore()`, and register `WKURLSchemeHandler` for `iterm2-about`, `iterm2-file`, and `iterm2-ssh`.
- **Isolated world:** Use `WKContentWorld::worldWithName:` for Termurion's privileged client world, `WKUserScript` (`forMainFrameOnly: false`) for startup injection, and `WKScriptMessageHandlerWithReply` for page-to-app RPCs.
- **Feature parity:** Wire navigation, zoom (`pageZoom`), ad-blocking (`WKContentRuleListStore`), audio muting (macOS 12+ media playback state / mute APIs), permissions (`WKUIDelegate` media capture/geolocation), downloads (`WKDownloadDelegate` + quarantine), context menus, `capture_png` (`takeSnapshotWithConfiguration`), `print_ui` (`NSPrintOperation`), `WebPopover` (floating borderless `NSPanel` hosting a `WKWebView`), and `Rasterizer` (offscreen `WKWebView`).
- **Known engine delta (documented):** Browser extensions (`add_extension` / `list_extensions`) on macOS `WKWebView` use `WKWebExtension` (macOS 15.4+) where available, otherwise report an explicit unsupported-extension notice without breaking core browser panes.

### Phase 4C: Linux `WebKitGTK` backend (`src/platform/linux/browser.rs` + `termurion-web-gtk`)

- **Process isolation (preserves GTK-free main binary):** Build a companion binary `src/bin/termurion-web-gtk.rs` targeting `webkit2gtk-4.1` (GTK3, matching Ubuntu 22.04 `packaging/linux/appimage-builder.Dockerfile` and broadly available on Ubuntu 22.04/24.04, Debian, Fedora, and Arch). Probe `termurion-web-gtk` and `libwebkit2gtk-4.1` at runtime so systems without WebKitGTK still launch `termurion` cleanly and show an install hint only when a Browser pane is opened. Communicate over a private `0600` Unix socketpair (`SOCK_SEQPACKET` / length-prefixed JSON + shared memory / memfd frame buffers).
- **Window embedding:**
  - On **X11**, embed the helper's `GtkWindow` / `XWindow` cleanly into the Termurion pane rect (or keep it synced as an owned transient child overlay aligned to pane bounds).
  - On **Wayland**, render embedded split panes via offscreen frame streaming (memfd BGRA frames) plus forwarded pointer, wheel, and keyboard input over the private socketpair (since Wayland `xdg-foreign` only parents floating toplevel windows, not clipped split rects), and use native `xdg-foreign` transient toplevel windows for `WebPopover`.
- **Isolated world, custom schemes, and extensions:** Use `WebKitUserContentManager` (`webkit_user_content_manager_add_script` in a named `WebKitScriptWorld` + `script-message-received` handlers), `webkit_web_context_register_uri_scheme` for `iterm2-about`/`iterm2-file`/`iterm2-ssh`, and ephemeral `WebKitNetworkSession` for `DevNull` / Quick Look. Report an explicit `"Browser extensions are not available on Linux yet"` notice for extension management (WebKitGTK has no WebExtensions API) without blocking core browser panes.
- **Packaging:** Bundle `termurion-web-gtk` in `scripts/linux-appimage` (dynamically linking system WebKitGTK if present, or documenting the runtime library contract cleanly).
- **Unlock cross-OS gates:** Replace `crate::platform::IS_WINDOWS` browser gates in `src/commands.rs`, `src/builtin_fns.rs`, `src/api_proto.rs`, and `src/app/browser_app.rs` with runtime `platform::browser::available()`.

---

## Track 5: True HDR and Display P3 wide-gamut swap chain

### 5.1 Extended linear color pipeline (shared across OSes)

- **Preserve wide-gamut input:** Stop clipping Display P3 colors in `src/import.rs` (`p3_to_srgb`) and `src/hexcolor.rs` when storing profile colors. Store profile/palette colors with their color space (`ColorSpace::Srgb` vs `ColorSpace::DisplayP3`) or lossless linear extended `f32` RGB (`[f32; 4]`) in Display P3 / extended-sRGB space, converting to sRGB only when writing to an 8-bit SDR surface.
- **HDR brightness multipliers:** Pass `HDR Cursor` + `HDR Cursor Brightness` (default `16.0`), `HDR Text` + `HDR Text Brightness` (default `3.0`, focused pane only), and `AllowHDR` (tab outline / UI highlights) into `src/scene.rs` and `src/render.rs`:
  - On an HDR-active surface, scale cursor and focused-pane bright text linear RGB values by the configured multiplier clamped to the display's reported EDR headroom (macOS `NSScreen::maximumExtendedDynamicRangeColorComponentValue`, Windows `DXGI_OUTPUT_DESC1::MaxLuminance` / SDR white level, Linux Wayland `wp-color-management-v1` headroom).
  - Update glyphon text rendering (patched `crates/glyphon`) so HDR text spans carry a per-span brightness scale uniform/vertex attribute (instead of squeezing through 8-bit `glyphon::Color::rgb`), keeping non-HDR glyphs on the existing fast path.
- **Render plugins / FX chains:** When HDR is active, allocate `render_fx_gpu` and `metal_backend::chain` offscreen render targets as `Rgba16Float` (linear) and keep shader outputs unclamped above `1.0` where effects run on HDR panes; when SDR, keep `Bgra8UnormSrgb` with zero extra VRAM or bandwidth cost.

### 5.2 Platform swap chains

- **macOS (`src/metal_backend/surface.rs`, `src/metal_backend/window.rs`):**
  - Query `NSScreen::maximumPotentialExtendedDynamicRangeColorComponentValue` and wide-gamut capability.
  - Keep the existing `ContentsLayer` (`IOSurface` on plain `CALayer` with `MTLPixelFormat::BGRA8Unorm_sRGB`) for SDR-only windows so 1.1.16 `draw-bench` numbers stay untouched.
  - When `P3` or any HDR setting (`HDR Cursor`, `HDR Text`, `AllowHDR`) is active on a capable display, switch that window's `Surface` to `CAMetalLayer` (since plain `CALayer` does not expose `setWantsExtendedDynamicRangeContent`) configured with `MTLPixelFormat::RGBA16Float`, `CGColorSpaceCreateWithName(kCGColorSpaceExtendedLinearDisplayP3)`, and `setWantsExtendedDynamicRangeContent(true)`, paced by the same `CADisplayLink`.
  - Re-evaluate dynamically on screen-change / display-profile notifications (`NSWindowDidChangeScreenNotification` / `NSWindowDidChangeScreenProfileNotification`).
- **Windows and Linux (`src/gpu_window.rs`):**
  - On Windows (DX12 / Vulkan via wgpu 30), when HDR is enabled on the target monitor and an HDR profile/global setting is active, configure the swap chain with `TextureFormat::Rgba16Float` and extended linear scRGB color space (`SurfaceColorSpace` / DXGI `DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709` via wgpu), scaling by the monitor's SDR white-level ratio so SDR text matches normal desktop brightness while HDR cursor/text rises cleanly above `1.0`.
  - On Linux (Vulkan via wgpu 30 on Wayland with `wp-color-management-v1`), probe `Rgba16Float` / `Rgb10a2Unorm` HDR surface capabilities; fall back cleanly to `Bgra8UnormSrgb` when the compositor does not advertise HDR.
- **Settings UI & docs:** Remove the unconditional SDR-only warning (`hdr_sdr_note` in `src/schema.rs`) when the current display runs an HDR swap chain, showing `"Current display is in SDR mode"` only when the active monitor does not support HDR. Upgrade `HDR Cursor`, `HDR Text`, `HDR Text Brightness`, `AllowHDR`, and `P3` in `docs/parity/01..02`.

---

## Track 6: Bundled password manager adapters on all OSes

- **`src/pwm_adapter.rs:358-365`:** Replace hardcoded `.exe` adapter names (`iterm2-keepassxc-adapter.exe`, `iterm2-bitwarden-adapter.exe`, `iterm2-keeper-adapter.exe`) with `format!("iterm2-{kind}-adapter{}", crate::platform::EXE_SUFFIX)`.
- **Enable Unix entrypoints:**
  - `src/bin/iterm2-keepassxc-adapter.rs`: enable `#[cfg(unix)]` (skipping Windows `dll::harden_process()`), backed by `platform::unix::proc::ProcessRunner`.
  - `src/bin/iterm2-bitwarden-adapter.rs`: enable `#[cfg(unix)]`, backed by `platform::unix::proc::ProcessRunner`.
  - `src/bin/iterm2-keeper-adapter.rs`: enable `#[cfg(unix)]`, backed by the new blocking Unix `pwm_keeper::Http` adapter over Track 3.1's `src/platform/unix/http.rs`.
- **Packaging:** Add all three binaries to `scripts/mac-bundle` (`Termurion.app/Contents/MacOS/`) and `scripts/linux-appimage` (`usr/bin/`), and keep them in Windows Inno Setup and portable bundles.
- **Verification:** Run adapter handshake/list/get unit tests on all 3 OSes plus live binary smoke checks (`--handshake`) on Linux, macOS, and Windows.

---

## Track 7: Long-standing exclusions (`-suite` and online AI model catalog)

### 7.1 `-suite` isolated instances

- **CLI parsing (`src/launch.rs`):** Recognize `-suite <name>` (and `--suite <name>` / `--suite=<name>`) alongside existing flags. Validate `<name>` strictly (`[A-Za-z0-9._-]`, 1 to 64 chars, no path separators or `..`) and fail fast with a clear usage error on invalid names.
- **Suite-rooted storage and IPC (`src/platform/paths.rs`, `src/platform/{windows,unix}/ipc.rs`):**
  - Default (no `-suite`): zero path changes for existing users.
  - With `-suite <name>`:
    - Config, data, local cache, webhost profile, `uv` runtime, dynamic profiles, scripts, and logs root under `<base>/suites/<name>/` (judged through `localfs`).
    - Named pipes (Windows) and Unix sockets (`host.sock`, `ssh-secret.sock`, `launch.sock`, `api.sock`) include `-suite-<name>` in their path/name so suites never hijack or collide with the default instance or each other.
    - Loopback API discovery & client routing (`src/api_client.rs`, `src/script_launch.rs`, `src/platform/{windows,unix}/ipc.rs`):
      - Inject `TERMURION_SUITE=<name>` into every shell and launched script started inside a `-suite` instance so `it2`, `cc-status`, and `termurion-utils` automatically target the matching suite instead of the default instance.
      - On Unix, suite instances listen on their suite-scoped Unix domain socket (`api-suite-<name>.sock`) and export `ITERM2_SOCKET_PATH` in shell/script environments so the stock `iterm2` PyPI package connects directly without port collisions.
      - On Windows, the default instance keeps TCP loopback port `1912`; suite instances bind an ephemeral loopback port (`127.0.0.1:0`), write it to `<suite_dir>/api-port` (owner-only), export `TERMURION_API_PORT` for `it2`/`cc-status`, and inject a minimal `sitecustomize` port-override env (`ITERM2_PORT`) when launching Python scripts under `Scripts > Manage` so secondary suites never hijack or collide with port `1912`.
    - Window handoff (`url_launch::hand_to_running`): routes only to a running instance of the same suite.
- **Dock / Taskbar icon badge (`ShowSuiteNameInDockIcon`):** When running under `-suite <name>` and `ShowSuiteNameInDockIcon` is `true`, render the suite name pill onto the macOS Dock icon (`NSApplication::applicationIconImage`), Windows taskbar overlay icon, and Linux window icon/title badge.
- **Parity inventory:** Upgrade `-suite isolated instances` from `missing` to `have` and `ShowSuiteNameInDockIcon` from `partial` to `have` in `docs/parity/02-global-settings.md` and `src/parity_audit.rs`.

### 7.2 Online AI model catalog updates (`AIModelUpdatesEnabled` / `AiModelCatalogURL`)

- **Runtime catalog store (`src/ai_catalog.rs`):**
  - Replace the static `OnceLock<Catalog>` with an `RwLock<Arc<Catalog>>` initialized from `<data_dir>/ai-models-cached.json` (if present, `localfs`-judged, and newer/valid) falling back to `BUNDLED_JSON`.
  - Support live reload without restarting Termurion.
- **Fetch & security rules (owner ruling):**
  - Use `platform::http` (WinHTTP on Windows, Track 3.1 Unix HTTP on macOS/Linux).
  - Keep Termurion's existing default `AiModelCatalogURL` from `src/links.rs` (`https://raw.githubusercontent.com/datbird/termurion/main/dist/downloads/ai/manifest.json`) and ship `dist/downloads/ai/manifest.json` in this repository.
  - When the user configures a custom `https://` `AiModelCatalogURL` on a non-default host, require Termurion's existing one-time per-host consent prompt (matching AI provider host consent in `src/settings_ai.rs`) before connecting.
  - Enforce HTTPS-only, `ai_policy::url_parts` validation, response size cap (1 MiB), strict `ai_catalog::validate(json)` schema validation (must parse cleanly and carry at least one valid model; malformed or empty manifests are rejected without touching the active cache), and atomic write-through `localfs`.
  - Never phone home when `AIModelUpdatesEnabled` is `false` (default `false`); only fetch on explicit `Update Now` click or periodic 24-hour check when the user turns `AIModelUpdatesEnabled` on.
- **Settings UI (`src/settings_ai.rs`):** Enable the `AIModelUpdatesEnabled` checkbox and `Update Now` button, displaying last-updated timestamp, catalog version, and any fetch/validation error cleanly in-line.
- **Parity inventory:** Upgrade `AIModelUpdatesEnabled` and `AiModelCatalogURL` from `partial` to `have` in `docs/parity/02-global-settings.md`.

---

## Execution waves (recommended order when owner says go)

Each wave leaves `main` green and releasable across Windows, macOS, and Linux:

- **Wave A: Foundations & Quick Wins**
  - Track 2B (1.1.16 leftovers: Web menu 5 items + visibility toggle, FFM freeze/rebaseline, tmux `modifyOtherKeys` detach restore, `ui_labels.toml` refresh, `watch.rs` fixes).
  - Track 2A (Window 3 portable fixes, excluding timed snooze which pairs with Wave B).
  - Track 3.1 (Shared Unix HTTP backend) + Track 3.6 (Unix Conductor path-judge fix + Unix Unicode normalization & code pages) + Track 6 (KeePassXC/Bitwarden/Keeper adapters on Unix + packaging).
- **Wave B: Wave 2 Small/Medium Features & Tab Suite**
  - Track 1 Tasks 35 to 46 + 3.7.10beta2 tab features + `99efdd29c` Timed Tab Snooze (including Task 44 weighted single `parse_thread` slices).
- **Wave C: Wave 2 Large Features (Floating Panes, SSH v2, tmux Workgroups, API 1.25)**
  - Track 1 Tasks 47 to 60 (including Task 60 `jobwatch` local tmux `#{pane_pid}` roots and protocol `"1.25"`).
- **Wave D: Remaining Unix Tier 2B Backends**
  - Track 3.2 (Python/`uv` script runtime & launcher on macOS/Linux), Track 3.3 (Printing on macOS/Linux), Track 3.4 (Spaces/Virtual Desktops on X11/macOS), Track 3.5 (Bonjour discovery on macOS/Linux).
- **Wave E: `-suite` Isolated Instances & Online AI Model Catalog**
  - Track 7.1 (`-suite` CLI, isolated dirs/sockets/ports, Dock/taskbar overlay) and Track 7.2 (`AIModelUpdatesEnabled` / `AiModelCatalogURL` live verified fetch).
- **Wave F: True HDR & Display P3 Wide-Gamut Swap Chain**
  - Track 5 (extended linear color pipeline, `render_metal` EDR/P3 `RGBA16Float`, `render_wgpu` DX12/Vulkan HDR `Rgba16Float`, glyphon HDR span multiplier, FX chain HDR targets, benchmarks).
- **Wave G: Cross-OS Browser Panes (macOS `WKWebView` + Linux `WebKitGTK`)**
  - Track 4A (semantic `WebView` refactor + Windows WebView2 regression pass), Track 4B (macOS `WKWebView`), Track 4C (Linux `termurion-web-gtk` helper + Wayland/X11 integration), unlock cross-OS browser gates (also enabling Tasks 37 and 42 on macOS and Linux).
- **Wave H: Final Parity Docs, Whole-Branch Flagship Review, 3-OS Suites & Benchmarks, Release 1.1.18**
  - Refresh `docs/parity/00..03`, `docs/port/unix-test-gaps.md`, `docs/ROADMAP.md`, `docs/FIXES.md`.
  - Full automated suites on Windows, macOS, and Linux, live GUI/WebView/HDR/SSH/tmux checks, 3-OS `draw-bench` zero-regression verification, and 3-OS release + 4-host deployment.

---

## Owner rulings (2026-12-03)

Confirmed by the owner before locking this design:

1. **Full v1.1.18 scope:** Fold all five remaining parity tracks (Unix Tier 2B pack, macOS and Linux Browser panes, True HDR and P3 wide-gamut swap chain, bundled Password Manager adapters, and `-suite` + online AI model catalog updates) into v1.1.18 alongside Wave 2 Class B, 3.7.10beta2 tab features, Window 3 commits, and 1.1.16 leftovers.
2. **Schedule:** Save this scope and design document now, and hold implementation until the owner says go.
3. **macOS Spaces:** Use public AppKit APIs only (`All Spaces` + active-space check; keep per-Space ID restore unsupported on macOS rather than linking private SkyLight/CGS symbols).
4. **Online AI model catalog default URL:** Fetch from Termurion's GitHub manifest (`https://raw.githubusercontent.com/datbird/termurion/main/dist/downloads/ai/manifest.json`, matching `src/links.rs`), with per-host consent for custom HTTPS URLs.

## Builder calls (set in this design; adjustable before coding starts)

1. **Linux WebKitGTK architecture & Wayland splits:** Isolated companion binary `termurion-web-gtk` targeting `webkit2gtk-4.1` (GTK3, matching the Ubuntu 22.04 AppImage builder), using offscreen memfd frame streaming + forwarded input for Wayland split panes and `xdg-foreign` transient windows for `WebPopover`.
2. **Semantic `WebView` fallbacks on `WKWebView` / `WebKitGTK`:** Backing view recreation (or software back-stop guard) for `reset_navigation_history`; `createWebArchiveData` / `WebKitWebView::save` + same-origin `fetch()` for `read_frame_resource`; native `NSView` / GTK events for synthetic input; explicit `"Browser extensions are not available on Linux yet"` on Linux WebKitGTK; `WKWebExtension` on macOS 15.4+ with explicit fallback notice on older macOS.
3. **macOS 14+ HDR/P3 layer path:** Keep `ContentsLayer` (`IOSurface`) for SDR-only windows to preserve 1.1.16 `draw-bench` speed, switching to `CAMetalLayer` (`RGBA16Float` + `kCGColorSpaceExtendedLinearDisplayP3` + `wantsExtendedDynamicRangeContent`) only when HDR or P3 is active on a capable display.
4. **`-suite` API discovery:** Export `TERMURION_SUITE` + suite-scoped Unix socket (`ITERM2_SOCKET_PATH`) on Unix, and ephemeral loopback port in `<suite_dir>/api-port` + `ITERM2_PORT` sitecustomize shim for Python scripts on Windows.
5. **`.its` archive verification on Unix:** Strict `SIGArchive` X.509 DER + RSA-SHA256 verification against OS trust stores (`Security.framework` on macOS, `rustls-webpki`/OpenSSL + system CAs on Linux), matching Windows refusal of unsigned/untrusted archives.
6. **Unix HTTP backend:** Pure-Rust blocking/streaming HTTP client with OS certificate verification (`src/platform/unix/http.rs`) shared across `uv` downloads, Keeper adapter, and AI catalog updates.
7. **Window 3 `b3e5c69d8` (`EL`/`ED` pending wrap):** Re-check upstream HEAD before coding because upstream flipped this rule twice on 2026-11-30.

## Verification plan

1. **Automated test suites on all 3 OSes:**
   - Windows: `scripts/win-check` (0 errors) and `scripts/xt test --lib -- --test-threads=1` (0 failures).
   - Linux: `scripts/check-unix --linux-only --test` (baseline failures drop substantially as the 33 script/archive, 10 encoding/normalization, and 4 conductor/ssh_inject gaps turn green).
   - macOS: `scripts/check-unix --mac-only --test` on the macOS build host.
2. **Security and repository gates:**
   - `scripts/cfg-audit` exits 0.
   - `localfs::tests::every_path_probe_goes_through_the_judge` passes on all 3 OSes.
   - `api_proto::tests::advertised_version_has_every_feature` confirms `"1.25"` matches implemented features.
   - Public-repo hygiene scan confirms zero private hostnames, personal usernames, or AI trailers.
3. **Live cross-OS checks:**
   - Browser panes + isolated world (`browser_eval_js`, `View Source`, Quick Look) on Windows, macOS, and Linux.
   - HDR cursor/text brightness on HDR display + SDR fallback parity check.
   - `-suite test` concurrent launch alongside default Termurion without config/socket/port collision.
   - `Scripts > Manage` (`uv` provision + sample Python script), Printing dialog, Bonjour browse, and KeePassXC/Bitwarden/Keeper adapter `--handshake` on macOS and Linux.
   - Live SSH v2 flow control + remote `it2` + tmux Workgroups detach/reattach.
4. **Performance gate:**
   - 3-OS `draw-bench` (`idle`, `stream20`, `claude`, `flood`, plain and Lightning) matches or beats 1.1.16 numbers on SDR, and confirms HDR mode introduces no idle CPU regression.
