# Milestone 14c acceptance checklist

Build a release binary (`scripts/xt build --release`). Close any open Termurion window, copy
`tandem.exe`, `tandem-host.exe`, `tandem-git.exe`, `tandem-utils.exe` (SSH profiles run its
`utilities\it2ssh.exe`), `conpty.dll`, and `OpenConsole.exe` from
`%USERPROFILE%\src\termurion\target\release\` (the worktree build is in
`%USERPROFILE%\src\termurion-14c\target\release\`) together, then run `tandem.exe` once. Check that the
`utilities` folder beside `tandem.exe` holds `it2ssh.exe`. Quit Termurion, end `tandem-host.exe`
(Task Manager), and start Termurion again.

Setup:

- Host A: a Linux host with Python 3.7 or later, reachable with OpenSSH for Windows and key
  authentication (`ssh user@host` from PowerShell connects without a password), with `vim`, `htop`,
  `tmux` and `mpstat` (the sysstat package) installed. For the Clock checks it should be in a time
  zone other than this PC's (set `TZ` for the user or pick a host in another region).
- Host B: a Linux host with only Python 3.6 or none on PATH.
- Host C: a second host reachable from host A with a key (`ssh userc@hostc` from host A logs in
  without a password), for the nested checks. A nested hop hooks only through it2ssh run ON host A
  (the framer does not install iTerm2's utilities there): copy `resources/ssh/it2ssh` from the
  Termurion source to a folder on host A's PATH (for example `~/bin/it2ssh`) and `chmod +x` it.
- The `SSH test` profile of milestone 14b (General > Command type SSH, Command `user@hostA`,
  Configure...: SSH Integration on), and a copy `SSH old` with Command `user@hostB`. Either
  profile or `it2ssh user@host` typed in a Termurion pane from 14a reaches the same code.
- A badge on `SSH test` (Settings > Profiles > General > Badge): `\(session.sshIntegrationLevel)
  \(session.uname)`. Add the status bar components Clock (with "Show server time in SSH
  integration?" and "Use server time zone in SSH integration?" on), Job Name and CPU Utilization.

Run every check in a new session unless it says otherwise. Mark each line pass or fail.

| # | Check | Result |
|---|---|---|
| 1 | Open `SSH test` (host A). The prompt appears, and the badge reads `2 Linux`. Run `it2getvar session.sshIntegrationLevel`, `homeDirectory`, `shell` and `uname`, or add them to a badge: level 2, the host's home directory, its login shell and `Linux`. (The remote's values are cleaned of control characters and cut at 1024 characters.) | |
| 2 | In that session run `vim`, then `htop`, then `tmux -CC` (tmux integration attaches as in milestone 8). Each renders and takes keys; leave each with its own quit key. | |
| 3 | Paste 5000 characters (for example `python -c "print('x'*5000)"` copied on the PC) into `cat > /tmp/p.txt`, press Ctrl+D, then `wc -c /tmp/p.txt` on the host: 5000 (plus the newline if you pasted one). The paste arrives whole, in order. | |
| 4 | Run `printf '\033[c'` on the host: a terminal answer (a `^[[?...c` text) is printed and the session stays usable (a device-attributes reply does not corrupt the framed channel; typing still reaches the remote). | |
| 5 | Start `sleep 300` (or `vim`) on the host: the tab title and the Job Name component show it; leave it and the title returns to the shell. A login shell shows its leading "-" in the job (iTerm2 quirk). | |
| 6 | Close the tab while `vim` runs: the question names `vim` (the last remote process list; a job started less than a second before closing may be missed, ruling). With more than 32 remote programs the list ends "plus N others". | |
| 7 | Run `yes > /dev/null` on the host for 10 seconds: the CPU Utilization component shows the remote CPU rising (not this PC's). On a host without `mpstat` the graph stays empty (iTerm2 same). | |
| 8 | With Clock on a host in another zone: the Clock shows the host's time followed by a globe glyph (Segoe Fluent Icons, not an emoji). Turn off "Use server time zone in SSH integration?" for that bar component: the zone part goes. Turn off "Show server time in SSH integration?": the Clock shows this PC's time with no globe. The time is refreshed about every 15 minutes and on a host change. | |
| 9 | Run `sudo -k; sudo true` (or `su`) on the host: at the password prompt the password manager's key cursor shows (a framed channel carries the remote's echo-off flag, like a local prompt). Cancel with Ctrl+C. | |
| 10 | Resize the window while `htop` runs. Over the ConPTY transport (the default, ruling 1) `htop` reflows to the new size. If the transport fell back to pipes, a resize does not reach the remote and `htop` keeps its old size: that is documented, not a failure. | |
| 11 | Open the Shell menu > ssh: the Disconnect item reads "Disconnect from userA@hostA" (the host's description) and is enabled. In a local pane it is disabled. Choose it: a gray banner "Disconnected from userA@hostA" shows and the ssh session ends. The terminal then waits: press Enter once and the local prompt returns (it2ssh waits for a newline, iTerm2 quirk). | |
| 12 | Open `SSH old` (host B, Python older than 3.7): the badge reads `1 Linux` (or an empty uname), typing works, and Shell > ssh > Disconnect shows "Can\u{2019}t Disconnect"; choosing it raises an alert "Advanced SSH features are unavailable because Python 3.7 or later was not found on userB@hostB" with one OK button and no "Do not show again" box (iTerm2 passes no identifier). Closing the alert counts as OK. | |
| 13 | In `SSH test` run `it2ssh userc@hostc` (it2ssh installed on host A, see Setup; a plain `ssh` does not hook) (use `cd /tmp` first and `cd /var` there). The second hop frames too: the badge still reads level 2, the Disconnect item names the innermost host, the Job Name shows the hop's jobs. | |
| 14 | In the nested session, Session > Duplicate Session (or Shell > Duplicate Session): the new session reconnects to host A only, in host A's directory (`/tmp`). Run `hostname` to confirm: host A. Only a hop Termurion's origin token vouched for (the first) is reconnected through; host C's hop is text host A printed and is never jumped through (ruling, final review I1; iTerm2 reconnects through both). | |
| 15 | In the nested session, Session > Split Vertically: the new pane opens ssh to host A, the outermost host, never host C (iTerm2 254b69486). A nested hop's host was named by the host it runs on, so it never goes into a local ssh command line. When host A's arguments were not bound by it2ssh here, the pane's saved profile opens. In `SSH test` with no nested hop, a split opens ssh to host A directly. | |
| 16 | In `SSH test` (single hop, directory `/tmp`), quit Termurion with the session open (File > Quit; tandem-host keeps it) and start `tandem.exe` again: the session returns and keeps working; typing reaches the remote, the badge, Job Name and Disconnect item are right, and jobs update. | |
| 17 | After 16, Duplicate Session in the restored session: a plain new session of the same profile opens (a restored conductor is never vouched for by Termurion's origin token, so no local ssh command is built from it; ruling). A session opened fresh from the profile after the restart duplicates through its first hop. | |
| 18 | Kill Termurion without saving state (Task Manager > End task on `tandem.exe`, leave `tandem-host.exe`) and start it again. Usually the state file already holds the session's conductor (output marks the state dirty and it is saved within seconds), so the session returns silently through the restore path, as in check 16, and works: that is a pass. To see the in-band recovery: End task again, open `%APPDATA%\Tandem\state` in Notepad, delete the session's three keys `Conductor`, `Conductor DCS ID` and `Conductor Parser Tree` (keep `SSH Session = true` and the host key), save, and start Termurion: "Recovering ssh connection\u{2026}" shows, then "ssh connection recovered!", and the session works. A session adopted as an orphan with no saved session table never recovers (F27). Recovery turns on only for a session that began with a hook that passed Termurion's origin token check (an SSH profile, or it2ssh run in a Termurion pane): an it2ssh from iTerm2's own bash script on a Mac or WSL does not enable it (ruling). | |
| 19 | In a local PowerShell pane (no ssh), print a recovery attempt: `[Console]::Out.Write([char]27 + ']1337;it2ssh=a b c d' + [char]7 + [char]27 + ']134;:begin-recovery' + [char]7)`. Nothing is typed into the shell and no host appears in the Disconnect title (an it2ssh OSC alone never enables recovery). | |
| 20 | Arrangements: save an arrangement (Window > Save Window Arrangement as...) holding the nested session: its "Pending Jumps" hold host A's hop only (the vouched one, ruling, final review I1). Edit the saved file so the entry is not in exact `printf "%q "` form (for example add a space or a `;`), or holds an option that runs a command or loads a configuration (`-oProxyCommand=...`, `-o LocalCommand ...`, `-F file`, any case or spelling), and restore it: the hop list is dropped and the pane starts as an ordinary session of its profile. With the unedited file the restore asks to trust the arrangement and the prompt lists each hop's text (also for a session with no "Bookmark" table, named "Default profile"); accepting reconnects through the hop. | |
| 21 | Pending Jumps apply only to a session of an SSH profile; a plain profile's session ignores them. | |
| 22 | A coprocess started on a framed session receives only the remote's raw output (depth 0), and on `SSH old` (level 1) it receives nothing (iTerm2 quirk, ruling 14c-4). Its output typed into the session reaches the remote. | |
| 23 | Wire quirks kept for parity (invisible but pinned by tests): the framer deregistration command is spelled `dereigster`; Disconnect and the framed shell's exit send the framer's own `quit` (before 1.1.23 the pre-framer one, which the newer framer refuses); a background job whose stderr speaks completes twice. | |
| 24 | A laptop that sleeps for a minute with a framed session open: the session still works after waking (after framing only file commands keep the 30 second timeout, M14-I2). | |
| 25 | Windows-only values with no ssh: in a local pane the badge reads `0 Windows_NT` and `homeDirectory` is `%USERPROFILE%`; a script's `get_time_offset` answers the Windows zone name as `tz`. | |
| 26 | `\(session.shell)` in a local pane gives the shell integration's shell, else the profile command's program name. | |
| 27 | Restart with a nested chain open: with the session of check 13 (host A, then host C) open, quit Termurion (File > Quit; tandem-host keeps the sessions) and start `tandem.exe`. The chain restores and keeps working; the Job Name and the close question name programs of the outer host (host A) as well as the inner one (its process list returns, since every conductor of a restored chain resynchronizes); Disconnect names the innermost host. No conductor is trusted from the state file: Duplicate Session and a split of the restored session open plain sessions of the profile (no local ssh command is built), and editing `local_origin` into the saved state file changes nothing. | |
| 28 | In a LOCAL pane (a plain PowerShell or cmd profile, no ssh), `cat`/`Get-Content` a file holding an it2ssh OSC (`ESC ]1337;it2ssh=a b c d BEL`) followed by a fake DCS hook (`ESC P 2000p`, then `%begin`/`%output` lines and an OSC 134 recovery block). No recovery turns on, nothing is typed into the shell (no base64 text, no `reset2`, `autopoll` or `register` lines at the prompt), and no host appears in the Disconnect title. Quit Termurion and start it again: the pane restores as a plain local session, still with no recovery and nothing typed; run the same file again to confirm. | |
| 29 | In `SSH test`, exit the ssh session (`exit`, then Enter at the it2ssh wait) so the pane is back at the local prompt, then `Get-Content` the file of check 28: nothing is typed into the shell and no host appears in the Disconnect title (the recovery right ends when the last hop ends, ruling, final review I2). Quit Termurion and start it again: the pane restores with no recovery right. |

Rulings that decide what you see (full list with costs in
`docs/superpowers/rulings/m14c-rulings.txt`): framer.py and it2ssh ship byte for byte; hook nesting
depth is capped at 8 (a ninth hop's integration shows as plain output); every remote size is capped;
input is never sent raw to the pty while any ancestor conductor frames; a local ssh command is
built only from a chain Termurion's origin token vouched for; Duplicate Session, Duplicate Tab and
arrangements reconnect only through vouched hops that pass one validator (exact `printf "%q "` form,
no option that runs a command or loads a configuration, every argument `%q`-quoted into the remote
eval), else a plain session; recovery starts only after a vouched hook and ends when EndSSH empties
the hop list; a recovered conductor takes the id of the hop it replaced; a restored conductor is
never vouched; arrangement Pending Jumps are shown in the trust prompt.
