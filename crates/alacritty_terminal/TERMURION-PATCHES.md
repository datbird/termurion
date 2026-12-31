# Termurion patches to alacritty_terminal 0.26.0

This is alacritty_terminal 0.26.0 from crates.io (Apache-2.0, see LICENSE-APACHE), used
through `[patch.crates-io]` in Termurion's Cargo.toml. The `tests/` directory (46 MB of ref
test data) is left out. Changes:

1. `grid/row.rs`: `Row` has `mark: u32` and `manual: u32` fields with `mark()`, `set_mark()`,
   `manual()`, and `set_manual()` (a row can hold a prompt mark and a manual mark). Termurion stores
   shell-integration and manual marks there, so a mark moves with its row through scrolling,
   scrollback, and reflow. `Row::reset` clears it, so a recycled row starts unmarked.
2. `grid/resize.rs`: when widening merges a wrapped continuation row into the row above,
   that row takes the continuation's mark if it has none. Narrowing keeps the mark on the
   first part of a split line.

3. `grid/resize.rs`: `Grid::cut_from(line)` removes every row from a line to the bottom,
   scrollback included (iTerm2's Clear to Last Mark).

4. `term/mod.rs`: `Term::primary_grid()` and `primary_grid_mut()` give the main screen's grid
   while the alternate screen is up, so marks survive full-screen apps.

5. `grid/row.rs`: `Row` also has `time`, `fold`, and `note` slots with getters and setters,
   cleared by `reset`. Reflow merges a continuation row's ids and later time into the row
   above (`absorb_tags`), and a split-off part keeps its line's time. `term/mod.rs`: `Term`
   has a `stamp` (Unix seconds) that `write_at_cursor` puts on the row it writes (timestamps).

6. `grid/resize.rs`: `Grid::splice(first, last, with)` replaces a run of rows and returns the
   removed ones (folds and Replace Selection). Rows saved at another width grow or wrap to
   the current width.

7. `term/cell.rs`: `CellExtra` holds an inline image `Tile` (image id, column, and row in the
   image) with `Cell::image()` and `Cell::set_image()`; a cell with a tile is not empty.

8. `term/mod.rs`: device attributes follow iTerm2 for `Term.emulation_level` (100 to 500,
   default 500): DA1 `CSI ? 1 ; 2 c` (VT100), `CSI ? 62 ; 1 ; 2 ; 4 ; 6 ; 22 ; 28 c` (VT200 and
   VT300), `CSI ? 64 ; 1 ; 2 ; 4 ; 6 ; 17 ; 18 ; 21 ; 22 ; 52 c` (VT400 and VT500; 4 is sixel);
   DA2 `CSI > vt ; 2500 ; 0 c` (vt 0, 1, 32, 41, 64); DA3 (VT400 and up) `DCS ! | 6954726D ST`. `Term.da1_clipboard` (default true) drops `52` when
   the clipboard policy says programs may not use it.

9. `term/mod.rs`: `Term.modify_other_keys` (0, 1, 2) is set by `CSI > 4 ; n m` and reported
   for `CSI ? 4 m` as `CSI > 4 ; n m`; RIS clears it. `Config.kitty_keyboard` now means
   "programs may change how keys are reported" (Termurion's profile setting Allow
   modifyOtherKeys) and gates both kitty flags and modifyOtherKeys. Upstream's
   `push_keyboard_mode` removed the oldest entry from the title stack when the keyboard stack
   was full, which panics on an empty title stack; it now removes from the keyboard stack.
   `Term::clear_keyboard_modes` drops every program request (Terminal State > Reset), and
   `Term::scroll_region` reads the scrolling region (DECRQSS).

10. `grid/row.rs`: `Row` has a `block` slot (`block()`, `set_block()`), cleared by `reset`, merged by
    `absorb_tags` and kept by split rows like `time`. `term/mod.rs`: `Term.block` (0 for none) is
    stamped on the row `write_at_cursor` writes, and `Term.line_block` on the row a line feed
    leaves (OSC 1337 Block). A soft reset clears `block` only (patch 64).

11. `grid/row.rs`: `Row` has a `button` slot (`button()`, `set_button()`), the key of the OSC 1337
    buttons on the row, cleared by `reset` and merged by `absorb_tags`. Split rows do not keep it:
    a button belongs to the part it was written in.

12. `grid/row.rs`: `Row` has a `porthole` slot (`porthole()`, `set_porthole()`), the porthole a row
    stands for, cleared by `reset`, merged by `absorb_tags`, and kept by split rows like `block`.
    `grid/mod.rs`: `Grid::max_scroll_limit()` reads the history limit (a porthole never takes
    more rows than the buffer holds).

13. `grid/mod.rs`: each `Grid` counts rows that scroll up off the top of its screen
    (`Grid::scroll_up` with the region starting at the top, which clearing the screen also uses);
    `Grid::scrolled_off()` reads it, so triggers can number rows.

14. `term/mod.rs`: `Term::set_scrollback_with_region(bool)` (default true). When it is off, a scroll
    region that starts at the top but stops above the bottom row (an app's status line) scrolls in
    place through `Grid::scroll_up_in_place` (`grid/mod.rs`), like a region below the top, so no
    line reaches history (iTerm2's Scrollback With Status Bar). `grid/storage.rs`: `Storage::swap`
    swaps whole rows with `slice::swap`; upstream copied four qwords, the size of an unpatched
    `Row`, so the Termurion row slots stayed behind and debug builds panicked on region scrolls.

15. `grid/mod.rs`: each `Grid` also counts rows lost off the top of its history (`dropped`): a full
    history scrolling, a smaller history limit, and the history limit cut in `resize.rs`'s
    `shrink_columns` and `splice`. Clearing the history does not count. `Grid::dropped()` plus the
    history size numbers lines as iTerm2's API does, which a reflow cannot move below zero.

16. `term/mod.rs`: DECSET 1007 starts off, as iTerm2 (`VT100Terminal.m:399`), and upstream's default
    had it on; `Term.alternate_scroll_allowed` (default true) refuses a set, never a reset (the
    profile's Allow Alternate Mouse Scroll). `Term::clear_alternate_scroll` turns it off for an
    initial OSC 133 prompt mark.

17. `term/mod.rs`: `Term::set_cursor_blink_change(bool)` (default true). When it is off, programs
    change the cursor's shape but not its blink: DECSCUSR keeps the current blink and
    DECSET/DECRST 12 are ignored; DECSCUSR 0 and RIS still restore the configured style (iTerm2's
    Allow Change Cursor Blink).

18. `term/cell.rs`, `term/mod.rs`: `Flags::BLINK` (the last free bit of the `u16`), set by SGR 5
    (`Attr::BlinkSlow`) and SGR 6 (`Attr::BlinkFast`) and cleared by SGR 25 (`Attr::CancelBlink`)
    and `Attr::Reset`. Upstream ignored all three. Termurion draws BLINK text in the off phase of the
    blink clock when the profile allows blinking text.

19. `selection.rs`, `term/mod.rs`: `Selection.runs` (inclusive per-line `(first, last)` cell pairs),
    `Selection::set_visual` (sets the runs and makes the region their hull) and
    `Selection::covers` (inside the runs, or true with none). `Term::selection_to_string` copies
    the runs, each line in logical order, joined by newlines (not across a wrapped line).
    `Selection::update` drops the runs; `rotate` moves them (and the visual drag's anchor,
    `set_visual_anchor`/`visual_anchor`, a grid line plus visual column) with the content and
    drops the runs that scroll out of the region. Termurion's visual character selection on
    bidirectional rows uses it (iTerm2's live visual range, `iTermSelection.m:409`).
    `Selection::drop_above` (called after `scroll_up_relative` scrolls the grid) drops runs
    above the oldest buffer line (alternate screen, full scrollback) and clamps the anchor;
    `selection_to_string` skips such runs; `rotate` returns None when every run was dropped.
    `Selection::rotate_in_place` is `rotate` for a scroll that moves only the region's rows even
    from the top (upstream's `range_top == 0` case, which moves history with it, becomes the
    `into_history` flag of `rotate_region`): `scroll_up_relative` uses it when the region
    scrolls in place (patch 14's `keep`) and `scroll_down_relative` always (a scroll down never
    moves history). History stays put; runs, the anchor and the hull leaving the region's top
    are dropped or clamped to it as below a fixed top.
    `Selection::shift_lines` replaces upstream's `rotate` in a height-only `Term::resize`: every
    line moved by `delta`, and runs and the visual anchor on a line now outside the buffer (rows
    cut below a high cursor, the oldest full scrollback, the alternate screen's top rows) are
    dropped; a visual selection's hull becomes its remaining runs', and a logical selection
    whose end left the buffer is cleared (None, as when nothing is left).

20. `term/mod.rs`: the plumb knobs of milestone 13o. `Term.tab_width` (default 8) and
    `Term::set_tab_width`: `TabStops::new(columns, width)` and `TabStops::resize(columns,
    width)` take the spacing (at least 1) and a reset or a wider grid uses `tab_width`;
    `set_tab_width` resets every stop, so it runs only on a session's first byte (iTerm2's
    Default tab stop width). `Term.xterm_version` (default 2500) is the version `identify_terminal`
    puts in DA2. `Term.color_report_16` (default true): `dynamic_color_sequence` formats `{:02x}`
    per channel when it is false (oscColorReport16Bits). `Term.focus_reporting_allowed` (default
    true): a DECSET 1004 is refused while false and DECRQM answers reset (iTerm2's
    `reportFocus = mode && terminalFocusReportingAllowed`, `VT100Terminal.m:857`, `:5691`); a reset
    is never refused (the shape of patch 16's `alternate_scroll_allowed`).

21. `term/mod.rs`: `Term.max_url_len` (default 2097152, iTerm2's maxURLLength). `set_hyperlink`
    returns before touching the template when the URI is longer, so a refused link neither starts
    nor ends one (`VT100Terminal.m:4189`); a later OSC 8 with no URI still ends an open link.
22. `term/mod.rs`: the title stack holds at most 10 titles (xterm's depth; it was 4096) and each
    entry is cut at 4096 bytes on a character boundary, so `CSI 22 t` repeated cannot hold
    gigabytes of a program's 1 MiB title. `KEYBOARD_MODE_STACK_MAX_DEPTH` keeps 4096 (it shared
    the constant). A title longer than 4096 bytes comes back cut from `CSI 23 t`. `Term::title_stack()`
    lets Termurion's tests read the stack.
23. `term/cell.rs`: `Cell::push_zerowidth` keeps at most `MAX_ZEROWIDTH` (16) marks per cell; later
    ones are dropped. Without it one `CSI 65535 b` after a combining mark added 65535 marks to a
    cell (REP now repeats the whole cell, in Termurion's `pass`, but any stream of marks was unbounded).
24. `term/mod.rs`, `grid/mod.rs`: scrollback in the alternate screen (iTerm2's Scrollback in
    Alternate Screen, on by default; upstream kept none). `Term.alt_scrollback` and
    `Term::set_alt_scrollback`: the alternate grid's history limit is the main screen's, or 0
    (`update_history_limits`, also run by `set_options`). Entering the alternate screen clears its
    history; leaving moves it into the main grid with `Grid::take_history` and
    `Grid::append_history` (rows go above line 0, oldest first, past the limit they are dropped
    from the top and counted in `dropped`; `scrolled_off` does not change, so rows on the screen
    keep their numbers).
    `Term::scroll_screen_into_history` (iTerm2's `scrollScreenIntoHistory`: the rows through the
    last non-empty one scroll up into the shown grid's history, whatever the scroll region).
    `Term.save_screen_on_clear`: ED 0 from the home cell of the alternate screen calls it first
    (iTerm2's saveScrollBufferWhenClearing; the main screen never does, zsh issue 8822).
    `Term.printed` counts characters written, for "has the program drawn anything since".
25. `term/mod.rs`: `WidthRule` and `Term.width_rule: Option<WidthRule>` (None keeps upstream's
    `c.width()`). `input` takes the cells of a character from the rule's `width` function
    (Termurion's: iTerm2's tables, U+200B by `zwsp_advances`). A U+FE0F after a narrow cell whose
    base `accepts_vs16`, with `vs16` or (`vs16_primary` and not in the alternate screen), widens
    that cell (`widen_previous`): the spacer is written and the cursor moves one more column; a
    cell in the last column moves to the next row first when line wrap is on (a leading spacer
    stays), and stays narrow when it is off. A regional indicator right after a cell holding a
    lone regional indicator joins it as a zero-width mark (one cluster) and the pair is always
    two cells: it widens a one-cell first indicator the same way (iTerm2 `StringToScreenChars`).
    A skin tone modifier after an `is_modifier_base` (`Emoji_Modifier_Base`, optionally
    separated by one U+FE0F) joins that cell as one two-column cell, widening a narrow base even
    in the alternate screen (iTerm2 `ec087cf9b`). After anything else, a skin tone modifier keeps
    its own cell; a pictograph (`is_pictograph`) right after a ZWJ in a pictograph's (or a skin
    tone's) cell joins it, so a ZWJ sequence is as wide as its first emoji.
26. `term/mod.rs`: ED 2 in the alternate screen first scrolls the screen into its history when
    `alt_scrollback` is on (iTerm2 `MS:1712-1720`; patch 24 did it for ED 0 at home only).
    `Term.history_splices` and `take_history_splices`: leaving the alternate screen records
    `(main scrolled_off, rows spliced)`, so a holder of absolute row numbers (those below
    `scrolled_off` named history rows) can move them down by the rows inserted after them.
27. `term/mod.rs`: DEC mode 2048 (in-band resize reports), `Term.resize_reports`. DECSET and
    DECRST set and clear it (also inside a parameter list), DECRQM answers set or reset instead of
    not recognized, RIS clears it. The report itself is written by Termurion after a pty resize.
28. `term/mod.rs`: `Term.tabs_wrap` (iTerm2's tabsWrapAround, default false) and `put_tab`. A
    tab in the pending-wrap state does nothing (upstream wrapped the line); with `tabs_wrap` a
    tab at the last column (or pending wrap) wraps the line softly and moves to the first tab
    stop after column 0 (`MS:2795-2818`), whether DECAWM is on or off (`wrapline_always`).
29. `term/mod.rs`: `Term.resets` counts RIS (`reset_state`), so Termurion can stop an OSC 9;4 progress bar on
    a reset (iTerm2 `terminalDidReset`).
30. `term/mod.rs`: `Term.history_clears` counts scrollback clears (`ClearMode::Saved` with history), so
    Termurion's extra selections, numbered by buffer row, can drop when a clear renumbers the rows.
31. `term/mod.rs`: `Term::is_tab_stop(column)`, so the copy text model can tell a tab's blanks from
    typed spaces (13s Task 3).
32. `tty/windows/conpty.rs`: `LoadLibraryExW("conpty.dll", NULL, LOAD_LIBRARY_SEARCH_SYSTEM32)`
    instead of a bare load, so no conpty.dll beside the exe or in the current folder loads.
33. `term/mod.rs`: `TermMode::META_SENDS_ESCAPE` (bit 23), DEC mode 1036 (xterm metaSendsEscape). DECSET and
    DECRST set and clear it (also inside a parameter list), DECRQM answers set or reset, RIS clears it
    (`mode &= VI`). DECSTR clears it too (Termurion's byte list in `Screen::soft_reset` sends `?1036l`, as iTerm2's softReset does). Termurion reads it in `KeyOptions::effective`.

34. `grid/mod.rs`, `grid/resize.rs`: `Grid.grow_keeps_rows`. When set, growing the screen adds blank rows
    at the bottom and keeps the cursor row, instead of pulling scrollback down. Termurion sets it for
    a pty-backed screen, because ConPTY does the same and the two must agree on the prompt's row.
    `grow_columns` (lines merging) and `shrink_columns` (lines wrapping) likewise keep the top of the
    screen in place: the rows a merge would pull from history are not pulled, and the rows a wrap adds
    above the cursor move the text down into the blank rows under it before history takes any.

35. `term/mod.rs`: `Term::resize` leaves the main screen alone while the alternate screen is up, and
    `resize_main_to_current` resizes it once, to the size in force, when the alternate screen ends
    (`swap_alt` back, RIS). conhost does the same (`SCREEN_INFORMATION::_handleDeferredResize`). Step by
    step, a shrink pushed main rows into history and the next growth pulled none back, so after the
    program left, the grid's prompt sat far above ConPTY's.

36. `grid/row.rs`: `Row` has an `alt` flag (`alt()`, `set_alt()`), cleared by `reset` and kept by split
    rows. `term/mod.rs`: `swap_alt` sets it on the alternate screen's history rows as they join the
    main history, so session restoration can leave them out, and clears the wrap on the newest of
    them (its continuation was not kept). `grid/resize.rs`: reflow never joins an alternate row with
    a main one (`grow_columns` does not merge them, `shrink_columns` does not carry wrapped cells
    across; a row that stops at such a boundary keeps its wrap on its last column, counted as
    occupied so a later `reset` clears it), and `write_at_cursor`, an erase of a whole row (EL,
    ED's cursor row) and every row reset clear the flag on the row.

37. `term/mod.rs`: ED 1 (erase above) with the cursor on the second row erases the first row too.
    Upstream reset the rows above only from the third row down.

38. `term/mod.rs`: left and right margins. DEC mode 69 (DECLRMM) turns them on; `CSI Pl ; Pr s`
    (DECSLRM) sets them while it is on, and a bare `CSI s` saves the cursor while it is off.
    With margins narrower than the screen: LF, RI, SU, SD, IL and DL scroll only the columns
    between them (`scroll_lr`, never into history) and do nothing to the scroll edge row when the
    cursor is outside them; text wraps at the right margin to the left one; CR goes to the left
    margin; ICH and DCH stop at the right margin; origin mode counts columns from the left margin.
    RIS, mode 69 off and a resize reset them. tmux turns margins on for Termurion and redrew
    side-by-side panes wrongly without them. `Term::lr_active` is `pub` so kitty image cursor
    moves know when left/right margins are in force, and `Term::alt_epoch` counts alternate-screen
    switches and clears for direct kitty placement isolation.

39. `term/mod.rs`: where printing lands, for the cursor effects. `echo_armed` (set by a
    keystroke) makes the next printed character record its cell in `echo_point`. `print_watch`
    is a block of cells (top line, bottom line, first column, last column); a character printed
    inside it sets `watch_hit`. Termurion watches the tmux pane Enter was pressed in, so another
    pane's output does not hold back or fire that pane's done effect.

40. `term/mod.rs`: `erases`, a count of the ED 2 and ED 3 erases that ran (`ClearMode::All`, and
    `ClearMode::Saved` whether or not there was history to drop). Termurion's `Screen` reads it
    after each feed (with `resets` and the alternate screen exit) into `Screen.clears`, so FX
    profile detection forgets what a region showed once the screen was cleared.

41. `term/cell.rs`: `Cell` and `CellExtra` derive `Hash` (they already had `Eq`). Termurion's row
    cache (`src/scene_rows.rs`) keys a built row by the row's cells, so a row that did not change
    can be placed again instead of rebuilt. Needs `Hash` on `Color`, `Rgb` and `NamedColor` in vte.

42. `term/mod.rs`: printable ASCII parses fast. `Term.fast_ascii` (default true; false sends every
    character through `input`, the tests' oracle). In `input`, 0x20 to 0x7E is one cell without
    asking the width rule, and the regional indicator and pictograph checks are skipped (none of
    them can match ASCII). `Handler::input_ascii` (vte patch 4) writes a run a row segment at a
    time: wrap first when a wrap is pending, stamp the row once, clear the other half of any wide
    character written over (`clear_wide_for_write`, moved out of `write_at_cursor`), write the
    charset-mapped characters with the template's colors, flags and extra, add to `printed` and
    leave the cursor as `input` would. An armed echo lands on a segment's first cell and a print
    watch is hit when any of its cells is inside the block (patch 39, per segment). Insert mode,
    DECAWM off and left and right margins in force go through `input` per character.
    `ascii_bulk` counts the cells written in bulk, for tests.

43. `grid/row.rs`, `grid/mod.rs`, `term/cell.rs`: `Row::reset` calls `GridCell::reset_span`, which for
    `Cell` fills the occupied span with one blank built from the template, instead of resetting cell by cell (a recycled scrollback row was the biggest cost of
    a flood). Same result: `GridCell::reset` never depended on the old cell. `reset_per_cell`
    stays under `#[cfg(test)]` as the oracle (`bulk_reset_tests`).

44. `grid/storage.rs`, `grid/row.rs`, `grid/mod.rs`: `scroll_up` (region at the top) prefetches the row
    the next scroll will recycle (`Storage::next_recycled`: the row before `zero`, spare rows past `len`
    counted, as `rotate` turns them too; `Row::prefetch`: the occupied span and the last cell), so its
    memory is on the way while the line parses. x86_64 only (`_mm_prefetch`); the aarch64 hint cost 9%
    (Task 4b). Results in Task 14c's report.

45. `term/mod.rs`: rectangular area operations `copy_rect` (DECCRA), `fill_rect` (DECFRA, 32..=126
    and 160..=255 only), and `erase_rect` (DECERA) for VT400+, clipping to the screen or active
    margins in origin mode, copying through a temporary buffer for overlaps. Also `insert_blank`
    (ICH), `delete_chars` (DCH), and `erase_chars` (ECH) clear `input_needs_wrap` so they act on
    the last column right after printing there (while ICH and DCH still return early outside
    left/right margins), and `erase_chars` clamps `count` before adding to `start`.

46. `grid/row.rs`, `grid/resize.rs`, `term/mod.rs`: BDSM (`CSI 8 h` / `CSI 8 l`, `DECRQM 8`) and
    SCP (`CSI Ps SP k`). `Row` stores `rtl: bool` and `bidi_dir: u8` (cleared on `reset`, carried
    across `splice` and `shrink_columns`, merged by `absorb_tags`). `Term` tracks `bidi_explicit`,
    `bidi_dir`, `honor_bdsm`, `bidi_enabled`, and `is_rtl`; `write_at_cursor`, `input`,
    `input_ascii`, `copy_rect`, and `fill_rect` update per-row RTL metadata, and `reset_state`
    restores implicit mode and default direction.

47. `term/cell.rs`, `grid/mod.rs`, `grid/row.rs`, `grid/storage.rs`, `grid/resize.rs`,
    `term/mod.rs`: dual-mode light/dark SGR colors (`38:12/13`, `48:12/13`, `58:12/13`). `Cell`
    keeps the light variant in `fg`/`bg`/`underline_color` and stores optional dark variants in
    `CellExtra` (`dark_fg`, `dark_bg`, `dark_underline_color`). `Cell::blank_from` carries only `bg`
    and `dark_bg` (reusing `template.extra`'s `Arc` when it holds nothing else, zero heap
    allocations per cell) across `reset`, `reset_span`, `ResetDiscriminant`, erases (`EL`, `ED`,
    `ECH`, `ICH`, `DCH`, `DECERA`), `copy_rect` split wide edges, scrolls (`scroll_up`,
    `scroll_down`, `scroll_lr`), and `Grid::resize` (`grow_lines`, `grow_columns`,
    `shrink_columns`).

48. `term/mod.rs`: `Term.kitty_whole_replaces` counts whole-value kitty keyboard mode writes
    (`CSI = flags ; 1 u` via `Handler::set_keyboard_mode` with `Replace`), excluding push, pop,
    merge modes (2 and 3), alternate-screen swaps, and `clear_keyboard_modes` (local resets).

49. `term/mod.rs`: session lifecycle helpers. `Term::move_screen_content_to_bottom` (iTerm2's
    `moveScreenContentToBottom`: blank rows go in at the top of the main screen, only empty rows below
    the content are given up, marks move with their rows), `Term::slide_screen_up` (scrolls the whole
    main screen up into the history and moves the cursor with it, so a restored session returns to
    the rows it was saved on) and `Term::restore_scroll_region` (sets a saved scroll region without
    homing the cursor). `Term.scroll_region_sets` counts the regions a program set (DECSTBM that took
    effect), so a restored session can tell its saved region from one set since.

50. `term/mod.rs`: Window 3 emulation fixes (iTerm2 `d7bb3e289`). `scroll_up` and `scroll_down` return
    early when `lines == 0`. `insert_blank_lines` (IL) and `delete_lines` (DL) without L/R margins
    move the cursor to column 0 and clear `input_needs_wrap` when they act (`lines > 0` and inside
    the scroll region). `clear_screen` (`ClearMode::Below`, ED 0) leaves the cursor's row and its
    last column untouched while `input_needs_wrap` is set, erasing only `(cursor.line + 1)..` when
    below the cursor's row exists.

51. `term/mod.rs`: XTSAVE (`CSI ? Pm s`) and XTRESTORE (`CSI ? Pm r`) via
    `Handler::{save_private_modes, restore_private_modes}` (iTerm2 `515ec4aec`, `8491ed4ed`).
    `Term.saved_private_modes` stores at most one saved bool per supported DEC private mode number,
    queried from `private_mode_state` (shared with `report_private_mode`); `reset_state` clears
    it, and `Term::saved_private_modes_len` exposes its size.

52. `term/cell.rs`, `term/mod.rs`: `Flags` widened from `u16` to `u32` (uses existing padding so
    `Cell` stays 24 bytes), adding `Flags::OVERLINE` (bit 16). Set by SGR 53 (`Attr::Overline`),
    cleared by SGR 55 (`Attr::CancelOverline`) and `Attr::Reset`, and treated as non-empty by
    `GridCell::is_empty` (iTerm2 `abda4180e`).

53. `term/cell.rs`, `term/mod.rs`: DECSCA (`CSI Ps " q`), SPA (`ESC V`), EPA (`ESC W`),
    DECSED (`CSI ? Ps J`), DECSEL (`CSI ? Ps K`), DECSERA (`CSI Pt;Pl;Pb;Pr $ {`), and
    DECSTR (`CSI ! p`) (iTerm2 `d6e14191b`, `1945353fd`). `Flags::PROTECTED` (bit 17) is
    stamped onto newly written cells when DECSCA 1 or SPA is active (preserved across SGR 0,
    never set by `Cell::blank_from`). `Term` separates character protection (`char_protected_mode`)
    from screen protection (`screen_protected_mode`): `DECSCA` always puts the screen in DEC mode
    (DECSED, DECSEL, DECSERA skip protected cells; plain ED, EL, ECH erase them), `SPA` puts the
    screen in ISO mode (ED, EL, ECH, DECSED, DECSEL skip protected cells), `EPA` ends protection
    for new characters while leaving ISO mode active on screen, and RIS / DECSTR (`soft_reset` /
    `reset_protected_mode`) clear both. `Term::decsca_active` feeds DECRQSS `" q`, and
    `Cell::clear_content_keep_attrs` clears character/payload while preserving SGR attributes for
    DECSERA.

54. `term/cell.rs`, `term/mod.rs`: `Flags::OCCUPIED` (bit 18) marks cells written or filled by
    DECFRA/DECALN (`Cell::is_unoccupied` treats unwritten and erased cells as unoccupied).
    DECCARA (`change_rect_attrs`), DECRARA (`reverse_rect_attrs`, with `0` reversing bold,
    underline, blink, and inverse), and DECSACE (`set_attr_change_extent`) fold attribute lists
    into bit masks and walk the range in one pass (`rect_attr_walks`), leaving unoccupied cells
    alone in stream mode (iTerm2 `f7b26c134`, `b49a1fbe6`).

55. `term/mod.rs`: `Term.max_emulation_level` allows DECSCL (`set_conformance_level`) to raise
    `emulation_level` back up after lowering to VT100 (clamped to `max_emulation_level`) unless the
    terminal type restricts it (iTerm2 `29a67ae8f`). `resolve_rect` clamps corners to active margins
    in origin mode (iTerm2 `9bb64a674`), and `fill_rect` treats omitted or `0` character as space
    (iTerm2 `2b2223314`).

56. `term/mod.rs`: pending-wrap fixes at right margin and right edge (iTerm2 `876219284`).
    `backspace` and `move_backward` spend the first step cancelling `input_needs_wrap`;
    `linefeed`, `reverse_index`, `move_backward_tabs`, and `restore_cursor_position` clear
    `input_needs_wrap`; `erase_in_line` `Right` with `input_needs_wrap` erases past a right
    margin; `input`, `move_forward`, and `wrapline_always` respect left/right margins and clear
    `WRAPLINE` when margins are narrower than the screen.

57. `term/mod.rs`: `TermMode::SIXEL_DISPLAY_MODE` (bit 24) for DECSDM (`DEC` mode 80).
    `set_private_mode` and `unset_private_mode` set and clear it; `private_mode_state`
    reports it for `emulation_level >= 300` (for DECRQM and XTSAVE/XTRESTORE); `soft_reset`
    and `reset_state` clear it.

58. `grid/mod.rs`, `grid/resize.rs`, `term/mod.rs`: screen-level hooks for per-screen kitty
    graphics stores (`KittyScreenOp`, `take_kitty_ops`, `kitty_watching`,
    `kitty_primary_bottom_abs`, `last_reflow_delta`). `clear_viewport_min_rows` and
    `scroll_screen_into_history_with_min` include rows covered by direct kitty placements on the
    primary screen, `splice_counted` returns the fitted row count for folds and portholes,
    `resize_with_reflow_delta` isolates column-reflow `abs_base` shifts from vertical line
    resizing, `scroll_up_relative` branches on actual `abs_base` advancement, and `swap_alt`,
    `erase_in_display`, `reset_state`, `scroll_up_relative`, `scroll_down_relative`,
    `insert_blank_lines`, and `delete_lines` record stream-ordered ops so placements follow their
    screen across scrolls, ED 2, ED 3, RIS, resize, and alternate-screen transitions.

59. `selection.rs`: `Selection::anchors` and `Selection::set_anchors` read and replace the
    region's two anchors (point and side) and keep everything else, so Termurion can move a
    drag's ends past a line's trailing blanks as iTerm2's `extendPastNulls` does.

60. `term/mod.rs`: CSI 3 J on the alternate screen clears the main screen's history too, as
    iTerm2's one shared scrollback goes (`terminalClearScrollbackBuffer`), with a `ClearSaved`
    op for each screen whose history went.

61. `term/mod.rs`: DEC 47 and 1047 (`swap_alt_keeping_cursor`), as iTerm2's `VT100Terminal.m`
    handles them: the alternate screen keeps what it showed last time and the cursor keeps its
    place across the switch, with its colors, attributes and charsets; each screen keeps its own
    DECSC cursor; DECRST 1047 clears the alternate screen first. DECRQM answers both.

62. `term/mod.rs`: `scroll_down_relative` moves `kitty_primary_bottom_abs` down with the region
    (never past its bottom), so an ED 2 later in the same batch still pushes a scrolled image's
    rows into history.

63. `term/mod.rs`: DECSET and DECRST 1049, 1048 and DECSC/DECRC as iTerm2's `VT100Terminal.m`
    has them. 1049 always saves the shown screen's cursor, shows the alternate screen (or clears
    it when it already shows) and homes through the origin-aware `goto`; DECRST 1049 shows the
    main screen and restores its saved cursor, whichever screen was showing. 1048 saves and
    restores the cursor. DECSC also saves, per screen, the GL charset choice, origin mode and
    wraparound (`SavedModes`, iTerm2's `VT100SavedCursor`); DECRC restores wraparound only from a
    cursor that was saved. RIS forgets both; DECSTR saves the reset state.

64. `term/mod.rs`: `soft_reset` (DECSTR, and DECSCL through it) resets what iTerm2's
    `VT100Terminal.m` `softReset` resets, and no more: mouse reporting, focus reports, bracketed
    paste, BDSM, SCP and DECSACE stay; of the rendition, colors, bold, blink, invisible, the
    underlines, strikethrough and reverse go, and faint, italic, overline and the underline and
    dark-mode colors stay. It clears `Term.block` (the terminal's `currentBlockIDList`) and counts
    itself in `Term.soft_resets`, which the screen reads for its own share (its block list, mode
    2031).

65. `term/mod.rs`: `Term.tmux_mode`, set for a tmux pane. DECSC, DECRC and DECSTR's save then use
    only the main screen's saved cursor and its `SavedModes` slot, on either screen, as iTerm2's
    `savedCursor` does in `_tmuxMode` (`saved_slot`, `saved_cursor_mut`). DECRC keeps the
    restored cursor inside the screen it lands on.

To update alacritty_terminal, copy the new version here and apply these changes again.

66. `grid/mod.rs`, `grid/resize.rs`, `term/mod.rs`: a tmux pane follows tmux's count of scrolled
    lines (iTerm2 cc651f091). `Grid.pull_cap` limits the rows a grow pulls from history; the rest
    of the new rows are blank at the bottom and the rows left in history stay, a full history too.
    `Term.tmux_counts` (whether tmux counts a cell as written; None outside tmux panes) makes
    ED 2, ED 0 from home, ED 3 and RIS list a `TmuxClear` in `Term.tmux_clears`.
