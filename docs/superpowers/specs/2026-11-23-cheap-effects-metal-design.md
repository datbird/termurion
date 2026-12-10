# Cheap effects and full Metal on macOS: design

Date: 2026-11-23. Target release: 1.1.12 on Windows, macOS and Linux.

## Intent

An effect must be cheap enough that a person turns it on just for fun and
gives up nothing that matters. The owner's words: "at the heart I want this
to be really performant", and "so reasonable that if someone wants to use
just for fun they are not compromising in any major way performance."

## Where we are (measured on the macOS VM, 1.1.11, 2 passes)

All 13 effects cost about the same. The shader is not the cost. The fixed
work around each animation frame is the cost.

| config | idle CPU % | stream20 CPU % | claude CPU % | idle frames/s |
|---|---|---|---|---|
| Ghostty, its effect | 5.5 | 11.8 | 7.3 | 60.0 |
| Termurion, no effect | 0.7 | 12.6 | 7.5 | (no animation) |
| Termurion, 13 effects (range) | 8.4 to 9.6 | 12.6 to 16.8 | 11.3 to 12.8 | 27.4 to 27.9 |

CPU per animation frame: Termurion about 3.2 ms, Ghostty about 0.9 ms.
Termurion draws about 28 frames/s because the default "Effects animation"
setting (Balanced) caps effects at 30 frames/s and pauses them after 2
minutes idle. Ghostty draws 60. At 60 frames/s Termurion's effect would
cost about 19% idle CPU today, so the per-frame cost is the real target.

A profile shows the time goes to:

1. wgpu-core work on each submit (validation, tracking, encoder setup).
2. Copy passes around the effect (scene to effect input, effect output to
   the surface).
3. `App::render` bookkeeping that runs even when only the effect moved and
   no cell changed.

## Goals

1. Every row of the table above meets or beats Ghostty, with and without an
   effect, on macOS. On a row where a doable major change can beat Ghostty
   by a clear margin, take it.
2. Per-frame CPU drops to Ghostty's level or below (about 0.9 ms), so
   every "Effects animation" choice gets cheaper. At the new 60 frames/s
   default, every effect row meets or beats Ghostty's effect row.
3. Windows and Linux get the shared effect fixes and a measured gain.
4. One matching 1.1.12 release on all 3 OSes, installed on the Windows host, the Linux laptop and
   the owner's Mac.
5. Docs reflect reality (see Documentation).

## Non-goals

- New effects, or new effect settings.
- Metal on Windows or Linux. They keep wgpu.
- Changes to the flood, parse or text paths that 1.1.11 shipped.

## Anti-goals (a failure even if it works)

- Any pixel change in any effect, or in plain text. Output stays
  byte-equal to 1.1.11.
- Any timing change: an effect keeps its speed, phase and look.
- A silent fallback. If Metal fails to start, the user sees an error. The
  app never quietly drops to another path.
- Faster numbers bought by a lower frame rate, a smaller surface or
  skipped frames the eye can see.

## Decisions the owner made

- macOS uses Metal for everything: text, cells, cursor, effects and
  present. ("everything on macOS, go full Metal")
- Windows and Linux are included, with matching releases on all 3 OSes.
- Target: the Ghostty numbers, unless a doable major change does better.
- Default effect rate: a new 60 frames/s cap, even on 120 Hz screens.
- The README is updated to reflect reality and spotlights the many days of
  optimization, performance and accurate-rendering work. It links a new
  `docs/PERFORMANCE.md` with tables that compare terminals and name no
  hardware.

## How (decided parts)

### macOS: full Metal

- A Metal renderer replaces wgpu on macOS for the whole frame.
- Effect GLSL keeps its source. naga translates it to MSL at build or load
  time, the same translation wgpu uses now. This keeps pixels byte-equal.
- Text: the glyph atlas and cell layout stay the same data. Only the
  submission layer changes.
- During the move, the wgpu path stays on macOS behind a hidden switch, so
  every bench and pixel test can run A/B. The switch and the wgpu macOS path
  are removed before 1.1.12 ships.
- A Metal start failure shows an error dialog with the reason, and the
  app does not try another API. GPU-lost recovery on macOS remakes the
  Metal device; if that fails, the existing "restart Termurion" banner
  shows. (my call)
- Screenshot, promo-shot and readback paths also run on Metal, so tests
  see what users see. (my call)

### All OSes: shared effect fixes

- Draw the effect straight into the surface where the effect allows it, and
  cut the copy passes.
- An animation-only frame (no cell changed) skips the `App::render`
  bookkeeping and reuses the last frame's cell data.
- "Effects animation" gets a new choice, capped at 60 frames/s even on
  a 120 Hz screen, and it becomes the default (owner's decision). This
  matches Ghostty frame for frame. Full (display rate), Balanced (30) and
  Light (15) stay, so users CAN still lower the rate (owner's rule). The
  lower choices keep their labels, caps and pauses, and get cheaper too.

## Proof

- Pixel tests: every effect and plain text, compared byte for byte against
  1.1.11 output, on each OS (GL path on Linux CI, Metal on the macOS VM).
- Bench: `scripts/draw-bench` on the macOS VM with configs termurion, all 13
  `termurion-fx-*`, ghostty, ghostty-fx and iterm2, workloads idle,
  stream20, claude and flood. The 13-effect support in the scratchpad copy
  goes into the repo script.
- Windows and Linux: the same workloads, timed against the comparison
  terminals below.
- The owner's Mac: the 120 Hz check repeats (it was 25.3% with Lightning
  on 1.1.11).

## Documentation

- `README.md`: renderer badge and feature list match reality (Metal on
  macOS, wgpu on Windows and Linux). A short section spotlights the
  performance, memory and accurate-rendering work, with a link to
  `docs/PERFORMANCE.md`.
- `docs/PERFORMANCE.md` (new): one table per OS and workload, with and
  without an effect, CPU %, frames/s, MB/s and memory, Termurion against the
  other terminals. No hardware names. It also shows the Termurion history
  from 1.1.0 to 1.1.12 where we have numbers.
- `docs/FIXES.md`, `docs/ROADMAP.md`, help docs and installer: the usual
  version and entry updates.

## Builder's calls (marked as mine, the owner can change them)

- Comparison terminals. macOS: Ghostty and iTerm2. Windows: Windows Terminal
  and WezTerm. Linux: Ghostty, Alacritty and the desktop terminal (Ptyxis on
  the the Linux laptop).
- PERFORMANCE.md includes the 1.1.0 to 1.1.12 history.
- Pixel proof: the reference images come from a 1.1.11 build on the same
  OS. The target is an exact match. Where only float rounding in the MSL
  compile differs, at most 1 step per color channel is allowed, and every
  such difference is listed in the ledger. Any larger difference is a bug.
- Copy-pass cuts: the renderer reads from naga IR whether an effect
  samples the scene texture. Effects that do keep a scene copy; effects
  that do not draw straight into the surface. No manifest change, so user
  plugins keep working unchanged.
- Animation-only frames: the builder audits all 13 effects for per-frame
  cell, cursor or selection inputs, and keeps those inputs updated.
- A backend-neutral layer is split out of `App::render` only as far as
  Metal and wgpu need to share it.
- naga MSL translation runs at build time if that is simpler and keeps
  plugin loading working for user plugins. Otherwise at load time.

- The new choice is named "Smooth" and stored as a new setting value, so
  the old values keep their meaning. A user who saved a choice keeps it.
  Smooth pauses after 2 minutes idle, like Balanced. Help docs and the
  iTerm2 label table get the new choice.

## Left to the builder

- The Metal crate (metal-rs, objc2-metal or similar) and module layout.
- The order of work, as long as each step keeps pixels byte-equal and the
  A/B switch works until the end.
- How the animation-only frame is detected.
