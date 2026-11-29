# Session Restoration

Session restoration runs your shells in a separate process, termurion-host, so they survive crashes, force quits, and upgrades. When Termurion starts again, each window comes back with its sessions still running, and the output they wrote while Termurion was away.

Turn it on or off in Settings > Advanced > Session > "Enable session restoration." It is on by default. You must restart Termurion for a change to take effect.

## Reading session output in Termurion

Settings > Advanced > Session > "Read session output in Termurion, not through termurion-host." changes who reads a session's output while a window shows it. It can be changed only while session restoration is on, and it is shown only on macOS and Linux, where it is on by default. Windows always reads through termurion-host.

While a window shows a session, Termurion reads the program's output itself. A flood of output is faster and uses less CPU. Sessions still survive crashes, force quits, and upgrades, but after a crash the session shows only the output from before Termurion took over, then the live session. Turn this off to keep a full replay after a crash. The change applies to sessions as they attach.

With it on, output written while Termurion was crashed may be missing after it comes back. A Quit is not a crash: before Termurion saves its windows, it shows all the output it read itself, however long that takes, and then hands each session back to termurion-host. A session still being handed over when you quit stays with termurion-host, and the keys you typed reach it in order. Output that arrives after the Quit is kept by termurion-host, as with this setting off.
