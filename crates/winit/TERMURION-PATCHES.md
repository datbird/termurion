# Termurion patches to winit 0.30.13

This is winit 0.30.13 from crates.io (Apache-2.0, see LICENSE), used through `[patch.crates-io]`
in Termurion's Cargo.toml. The `examples/`, `tests/` and `docs/` directories and the
dev-dependencies are left out. Each changed site carries a `// Termurion patch:` comment. Changes:

1. Retina custom cursors on macOS. Stock winit gives a custom cursor's `NSImage` one point per
   image pixel, so an image drawn at 2x shows twice as big on a Retina screen. `CursorImage` has
   a `scale` (device pixels per point, 1.0 by default), `platform::macos` has
   `CustomCursorSourceExtMacOS::with_scale`, and `platform_impl/macos/cursor.rs` divides the
   image size and the hot spot by it. Other platforms ignore it.
2. System DLLs load from System32 only. `platform_impl/windows/util.rs` (`get_function_impl`)
   and `dark_mode.rs` (uxtheme.dll) call `LoadLibraryExW` with `LOAD_LIBRARY_SEARCH_SYSTEM32`
   instead of a bare `LoadLibraryA`, as Termurion's DLL rule asks (`src/dll.rs`).
3. Whether the compositor can blur. `platform::wayland::WindowExtWayland` has `has_blur_manager`
   (`window/mod.rs` and `window/state.rs` under `platform_impl/linux/wayland`), so Termurion can say
   when `Window::set_blur` does nothing without opening a second Wayland connection.
4. A key translator on macOS. `platform::macos::set_key_translator` and
   `platform_impl/macos/event.rs` (`create_key_event`) let Termurion rewrite a key event's code and
   character before winit reads it, as iTerm2 does to undo fn's arrow translation when fn is
   remapped (`iTermModifierRemapper.m`).
5. A shown X11 window is visible before its map is acknowledged. Stock `is_visible` is false
   until the X server's VisibilityNotify arrives (`Visibility::YesWait`), so a window remade for
   transparency at startup, before the event loop has read anything, carried "hidden" and was
   never mapped. `platform_impl/linux/x11/window.rs` (`is_visible`) counts `YesWait` as visible.

6. The Shift-only character of a macOS key event. `platform_impl/macos/event.rs` keeps
   `KeyEventExtra::key_with_shift_only` (`charactersIgnoringModifiers` through
   `get_logical_key_char`), read through `platform::macos::KeyEventExtMacOS`, so Option set to Meta
   or Esc+ sends the shifted character as iTerm2 does (Option-Shift-. is ESC >).

7. Keys that skip the input context on macOS. `platform::macos::set_input_context_bypass` and
   `platform_impl/macos/view.rs` (`key_down`) let Termurion keep a key out of
   `interpretKeyEvents`, as iTerm2's `keyMapperShouldBypassPreCocoaForEvent` does for Option set to
   Meta or Esc+, so Option-e there is ESC e and not a dead key. The app is told whether marked
   text was up at key down, and never skips the input context then (iTerm2's
   `shouldSendEventToController` with `_hadMarkedTextBeforeHandlingKeypressEvent`).

8. The exit closes only winit's windows on macOS. Stock `notify_windows_of_exit`
   (`platform_impl/macos/event_loop.rs`) sends `-close` to every window in `NSApp.windows`,
   AppKit's own too (a menu's window, the status bar's). Quit picked from the menu bar icon's menu
   ends the loop in the pass that ran that menu, and on macOS 27 the close over-released the menu's
   window, which crashed when the pass's autorelease pool drained. It skips any window that is not
   a `WinitWindow`, and `window_activation_hack` (`app_state.rs`) skips them the same way.
   Termurion's test `walks_of_every_macos_window_touch_only_winit_windows` (src/app/mod.rs) fails
   if either check is missing or a new walk of the app's windows appears in this folder.

To update winit, copy the new version here and apply these changes again.
