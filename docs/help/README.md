# Termurion Help

These pages describe Termurion 1.1.20 on Windows, macOS, and Linux. The shortcuts are written for Windows and Linux, where Open Settings is Ctrl+Shift+, . The app Shortcut Key (the key iTerm2 calls Cmd) defaults to Ctrl+Shift there. You can change it to Ctrl+Alt in Settings > Keys. Option is Alt. No shortcut uses the Win key, which Windows keeps. On macOS the Shortcut Key is Cmd and Option is Option, so every shortcut is iTerm2's own: read Ctrl+Shift as Cmd.

Most features run on all three operating systems. A few OS-specific limits remain (such as Wayland global hotkeys, Linux browser extensions, and Windows-only `Run Command...` triggers); [Installing](installing.md) and [unix-test-gaps.md](../port/unix-test-gaps.md) list them. The chords that need three of iTerm2's modifiers have keys of their own, listed in [Shortcut keys on Windows](copy-mode.md#shortcut-keys-on-windows).

## Full screen

View > Toggle Full Screen is F11 in every Shortcut Key mode, and also Ctrl+Alt+F. A key mapping you make for F11 takes the key from full screen. In full screen the menu bar is hidden when Settings > Appearance > Windows > "Auto-hide menu bar in non-native fullscreen" is on. To get it back, press and release Alt on its own, or move the pointer to the very top edge of the window. Tap Alt again to hide it, or pick a command. Because of this you can always leave full screen from the menu: View > Toggle Full Screen.

## Paste

Ctrl+V pastes in every Shortcut Key mode, as in Windows Terminal, beside the Shortcut Key's own Paste (Ctrl+Shift+V by default). To send a program a raw Ctrl+V (vim's block selection, a shell's quoted insert), make a key mapping for Ctrl+V with the action Send Hex Code 0x16. Any key mapping you make for Ctrl+V takes the key from paste. In Copy Mode, Ctrl+V still starts a box selection.

## Pages

- [Badges](badges.md): a large label in the corner of a pane, such as the host name.
- [Captured Output](captured-output.md): collect matching lines in a Toolbelt tool and jump to them.
- [Claude Code](claude-code.md): per-tab status for Claude Code, plus a Claude Code workgroup.
- [Color Presets](color-presets.md): ready-made color schemes you can load into a profile.
- [Coprocesses](coprocesses.md): a program wired to a session's input and output.
- [Copy Mode](copy-mode.md): select and copy text from the keyboard.
- [Dynamic Profiles](dynamic-profiles.md): define profiles in JSON or property list files.
- [FX Profiles](fx-profiles.md): rules that tell the cursor effects how an app lays out its screen.
- [GPU Renderer](gpu-renderer.md): which graphics API and which GPU Termurion draws with, on each system.
- [Installing](installing.md): Windows (the installer and the portable zip), macOS, and Linux.
- [Inline Images](inline-images.md): show pictures in the terminal with imgcat, sixel, and kitty graphics.
- [Paste Bracketing](paste-bracketing.md): how Termurion marks pasted text for the shell.
- [Password Manager](password-manager.md): store and type passwords, with Credential Manager, the Keychain, the Secret Service, LastPass, and others.
- [Python API](python-api.md): script Termurion with Python.
- [Python API Authentication](python-api-auth.md): how a script proves it may use the API.
- [Python API Security](python-api-security.md): what the API can do and how to keep it safe.
- [Scripting Fundamentals](scripting-fundamentals.md): scripts, functions, and interpolated strings.
- [Search Syntax](search-syntax.md): how to write a search in the find bar.
- [Session Restoration](session-restoration.md): shells that survive crashes, force quits, and upgrades.
- [Shell Integration](shell-integration.md): marks, the current directory, and other shell features.
- [Smart Selection](smart-selection.md): rules that select and act on text you double-click.
- [SSH Integration](ssh-integration.md): ssh sessions with file download, upload, and reconnection.
- [Status Bar](status-bar.md): live information at the edge of a session.
- [tmux Integration](tmux-integration.md): use tmux sessions as native tabs and panes.
- [Triggers](triggers.md): run an action when text appears in the output.
- [Variables](variables.md): the session, window, and user variables you can read.
- [Web Browser](web-browser.md): browse web pages in a pane.
- [Workgroups](workgroups.md): start a set of related sessions with one command.

## Report a bug

Report bugs and ask for features at https://github.com/datbird/termurion/issues.
