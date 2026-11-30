# Termurion roadmap

Where the port stands and what comes next. Update this file when a milestone or a release lands.

## Status

Termurion started on 2026-09-23. Every planned parity milestone is done. 1.0.0, the first stable
release, is out on Windows, macOS, and Linux.

| | |
|---|---|
| Release | 1.1.15 (2026-11-29), the current stable release, on Windows, macOS, and Linux. 1.1.15 cuts job watcher CPU on every OS, cuts Linux effect and menu bar per-frame cost in half, and fixes the OS program name in usage text ([`PERFORMANCE.md`](PERFORMANCE.md), [`FIXES.md`](FIXES.md)). 1.1.14 fixed shared menu chords, the debug log on macOS and Linux, and an unresponsive session host. 1.1.13 matched Ghostty on macOS flood speed. 1.1.12 drew with native Metal on macOS. 1.1.0 added FX profiles ([`help/fx-profiles.md`](help/fx-profiles.md)) |
| Milestones done | 0 to 14, including 13a to 13y2 and the AI browser tools |
| Tests | 8,116 (`#[test]` functions in `src` and `tests`) |
| Rust | about 655,000 lines (`src`, `crates`, and `tests`) |
| Commits | about 2,950 (`git rev-list --count HEAD`) |

## Next

- Release order (owner, 2026-11-29): 1.1.14 fixed the open items in [`FIXES.md`](FIXES.md) (20, 30, 38). 1.1.15 shipped the job watcher and Linux effect performance work plus FIXES 40. 1.1.16 starts the iTerm2 parity plan.
- macOS and Linux ports, from one tree with a shared Unix layer: [`superpowers/specs/2026-10-31-macos-linux-port-design.md`](superpowers/specs/2026-10-31-macos-linux-port-design.md). P0 (compile everywhere) is done: the whole crate and all five programs build on Linux and macOS, and a feature with no Unix backend reports "<feature> is not available on <OS> yet". Test status on Unix: [`port/unix-test-gaps.md`](port/unix-test-gaps.md). P1 (the Unix core) is done: a local shell, the session host, job tracking, paths, the clipboard, tmux `-CC` and window restore run on Linux and macOS, and the Win32 twins moved under `src/platform/`; its Windows test run is pending until the Windows host is back. P2 (macOS: the Cmd shortcut key, the native menu bar, Quit and Dock handling, the ad hoc signed `Termurion.app`, system-wide hotkeys, notifications, the Keychain and Touch ID, quarantine, Finder aliases and the iTerm2 settings import) is done on the macOS VM; the owner's own run on a Mac and the Windows test run are pending, and the record is in [`port/unix-test-gaps.md`](port/unix-test-gaps.md). P3 (Linux: an AppImage, the GNOME tray icon, the launch socket, Wayland and X11) is done. 1.0.0 ships all three builds. It has the same code as 0.0.1-beta11, the first release with macOS and Linux builds. Render plugins (beta8, [`render-plugins.md`](render-plugins.md)) run on wgpu on Windows and Linux, and on Metal on macOS since 1.1.12.
- Flood throughput is done in 1.1.13 and idle/effect cost in 1.1.15: on macOS a flood takes 122 MB/s in Termurion against 122 MB/s in Ghostty for about a quarter less CPU per MB/s, Linux plain idle dropped from 2.8% to 0.5% and Lightning idle from 10.4% to 5.1% at 36 frames/s, and Windows plain idle dropped from 2.59% to 0.29% and claude from 3.38% to 2.05% by cycles ([`PERFORMANCE.md`](PERFORMANCE.md)).
- tmux on Windows: psmux (native), WSL tmux, and tmux over ssh each have a live suite (FIXES item 3, and `docs/probe/2026-10-14-psmux-wsl-tmux-results.md`).
- Fixes from people who use the stable release. File bugs at https://github.com/datbird/termurion/issues.
- The open items in [`FIXES.md`](FIXES.md) (found after the first beta) and [`TWEAKS.md`](TWEAKS.md).
- The rows still marked `partial` or `missing` in the parity inventory.
- Linux app stores, after 1.1.13. Flathub first: it feeds the Mint Software Manager, GNOME Software, KDE Discover, Fedora, Pop!_OS and the Steam Deck. It needs a Flatpak build from source with vendored crates, AppStream metadata with screenshots, and shells started on the host through `flatpak-spawn --host` (a pty and host layer change), then a reviewed PR to `flathub/flathub`. The Snap Store second (the Ubuntu App Center): a `snapcraft.yaml` with classic confinement, which Snap Store staff approve by hand; no code change. A `.deb` on each GitHub release is a quick extra. Debian and Ubuntu's own archives are out: they need every Rust crate packaged in Debian.

## Where the detail lives

- The parity roadmap and inventory: [`parity/00-roadmap.md`](parity/00-roadmap.md).
- One hands-on checklist per milestone: [`acceptance/`](acceptance/).
- Plans and rulings for each milestone (every kept iTerm2 quirk and every Windows-specific
  choice): [`superpowers/`](superpowers/).
