# Flood on par: design

Date: 2026-11-27. Target release: 1.1.13 on Windows, macOS and Linux.

## Intent

The owner's words: "get flood performance up to par" with Ghostty, and from
the last project, "at the heart I want this to be really performant". A
flood of output (`cat` of a big file, a build log, a test run) should read
as fast as Ghostty on the same machine, and cost no more CPU per MB/s.

## Where we are (1.1.12, measured 2026-11-27)

Evidence lives in `.superpowers/research/2026-11-27-flood/`
(`mac-flood-profile.md`, `win-flood-profile.md`, `linux-flood-profile.md`).
Every number below comes from those reports. Each table is one session;
do not compare across OSes.

macOS, 20 s flood, 220 columns, same session:

| Run | MB/s | CPU % (app + host) | CPU per MB/s |
|---|---|---|---|
| Ghostty (4 runs) | 114.7 to 126.6 | 248.5 to 251.6 | 2.0 to 2.2 |
| Termurion 1.1.12, hosted (default, 7 runs) | 79.1 to 86.4, median 84.4 | 258 to 263 | 3.1 |
| Termurion, `RunJobsInServers = false` (2 runs) | 100.6, 101.9 | 180.7, 180.9 | 1.8 |
| Raw pty ceiling, a reader that spins | 173 to 174 | 100 (one core) | |
| Raw pty ceiling, blocking reads | 74 to 78 | 57 | |

Windows: Termurion 185.8 MB/s median at 247 to 260% CPU. The ConPTY
ceiling (a null consumer on Termurion's own reader) is 196, Windows
Terminal 196.9. OpenConsole's one console thread sits at 95 to 100% of a
core in every terminal. There is no Windows Ghostty. Termurion is at 94.5%
of the ceiling, so Windows can gain about 6% in MB/s at most; the rest of
the goal shows as CPU.

Linux: Termurion 59.4 MB/s at 211% CPU (3.55 per MB/s), Ghostty 13.6 MB/s
at 129.6% (9.5 per MB/s). Termurion is already 4.4x Ghostty there, so
Linux is not the parity target. The raw ceiling of that machine is 112 to
114 MB/s, and Termurion reaches 53% of it.

What limits the flood, by OS:

- **macOS: the host relay first, then the main thread.** With the shell's
  pty read inside the app, Termurion takes 101 MB/s at 181% CPU, against 84
  MB/s at 260% through `termurion-host`. The relay costs about 80 points of
  CPU and about 18 MB/s. Each byte takes 7 user copies, 4 kernel copies, 4
  threads and 4 wakeup handoffs per 16 KiB. The copies are 1 to 2% per
  thread; the cost is the threads and wakeups. Without the host the main
  thread is saturated (95 to 100%: parse 53%, render 41%), which caps the
  rate near 100 MB/s.
- **Linux: the main thread.** It is 87% busy: frame build and draw 61%,
  parse slices 30%. `Renderer::prepare` is 41% of it and shaping 25%.
  Turning off Parse output while a frame is drawn halves the rate (27.8
  MB/s), so throughput is bound by parse and draw sharing the main thread.
  The host reader is 47% of a core on 168k reads a second, but it outruns
  the producer.
- **Windows: ConPTY.** The main thread is still saturated (95 to 97%:
  about 62% frame build and draw, 35% parse), and heap calls are about 20%
  of it.

Shared per-byte costs, from every report:

- `Row::reset` in `Grid::scroll_up`: 12.0% of the macOS main thread (about
  23% of parse), 28% of Windows parse, 38.6% of the Linux parse worker.
  Once the scrollback is full, every scrolled line resets about 90 cells of
  32 bytes, then `input_ascii` writes the same cells again.
- `input_ascii`: 16.9% of the macOS main thread, 23.3% self on the Linux
  worker, part of the 29% `Term::input` share on Windows.
- `osc::Scanner::scan_spans`, a second pass over every byte: 6.1% (macOS),
  8.4% plus 2.6% for its `Tap` parser (Linux), 5% (Windows).
- `from_utf8`: 2.6 to 3.5%.

## Goals and targets

All targets are measured in one session, interleaved with the comparison
terminal, by the fixed benches (item G).

1. **macOS:** flood MB/s at or above Ghostty's MB/s in the same session,
   and CPU per MB/s at or below Ghostty's.
2. **Windows:** flood MB/s within 2% of the ConPTY ceiling measured in the
   same session (the null consumer), with less CPU than 1.1.12 in that
   session.
3. **Linux:** flood MB/s no lower than 1.1.12 in the same session, with
   less CPU.
4. **No regressions:** the idle, stream20 and claude rows are not worse
   than 1.1.12 on any OS, with and without an effect.
5. **Pixels:** every pixel unchanged. The existing pixel tests and the
   `metal_` hash tests pass without re-recording anything.
6. One release, 1.1.13 (patch bump), the same version on all 3 OSes.

## Non-goals

- Effects work of any kind.
- iTerm2 parity features.
- Making ConPTY itself faster.

## Anti-goals (a failure even if it works)

- Any pixel change, in a flood or anywhere else.
- A number bought by a lower frame rate, skipped frames the eye can see,
  or output that shows late or out of order.
- With the new switch off, any change in behavior from 1.1.12.
- A silent fallback that hides an error. A handover that fails is logged
  with its reason and the session stays on the relay, which is the
  documented old path, not a hidden one.

## Decisions the owner made

- The session host hands the pty to the app, and the app reads it
  directly, as iTerm2 does. This sits behind a Settings switch.
- **The switch's default is whichever mode measures faster on each OS.**
  The rule: on each OS the default follows the flood bench (higher MB/s and
  lower CPU per MB/s), and only if idle and claude are not worse. The
  measured result is recorded in this spec's done-when for item A and in
  `docs/PERFORMANCE.md`. Expected from the profiles: on for macOS and
  Linux. On Windows it stays off (the relay) unless the `DuplicateHandle`
  spike measures a gain.
- The switch exists on every OS where the handover works. If Windows does
  not ship the handover, the switch is not shown there.
- With the switch off, the old relay stays: a full replay after an app
  crash, exactly as 1.1.12.
- With the switch on, a reattach after an app crash misses the output that
  arrived after the handover. The session itself survives.
- Every pixel unchanged; same version on all 3 OSes; version 1.1.13.

## The Settings switch

iTerm2 has no matching control: it always reads the pty in the app, and
its only related key is `RunJobsInServers` ("Enable session restoration."),
which Termurion already has. So the switch uses plain wording in the same
section style, and the schema comment says "Termurion's own (iTerm2 has no
such key)", like `ParseWhileDrawing`.

- Place: Settings > Advanced > Session, right after "Enable session
  restoration.", and disabled while that one is off (there is no host to
  hand over from).
- Key (my call): `ReadSessionOutputInApp`, bool, default per OS by the rule
  above.
- Label: "Read session output in Termurion, not through termurion-host."
- Help: "Read session output in Termurion, not through
  termurion-host.\nWhile a window shows a session, Termurion reads the
  program's output itself. A flood of output is faster and uses less CPU.
  Sessions still survive crashes, force quits, and upgrades, but after a
  crash the session shows only the output from before Termurion took over,
  then the live session. Turn this off to keep a full replay after a
  crash.\nThe change applies to sessions as they attach."
- `docs/parity/02-global-settings.md` gets no row (not an iTerm2 key); the
  help page that covers session restoration, if one exists, gets a short
  paragraph. Otherwise the setting's help text is the documentation.

## Scope

Each item gives the measured reason, the expected gain, and the done-when
test. Gains marked "guess" are not measured.

### A. Pty handover

**Reason.** On macOS the relay costs about 80 CPU points and 18 MB/s
(84.4 hosted against 101 without the host, same session). Making the relay
cheaper does not work: 64 KiB chunks (4x fewer frames, sends and wakes)
gave +4% at the same CPU. On Linux the host takes about 57 core-percent
(reader 47, pump 6.2, socket writer 3.1, plus 3.7 for the app's receive
thread) without being the limit. On Windows the host is 12 to 16% in all.

**Design (macOS and Linux).** A new protocol version, 7, in
`src/host_proto.rs`. Hosts at version 6 and older keep the relay.

1. The app asks for a direct attach (`Attach` with a direct flag) only
   when the switch is on and the host's `Welcome` says version 7 or later.
2. The host parks that session's pty reader: it sets the stop flag, wakes
   the reader, and waits until the reader thread says it is parked. From
   then on the host holds the master fd but never reads it.
3. The host pushes every chunk the reader already read into the ring and
   sends the ring tail as `Output` frames, as today.
4. The host sends a `Handover` message carrying the master fd as an
   `SCM_RIGHTS` message on the host socket (`src/platform/unix/ipc.rs`).
5. The app parses every frame that came before `Handover`, and only then
   starts its own reader on the fd: the same `start_reader` and `Budget`
   as `Io::Local` (`src/pane.rs` `Io::Hosted`, `src/host_client.rs`).
6. Typing goes straight to the fd (one hop less). Resize goes through the
   host as today, so the host keeps the size it restores with (my call; the
   builder may move it if it measures a gain).
7. Exit and pending reporting stay in the host: it still owns `waitpid`.
   The app treats EOF or EIO on its fd as "wait for the host's exit
   message".
8. Hand back: on a graceful detach or Goodbye, the app stops its reader,
   joins it, parses what it read, and only then sends `Released`. The host
   unparks on `Released`, or on the socket closing when the app crashed or
   was killed (the kernel has then closed the app's copy of the fd).

**Handover safety (each is a test).**

- Bytes the host already read reach the app first (steps 2 to 5).
- Host and app never both read. The host's reader parks before the fd is
  sent and unparks only after `Released` or the socket closing. One flag
  under one lock, and the reader checks it before every read.
- Older hosts (protocol 6 and older) get the relay, with no change.
- The switch off means today's behavior exactly: no direct flag is sent,
  and the version 7 host serves the session as version 6 did.

**Windows.** Spike `DuplicateHandle` of the ConPTY output pipe's read
handle into the app process (the app reads it with the same reader as a
local ConPTY). The expected gain is CPU only, at most the host's 12 to 16%
less the reader's new cost in the app (guess: 5 to 10 points), because
ConPTY sets the MB/s. Ship it on Windows only if it measures a gain under
the default rule. Otherwise Windows keeps the relay, the switch is not
shown there, and `docs/PERFORMANCE.md` and FIXES say so.

**Expected gain.** macOS: hosted reaches the no-host rate, about 100
MB/s, and CPU drops about 80 points (to about 181%). Linux: no MB/s gain
before B, since the main thread is the limit; CPU drops by the relay share
(guess: 10 to 15 points, since the reader's cost moves into the app).

**Done when.**

- `host::tests`: attach, detach and reattach in a loop during a flood; the
  app side receives every byte exactly once, in order, across each
  handover and hand back.
- A test with a pre-handover backlog in the ring: those bytes come first.
- A test against a version 6 host: the relay is used.
- A test with the switch off: the wire traffic matches 1.1.12's (no direct
  flag, no `Handover`).
- An app-crash reattach (`kill -9` of the app, the host reopens it): the
  same shell pid, the pre-handover output, and a live prompt.
- `relay_bench` becomes a direct-against-relay bench.
- Flood bench, hosted with the switch on, reaches the
  `RunJobsInServers = false` rate in the same session (within 3%).
- **Default per OS (measured, Task 18):** macOS: direct (122.79 MB/s
  against relay 107.52, Ghostty 121.58; 1.56 CPU per MB/s against 2.03),
  Linux: direct (75.87 MB/s against relay 71.95; 2.86 CPU per MB/s against
  3.28), Windows: relay, the switch not shown (Task 11 kept the relay; relay
  221.91 MB/s). The same table goes in `docs/PERFORMANCE.md`.

### B. A parse thread that keeps running

**Reason.** The main thread parses and draws in turns, and it is the
limit on macOS once the relay is gone (parse 53%, render 41%, saturated)
and on Linux now (87% busy). Today's worker (`src/app/parse_meanwhile.rs`)
parses only inside `render_frame`, and the main loop's slices drain the
output before the frame starts, so `parse_owed` is false and no job is
lent. On macOS the worker ran on 43 of about 1,200 frames without the host.
On Linux, where it does run, it is worth 2x (59.4 against 27.8 MB/s).
Ghostty parses on its io-reader thread; the renderer takes the terminal
lock briefly (its io-reader waits on it 29% of the time).

**Design.**

- **Ownership change for `Pane`.** A pane that `parses_alone()` (no tmux,
  SSH or coprocess hook) moves its parse state (the screen, the vte
  parser, the OSC scanner and the output queue) into a shared `ScreenCell`
  behind one mutex, the renderer lock. A persistent parse thread owns
  parsing for those panes. It takes the lock per chunk, or per 4 ms slice
  as today, and releases it between slices. The main thread keeps the rest
  of `Pane` (UI state, hooks, triggers' actions, API state) and takes the
  lock only for `build_frame`'s read of the rows and for its own short
  writes (selection, resize, clear). tmux, SSH and coprocess panes stay on
  the main thread as today.
- **Trigger order.** The parse thread never runs a trigger's action. It
  queues `Parsed` results (trigger matches, API output, replay frames,
  title and bell events) in parse order on one queue per pane. Main drains
  that queue in order in `pump_tail` before it builds the next frame, so a
  trigger's effect lands in the same order relative to the output as in
  1.1.12. A trigger that must act before more output parses (for example
  one that injects input) uses today's rule; the builder lists every such
  trigger and keeps its order with a test.
- **Draw reads no pane.** `the_scope_reads_no_pane` (a source-scan test)
  becomes `the_draw_reads_no_pane`: the frame build reads only the locked
  `ScreenCell` and main-owned fields, never a field the parse thread
  writes. A frame reads a consistent screen because it holds the lock for
  the whole row read.
- The lend-during-draw worker is removed. `ParseWhileDrawing` keeps its
  meaning: off parses on the main thread in slices, exactly the 1.1.10
  path the setting promised.
- Wakeups: the parse thread sleeps on the pane queues and wakes the main
  loop once per parsed batch (coalesced to the frame cadence), not per
  chunk.

**Expected gain.** macOS: the cap rises from about 100 MB/s to the
reader's limit, about 120 to 125 MB/s (from the Mac report), and the main
thread frees about half a core. Linux: the main thread loses its 30% parse
share (guess: +20 to 40% MB/s, since frame build becomes the limit).
Windows: CPU only, plus fewer joins (3% of main).

**Done when.**

- `the_draw_reads_no_pane` passes.
- `the_worker_parses_like_the_slices` (renamed for the thread) passes: the
  thread and the slices give the same screen for the golden inputs.
- The golden pane frames (`tests/fixtures/pane-frames`) and every pixel
  and `metal_` hash test pass without re-recording.
- A trigger-order test: a flood with triggers gives the same action order
  as 1.1.12.
- Flood bench with `RunJobsInServers = false` on macOS reaches at least
  115 MB/s (guess-based gate; the real gate is target 1).

### C. The pty reader leads the writer

**Reason.** Termurion's reader finds the tty empty on only 10 to 20% of
its reads, Ghostty's on 28 to 45%, so Ghostty always waits on the writer
and never the other way round. `start_reader`
(`src/platform/unix/pty.rs:546`) spins only 16 times (`SPINS`), then
sleeps in `poll`. Every 16 KiB it adds a `poll(0)` on the wake pipe
(`woken(0)`; 98k to 123k a run) and a fresh 16 KiB `to_vec` plus a channel
send. Each syscall costs about 3 to 4.5 us of trap cost on the macOS test
machine. A spin reader reaches 173 MB/s there; blocking reads reach 75.

**Design.** Spin by time (guess: 50 to 100 us of EAGAIN reads) rather than
16 tries, then `poll` as today. Check the stop flag with an atomic, not a
`poll(0)` per chunk; the wake pipe stays for the sleep. Reuse chunk
buffers (a pool the parser hands back) instead of a fresh Vec per chunk.
The `Budget` mutex per read may become an atomic. Shared with Linux, and
with the host's reader while the relay is used.

**Expected gain.** +5 to 15% on top of A and B on macOS (from the Mac
report). About 1 to 3% more CPU while flooding (spinning), none at idle,
since the spin ends in `poll`.

**Done when.** The existing reader tests pass with the time-based spin
(the `SPINS` test is rewritten for time). The flood bench shows the reader
missing on at least 25% of reads on macOS (Ghostty's range). Idle and
claude CPU are not worse than 1.1.12 in the same session.

### D. Parse per-byte cost

**Reason.** See "Shared per-byte costs" above: `Row::reset` 23 to 39% of
parse, `input_ascii` 17 to 29%, `scan_spans` 5 to 8% plus its `Tap`
parser.

**Design.**

- `Row::reset` (`crates/alacritty_terminal/src/grid/row.rs:124`): reset
  the recycled row with a bulk fill from the template
  (`fill` or `copy_from_slice` when the template cell has no extra data)
  instead of cell by cell. If that is not enough, try a lazy reset (the
  row keeps an "occupied" mark and cells past it read as the template).
  The lazy form changes a grid invariant, so it ships only with its own
  tests (guess: the bulk fill alone halves the cost).
- `input_ascii`: write a run of cells in one pass, with one bounds check
  and one attribute clone per run, not per cell.
- `scan_spans` (`src/osc.rs`): skip the whole chunk when it has no `ESC ]`,
  0x9D or DCS start, using `memchr` on the pair, not on every ESC (a
  colored flood has an ESC every few bytes, which is likely why the
  existing skip still costs 6%; guess). Carry the scanner's state across
  chunks, so a sequence split at a chunk edge is still found.
- Pool the chunk Vecs (shared with C).

**Expected gain.** +20 to 30% parse rate (Mac report). It helps every OS
and both the relay and direct paths.

**Done when.** The golden fixtures, `fast_parse_tests` and the OSC tests
pass, plus a new test for an OSC split at every byte position across two
chunks. A parse microbench shows `Row::reset` under 10% of parse on the
flood block.

### E. Flood frames re-shape every row

**Reason.** Linux: `Renderer::prepare` is 41% of main, shaping 25%, drops
of the per-row `(cosmic_text::Buffer, Spans, ...)` 5.8%, malloc and free
about 16%. Windows: shaping and layout 38% of draw, heap calls 41% of draw
(about 20% of the whole main thread). macOS: cosmic-text shaping 26% of
main. In a full flood almost every row is new text each frame, so the
shape caches miss (`ShapeRunCache::get` 4%).

**Design.**

- Key the row's shaped result by its content (cells and attributes), not
  by its row index, so a row that only moved up the screen keeps its shape.
  Skip shaping for rows whose content did not change. This mostly helps
  stream20, claude and slower floods; in a full flood it helps little
  (guess).
- Cut the heap churn on that path: keep each row's `Buffer`, shaped glyph
  Vecs and `AttrsList` across frames and reuse them, instead of building
  and dropping them per frame.
- Pixels must not change: the cached or reused path must produce the same
  glyph positions as a fresh shape.

**Expected gain.** Guess: 10 to 20 points of main-thread CPU in a flood on
Windows and Linux from the heap work, more on stream20 and claude.

**Done when.** Every pixel and `metal_` hash test passes without
re-recording. A test shapes the same rows fresh and through the cache and
compares glyph positions. Heap calls drop on the Windows main-thread
profile, and stream20 and claude are not worse.

### F. Windows ConPTY pipe buffer size

**Reason.** `CreatePipe(..., 0)` (`src/platform/windows/pty.rs`, two
places) gives the default small buffer. A 1 MiB buffer lifted the
null-consumer ceiling from 196 to 200 MB/s and Termurion from 187.3 to
190.8 median (3 runs each, within noise).

**Design.** Measure only: try 1 MiB on the output pipe, keep it if it
helps.

**Done when.** 3 interleaved rounds each way in one session. Keep it if
the median rises and CPU is not worse; otherwise revert, and say so in the
report.

### G. Bench fixes

**Reason.** The Windows bench divides the bytes by a wall time that
includes about 4 s of block preparation, so flood MB/s reads about 25%
low (135 against 182 on the same run), and every Windows flood number in
`docs/PERFORMANCE.md` is low. The restore fix (799b6a88) brings settings
back after a crash, but a terminal the bench left running after a crash
stays running.

**Design.**

- `scripts/draw-bench-win.ps1`: time only the flood loop (start the clock
  after the block is built); check the macOS and Linux benches for the
  same mistake.
- All three benches: record the pid of each terminal they start in their
  work folder, and on the next start kill only those pids if they are still
  running. Never match by name, so the owner's own terminals are safe.
- Fold the profiling modes from the macOS research (per-thread and
  syscall counts, sample every pid, one setting per run) into
  `scripts/draw-bench` (my call).
- Rerun the Windows flood and correct its MB/s in `docs/PERFORMANCE.md`
  (a rerun, not a scaled number).

**Done when.** A Windows flood run reports the flood-loop rate (it matches
the null-consumer method within noise). A bench killed mid-run, then
started again, leaves no terminal of its own running and none of the
owner's touched. `docs/PERFORMANCE.md` shows the corrected Windows flood.

## Order of work

1. **G** first, so every later number is right.
2. **D**, small and low risk, helps every OS and the relay path, so it
   gains even where the switch is off or Windows keeps the relay.
3. **A**, the largest macOS gain (about +18 MB/s and -80 CPU points).
   Without it, B's gain cannot show hosted on macOS, because the relay
   limits first (halving the frame rate gained only 3% hosted).
4. **B**, the next macOS cap and the Linux limit; it also helps the relay
   path.
5. **C**, the margin over Ghostty on macOS.
6. **E**, CPU on Windows and Linux.
7. **F**, any time on Windows.

After each step: the flood bench against no-host and Ghostty in the same
session on macOS, Termurion against 1.1.12 on Windows and Linux, plus the
idle, stream20 and claude rows. Then the final full bench on all 3 OSes
sets the switch default per OS.

## Risks

- **Restore after a crash with the switch on.** The ring no longer sees
  output after the handover, so the reattach shows only the
  pre-handover output and then the live session. This is the owner's
  accepted trade. The builder checks what `Attach { since }` and
  `Attached { from, dropped }` show in that case, and that the pane does
  not look broken (no stale "dropped" banner that misleads).
- **Two readers on one fd** loses or splits bytes. Covered by the park
  handshake and the byte-exact loop test.
- **A host that dies while the app holds the fd.** The app's reader keeps
  working, but the shell's parent is gone. Behavior must match 1.1.12's
  host-died case; a test covers it.
- **Lock contention in B.** If the frame build holds the renderer lock
  long, the parse thread waits (Ghostty's waits 29%). The row read under
  the lock must copy, not shape.
- **Trigger order in B.** A trigger effect that lands late or in a
  different order is a correctness bug. Covered by the order test.
- **Pixel drift from D or E.** Covered by the golden fixtures and the
  pixel and `metal_` hash tests, which must pass without re-recording.
- **Spin cost in C** on battery or a busy machine. Bounded by time, and
  the idle and claude rows gate it.
- **Noise.** Flood rates move about 20% between sessions (Ghostty itself
  read 90 and 122 MB/s in two sessions). Every target is a same-session,
  interleaved comparison.

## Documentation

- `docs/FIXES.md`: a new entry for the flood work, with the measured
  before and after per OS.
- `docs/PERFORMANCE.md`: the new flood rows per OS, the per-OS default of
  the switch and the numbers behind it, and the corrected Windows MB/s.
- `schema/global.toml`: the new switch and its help text.
- `docs/ROADMAP.md`, help pages and installers: the usual 1.1.13 version
  updates.

## Builder check answers (2026-11-27)

A builder read this spec before planning. Its questions and the answers:

1. **Bench machines.** The builder runs every bench itself: macOS on the the macOS VM VM
   (`ssh the macOS VM`, scripts/draw-bench, Ghostty installed there), Windows on the Windows host
   (`ssh extreme`, scripts/draw-bench-win.ps1, Windows Terminal as the reference and the ConPTY
   null consumer from `.superpowers/research/2026-11-27-flood/win-flood-profile.md`), Linux on
   the Linux laptop (`ssh the Linux laptop`, scripts/draw-bench-linux, Ghostty installed). Installing scratch builds there
   is allowed; the released 1.1.12 is installed on all three for the baseline. (Controller's answer.)
2. **"Not worse" for frame rate and latency (anti-goal 2).** Controller's call: stream20 and claude
   frames/s within 5% of 1.1.12 in the same session (Linux through DRAW_BENCH_FPS, macOS through
   the bench's frame count), and no output out of order (the golden tests). No new latency metric.
3. **A and B together.** Controller's call: the direct read (A) applies to every hosted pane,
   whoever parses it; it changes who reads the fd, not who parses. The switch is global and takes
   effect per session at attach. Before B lands the app parses on the main thread as today; after
   B, panes that `parses_alone()` parse on the parse thread and the rest on main. A and B are
   built and tested on their own; A's byte-order test runs with B off and again with B on.
4. **The pane after an app-crash reattach, switch on.** Controller's call, by the iTerm2-default
   rule: show what iTerm2 shows, the restored screen followed by live output, with no gap marker
   or banner. The help page says plainly that output during the crash may be missing.
5. **Live toggle.** No. Changing the switch applies at the next attach of each session; the help
   text says so. No mid-session park and unpark path.
6. **ParseWhileDrawing and the tests.** The setting keeps its current default. With it on, panes
   use the parse thread; with it off, the main thread parses in slices as in 1.1.10, and no parse
   thread starts. Golden and pixel tests (including metal_ hash tests) run with it on and drain the
   parse thread before each frame they check (a test-only sync point), so they exercise B; one test
   repeats with it off.

## Left to the builder

- The exact message layout of version 7, and how `ScreenCell` is split out
  of `Pane`.
- The spin time in C and the buffer pool's size, by measurement.
- Bulk fill against lazy reset in D, by measurement.
- The cache key and reuse scheme in E.
- Whether resize goes straight to the fd in A.
- The order inside each step, as long as each step keeps pixels unchanged
  and the switch off keeps 1.1.12's behavior.
