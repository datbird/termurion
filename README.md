<div align="center">

<img src="docs/assets/termurion/termurion-mark.png" width="128" alt="Termurion logo">

# Termurion

**iTerm2, on Windows, macOS, and Linux. All of it.**

A native terminal for Windows, macOS, and Linux, written in Rust, that aims at full 1:1 parity with iTerm2:
the same settings, the same menus, the same mouse, the same tmux integration, the same Python API.

![Platform](https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux-0078D4?style=flat-square)
![Language](https://img.shields.io/badge/Rust-2024%20edition-B7410E?style=flat-square)
![Renderer](https://img.shields.io/badge/renderer-Metal%20%7C%20wgpu-5b8cff?style=flat-square)
![Status](https://img.shields.io/badge/release-1.1.20-7a5cff?style=flat-square)

[Why Termurion](#why-termurion) ·
[Features](#features) ·
[Performance](#performance-and-accuracy) ·
[Screenshots](#screenshots) ·
[How it compares](#how-it-compares) ·
[Architecture](#architecture) ·
[Download](#download) ·
[Building](#building) ·
[Credits](#credits-and-licenses)

</div>

<p align="center"><img src="docs/assets/screenshots/settings-profiles.png" width="900" alt="Termurion settings window open over a PowerShell session"></p>

---

## Why Termurion

Termurion 1.1.20 is the current stable release. It runs on Windows 10 and 11, on macOS (Apple
Silicon), and on Linux (x86_64), from one code base.

If you live in iTerm2 on a Mac, every Windows terminal feels like a step down. Some have tabs and
splits. A few have a drop-down window. None of them has tmux control mode, triggers, the toolbelt,
Instant Replay, or iTerm2's mouse.

Termurion does not borrow iTerm2's look. It ports iTerm2's behavior. Every profile setting, global
setting, menu item, and feature in iTerm2 is a row in a parity inventory, and each milestone closes
rows until they read `have`. Where iTerm2 has a quirk, Termurion keeps it and writes it down.

- **Your Mac settings, as they are.** Termurion reads iTerm2's own plist. Profiles, colors, keys,
  triggers, and arrangements come across without a conversion step.
- **Your scripts, unchanged.** The stock `iterm2` pip package connects to Termurion and works.
- **Your muscle memory.** iTerm2's menu bar, key actions, and pointer actions, with Ctrl+Shift in place of Cmd on Windows and Linux (or Ctrl+Alt, your pick), and the real Cmd key on macOS. No shortcut uses the Win key.

## Features

<table>
<tr>
<td width="50%" valign="top">

### Terminal
- Native sessions: ConPTY on Windows, with the current OpenConsole shipped beside the exe, and a pseudo terminal on macOS and Linux
- GPU renderer: native Metal on macOS, wgpu on Windows (DirectX 12) and Linux (Vulkan, then OpenGL), with ligatures, box drawing, bidi, true color, HDR cursor/text, and Display P3 support
- 13 animated cursor effects, cheap enough to leave on: about 3.5% of a core at 60 frames a second on macOS
- Inline images: OSC 1337 File, sixel, the kitty graphics protocol, animated GIFs
- Every keyboard protocol: CSI u, modifyOtherKeys, and kitty flags with key releases
- Mouse reporting that works in vim, tmux, and htop, on WSL and native shells
- Sessions in `termurion-host` (`termurion-host.exe` on Windows), so shells outlive a crashed window

</td>
<td width="50%" valign="top">

### tmux integration
- `tmux -CC` control mode: tmux windows become real Termurion windows and tabs
- Pause and resume, the tmux dashboard, and option monitors
- Edits, moves, clipboard, client lists, and persistence
- The tmux status bar inside Termurion's own status bar
- On macOS and Linux, tmux `-CC` runs your own `tmux`. Three ways to run tmux on Windows: psmux (recommended for native tmux, no WSL; `winget install psmux`, https://github.com/psmux/psmux), tmux in WSL, and tmux over ssh
- Shell > tmux > New psmux Session and New tmux Session in WSL start the first two
- Native Windows support is tested against psmux 3.3.8, and WSL support against tmux 3.4, with a live suite that drives real servers

</td>
</tr>
<tr>
<td valign="top">

### Shell integration
- OSC 133 marks, OSC 7 directories, and the 1337 shell keys
- A PowerShell script on Windows, plus iTerm2's own installer for bash, zsh, and fish
- Command history, recent directories, prompt navigation, and alerts on finish
- Automatic Profile Switching by host, user, path, and job

</td>
<td valign="top">

### Triggers and automation
- Triggers in iTerm2's stored form, with every action iTerm2 lists
- Coprocesses, badges, system notifications, and idle and output alerts
- Broadcast input across panes, tabs, and windows
- Smart Selection and Semantic History, with all of their actions

</td>
</tr>
<tr>
<td valign="top">

### Windows and sessions
- Hotkey windows, including the drop-down style, and floating panes
- Window arrangements in iTerm2's plist form, plus restoration and `-suite` isolated instances
- Every window style, Lock Size, Lock Layout, and Undo Close
- Nested tab groups, rich multi-line tabs, timed tab snooze, pane title bars, transparency, and Spaces/virtual desktops

</td>
<td valign="top">

### Tools
- The toolbelt with all twelve built-in tools
- Status bar with every component: clock, git, CPU, memory, network, and more
- The Composer, Open Quickly, Instant Replay, and Copy Mode
- Find, Find Globally, Filter, folds, annotations, and named marks

</td>
</tr>
<tr>
<td valign="top">

### Scripting
- iTerm2's Python API server, protocol 1.25, on loopback TCP and Unix domain sockets, with `uv` script runtime provisioning
- Script functions, the expression language, and the Scripts menu
- The Script Console and the Scripting Inspector
- `imgcat`, `it2dl`, `it2copy`, `it2ssh`, and the other utilities, built for Windows, macOS, and Linux

</td>
<td valign="top">

### AI, SSH, and the browser
- AI chat, inline help, the Cockpit, and online AI model catalog updates, with Anthropic, Gemini, DeepSeek, and Ollama
- Claude Code integration through the `cc-status` hook on Windows, macOS, and Linux
- Cursor effects that find the input box of Claude Code, Codex, opencode, Hermes, agy, and shells, set by [FX profiles](docs/help/fx-profiles.md) you can edit, add, import, and export
- iTerm2's SSH Integration v2: conductor, pipelined file transfers, remote git/jobs/workgroups, and `ssh:` URLs
- Cross-OS browser panes (WebView2 on Windows, `WKWebView` on macOS, isolated `WebKitGTK` helper on Linux) with find, Copy Mode, marks, triggers, reader mode, and custom schemes
- A password manager on Windows Credential Manager, the macOS Keychain, or the Linux Secret Service, plus 1Password, LastPass, KeePassXC, Bitwarden, and Keeper on all three systems

</td>
</tr>
</table>

## Performance and accuracy

Every release from 1.1.0 to 1.1.13 spent its days on speed, memory and drawing each pixel right.
The numbers are in [`docs/PERFORMANCE.md`](docs/PERFORMANCE.md), with tables against other
terminals on the same machine.

- **Effects you can leave on.** On macOS an effect at an idle prompt costs 3.3 to 4.0% of a core
  at 60 frames a second, less than Ghostty running the same shader (4.3%). In 1.1.11 it was 8.4
  to 9.6% at 28 frames a second. One animation frame went from about 3.2 ms of CPU to about 0.6 ms.
- **Native Metal on macOS.** 1.1.12 draws text, cells, effects and the settings windows with
  Metal directly, into its own surfaces, paced by the display. Windows and Linux keep wgpu.
- **Only what changed is drawn.** Rows that did not change are not built again (1.1.7), a cursor
  blink no longer rebuilds the screen (1.1.8), and an animation frame reuses the cells it already
  has (1.1.6, 1.1.12). Claude Code streaming went from 15.2% of a core in 1.1.8 to 6.4% in 1.1.12.
- **Floods without the memory.** A `cat` of a big file grew Termurion to 970 MB in 1.1.10. Since
  1.1.11, flow control keeps it under 200 MB, and it keeps drawing about 60 frames a second
  while it reads.
- **Floods at Ghostty's speed.** 1.1.13 reads a `cat` of a big file at 123 MB/s on macOS, where
  1.1.12 read 87 and Ghostty reads 122, and uses 1.56 points of CPU for each MB/s against Ghostty's
  2.03. On Linux the same flood went from 61 to 76 MB/s. Windows already matched Windows Terminal
  (222 against 214 MB/s, at 0.99 against 1.24 CPU per MB/s).
- **Exact rendering.** Text is the same size as in iTerm2 on macOS and as in Windows Terminal and
  Ptyxis on Windows and Linux (1.1.3, 1.1.5). A frame rebuilt from kept rows equals a full one
  exactly, and the Metal renderer was held to the old renderer's output byte for byte on every
  effect, checked against recorded reference pictures.

## Screenshots

<p align="center"><img src="docs/assets/screenshots/acid.gif" width="900" alt="Termurion running its render test: the wordmark in a moving gradient, a half-block plasma, a test card of colors, text styles and Unicode, and a spinning shaded torus"></p>

The render test, [`scripts/acid.py`](scripts/acid.py): 24-bit color, half-block pixels, every text
style and underline kind, box drawing, braille, wide and combining characters, and links. Run it
with `python scripts/acid.py` (add `--loop` to repeat). [Full-size video](docs/assets/acid.mp4).

<p align="center"><img src="docs/assets/render-plugins.gif" width="830" alt="Termurion's 13 cursor effects in a Claude Code session: each one types, plays its Enter look along the input box lines when the prompt is sent, and its done look when the answer arrives; Neon's long prompt grows the input box"></p>

Render plugins: the 13 built-in cursor effects from
[ghostty-cursor-fx](https://github.com/Avarce/ghostty-cursor-fx), each with its own Enter and
done look on an AI tool's input box (at any font, size and box height), and nothing to install
on the host. The video shows Claude Code. Codex, opencode, Hermes, agy, and plain shells work
too, also in each pane of a tmux window. Drawn by Termurion's own renderer
(`render_demo_video` in `src/render.rs`). [Full-size video](docs/assets/render-plugins.mp4),
[how to turn them on](docs/render-plugins.md). [FX profiles](docs/help/fx-profiles.md) tell them how each app lays out its screen.
Termurion picks a profile for each pane on its own, and you can pick one by hand. Make your own
for any other app in Settings > FX Profiles.

<table>
<tr>
<td width="50%"><img src="docs/assets/screenshots/menu-shell.png" alt="The Shell menu: windows, tabs, splits, archives, workgroups, broadcast input, tmux and ssh"></td>
<td width="50%"><img src="docs/assets/screenshots/menu-view.png" alt="The View menu: toolbelt, annotations, composer, timestamps, Instant Replay"></td>
</tr>
<tr>
<td width="50%"><img src="docs/assets/screenshots/settings-appearance.png" alt="Settings, Appearance: tabs, panes and window options"></td>
<td width="50%"><img src="docs/assets/screenshots/settings-keys.png" alt="Settings, Keys: key bindings, shortcut key and modifier remapping"></td>
</tr>
</table>

iTerm2's menu bar, settings window and key bindings, shown on Windows. The Shortcut Key (iTerm2's Cmd) is Ctrl+Shift by default on Windows and Linux. On macOS it is Cmd.

<p align="center"><img src="docs/assets/screenshots/tmux-over-ssh.png" width="900" alt="tmux over ssh with Claude Code running, a header row of colored status chips above and two status lines below"></p>

tmux over ssh, with Claude Code in the pane and a busy custom header and status line: 256 colors, bold, and box and block glyphs drawn cell for cell.

## How it compares

Termurion is the only Windows terminal we found that has the full iTerm2 set. The deciding feature
is native tmux control mode, which no other Windows terminal ships.

| | Hotkey window | Shell integration | Triggers | tmux `-CC` | Reads iTerm2 settings |
|---|:-:|:-:|:-:|:-:|:-:|
| Windows Terminal | Yes | Yes | No | No | No |
| WezTerm | With Lua | Yes | Partial | No | No |
| Tabby | Yes | Partial | No | No | No |
| Warp | Yes | Yes | No | No | No |
| **Termurion** | **Yes** | **Yes** | **Yes** | **Yes** | **Yes** |

## Architecture

```mermaid
flowchart LR
    subgraph Host["termurion-host.exe"]
        CP["ConPTY<br/>(OpenConsole)"] --> SH["Shells: pwsh, cmd, WSL, ssh"]
    end
    subgraph App["termurion.exe"]
        PTY["Own ConPTY layer"] --> EMU["alacritty_terminal<br/>(patched core)"]
        EMU --> R["GPU renderer<br/>Metal on macOS, wgpu elsewhere<br/>(glyphon text)"]
        UI["iTerm2 UI<br/>menus, toolbelt, status bar"] --> R
        TMUX["tmux gateway"] --> EMU
        API["Python API server<br/>:1912 loopback"] --> UI
        WV["Browser pane<br/>WebView2 / WKWebView / WebKitGTK"] --> UI
    end
    Host <--> PTY
    PL["iTerm2 plist"] --> UI
    Scripts["iterm2 pip package"] <--> API
```

- **Core.** `alacritty_terminal` 0.26 parses and stores the grid. Termurion carries a small set of
  patches for marks, row time, folds, image tiles, and blocks. Each patch is listed in
  `crates/alacritty_terminal/TERMURION-PATCHES.md`.
- **ConPTY.** Termurion has its own ConPTY code. The shipped `conpty.dll` and `OpenConsole.exe` load
  from beside the exe, never from the inbox console host by accident.
- **Unix.** macOS and Linux share one Unix layer under `src/platform/`. A feature that has no Unix backend yet says "<feature> is not available on <OS> yet". The list is in [`docs/port/unix-test-gaps.md`](docs/port/unix-test-gaps.md).
- **Safety.** Every program links the C runtime statically and loads its imports from System32
  only. Downloads, imports, and escape sequences that can act go through trust gates first.

## Download

Termurion 1.1.20 is the current stable release. Get it from
[Releases](https://github.com/datbird/termurion/releases) (the 1.1.20 release is marked Latest). There is one file for each system. [Installing](docs/help/installing.md) has the steps in full. Report bugs in [Issues](https://github.com/datbird/termurion/issues).

**Windows 10 or 11 (x64)**

- `Termurion-1.1.20-win64-installer.exe` installs for your user (no admin prompt), adds Start Menu entries, and upgrades earlier betas in place.
- `Termurion-1.1.20-win64-portable.zip` is the portable build. Unzip it anywhere and run `termurion.exe`. Keep all the files together.
- The files are not code-signed yet. If SmartScreen says they are unrecognized, choose More info, then Run anyway.

**macOS (Apple Silicon)**

- `Termurion-1.1.20-macos-arm64.zip` holds `Termurion.app`. Unzip it and move the app to Applications.
- The app is ad hoc signed and not notarized, so the first open is blocked. Open System Settings > Privacy & Security, choose Open Anyway, then open the app again.

**Linux (x86_64)**

- `Termurion-1.1.20-x86_64.AppImage`. Run `chmod +x` on it, then run it. The first run adds Termurion to the app launcher with its icon.
- AppImageUpdate and AppImage managers can update it in place from the latest GitHub release.
- It needs FUSE (`fusermount3`), which most desktops have. Where FUSE is missing, start it with `--appimage-extract-and-run`.
- Tested on Ubuntu 26.04 with GNOME on Wayland. X11 also works. System-wide hotkeys work on X11 only.

## Building

Termurion builds on Windows with the MSVC Rust toolchain. The steps below are for Windows.

```powershell
# 1. Fetch the pinned ConPTY package (checked by SHA-256)
.\scripts\fetch-conpty.ps1

# 2. Build
cargo build --release

# 3. Run
.\target\release\termurion.exe
```

The build copies `conpty.dll` and `OpenConsole.exe` next to the exe. The browser pane needs the
WebView2 runtime, which Windows 10 and 11 normally have.

On macOS and Linux, `cargo build --release` builds the same programs. `scripts/linux-appimage` makes the Linux AppImage (it writes `target/linux/Termurion-<version>-x86_64.AppImage` and its `.zsync` update file; it needs `zsyncmake`, from the `zsync` package).

`.cargo/config.toml` sets `+crt-static`. The build stops if that flag is missing.

### Repository layout

| Path | What it holds |
|---|---|
| `src/` | The app, about 610 top-level modules |
| `src/bin/` | `termurion`, `termurion-host`, `termurion-utils`, `termurion-git`, `cc-status`, `it2`, and the probes |
| `crates/` | Patched `alacritty_terminal`, `vte`, `glyphon`, `cosmic-text`, `wgpu-hal`, `winit`, plus `web-ipc` and `web-gtk` (Linux browser helper) |
| `resources/` | Shell integration, color presets, tab icons, terminfo, and AI prompts |
| `proto/`, `schema/` | iTerm2's API protocol and the settings schema |
| `docs/parity/` | The parity inventory: 1,942 rows across profile, global, and feature settings |
| `docs/acceptance/` | One hands-on checklist per milestone |
| `docs/superpowers/` | Specs, plans, and rulings for each milestone |
| `tests/` | Integration tests and fixtures |

## Credits and licenses

Termurion is free software under the GNU General Public License v3 or later. See [`LICENSE`](LICENSE).

Termurion stands on these projects:

- [iTerm2](https://github.com/gnachman/iTerm2) by George Nachman, the reference for every
  behavior. Files copied from iTerm2 (color presets, script templates, AI prompts, tips, and the
  utilities) are used under iTerm2's GPL v2 or later. See [`resources/LICENSE`](resources/LICENSE).
- [alacritty_terminal](https://github.com/alacritty/alacritty), [vte](https://github.com/alacritty/vte),
  and [glyphon](https://github.com/grovesNL/glyphon), under their own licenses in `crates/`.
- [Windows Terminal](https://github.com/microsoft/terminal) for ConPTY and OpenConsole.
  The notices are in `resources/conpty/`.
- [ghostty-cursor-fx](https://github.com/Avarce/ghostty-cursor-fx) by AONIR, the 13 built-in
  cursor effects, and its `cursor-fx signal` idea for the Enter and done effects, under the MIT
  license. See [`resources/render_plugins/LICENSE`](resources/render_plugins/LICENSE).
- [Ghostty](https://github.com/ghostty-org/ghostty) by Mitchell Hashimoto and the Ghostty
  contributors: render plugins use the uniforms of Ghostty's custom shaders, and Termurion's
  shader prefix is adapted from Ghostty's, under the MIT license. See
  [`resources/render_plugins/LICENSE-ghostty`](resources/render_plugins/LICENSE-ghostty).

Termurion shows every bundled license at runtime, gathered at build time into one list.

<div align="center">
<sub>Built for people who miss iTerm2 every time they sit down at a machine that is not a Mac.</sub>
</div>
