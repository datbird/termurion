# Performance

How fast Termurion draws, how much CPU and memory it uses, and how that compares with other
terminals on the same machine. Every number here comes from the bench scripts in `scripts/`
(`draw-bench` on macOS, `draw-bench-win.ps1` on Windows, `draw-bench-linux` on Linux). No
hardware is named: read each table against the other rows of the same table, not against
another OS or another machine.

The goal of 1.1.12 was simple: an effect should be cheap enough to leave on just for fun.
The goal of 1.1.13 was the flood: reading and parsing a burst of output as fast as the best
terminal on each OS, for less CPU.
The goal of 1.1.15 was idle and effect cost: cutting the job watcher on every OS and cutting
per-frame effect and menu bar work on Linux.

## How we measure

**The window.** 220 columns by 63 rows (or as many rows as the screen allows), the same font
and size for every terminal (Monaco 12 on macOS), at the same place where the system allows it.

**The workloads.** A small program inside the terminal writes straight to its tty for 20
seconds:

- **idle**: a prompt with a still cursor. Nothing is written.
- **stream20**: 20 new lines a second, each a different line of 60 to 110 characters.
- **claude**: Claude Code's bottom area, redrawn 10 times a second: a spinner row and a 3-row
  input box, with a new line of answer above them every other tick.
- **flood**: a 1 MB block of colored text, written over and over as fast as the terminal reads
  it.

**Passes.** Every run is done twice (2 passes) and the tables show the mean of the two. On
macOS a run is repeated when the terminal lost the front or other processes used more than a
quarter of a core; on Linux the noise limit is set per machine and stated in the section. On
Windows each run first measures the other processes' CPU for 4 seconds, and a run is repeated
when they use more than one core above that baseline during it (the noise gate); the Windows
flood below took 3 interleaved passes of 20 seconds and no run needed a repeat.

On Windows each config's CPU is summed over its own processes only, never by process name: the
process the bench launched, everything below it by parentage, and the app, session host and
console process above the writer shell. That includes a terminal's console process
(OpenConsole), which a name match misses.

**The columns.**

- **CPU %**: CPU time of the terminal's processes (the app plus its session host, and on
  Windows its console process) per second of wall time, as a percent of one core. A busy terminal uses several threads, so the flood
  goes above 100%.
- **frames/s**: frames the terminal presented to the screen. Termurion draws only when
  something changed, so plain Termurion shows 0 at idle and about 20 for stream20. A terminal
  running an animated effect draws every frame. On Windows this column needs PresentMon, which
  was not used, so it reads "-".
- **MB/s**: bytes the workload got into the tty per second. Only the flood is limited by the
  terminal; the other workloads write a fixed, small amount. On Windows the rate is taken over
  the write loop alone: the 1 MB block is built before the run starts and is not part of the time.
- **memory MB**: resident memory of the terminal's processes at the end of the run.

**Configs.** "Termurion" is plain Termurion. "Termurion + Lightning" turns on the Lightning
effect at the default "Effects animation" choice (Smooth, up to 60 frames a second). "Ghostty +
Lightning" is Ghostty with the same Lightning shader as a Ghostty custom shader
(`custom-shader-animation = always`), so both terminals run the same effect.

**Noise.** Two runs on the same machine on different days can differ by about 20% (Ghostty's
own idle row went from 5.5% to 4.3% between two sessions on macOS, and its flood from 90 to
122 MB/s). Compare rows from the same table; the history table at the end mixes sessions and
says so.

## macOS

Termurion 1.1.12 draws with native Metal. Measured on a macOS virtual machine (its
paravirtual GPU reports no GPU load, so GPU time is not measured). Source:
`target/draw-bench/final-mac-full` and `target/draw-bench/final-mac-idle`, 2 passes each.

### idle

| Terminal | CPU % | frames/s | MB/s | memory MB |
|---|---|---|---|---|
| Ghostty + Lightning | 4.3 | 60.0 | 0.00 | 133 |
| Termurion | 0.9 | 0.0 | 0.00 | 117 |
| Termurion + Lightning | 3.7 | 59.9 | 0.00 | 123 |

With an effect on, Termurion draws the same 60 frames a second as Ghostty for about 15% less
CPU. The system compositor (WindowServer) also does less work: about 12% of a core for
Termurion + Lightning against about 15% for Ghostty + Lightning.

### stream20

| Terminal | CPU % | frames/s | MB/s | memory MB |
|---|---|---|---|---|
| Ghostty + Lightning | 9.5 | 60.0 | 0.00 | 137 |
| Termurion | 7.0 | 19.8 | 0.00 | 153 |
| Termurion + Lightning | 7.1 | 60.0 | 0.00 | 158 |

### claude

| Terminal | CPU % | frames/s | MB/s | memory MB |
|---|---|---|---|---|
| Ghostty + Lightning | 6.1 | 59.9 | 0.01 | 139 |
| Termurion | 6.4 | 9.9 | 0.01 | 157 |
| Termurion + Lightning | 5.7 | 59.9 | 0.01 | 161 |

Plain Termurion draws only the 10 frames a second that change. With Lightning it draws 60, and
because an animation frame reuses the cells it already built, that row costs less than the
plain one in this run (the two are within noise of each other).

### flood

1.1.13 against 1.1.12 and Ghostty, median of 3 passes, 20 seconds each. "Relay" reads the
session's output through termurion-host; "direct" reads it in the app (the setting "Read session
output in Termurion, not through termurion-host"). Source: `target/draw-bench/t18-mac`. The
Lightning set was not run on macOS in this round (the runs take about 3 minutes each with the
virtual machine's retries), so there are no 1.1.13 Lightning rows here; the 1.1.12 Lightning
row above stands for what an effect costs.

| Terminal | CPU % | CPU per MB/s | frames/s | MB/s | memory MB |
|---|---|---|---|---|---|
| Termurion 1.1.12 | 257.5 | 2.95 | 62.1 | 87.3 | 162 |
| Termurion 1.1.13, relay | 218.6 | 2.03 | 58.9 | 107.5 | 154 |
| Termurion 1.1.13, direct | 191.4 | 1.56 | 58.7 | 122.8 | 147 |
| Termurion 1.1.13, direct, no host at all | 192.2 | 1.58 | 58.6 | 122.0 | 137 |
| Ghostty | 246.4 | 2.03 | 59.3 | 121.6 | 166 |
| Ghostty + Lightning | 247.1 | 2.03 | 59.9 | 121.9 | 184 |

Direct floods at Ghostty's speed (every direct pass is above every Ghostty pass, by about 1%)
with about a quarter less CPU for each MB/s (1.56 against 2.03). It is 41% faster than 1.1.12.
Relay, the other setting, is 23% faster than 1.1.12 and still trails Ghostty. Reading through
termurion-host costs almost nothing once the app reads the output itself: direct is within 1%
of a build with no host at all. 1.1.12 drew about 62 frames a second during a flood, a little
over the display's pace; 1.1.13 holds about 59, as Ghostty does. Idle, stream20 and claude are
equal or better than 1.1.12 in every config (idle 1.4%, stream20 7.6 against 8.1, claude 5.8
against 6.0 for direct).

### 1.1.15 vs 1.1.14 (job watcher)

1.1.15 walks only the watched shells' subtrees with `proc_listchildpids` instead of scanning
every process on the machine twice a second. Same-session comparison on the macOS VM (1 pass,
20 seconds each). Source: `target/draw-bench/r115-mac`.

| Workload | 1.1.14 CPU % | 1.1.15 CPU % | 1.1.14 MB/s | 1.1.15 MB/s |
|---|---|---|---|---|
| idle | 0.9 | 0.6 | 0.00 | 0.00 |
| stream20 | 7.6 | 7.1 | 0.00 | 0.00 |
| claude | 6.9 | 6.2 | 0.01 | 0.01 |
| flood | 191.1 | 190.9 | 120.8 | 121.7 |

### Every effect at idle

All 13 built-in effects at an idle prompt, Effects animation Smooth. Same session as above
(`target/draw-bench/final-mac-idle`), 2 passes. Teleport's first pass ran while other processes
used 23.6% of a core and read 13.5% at 49 frames/s; its row is pass 2 only.

| Config | CPU % | frames/s | memory MB |
|---|---|---|---|
| Ghostty + Lightning | 4.4 | 60.0 | 133 |
| Termurion | 0.9 | 0.0 | 115 |
| Termurion + Aurora | 3.5 | 60.0 | 120 |
| Termurion + Cyber | 3.6 | 60.0 | 125 |
| Termurion + Embers | 4.0 | 59.9 | 122 |
| Termurion + Fireworks | 3.5 | 60.0 | 123 |
| Termurion + Glitch | 3.6 | 60.0 | 123 |
| Termurion + Hologram | 3.3 | 60.0 | 123 |
| Termurion + Katana | 3.5 | 59.9 | 123 |
| Termurion + Lightning | 3.5 | 59.9 | 123 |
| Termurion + Mecha | 3.5 | 60.0 | 123 |
| Termurion + Neon | 3.5 | 60.0 | 123 |
| Termurion + Phosphor | 3.6 | 60.0 | 122 |
| Termurion + Shockwave | 3.8 | 60.0 | 122 |
| Termurion + Teleport (pass 2) | 3.6 | 59.9 | 122 |

Every effect costs 3.3 to 4.0% of a core at 60 frames a second, which is about 0.6 ms of CPU
per animation frame. Ghostty's frame costs about 0.7 ms. In 1.1.11 a Termurion animation frame
cost about 3.2 ms.

### How 1.1.12 got there (effect at idle, macOS)

Each step measured on the same machine with the same bench. The steps are from different
sessions, so allow for the noise above.

| Build | Renderer | Effects animation | Effect idle CPU % | frames/s | Ghostty + Lightning, same session |
|---|---|---|---|---|---|
| 1.1.11 | wgpu | Balanced (30 cap) | 8.4 to 9.6 (13 effects) | 27.4 to 27.9 | 5.5 at 60 |
| 1.1.11-era renderer, new Smooth pacing (Phase A) | wgpu | Smooth (60 cap) | 9.9 to 12.1 (3 effects) | 60.0 | 4.3 at 60 |
| Native Metal, drawing through the layer's drawables | Metal | Smooth | 6.3 to 6.8 (5 effects, 1 pass) | 59.9 to 60.0 | 4.2 at 60 |
| 1.1.12: Metal drawing into its own surfaces, paced by the display | Metal | Smooth | 3.3 to 4.0 (13 effects) | 59.9 to 60.0 | 4.3 to 4.4 at 60 |

Sources: the spec's 1.1.11 table (`docs/superpowers/specs/2026-11-23-cheap-effects-metal-design.md`),
`target/draw-bench/phase-a/table.md`, the first Metal pass
(`.superpowers/sdd/2026-11-23-cheap-effects-metal/task15-mac-pass1.tsv`), and the final runs above.

## Windows

Windows draws with wgpu on DirectX 12. The test machine ran other work during every session:
other processes used 36 to 152% of a core (mean 60%) during the like-for-like runs, and 55 to
110% in the other sessions. That load moves the
absolute numbers by several points from one session to the next, so the Windows rows below are
same-session comparisons of two Termurion builds, with the builds run in turn and the order
reversed on the second pass. Do not compare them with the macOS or Linux tables.

**1.1.21: memory and the screen reader's cost (HC-W7).** The 1.1.21 hand check saw this build's
working set about 150 MB above 1.1.20 in every workload. Working set is what Windows leaves the
process after trimming it, and it swings by a hundred MB between runs, so the bench now also
reports private bytes (`priv_mb`, "Private MB"). Side by side on the test machine (2 passes,
same session, the bench's own config):

| workload | 1.1.20 WS / private MB | 1.1.21 WS / private MB |
|---|---|---|
| idle | 291 / 433 | 292 / 435 |
| stream20 | 314 / 438 | 324 / 447 |
| claude | 310 / 438 | 326 / 451 |
| flood | 327 / 454 | 345 / 470 |

Private bytes are within 2 to 16 MB, so there is no 150 MB gap. That run found something else:
stream20 at 19% of a core (1.1.20: 6.6%), claude at 9.1% (2.2%), and the flood at 95 MB/s (170).
The window open at launch had gained its UI Automation host in this release, and on Windows
`UiaClientsAreListening` is true whenever any automation client runs anywhere (on the test
machine, a launcher and a mouse tool did), so the host built its snapshot every frame. Nothing is
built now until a client asks that window for its tree (WM_GETOBJECT, or AccessKit's activation
on macOS and Linux). With that, stream20 7.9% against 5.4% for the 1.1.21 build before the change
(2.0% in another run), flood 174 MB/s against 176, and private bytes 437 to 450 MB against 441 to 455.

**Windows Terminal is measured on the flood only.** The bench runs its own elevated Windows
Terminal process, so it does not join the one already open. Its other rows are not yet checked
and are left out. The idle, stream20 and claude tables below are Termurion against Termurion.

### idle, like for like

1.1.12 (build cfff08cc) at Balanced (30 frames a second, the old default) against 1.1.11 at its own default
(Balanced). The last column is 1.1.12 at its new default, Smooth (60 frames a second), for idle
only. CPU %, mean of 2 passes. Source: `.superpowers/sdd/2026-11-23-cheap-effects-metal/task15-win-balanced.md`.

| Config | Workload | 1.1.12 Balanced | 1.1.11 Balanced | 1.1.12 Smooth |
|---|---|---|---|---|
| Termurion | idle | 2.0 | 2.1 | not run |
| Termurion + Lightning | idle | 4.2 | 4.8 | 4.7 |
| Termurion + Cyber | idle | 4.4 | 5.2 | 6.7 |
| Termurion + Aurora | idle | 4.8 | 4.8 | 8.2 |

At the same frame rate an effect at idle costs the same or less than in 1.1.11. Smooth draws
twice the frames, so it costs more than Balanced on Windows (Lightning's Smooth pass 2 read 2.4,
against 7.0 on pass 1, so treat that cell as noisy). Pick Balanced in Settings > General > GPU
Renderer > Effects animation for 1.1.11's rate.

### claude

An earlier version of this file showed Windows claude rows of 18 to 27% of a core. They were
wrong. The bench's shell on Windows did not use UTF-8, so the workload's box-drawing and
spinner characters came out as garbage that wrapped and scrolled instead of redrawing in
place, and every terminal drew far more than the real workload. The bench now sets UTF-8 first
and screenshots show the thinking line and input box redrawn in place. Those rows, and the
1.1.11 and Lightning comparisons built on them, are removed; no run with the fixed workload
exists for them. What the fixed workload gives, median of 3 interleaved rounds:

| Terminal | CPU % |
|---|---|
| Termurion 1.1.12 | 4.7 |
| Windows Terminal | 1.8 |

The 1.1.13 comparison needs a different clock. The bench's CPU column comes from Windows'
per-process CPU time, which is charged in whole clock ticks of 15.6 ms. A claude run is about 0.8
seconds of CPU in 20, so each run has only about 50 ticks, and the column swings by 1.5 points
either way from run to run (one 1.1.12 run read 2.6 where the cycle count said 4.1). The bench
now also counts CPU cycles (the `CPU % by cycles` column, from `QueryProcessCycleTime`), which
has no such rounding. Median of 8 interleaved rounds, 20 seconds each, on the same build of
each:

| Termurion | CPU % by cycles | CPU % by ticks (the old column) |
|---|---|---|
| 1.1.12 | 4.06 | 4.35 |
| 1.1.13, Parse While Drawing on | 4.16 | 4.75 |
| 1.1.13, Parse While Drawing off | 4.08 | 4.10 |
| 1.1.13, without the 1 MiB ConPTY pipe | 4.19 | 4.25 |

By cycles 1.1.13 costs the same as 1.1.12 on the claude workload, within the noise (4.16
against 4.06), and neither the parse thread nor the larger pipe changes it. The tick column
made 1.1.13 look about half a point worse in an earlier run; that was the clock, not the code.

About 1.9% of a core of each figure is the job watcher, which looks at the process list twice
a second while a Termurion window has focus and its shell has a job. It costs the same in
1.1.12 and 1.1.13 and is the same whether Parse While Drawing is on or off. Without it, claude
costs about 2.2% of a core in both. Windows Terminal's 1.8% comes from the tick column, so it
is not a like-for-like comparison with the cycle figures; Windows Terminal also costs the
system compositor (dwm) more than Termurion does (on stream20 about 5 points against 3), so
part of the gap is work that moved elsewhere.

An earlier bisect of a 1.1.12 slowdown (a text buffer freed and grown again on every frame once
a frame passed 8 MiB) used the broken workload for its absolute numbers, which are dropped.
Its relative result stands: 1.1.12 keeps every such buffer at the size recent frames needed and
gives memory back only after the load stays lower for 300 frames, and that recovered most of
the extra cost, for about 40 MB more memory while a frame is large.

### stream20

Plain Termurion, CPU %, same session. Source: `.superpowers/sdd/2026-11-23-cheap-effects-metal/win-regression.md`.

| Build | CPU % |
|---|---|
| 1.1.11, built from source | 8.3 |
| 1.1.11, the released build | 7.4 |
| 1.1.12 work in progress (440c6559) | 5.5 |

### flood

Termurion 1.1.13 against 1.1.12, Windows Terminal and the ConPTY ceiling, median of 3
interleaved passes, 20 seconds each. CPU % is the config's own processes including its console
process. The ceiling is a program that reads the same pseudo-console through Termurion's reader
and drops the bytes. Windows keeps the relay in 1.1.13, so "1.1.13" is the relay. Source:
`.superpowers/sdd/2026-11-27-flood-par/task-18-win-bench.md`.

| Terminal | MB/s | CPU % | CPU per MB/s |
|---|---|---|---|
| Termurion 1.1.12 | 217.2 | 230.3 | 1.060 |
| Termurion 1.1.13 | 221.9 | 219.0 | 0.987 |
| Termurion 1.1.13 + Lightning | 224.1 | 215.5 | 0.961 |
| Windows Terminal | 213.7 | 265.6 | 1.243 |
| ConPTY ceiling | 120.1 | 98.5 | 0.820 |

1.1.13 floods 2% faster than 1.1.12 for 5% less CPU (7% less per MB/s), and about 4% faster
than Windows Terminal for 21% less CPU per MB/s. Lightning is not slower on the flood here.
There is no 1.1.12 Lightning run to compare it with. The ceiling read 120 MB/s in this session
against 197 in the earlier one, so it says little about this table; the terminals themselves
all reach about 215 to 225 MB/s. idle (0.6%) and stream20 (1.8 against 3.7) are equal or better
than 1.1.12.

Earlier Windows flood numbers in this file's sources divided by a wall time that included
building the block, so they read about 25% low (135 against 182 MB/s on the same run). Earlier
CPU for other terminals missed their console process, so it read far too low (73 to 83% for
Windows Terminal, against about 258% in the earlier session).

### 1.1.15 vs 1.1.14 (job watcher and single submit)

1.1.15 replaces `CreateToolhelp32Snapshot` in the job watcher with `NtQuerySystemInformation`
class 252 (`SystemBasicProcessInformation`), caches per-process metadata by sequence number,
and records uniform uploads and copies into one command buffer per frame. Same-session
comparison, mean of 2 interleaved passes, 20 seconds each, using the cycle counter (`CPU % by
cycles`). Source: `target/draw-bench/r115-win`.

| Config | Workload | 1.1.14 CPU % (cycles) | 1.1.15 CPU % (cycles) | 1.1.14 MB/s | 1.1.15 MB/s |
|---|---|---|---|---|---|
| Termurion | idle | 2.59 | 0.29 | 0.00 | 0.00 |
| Termurion | stream20 | 5.25 | 3.99 | 0.00 | 0.00 |
| Termurion | claude | 3.38 | 2.05 | 0.01 | 0.01 |
| Termurion | flood | 229.49 | 218.25 | 223.2 | 224.1 |
| Termurion + Lightning (Smooth) | idle | - | 3.83 | - | 0.00 |
| Termurion + Lightning (Smooth) | claude | - | 6.64 | - | 0.01 |

The job watcher cost drops from about 1.9% of a core to under 0.05%. Plain idle falls from
2.59% to 0.29%, claude falls from 3.38% to 2.05%, and flood uses 5% less CPU per MB/s (0.974
against 1.028). Lightning at Smooth (60 frames a second) idles at 3.83% by cycles.

## Linux

Linux draws with wgpu on Vulkan, with OpenGL as the fallback. Measured on a GNOME desktop on
Wayland, idle and claude workloads, 2 passes (median). Source:
`.superpowers/sdd/2026-11-23-cheap-effects-metal/task15-linux-bench-2.md`. stream20 and flood
were not run in this round, and Ptyxis was not measured in it. The flood below is from the
1.1.13 round.

An earlier Linux run was thrown away: a "Tips of the Day" question opened over every bench
window and stopped its animation, so every effect read the same as plain Termurion.

**Different grid.** The screen is too small for 220 x 63, so the compositor shrinks each
window: Termurion gets 173 x 45 cells and Ghostty 176 x 48. Termurion against Termurion is like
for like. The Ghostty rows draw a few more cells and are a guide, not a like-for-like comparison.

**Frame rate.** frames/s comes from a separate run that counts the window's Wayland commits
(that debug log costs CPU, so the CPU columns come from runs without it). At Smooth this machine
reached about 37 to 42 frames a second for most effects, not 60. Embers reached 33.5, Shockwave
36.8 and Cyber 29.6. At Balanced every effect drew 30.3 frames a second (Cyber 25.3), and 1.1.11
drew 29.8 (Cyber 25.1). Plain Termurion draws 2 frames a second at idle, for the cursor blink.

**Ghostty is still well ahead on Linux.** Ghostty with the same Lightning shader idles at 1.4%
of a core (plain Ghostty 0.3%), against about 7 to 9% for Termurion with an effect. Linux does not
match Ghostty yet. What 1.1.12 does on Linux is cost less than 1.1.11 at the same frame rate.

### idle

| Terminal | CPU % | frames/s | MB/s | memory MB |
|---|---|---|---|---|
| Ghostty (different grid) | 0.3 | - | 0.00 | - |
| Ghostty + Lightning (different grid) | 1.4 | - | 0.00 | - |
| Termurion 1.1.11 (Balanced) | 2.6 | 2 | 0.00 | 139 |
| Termurion 1.1.11 + Lightning (Balanced) | 8.9 | 29.8 | 0.00 | 148 |
| Termurion 1.1.12 (Smooth) | 1.8 | 2 | 0.00 | 139 |
| Termurion 1.1.12 + Lightning (Balanced) | 8.0 | 30.3 | 0.00 | 150 |
| Termurion 1.1.12 + Lightning (Smooth) | 8.0 | 37 to 42 | 0.00 | 150 |

### claude

No frames/s were taken for claude on Linux.

| Terminal | CPU % | frames/s | MB/s | memory MB |
|---|---|---|---|---|
| Termurion 1.1.11 (Balanced) | 8.4 | - | 0.01 | 149 |
| Termurion 1.1.11 + Lightning (Balanced) | 8.4 | - | 0.01 | 158 |
| Termurion 1.1.12 (Smooth) | 6.8 | - | 0.01 | 149 |
| Termurion 1.1.12 + Lightning (Balanced) | 8.8 | - | 0.01 | 160 |
| Termurion 1.1.12 + Lightning (Smooth) | 8.2 | - | 0.01 | 160 |

Plain Termurion streams Claude Code for 6.8% against 1.1.11's 8.4%. With Lightning the three rows
are within noise of each other.

### Every effect at idle

CPU %. 1.1.11 has no Smooth choice; its default is Balanced, so the Balanced columns are like
for like. frames/s as in the note above.

| Effect | 1.1.12 Smooth | 1.1.12 Balanced | 1.1.11 Balanced |
|---|---|---|---|
| none | 1.8 | 1.6 | 2.6 |
| Aurora | 7.9 | 7.8 | 9.1 |
| Cyber | 7.2 | 6.9 | 7.2 |
| Embers | 7.5 | 7.8 | 10.1 |
| Fireworks | 9.9 | 8.4 | 10.2 |
| Glitch | 7.9 | 8.1 | 9.0 |
| Hologram | 8.4 | 7.3 | 9.4 |
| Katana | 8.9 | 7.7 | 8.9 |
| Lightning | 8.0 | 8.0 | 8.9 |
| Mecha | 8.6 | 7.7 | 9.1 |
| Neon | 9.3 | 7.0 | 9.9 |
| Phosphor | 8.8 | 8.0 | 10.3 |
| Shockwave | 9.2 | 8.1 | 8.3 |
| Teleport | 8.7 | 7.3 | 8.2 |

At Balanced, the same 30 frames a second, every effect costs less in 1.1.12 than in 1.1.11 (6.9
to 8.4% against 7.2 to 10.3%). At Smooth, 1.1.12 draws 37 to 42 frames a second for 7.2 to 9.9%,
about what 1.1.11 spent on 30.

### flood

1.1.13 against 1.1.12 and Ghostty, median of 3 passes, 20 seconds each, with Lightning off and
on. Termurion's Lightning rows are the Termurion build with the Lightning effect; the Ghostty
Lightning row is Ghostty with the same shader. Source:
`.superpowers/sdd/2026-11-27-flood-par/task-18-linux-bench.md`.

| Terminal | Lightning | CPU % | CPU per MB/s | frames/s | MB/s |
|---|---|---|---|---|---|
| Termurion 1.1.12 | off | 210.0 | 3.44 | 45.3 | 61.1 |
| Termurion 1.1.13, relay | off | 235.7 | 3.28 | 58.5 | 72.0 |
| Termurion 1.1.13, direct | off | 217.2 | 2.86 | 58.5 | 75.9 |
| Ghostty | off | 131.0 | 8.89 | 40.0 | 14.7 |
| Termurion 1.1.12 | on | 211.2 | 4.45 | 38.9 | 47.4 |
| Termurion 1.1.13, relay | on | 225.9 | 3.64 | 36.6 | 62.1 |
| Termurion 1.1.13, direct | on | 205.4 | 3.15 | 38.3 | 65.2 |
| Ghostty + Lightning | on | 103.2 | 13.05 | 34.5 | 7.9 |

Direct is 24% faster than 1.1.12 without Lightning and 37% faster with it, and uses 17 to 29%
less CPU for each MB/s. Ghostty reads this flood slowly on this machine (14.7 MB/s, 7.9 with the
shader), so it is not a useful ceiling here; do not read the Ghostty rows as the speed of
Ghostty on other machines. Direct at 217% of a core is a few points above 1.1.12's 210% without
Lightning because it moves 24% more bytes. Idle, stream20 and claude differ from 1.1.12 by 0.1
to 1.4 points of a core, inside the spread of 3 passes (idle 2.0 against 1.9, claude 8.2
against 8.3 with Lightning off). Lightning idles at 8 to 11% of a core on every Termurion
build, 1.1.12 included, against 1.8% for Ghostty.

### 1.1.15 vs 1.1.14 (Linux effect cost and job watcher)

Profiling 1.1.14 on the Linux test machine (Wayland, OpenGL fallback) found why Lightning idled
at 10.4% of a core at 40 frames a second while Ghostty + Lightning idled at 1.6%:

1. **Frame rate difference.** Termurion ran at 40 frames a second (GPU-bound on the integrated
   OpenGL driver, not timer-limited). Ghostty runs the same shader across the whole window
   without region scissoring, so its GPU stalls at 3.4 frames a second at idle (about 305 ms per
   frame). Per frame, Ghostty spent about 4.7 ms of CPU against Termurion 1.1.14's 2.6 ms.
2. **Job watcher.** Scanning all of `/proc` twice a second cost about 1.7% of a core on every
   workload (two thirds of plain idle CPU).
3. **In-window menu bar.** Rebuilding the closed egui menu bar and submitting a second full-screen
   render pass on every animation frame cost about 3.0 to 3.7% of a core plus 3 points of
   compositor CPU.
4. **OpenGL effect passes.** The `ENCODE` pass ran three `pow()` calls per pixel, `DECODE` ran a
   full-screen fragment shader instead of a raw texture copy, and uniform uploads submitted an
   extra command buffer per frame.

1.1.15 walks only the watched shells' subtrees via `/proc/<pid>/task/*/children`, caches the
closed menu bar's uploaded egui buffers and merges its draw into the frame's single render pass
and submit, replaces `ENCODE` `pow()` with a 256-entry LUT, replaces `DECODE` with
`copy_texture_to_texture`, uses `LoadOp::DontCare` on full-screen overwrites, and records
uniform uploads into the frame's command encoder. The idle animation rate is unchanged.

Same-session comparison, mean of 2 passes, 20 seconds each. Source: `target/draw-bench/r115-linux`.

| Terminal | Workload | CPU % | Compositor % | frames/s | MB/s | memory MB |
|---|---|---|---|---|---|---|
| Termurion 1.1.14 | idle | 2.8 | 1.5 | - | 0.00 | 143 |
| Termurion 1.1.15 | idle | 0.5 | 0.6 | - | 0.00 | 144 |
| Termurion 1.1.14 | stream20 | 11.8 | 6.2 | - | 0.00 | 155 |
| Termurion 1.1.15 | stream20 | 10.4 | 6.7 | - | 0.00 | 156 |
| Termurion 1.1.14 | claude | 7.5 | 3.1 | - | 0.01 | 155 |
| Termurion 1.1.15 | claude | 5.5 | 3.5 | - | 0.01 | 156 |
| Termurion 1.1.14 | flood | 216.1 | 17.9 | - | 74.4 | 161 |
| Termurion 1.1.15 | flood | 213.9 | 17.8 | - | 75.3 | 162 |
| Termurion 1.1.14 + Lightning | idle | 10.4 | 11.2 | 40.0 | 0.00 | 152 |
| Termurion 1.1.15 + Lightning | idle | 5.1 | 8.8 | 36.0 | 0.00 | 155 |
| Ghostty + Lightning (different grid) | idle | 1.6 | 1.9 | 3.4 | 0.00 | 163 |
| Termurion 1.1.15 + Lightning | stream20 | 10.5 | 6.3 | - | 0.00 | 168 |
| Ghostty + Lightning (different grid) | stream20 | 19.6 | 8.7 | - | 0.00 | 165 |
| Termurion 1.1.14 + Lightning | claude | 9.2 | 5.5 | - | 0.01 | 162 |
| Termurion 1.1.15 + Lightning | claude | 6.6 | 5.3 | - | 0.01 | 168 |
| Ghostty + Lightning (different grid) | claude | 4.2 | 1.8 | - | 0.01 | 166 |
| Termurion 1.1.15 + Lightning | flood | 192.2 | 14.8 | - | 68.3 | 174 |
| Ghostty + Lightning (different grid) | flood | 106.4 | 11.8 | - | 5.4 | 175 |

Plain idle drops from 2.8% to 0.5% (5.6x lower). Lightning idle drops in half from 10.4% to 5.1%
at 36.0 frames a second (1.42 ms of CPU per frame, 3.3x cheaper per frame than Ghostty's 4.7 ms
at 3.4 frames a second), and compositor CPU drops from 11.2% to 8.8%. With Lightning on, 1.1.15
is cheaper than 1.1.14 without Lightning on both stream20 (10.5% against 11.8%) and claude
(6.6% against 7.5%), and uses almost half of Ghostty + Lightning's CPU on stream20 (10.5%
against 19.6%).

## Read session output in the app: the default per OS

The setting "Read session output in Termurion, not through termurion-host" is on by default
where it measured faster, and the faster setting is the default. Sessions still survive crashes,
force quits and upgrades either way; after a crash with the setting on, the session shows only
the output from before Termurion took over, then the live session.

| OS | Default | Direct | Relay | The reference |
|---|---|---|---|---|
| macOS | on (direct) | 122.8 MB/s, 1.56 CPU per MB/s | 107.5 MB/s, 2.03 | Ghostty 121.6 MB/s, 2.03 |
| Linux | on (direct) | 75.9 MB/s, 2.86 CPU per MB/s | 72.0 MB/s, 3.28 | 1.1.12 61.1 MB/s, 3.44 |
| Windows | off (relay), setting not shown | not used | 221.9 MB/s, 0.987 CPU per MB/s | Windows Terminal 213.7 MB/s, 1.243 |

On Windows the flood is limited by the console, not by the terminal, and the relay already
reaches the same speed as Windows Terminal, so the switch is hidden there and the relay stays.
On Linux idle and claude read 0.1 to 0.3 of a core higher for direct than for relay with
Lightning off and lower with it on, all inside the spread.

## History

Termurion's own numbers, release by release, from [`FIXES.md`](FIXES.md) entries 26 to 37 and
the benches above. All on macOS except the 1.1.13 row, the same machine and bench, 220 columns, Monaco 12, but in
different sessions, so small steps are within noise. "-" means the fix was not about speed or
no number was taken.

| Release | What changed | Measured |
|---|---|---|
| 1.1.3 | A point is one pixel on macOS, as in iTerm2 (FIXES 26) | Text the same size as iTerm2's (it was a third larger) |
| 1.1.4 | The Effects animation setting (Balanced by default: 30 frames a second, pauses after 2 minutes idle) | - |
| 1.1.5 | A point is 4/3 of a pixel on Windows and Linux (FIXES 27) | Text the same size as Windows Terminal's and Ptyxis's |
| 1.1.6 | An animation frame reuses the frame it built and runs only the shader passes (FIXES 28) | Lightning at an idle prompt used 30 to 45% before |
| 1.1.7 | Only rows that changed are built again (FIXES 29); a row partly under the announcement bar keeps its visible part (FIXES 31) | Idle tmux status bar and Claude Code used 3 to 30% before, 27 to 37% while streaming |
| 1.1.8 | Row hashes use FxHash; a cursor blink no longer rebuilds every row (FIXES 32) | Claude streaming used 18 to 27% before |
| 1.1.9 | Same frames are not drawn again, kept bind groups and glyphs, persistent buffers (FIXES 33); output parses in slices between frames (FIXES 34) | claude 15.2 to 10.8% plain, 17.4 to 13.4% with Lightning; stream20 19.9 to 14.9% plain; flood 0.1 to 25 frames/s at 69 MB/s |
| 1.1.10 | One staging belt for GPU uploads, cheaper Instant Replay (FIXES 35) | claude 10.8 to 8.6% plain (Ghostty 7.1%), 11.8% with Lightning |
| 1.1.11 | Flow control, ASCII parsed in runs, 16 KiB host relay, cached shaped words (FIXES 36) | flood memory 970 to 175 MB, 26 to 55 frames/s, 64 to 69 to 97 MB/s; claude 8.6 to 7.5% |
| 1.1.12 | Native Metal on macOS, cheaper effect frames on every OS, Smooth (60 frames a second) by default (FIXES 37) | effect idle 8.4 to 9.6% at 28 frames/s to 3.3 to 4.0% at 60 frames/s; claude 6.4% plain, 5.7% with Lightning; flood 86 MB/s at 178 MB |
| 1.1.13 | Flood: output read in the app on macOS and Linux (setting on by default there), a parse thread that keeps running, rows built under the frame hold, fewer allocations per frame | macOS flood 87 to 123 MB/s (Ghostty 122) at 2.95 to 1.56 CPU per MB/s; Linux 61 to 76 MB/s; Windows 217 to 222 MB/s for 5% less CPU |
| 1.1.15 | Subtree job watcher on Linux and macOS, `SystemBasicProcessInformation` (class 252) on Windows, cached closed Linux menu bar, single submit, LUT `ENCODE` and texture-copy `DECODE` | Linux plain idle 2.8 to 0.5%, Lightning idle 10.4 to 5.1% at 36 fps (1.42 ms/frame vs Ghostty 4.7 ms/frame at 3.4 fps); Windows idle 2.59 to 0.29% and claude 3.38 to 2.05% (cycles); macOS idle 0.9 to 0.6% and claude 6.9 to 6.2% |

The flood rate moves a lot from one session to the next: Ghostty itself took 90 MB/s in one
session (`target/draw-bench/phase-a/table.md`) and 122 MB/s in the 1.1.12 run. The 1.1.11-era
renderer took 88 MB/s in that first session and 1.1.12 takes 86 MB/s in its own. 1.1.12 did not
change the flood, parse or text paths.
