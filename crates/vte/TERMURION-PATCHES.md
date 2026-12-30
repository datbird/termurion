# Termurion patches to vte 0.15.0

This is vte 0.15.0 from crates.io (Apache-2.0 OR MIT, see the LICENSE files), used through
`[patch.crates-io]` in Termurion's Cargo.toml. The examples, tests and docs are left out. Changes:

1. `lib.rs`: `State` is public and `Parser::state()` returns it. Termurion's output scanner
   (`src/osc.rs`) runs a second parser over the same bytes and reads where it is, so the
   scanner can never disagree with the parser that runs the screen about where a control
   sequence or a string starts and ends (milestone 13o, Task 2 fix 1).

2. `ansi.rs`: `CSI Pl ; Pr s` calls the new `Handler::set_left_right_margins` (DECSLRM). Its
   default saves the cursor for a bare `CSI s`, as before; alacritty_terminal decides by DECLRMM.

3. `ansi.rs`: `Rgb`, `Color` and `NamedColor` derive `Hash`, so `alacritty_terminal`'s `Cell` can
   be hashed. Termurion's row cache (`src/scene_rows.rs`) keys a built row by its cells.

4. `lib.rs`, `ansi.rs`: printable ASCII in bulk. `ground_dispatch` passes each maximal run of
   0x20 to 0x7E to the new `Perform::print_ascii` (default: `print` for each character) and
   everything else (controls, DEL, non-ASCII) one at a time as before, in order. `Performer`
   hands the run to the new `Handler::input_ascii` (default: `input` for each character) and
   keeps the run's last character for REP. alacritty_terminal writes a run's cells in one pass
   (its patch 42), the flood parse's largest cost.

5. `ansi.rs`: `Rect1` and `Handler::{copy_rect, fill_rect, erase_rect}` for DECCRA (`$ v`),
   DECFRA (`$ x`), and DECERA (`$ z`), passing the 1-based parameters (`0` for omitted/default
   bottom or right).

6. `ansi.rs`: `NamedMode::BidiSupport = 8` for BDSM (`CSI 8 h` / `CSI 8 l` / `CSI 8 $ p`).

7. `ansi.rs`: `Attr::{DualForeground, DualBackground, DualUnderlineColor}` for colon-only
   dual-mode light/dark SGR colors (`38:12`, `38:13`, `48:12`, `48:13`, `58:12`, `58:13`).

8. `params.rs`, `lib.rs`, `ansi.rs`: `Params::is_explicit(index)` tracks whether a CSI parameter
   received ASCII digits (`0` vs omitted). `CSI 0 S` (SU) and `CSI 0 T` (SD) pass `0` through to
   the handler instead of turning `0` into `1`, while omitted (`CSI S`, `CSI ; S`, `CSI T`) still
   default to `1` (iTerm2 `d7bb3e289`).

9. `ansi.rs`: `PrivateMode::new` is public, `Handler` adds `save_private_modes` and
   `restore_private_modes`, and `CSI ? Pm s` (XTSAVE) / `CSI ? Pm r` (XTRESTORE) dispatch to them
   (iTerm2 `515ec4aec`, `8491ed4ed`).

10. `ansi.rs`: `Attr::{Overline, CancelOverline}` for SGR 53 and SGR 55 (iTerm2 `abda4180e`).

11. `ansi.rs`: DECSCA (`CSI Ps " q` -> `set_character_protection`), SPA (`ESC V` -> `start_protected_area`),
    EPA (`ESC W` -> `end_protected_area`), DECSED (`CSI ? Ps J` -> `selective_clear_screen`),
    DECSEL (`CSI ? Ps K` -> `selective_clear_line`), DECSERA (`CSI Pt;Pl;Pb;Pr $ {` ->
    `selective_erase_rect`), and DECSTR (`CSI ! p` -> `soft_reset`) (iTerm2 `d6e14191b`, `1945353fd`).

12. `ansi.rs`: DECCARA (`CSI Pt;Pl;Pb;Pr;Ps... $ r` -> `change_rect_attrs`, omitted `Ps` defaults
    to `0`), DECRARA (`CSI Pt;Pl;Pb;Pr;Ps... $ t` -> `reverse_rect_attrs`, omitted `Ps` defaults to
    `0`), DECSACE (`CSI Ps * x` -> `set_attr_change_extent`), and DECSCL (`CSI Pl;Pc " p` ->
    `set_conformance_level`) (iTerm2 `f7b26c134`, `b49a1fbe6`, `29a67ae8f`).

13. `ansi.rs`: `CSI 14 t` is not dispatched to `text_area_size_pixels`. Termurion's scanner holds
    the sequence and its screen answers only a trusted terminal (iTerm2 `cb639f98e`).

14. `lib.rs`, `ansi.rs`: a DCS keeps bytes from 0x80 up (UTF-8 text), and 0x9C ends it only when
    `Parser::set_c1_controls` (also on `Processor`) is on, as in an ASCII or Latin-1 session. The
    input is UTF-8, so a 0x9C after 0xC3 is then a letter's second half (iTerm2 `c7f29ab63`).

15. `ansi.rs`: an unknown underline style (`4:6` and up) is ignored (iTerm2 `691f87977`).

To update vte, copy the new version here and apply these changes again.
