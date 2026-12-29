# iTerm2 Security Parity (1.1.23) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Termurion 1.1.23 has every security and privacy fix iTerm2 made from `e91d51295` through `d54edaaf6` (2026-12-15 to 2026-12-28), on Windows, macOS and Linux, and nothing else.

**Architecture:** Five waves, most dangerous first: S1 untrusted output may not start SSH Integration, S2 SSH Integration against forged sequences (CVE-2026-160198, CVE-2026-160199), S3 kitty graphics input (file media, animation frames), S4 shell state secrecy for Clone Session, S5 release. Each fix is a pure function or a small state record with unit tests, wired into the one call site that needs it. Two tasks (S3.2, S4.1) build the untrusted-input half of a 1.1.24 feature as a pure, tested module that nothing outside its tests reaches yet; the feature plan wires them.

**Tech Stack:** Rust 2024; vendored `vte` and `alacritty_terminal`; `platform::ipc` (named pipes on Windows, Unix sockets elsewhere); the Rust `termurion-utils` it2ssh (`src/util_it2ssh.rs`) and the bundled shell scripts under `resources/ssh/`.

**Spec:** `docs/port/iterm2-upstream-2026-12-29.md` (items H2-1, H2-2, H2-5, H1-3, H2-19). Upstream source: `target/iterm2-upstream`. Read each named commit with `git -c gc.auto=0 -C target/iterm2-upstream show <sha>` before coding its task; its test files are the list of cases to copy. Never `git gc`, `repack` or `git log -S` there.

## Global Constraints

- Release: 1.1.23, a patch bump from 1.1.22. The feature plan (`2026-12-29-iterm2-feature-parity-1.1.24.md`) starts only after this ships.
- Each fix copies iTerm2's rule exactly, including error and dialog texts ("iTerm2" becomes "Termurion"; "this Mac" stays on macOS and becomes "this computer" on Windows and Linux, as `browser_autofill::CARD_TEXT` does; other Mac words go through `ui_labels::mac_words`). Where Termurion is already stricter, keep the stricter rule and add a test that pins it.
- Every fix applies on Windows, macOS and Linux unless the task says the code is OS-only; an OS that cannot do it returns `platform::Unsupported` with the reason in the task.
- `localfs` path judge for every file probe (`every_path_probe_goes_through_the_judge` stays green). `scripts/cfg-audit` stays clean.
- Vendored crate changes go in that crate's `TERMURION-PATCHES.md`.
- Secrets, tokens, bind keys, nonces and shell state are never printed, logged by `rlog!`, put in argv, saved to disk or shown in the Script Console; `Debug` on any type holding one prints only a count or a length (as `ssh_secret::Secrets` does).
- Commit subjects name the upstream commits and end `(iTerm2 <sha> ...)`. No em dashes, no emoji, no host or user names, no AI attribution or `Co-Authored-By` lines (public repo). Work on main, one commit per Commit step.
- If a task's first test already passes on main, the protection was already there: keep the test, say so in the report, go on. Never weaken a test.
- Tests: Linux `scripts/check-unix --linux-only --test [FILTER]`; macOS `scripts/check-unix --mac-only --test [FILTER]`; Windows `scripts/xt test --lib -- [FILTER]` (never two `scripts/xt` at once). `check-unix` runs under its memory cap; one suite at a time. Known failures are the 1.1.22 baselines in `.superpowers/HANDOFF.md` (Windows 9203/0, Linux 9199/0 plus render 151/0, macOS 9183/0).
- Long runs: never end a turn waiting on a background signal. Log to a file that ends with an `EXIT=` line and wait in the foreground in `timeout 540 ... until grep -q ^EXIT=` chunks.
- Implementers do not push, bump the version, edit `docs/FIXES.md` or release; the controller does at S5.

## Review Focus

1. **A recorded SSH Integration session shown with `cat`** (a log that holds `OSC 1337;it2ssh=`, `SendConductor`, `ESC P 2000 p` and OSC 134 lines), with the insecure-sequences setting on and off: Termurion types nothing into the shell and the keyboard keeps working. Tests: S1.1 `catted_ssh_log_types_nothing_when_untrusted`, S2.1 `replayed_hook_from_a_log_is_refused_when_trusted`.
2. **A hostile server that saw the token** prints `it2sshBind` and `it2ssh=` lines with its own ssh arguments: the binding is refused (no bind key), the connection is not local, and Duplicate Session and Split Pane run nothing on this computer. Tests: S2.2 `server_binding_without_a_key_is_refused`, `claim_with_other_arguments_is_not_local`.
3. **An it2ssh from an earlier Termurion or iTerm2** (no bind key, no nonce): the connection still works, it is not local, and nothing is replayed. Test: S2.2 `unbound_token_connects_but_is_not_local`.
4. **A kitty `t=f` name relative to Termurion's own folder, or a PNG-looking file that is not a PNG, or a file swapped after the check**: every case gets `EBADF:Failed to read image file` before anything else is read. Tests: S3.1 `relative_file_name_is_refused_before_any_probe`, `non_png_file_is_refused_whatever_its_size`.
5. **Shell state reaching a place that outlives the process** (raw log, asciicast, arrangement, restore file, argv, `Debug`, the Script Console): none holds it. Test: S4.1 `clone_state_reaches_no_saved_or_logged_place`.

---

## File Structure

- S1: Modify `src/marks.rs:2313,2381,2387` (OSC 1337 arms), `src/ssh_hook.rs` (hook and OSC 134 entry gain a trust input), `src/emu.rs` (`Held::WinPixelSize`), `src/screen.rs` (held arm), `crates/vte/src/ansi.rs:1921` (CSI 14 t goes through the held path), `schema/global.toml:458` (help text), `src/app/clipboard_ui.rs:25` (trust reaches the hook).
- S2: Create `src/ssh_hook_expect.rs` (nonce record, pure). Modify `src/ssh_handshake.rs:114` (`bootstrap`), `:66` (`send_conductor`), `src/ssh_secret.rs` (bind keys, `bind`, `claim`, `forgo`), `src/platform/ipc.rs`, `src/platform/unix/ipc.rs:795`, `src/platform/windows/ipc.rs:307` (`bind_key_pipe_name`), `src/platform/ssh_secret.rs`, `src/platform/{unix,windows}/ssh_secret.rs`, `src/util_it2ssh.rs` (bind key fetch, `it2sshBind` OSC), `resources/ssh/it2ssh` (upstream's bind lines), `src/app/ssh_app.rs:223` (claim), `src/ssh_hook.rs` (recovery depth), `src/pane.rs` (`note_ssh_session`), `src/proctree.rs` (it2ssh connection pids), `src/app/ssh_framer_app.rs` (announcement, End Connection), `docs/help/ssh-integration.md`.
- S3: Modify `src/kitty.rs` (`read_media` :1913, `decode_payload` :2490, `read_open` :1849), `src/screen.rs` (session-is-remote input). Create `src/kitty_anim.rs` (frames model, pure).
- S4: Create `src/clone_state.rs` (registry, pure). Modify `src/session_log.rs` (CloneState kept out of raw and asciicast logs), `src/dlog.rs` tests.
- S5: `Cargo.toml` version, `docs/FIXES.md`, `docs/port/iterm2-upstream-2026-12-29.md` (landed column for 1.1.23).

---

## Wave S1: untrusted output may not start SSH Integration (iTerm2 c95a6f23f, 101705bd9, cb639f98e, 408823f1f)

With `DisablePotentiallyInsecureEscapeSequences` on, `Screen::trusted` is false. Today `it2ssh` holds the keyboard for a conductor, `SendConductor` types one, DCS 2000p starts a conductor, OSC 134 starts framer recovery and `ReportWindowFrame` and CSI 14 t answer, all whatever the trust.

### Task 1 (S1.1): Refuse it2ssh, SendConductor, ReportWindowFrame, the hook, OSC 134 and CSI 14 t when untrusted

**Files:**
- Modify: `src/marks.rs` (arms at :2313, :2381, :2387), `src/ssh_hook.rs` (`Hook::feed` and the OSC 134 reader take `trusted: bool`), `src/pane.rs` (passes `Screen::trusted` to the hook), `src/emu.rs` (add `Held::WinPixelSize`), `src/screen.rs` (its arm beside `Held::TitleReport` at :2353), `crates/vte/src/ansi.rs:1921` and `crates/vte/TERMURION-PATCHES.md`, `schema/global.toml:458`
- Test: `src/marks.rs`, `src/ssh_hook.rs`, `src/screen.rs` tests

**Interfaces:**
- Produces: `ssh_hook::Hook::feed(&mut self, bytes: &[u8], trusted: bool) -> HookOut` (today's signature plus `trusted`); `Held::WinPixelSize` answered with today's `\x1b[4;{h};{w}t` only when `self.trusted`.
- Consumes: `Screen::trusted` (set in `app/clipboard_ui.rs:25`).

- [ ] **Step 1: Write the failing tests** (ports `UntrustedEscapeSequenceTests.swift` from c95a6f23f, 101705bd9 and cb639f98e; each refusal has a trusted control so it cannot pass vacuously):
  - `untrusted_it2ssh_holds_no_keys`: untrusted, feed `ESC]1337;it2ssh=a b c d BEL`; no `Request::SshWillBegin`. Trusted control: the request is there.
  - `untrusted_send_conductor_types_nothing`: run `it2ssh=` while trusted, then turn trust off, feed `SendConductor=v=3`: no `Request::SshSendConductor`.
  - `untrusted_report_window_frame_answers_nothing`; `report_screen_frames_stays_refused` (pin of today's gate).
  - `untrusted_hook_is_refused_and_unhooked`: untrusted, feed `ESC P 2000p` with valid fields then `hi`: no conductor starts and `hi` reaches the screen as output.
  - `untrusted_osc134_starts_no_recovery`: in a pane with the recovery right, untrusted OSC 134: no recovery line is typed.
  - `untrusted_csi_14t_answers_nothing`; `trusted_csi_14t_answers_pixels` (`\x1b[4;H;Wt` as today); `csi_16t_answers_whatever_the_trust` (pins cb639f98e's "The cell size (CSI 16 t) is still reported"); `csi_13t_is_never_answered` (Termurion does not report the window position at all: stricter, pinned).
  - `catted_ssh_log_types_nothing_when_untrusted`: a recorded handshake (Env, it2ssh, SendConductor, DCS 2000p, two OSC 134 lines) fed untrusted: no bytes go to the pty and the next typed key reaches it.
  - `insecure_setting_help_names_every_refused_sequence`: the help string equals upstream's after 408823f1f and cb639f98e with "iTerm2" as "Termurion": `...SetBackgroundImageFile, ReportWindowFrame, ReportScreenFrames, it2ssh, SendConductor, OSC 134, OSC 6\u{2019}s proxy icon-changing feature. The following DEC sequences are disabled: DECRQCRA. The following xterm extensions are disabled: Window Title Reporting, Icon Title Reporting, Window Position Reporting, Window Size Reporting. This will break displaying inline images, file download, some shell integration features, and other features. SSH integration (it2ssh) is also turned off.`
- [ ] **Step 2: Run them to see them fail.** Run: `scripts/check-unix --linux-only --test untrusted_ trusted_csi csi_13t csi_16t_answers catted_ssh insecure_setting_help`. Expected: FAIL on every untrusted case and the help text.
- [ ] **Step 3: Implement.** `it2ssh` and `SendConductor` arms get `if self.trusted`; `ReportWindowFrame` gets `if self.trusted`. In `ssh_hook`, an untrusted START is refused the way a refused depth is refused today (the parser unhooks, the bytes go on as output) with `rlog!("Ignore an SSH hook because the terminal is not trusted")`; an untrusted OSC 134 is ignored with `rlog!("Ignore framer output because the terminal is not trusted")`. CSI 14 t leaves vte as a held sequence (`Held::WinPixelSize`) so the screen decides with its trust, as `Held::TitleReport` does. Replace the help string.
- [ ] **Step 4: Run the tests on all three OSes.** Run: `scripts/check-unix --linux-only --test "untrusted_ ssh_hook marks:: csi_1"`, `scripts/check-unix --mac-only --test ...` (same filter), `scripts/xt test --lib -- untrusted_`. Expected: PASS; then `scripts/draw-bench-linux` once: no throughput change.
- [ ] **Step 5: Commit** `fix(ssh): refuse SSH Integration, its hook, framer recovery, ReportWindowFrame and CSI 14 t when untrusted (iTerm2 c95a6f23f 101705bd9 cb639f98e 408823f1f)`

---

## Wave S2: SSH Integration against forged sequences (iTerm2 254b69486, 00c48fba5, e9fc6f267, b8d060070, 80a472864)

The token it2ssh fetches travels through the remote's output, so a hostile server can print it back with ssh arguments of its own. Termurion's word allowlist (`ssh_jumps::safe_hops`) already refuses `-o`, `--` and remote commands, which leaves "connect to a host the server chose". This wave closes that and the typing paths.

### Task 2 (S2.1): Conductor lines start with ^C^U; each SendConductor gets a nonce the hook must repeat

**Files:**
- Create: `src/ssh_hook_expect.rs` (add `pub mod ssh_hook_expect;` in `src/lib.rs`)
- Modify: `src/ssh_handshake.rs:114-128` (`bootstrap`), `src/conductor.rs:1088` (the line prefix), `src/ssh_hook.rs` (hook acceptance), `src/marks.rs` (holds one `HookExpectations` per screen)
- Test: `src/ssh_hook_expect.rs`, `src/ssh_handshake.rs`, `src/ssh_hook.rs` tests

**Interfaces:**
- Produces: `pub struct HookExpectations` (Debug prints only `len`) with `pub fn make_nonce(&mut self, unique_id: &str, encoded_ba: &str, ssh_args: &str) -> String` (records `"{nonce} {unique_id} {encoded_ba} - {ssh_args}"`), `pub fn make_nonce_for(&mut self, hook_arguments: &str) -> String`, `pub fn take(&mut self, hook_parameters: &str) -> bool`; `pub const MAX_EXPECTED: usize = 8`. The nonce is 32 lowercase hex characters from `getrandom` (UUID without dashes upstream; same length and alphabet).
- Changes: `bootstrap(conductor: &str, h: &Handshake, nonce: &str) -> Vec<u8>`; the `main` call carries `nonce` in the token's place (`b64(nonce)`), so conductor.sh prints it as the hook's first field.

- [ ] **Step 1: Write the failing tests** (from `ConductorLineSafetyTests.swift` and `SSHHookExpectationsTests.swift` at 254b69486):
  - `bootstrap_begins_with_a_line_of_ctrl_c_ctrl_u`: `bootstrap` is one write of the lines `\x03\x15`, `-- BEGIN CONDUCTOR --`, the base64 lines and `\x1b`, each ended by `\n`; the lines after the first are bare, because the remote loop compares them exactly (upstream `Conductor.conductorTransfer`). Update the two existing `strip_prefix("\x03\n-- BEGIN CONDUCTOR --\n")` tests to `"\x03\x15\n-- BEGIN CONDUCTOR --\n"`; that is the intended change.
  - `conductor_command_lines_start_with_ctrl_c_ctrl_u_and_the_uuid`: a hook's conductor's `line_prefix` is `"\u{3}\u{15}"` plus its prefix UUID (was `"\u{3}"` plus the UUID); a restored conductor's stays empty.
  - `nonce_replaces_the_token_in_main`: the decoded message ends `main {b64(nonce)} {b64(uid)} {b64(ba)} {b64(args)}` and holds no `b64(token)`.
  - `hook_with_the_nonce_and_same_fields_is_taken_once`: `take("{nonce} {uid} {ba} - {args} D1")` is true, then false.
  - `hook_with_a_known_nonce_but_other_fields_is_refused_and_uses_it_up`; `unknown_nonce_is_refused`; `only_the_last_eight_nonces_are_kept`.
  - `replayed_hook_from_a_log_is_refused_when_trusted`: trusted pane, feed a hook line captured from an earlier session: no conductor starts, the bytes reach the screen, `rlog!` line `Ignore an SSH hook that this session's conductor.sh didn't make, or that changed what it was sent`.
- [ ] **Step 2: Run them to see them fail.** Run: `scripts/check-unix --linux-only --test "ssh_hook_expect bootstrap_begins conductor_command_lines nonce_replaces hook_with unknown_nonce only_the_last replayed_hook"`. Expected: FAIL (module missing).
- [ ] **Step 3: Implement** `src/ssh_hook_expect.rs`; `SshSendConductor` makes the nonce from the it2ssh flags and passes it to `bootstrap`; the hook asks `take` before it starts a conductor (an untrusted hook never gets this far, Task 1). `^C` then `^U` (`\u{3}\u{15}`, upstream's `lineSafetyPrefix`) replaces today's lone `^C` in both places.
- [ ] **Step 4: Live check** against a Linux host over SSH Integration (Ubuntu, `/bin/sh` is dash) and a macOS host: the connection completes and the shell sees no stray `^U`. Then run the filters on all three OSes. Expected: PASS.
- [ ] **Step 5: Commit** `fix(ssh): begin conductor lines with ^C^U and require the SendConductor nonce in the hook (iTerm2 254b69486)`

### Task 3 (S2.2): it2ssh binds its arguments to its token with a bind key that never leaves this computer

**Files:**
- Modify: `src/ssh_secret.rs` (bind keys, `bind`, `claim`, `forgo`), `src/platform/ipc.rs` and `src/platform/{unix,windows}/ipc.rs` (`bind_key_pipe_name`), `src/platform/ssh_secret.rs` and `src/platform/{unix,windows}/ssh_secret.rs` (serve and fetch on the second pipe), `src/util_it2ssh.rs` (fetch a bind key after the token; print `it2sshBind` before ssh runs), `src/util_cli.rs` (`Io` gains `bind_key: &mut dyn FnMut() -> Option<String>`), `resources/ssh/it2ssh` (upstream's lines from 254b69486; update `ssh_jumps` line-count test), `src/marks.rs` (`it2sshBind` arm), `src/app/ssh_app.rs:223` (claim), `src/dlog.rs` users in `ssh_app.rs` (bind key path redacted, e9fc6f267)
- Test: `src/ssh_secret.rs`, `src/util_it2ssh.rs`, `src/marks.rs`, `src/app/ssh_app.rs` tests

**Interfaces:**
- Produces in `src/ssh_secret.rs`: `pub enum Claim { Invalid, Claimed, ClaimedWithBoundArguments }`; `Secrets::mint_bind_key(&mut self, bytes: [u8; SECRET_BYTES]) -> String`; `Secrets::bind(&mut self, secret: &str, key: &str, arguments: &str) -> bool` (true only when the secret is live, not bound yet, and the key is live; the key is used up); `Secrets::claim(&mut self, secret: &str, arguments: &str) -> Claim` (uses the secret up; `ClaimedWithBoundArguments` only when the bound arguments equal `arguments` exactly); `Secrets::forgo(&mut self, secret: &str, key: &str) -> bool` (uses up both when both are live; for Task 5). `Secrets::check` is removed; its callers use `claim`.
- Produces in `platform::ipc`: `pub fn bind_key_pipe_name() -> Result<String, String>` (Unix: `suite_socket_path(&runtime_dir()?, "ssh-bindkeys")`, mode 0600 as the secret socket; Windows: `\\.\pipe\termurion-ssh-bindkeys-<sid>[-admin]<suffix>`, same security descriptor as the secret pipe).
- The OSC: `ESC ] 1337;it2sshBind={key} {token} {unique_id} {encoded_ba} {ssh_args_b64} ST`, printed by the local it2ssh to its own terminal before ssh starts. The bound arguments are everything after the token: `{unique_id} {encoded_ba} {ssh_args_b64}`; the claim's arguments are `it2ssh=`'s fields after the token in the same form.
- Consumes: Task 2's nonce (the hook no longer carries the token, so the claim happens at `SendConductor` from the `it2ssh=` flags).

- [ ] **Step 1: Write the failing tests** (from `It2sshBindTests.swift` and `SecretServerTests.swift` at 254b69486):
  - `bind_needs_a_live_key_and_a_live_unbound_secret`; `a_key_binds_once`; `a_token_is_never_a_bind_key` (a minted token passed as the key is refused).
  - `claim_with_bound_arguments_is_local`; `claim_with_other_arguments_is_not_local` (`Claim::Claimed`); `claim_uses_the_secret_up`.
  - `server_binding_without_a_key_is_refused`: the screen sees `it2sshBind=` with an unknown key and the real token, then `it2ssh=` with the server's arguments: the connection is set up with `local_origin == false`.
  - `unbound_token_connects_but_is_not_local`: an it2ssh with no bind key (older build): the conductor starts, `local_origin == false`, and `Conductor::reconnect_hops` gives nothing.
  - `it2ssh_prints_bind_before_ssh_runs`: `util_it2ssh` with a fake `secret` and `bind_key`: stdout holds the `it2sshBind` OSC with the exact field order before `run` is called; with no bind key it prints none.
  - `untrusted_bind_is_not_recorded`: the `it2sshBind` arm does nothing when untrusted (Task 5 adds the refusal path).
  - `bind_key_path_never_reaches_the_ring`: every `rlog!` in `ssh_app.rs` and `platform/*/ssh_secret.rs` that names the bind key pipe uses `dlog::private` (source scan, as `rlog_never_names_private_values`); the line upstream logs on failure is `Can’t serve bind keys at <private>: {error}. SSH Integration connections won’t be reconnected from this computer.` (with "this Mac" on macOS).
  - `secrets_debug_shows_counts_only` covers the new bind key list.
- [ ] **Step 2: Run them to see them fail.** Run: `scripts/check-unix --linux-only --test "ssh_secret bind_ claim_ server_binding unbound_token it2ssh_prints untrusted_bind bind_key_path secrets_debug"`. Expected: FAIL.
- [ ] **Step 3: Implement.** Serve bind keys on the second pipe from the same thread pool as secrets; a failure to listen there leaves tokens working and logs the line above. The Rust it2ssh asks for a bind key only when it got a token. `ssh_app.rs` replaces `check(&init.token)` with `claim(token, arguments)` at SendConductor time, and `local = claim == ClaimedWithBoundArguments`.
- [ ] **Step 4: Run the tests on all three OSes**, then a live check on each OS: connect with SSH Integration, then Duplicate Session and Split Pane reconnect to the host; print a forged `it2sshBind` from the remote (`printf` the OSC with the captured token): Duplicate Session opens a local shell and runs no ssh.
- [ ] **Step 5: Commit** `fix(ssh): bind it2ssh's arguments to its token with a local bind key; keep the bind key path out of the log (iTerm2 254b69486 e9fc6f267)`

### Task 4 (S2.3): Framer recovery only under a framing conductor at that depth; pin the stricter replay rules

Termurion already allows recovery only in a pane a vouched hook marked (`Pane::note_ssh_session`), and never replays nested hops or a connection saved without an origin. Upstream now also requires a framing conductor at the OSC 134's depth, and asks the user before replaying a nested hop or an old connection. Termurion keeps refusing those (stricter).

**Files:**
- Modify: `src/ssh_hook.rs` (`Tree::recovery_ok` becomes per depth), `src/pane.rs:1870` (`note_ssh_session` records the depth that hooked), `src/conductor_framer.rs` (reports which depths have a framing conductor)
- Test: `src/ssh_hook.rs`, `src/pane.rs`, `src/conductor_framer.rs` tests

**Interfaces:**
- Produces: `RecoveryTree::allow_at(&self, depth: i32)`, `RecoveryTree::forbid_at(&self, depth: i32)`, `RecoveryTree::allowed_at(&self, depth: i32) -> bool` (replace the single `recovery_ok` flag).

- [ ] **Step 1: Write the failing tests** (from `SSHAbandonedConductorRecoveryTests.swift` at 254b69486 and 00c48fba5):
  - `recovery_needs_a_framing_conductor_at_that_depth`: a vouched pane whose depth-1 conductor ended: an OSC 134 claiming depth 1 starts no recovery; depth 0 with its conductor running does.
  - `adopted_job_without_saved_connection_never_recovers` (pin: Termurion never asks "Resume SSH Integration?", it refuses).
  - `tmux_pane_without_connection_never_recovers` (pin, same reason).
  - `nested_hop_is_never_replayed` (pin; upstream asks "Connect to Nested Host Again?").
  - `connection_saved_without_an_origin_is_never_replayed` (pin; upstream asks "Connect to This Host Again?").
  - `split_pane_reconnects_to_the_outermost_host_only` (pin of 254b69486's "Split Pane goes to the outermost host only").
  - `identity_command_line_is_shell_quoted` (pin: `ssh_jumps::identity_is_safe` refuses an identity whose words would need quoting outside the allowlist).
- [ ] **Step 2: Run them to see them fail.** Run: `scripts/check-unix --linux-only --test "recovery_needs adopted_job tmux_pane_without nested_hop connection_saved split_pane_reconnects identity_command"`. Expected: the first fails; the pins pass on main (say so in the report).
- [ ] **Step 3: Implement** the per-depth right.
- [ ] **Step 4: Run on all three OSes.** Expected: PASS.
- [ ] **Step 5: Commit** `fix(ssh): recover a framer only where a framing conductor runs at that depth; pin the stricter replay rules (iTerm2 254b69486 00c48fba5)`

### Task 5 (S2.4): Explain and end an it2ssh that SSH Integration cannot serve

With the setting on, a genuine local it2ssh now waits forever with echo and signals off. Upstream checks and uses up the binding, says why, and offers End Connection.

**Files:**
- Modify: `src/marks.rs` (`it2sshBind` arm when untrusted queues `Request::SshRefusedLocalIt2ssh(String)`), `src/app/ssh_app.rs` (forgo the secret, then announce), `src/proctree.rs` (it2ssh connection pids), `src/platform/proc.rs` (new `pub fn terminate(pid: u32) -> Result<(), String>`: SIGTERM on macOS and Linux, `TerminateProcess` on Windows, in `src/platform/{unix,windows}/`), the pane announcement path used for per-session warnings, `src/app/ssh_framer_app.rs` (SSH profile variant), `docs/help/ssh-integration.md`
- Test: `src/proctree.rs`, `src/marks.rs`, `src/app/ssh_app.rs` tests

**Interfaces:**
- Produces: `proctree::it2ssh_connection_pids(procs: &[Proc], root: u32) -> Vec<u32>`: each it2ssh (its own name, or `bash`/`sh` with `it2ssh` as the second word, `.exe` stripped on Windows) and each `ssh` under one, at most 6 levels below `root` (the root itself counts), deepest first; a plain ssh not under an it2ssh, and a process that merely has it2ssh among later arguments, are left out.
- Texts (80a472864, b8d060070), identifier `SSHIntegrationOffForIt2ssh`, one button `End Connection`:
  - it2ssh run in a shell: `SSH Integration is off because “Disable potentially insecure escape sequences” is on in Settings > Advanced, so it2ssh can’t finish connecting and this session will stop responding to typing. End the connection to get your shell back, or turn that setting off and run it2ssh again.`
  - an SSH profile's session: `SSH Integration is off because “Disable potentially insecure escape sequences” is on in Settings > Advanced, so this SSH profile can’t finish connecting and this session will stop responding to typing. End the connection, or turn that setting off and open the profile again.`

- [ ] **Step 1: Write the failing tests:**
  - `untrusted_genuine_bind_is_used_up_and_announced`: untrusted, a binding with a live key and token: `forgo` returns true and one announcement with the first text queues; a second identical OSC queues nothing (the key is gone, and an announcement with that identifier shows once).
  - `untrusted_forged_bind_announces_nothing` (unknown key).
  - `ssh_profile_session_gets_the_profile_text` (the pane's profile is an SSH profile: second text, and no "run it2ssh again" advice, as 80a472864).
  - `end_connection_targets_it2ssh_and_its_ssh_deepest_first`: a process table login > zsh > it2ssh > ssh, plus a sibling `ssh git@host` under zsh: pids are `[ssh, it2ssh]`; `bash /path/it2ssh` counts; `vim it2ssh` does not; a root that is it2ssh itself counts.
  - `end_connection_never_signals_the_shell`.
- [ ] **Step 2: Run them to see them fail.** Run: `scripts/check-unix --linux-only --test "untrusted_genuine untrusted_forged ssh_profile_session end_connection_"`. Expected: FAIL.
- [ ] **Step 3: Implement.** End Connection ends the listed pids in order; the shell gets the terminal back. Nothing is typed into the session.
- [ ] **Step 4: Run on all three OSes**, then a live check on each OS: turn the setting on, run it2ssh: the announcement shows; End Connection gives the prompt back.
- [ ] **Step 5: Commit** `fix(ssh): explain and end an it2ssh that SSH Integration cannot serve (iTerm2 b8d060070 80a472864)`

---

## Wave S3: kitty graphics input (iTerm2 0ba18b4ac, aff305c48, 819d159f8)

### Task 6 (S3.1): File media: absolute path, whole PNG only, nothing for a remote session

**Files:**
- Modify: `src/kitty.rs` (`decode_payload` :2490, `read_media` :1913, `read_open` :1849), `src/screen.rs` and `src/marks.rs` (`Screen::session_is_remote()`), `docs/help/inline-images.md`
- Test: `src/kitty.rs` tests (the `READ_FAILED_1` pattern at :5598)

**Interfaces:**
- Produces: `fn file_keys_allowed(cmd: &Command) -> bool` (`f=100`, no `o`, `O` absent or 0, `S` absent or 0); `const PNG_SIGNATURE: [u8; 8] = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]`; `Screen::session_is_remote(&self) -> bool` = the shell's last reported host was judged not this computer (`Shell::host_local == Some(false)`) or an SSH Integration conductor is running. This is a refusal only; `host_local` still never grants an open or run (14d-G1).

- [ ] **Step 1: Write the failing tests** (from `KittyGraphicsFileMediaTests.swift` at 0ba18b4ac and aff305c48). Every failure answers exactly `EBADF:Failed to read image file`:
  - `relative_file_name_is_refused_before_any_probe`: `t=f` with `pic.png` while the working folder holds a real `pic.png`: refused, and the localfs probe counter shows no stat or open.
  - `file_media_needs_f100` (`f=32` with s and v refused), `file_media_refuses_compression` (`o=z`), `file_media_refuses_offset_and_size` (`O=8`, `S=8`).
  - `non_png_file_is_refused_whatever_its_size`: a text file under the budget and one over it get the same answer.
  - `png_over_the_budget_is_refused_after_the_signature`.
  - `whole_png_file_still_loads` (absolute path, `f=100`).
  - `remote_session_refuses_file_and_temp_media`: `Shell::host_local == Some(false)`: `t=f` and `t=t` refused before any probe; `t=d` still loads.
  - `shared_memory_stays_refused` (pin: Termurion answers `EINVAL:Shared memory is not supported`, stricter than upstream's read).
  - `temp_file_rules_unchanged` (`t=t` still reads raw pixels, offsets and `o=z`, as upstream leaves them).
  - Windows: `drive_absolute_path_is_accepted`, `drive_relative_path_is_refused` (`C:pic.png`).
- [ ] **Step 2: Run them to see them fail.** Run: `scripts/check-unix --linux-only --test "kitty::tests::"`. Expected: FAIL on the new tests.
- [ ] **Step 3: Implement.** In `decode_payload` before `read_media`: refuse a remote session (`rlog!("readMedium: medium {m} refused because the session is remote")`), then for `t=f` refuse keys other than a whole PNG; in `read_media` refuse a non-absolute name before `LocalPath::judge`. In `read_open` for `Rule::System`, read the first 8 bytes with the open handle and refuse unless they are the signature, then check the size. Both refusals come before anything on disk is looked at, so they take the same time whether or not the file exists.
- [ ] **Step 4: Run the kitty and localfs tests on all three OSes.** Expected: PASS; `every_path_probe_goes_through_the_judge` green.
- [ ] **Step 5: Commit** `fix(kitty): file transmissions read only whole PNG files by absolute path, never for a remote session (iTerm2 0ba18b4ac aff305c48)`

### Task 7 (S3.2): Animation frames: intake, budget and composition bounds

Frames come from program output. This task builds the frame store and every check on its input as a pure module; `kitty.rs` keeps answering `EINVAL:Animation is not supported` until the 1.1.24 feature task wires it.

**Files:**
- Create: `src/kitty_anim.rs` (add `pub mod kitty_anim;` in `src/lib.rs`)
- Test: `src/kitty_anim.rs` tests

**Interfaces:**
- Produces:
  - `pub const DEFAULT_GAP_MS: u32 = 40;` `pub const MAX_CHAIN: usize = 32;` `pub const FRAME_OVERHEAD: usize` (the size of `Frame`, counted with its pixels).
  - `pub struct Frame { id: u32, pixels: Vec<u8> /* RGBA */, x: u32, y: u32, w: u32, h: u32, gap: u32, base: u32, bg: u32 /* 0xRRGGBBAA */, blends: bool, opaque: bool }`.
  - `pub struct Animation { width: u32, height: u32, frames: Vec<Frame>, current: usize, state: State, max_loops: u32, loop_no: u32, shown_at: f64, bytes: usize }` with `pub enum State { Stopped, Loading, Running }`.
  - `pub struct FrameKeys { x: u32, y: u32, gap: i64, base_frame: u32, frame: u32, bg: u32, blend: u32 }` (kitty's `x`, `y`, `z`, `c`, `r`, `Y`, `X` for `a=f`).
  - `pub struct ComposeKeys { src_frame: u32, dst_frame: u32, src_x: u32, src_y: u32, w: u32, h: u32, dst_x: u32, dst_y: u32, blend: u32 }` (kitty's `r`, `c`, `X`, `Y`, `w`, `h`, `x`, `y`, `C` for `a=c`); `pub struct ControlKeys { state: Option<u32>, loops: Option<u32>, current: Option<u32>, gap_frame: Option<u32>, gap: Option<i64> }` (`s`, `v`, `c`, `r`, `z` for `a=a`); `pub struct Change { root_changed: bool, current_changed: bool }`.
  - `Animation::load(&mut self, pixels: Vec<u8>, w: u32, h: u32, opaque: bool, keys: &FrameKeys, byte_limit: usize, now: f64) -> Result<Change, String>`; `Animation::compose(&mut self, keys: &ComposeKeys, byte_limit: usize) -> Result<Change, String>`; `Animation::control(&mut self, keys: &ControlKeys, now: f64) -> Change`; `Animation::delete_frames(&mut self, free: bool) -> usize`; `Animation::bytes(&self) -> usize`; `Animation::next_due(&self) -> Option<f64>`.
  - Error texts, exactly as upstream's `KittyAnimation.swift` at 819d159f8: `ENOSPC:Cache size exceeded cannot add new frames`, `EINVAL:No frame with number: {n} found`, `EINVAL:Failed to get data from frame referenced by frame: {n}`, `EINVAL:No data associated with frame number: {n}`, `ENOSPC:Failed to cache data for image frame`, `ENOENT:No source frame number {n} exists in image id: {id}`, `ENOENT:No destination frame number {n} exists in image id: {id}`, `EINVAL:The destination rectangle is out of bounds`, `EINVAL:The source rectangle is out of bounds`, `EINVAL:The source and destination rectangles overlap and the src and destination frames are the same`, `EINVAL:Failed to get data for src frame: {n}`, `EINVAL:Failed to get data for destination frame: {n}`, `ENOSPC:Failed to store image data in cache`.

- [ ] **Step 1: Write the failing tests** (from `KittyAnimationTests.swift` at 819d159f8; copy every case that tests a limit or an error):
  - `frame_over_the_byte_limit_gets_enospc` and `frames_count_against_the_shared_budget` (`bytes()` is pixels plus `FRAME_OVERHEAD` per frame).
  - `frame_rect_outside_the_image_is_clipped_or_refused` per upstream (`x + w > width`).
  - `base_chain_past_32_is_made_whole`: a chain of 40 frames each based on the last: no composition walks more than `MAX_CHAIN` and memory stays bounded.
  - `compose_rects_are_bounds_checked` (each of the four rectangle errors).
  - `gap_zero_frame_is_skipped_when_running`; `negative_gap_is_gapless`; `absent_gap_is_40`.
  - `control_loops_and_stops_at_the_last_loop`.
  - `ten_thousand_gapless_frames_never_spin` (`next_due` never returns a time in the past twice in a row).
  - `unknown_frame_number_errors_name_the_number`.
  - `kitty_still_refuses_animation_until_wired` (in `src/kitty.rs`: `a=f` still answers `EINVAL:Animation is not supported`).
- [ ] **Step 2: Run them to see them fail.** Run: `scripts/check-unix --linux-only --test kitty_anim`. Expected: FAIL (module missing).
- [ ] **Step 3: Implement** the module following upstream's `KittyAnimation.swift` (frame numbers are 1-based; frame n is `frames[n - 1]`; composition follows kitty 0.51.1's graphics.c). Overflow-safe arithmetic throughout (`checked_mul` on every `w * h * 4`).
- [ ] **Step 4: Run on all three OSes.** Expected: PASS.
- [ ] **Step 5: Commit** `fix(kitty): animation frame intake with kitty's budget and bounds, not yet wired (iTerm2 819d159f8)`

---

## Wave S4: shell state secrecy (iTerm2 c5d721e8e, e43adb458, 93d8a9ff2, 9100bd28c)

### Task 8 (S4.1): The shell-state registry, in memory only

The state a shell reports for Clone Session is a whole environment. This task builds the registry and every rule that keeps it secret; the 1.1.24 Clone Session task wires OSC 1337 `CloneState`, the token in the environment, the setting and the menu.

**Files:**
- Create: `src/clone_state.rs` (add `pub mod clone_state;` in `src/lib.rs`)
- Modify: `src/session_log.rs` (raw and asciicast logs drop an `OSC 1337;CloneState=` string whole), `src/dlog.rs` tests (scan)
- Test: `src/clone_state.rs`, `src/session_log.rs` tests

**Interfaces:**
- Produces:
  - `pub const TOKEN_VAR: &str = "ITERM2_CLONE_TOKEN";` `pub const STATE_VAR: &str = "ITERM2_CLONE_STATE";` `pub const TOKEN_LIFETIME: Duration = Duration::from_secs(300);` `pub const MAX_ENCODED_LEN: usize = 120 * 1024;` `pub const MAX_SAVED_LEN: usize = 512 * 1024;`
  - `pub enum Issuer { Local, Connection(i32) }`; `pub enum Outcome { Registered, Updated, Disabled, Rejected(&'static str) }`.
  - `pub struct Registry` (no `Serialize`, no `Clone`; `Debug` prints only the issuer count) with `new(now: fn() -> Instant)`, `issue_token(&mut self, issuer: Issuer) -> String` (32 lowercase hex), `handle_report(&mut self, payload: &str, from: Issuer) -> Outcome`, `expire_token(&mut self, issuer: Issuer)`, `expire_unused_tokens(&mut self)`, `state(&self, issuer: Issuer) -> Option<&str>`, `discard(&mut self, issuer: Issuer)`, `discard_connections_at_or_deeper(&mut self, depth: i32)`, `revoke_all(&mut self)`, `saved_form(&self) -> Option<String>` (keys and states, never tokens, for the session host only), `restore_saved(&mut self, s: &str)`.
  - Rules, exactly as `CloneStateRegistry.swift` at `d54edaaf6`: payload `TOKEN:KEY:STATE` (three parts); key is hex, state non-empty base64url, else `Rejected("malformed")`; no entry `Rejected("no token was given to ...")`; disabled `Rejected("disabled")`; an empty token needs the registered key (`Rejected("unregistered key")`) and gives `Updated`; a wrong token `Rejected("wrong token")`; an unused token older than 5 minutes is expired (`Rejected("expired token")`); an unused token registers the key (`Registered`); a spent token with the same key is `Updated`; a spent token with another key disables the shell and forgets key and state (`Disabled`). A state longer than `MAX_ENCODED_LEN` is kept as none.

- [ ] **Step 1: Write the failing tests** (from `CloneStateRegistryTests.swift` at c5d721e8e and e43adb458):
  - One test per rule above, named after it (`first_report_needs_the_token`, `later_reports_need_the_key`, `second_key_on_one_token_disables`, `token_expires_after_five_minutes`, `token_expires_at_the_first_prompt`, `oversized_state_is_kept_as_none`, `turning_tracking_off_forgets_everything`, `connection_end_discards_deeper_issuers`).
  - `saved_form_has_no_tokens`; `saved_form_over_512_kib_keeps_nothing`.
  - `registry_debug_shows_no_state`.
  - `clone_state_reaches_no_saved_or_logged_place`: a source scan: no `rlog!`, `dlog!`, `serde` derive, `arrangement`, `restore_state` or `Command::arg` site in `src/` names `clone_state::Registry`, `STATE_VAR`'s value or `TOKEN_VAR`'s value; and a raw-log and asciicast test: output holding `ESC]1337;CloneState=abc:01:QUJD BEL` logs nothing of it (the rest of the chunk is kept).
- [ ] **Step 2: Run them to see them fail.** Run: `scripts/check-unix --linux-only --test "clone_state session_log::tests::clone"`. Expected: FAIL (module missing).
- [ ] **Step 3: Implement** the registry and the log filter.
- [ ] **Step 4: Run on all three OSes.** Expected: PASS.
- [ ] **Step 5: Commit** `fix(clone): a shell-state registry kept in memory and out of every log, not yet wired (iTerm2 c5d721e8e e43adb458 93d8a9ff2)`

---

## Wave S5: release 1.1.23

### Task 9 (S5.1): Docs, version, release on all three OSes (controller)

**Files:**
- Modify: `Cargo.toml` (`version = "1.1.23"`), `docs/FIXES.md` (one entry per wave, in the file's style), `docs/help/ssh-integration.md`, `docs/help/inline-images.md`, `docs/port/iterm2-upstream-2026-12-29.md` (Termurion commits for each 1.1.23 item)

- [ ] **Step 1: Full test runs** on Linux (split render and non-render, as `.superpowers/HANDOFF.md` says), macOS and Windows with no filter. Expected: only the 1.1.22 baselines.
- [ ] **Step 2: Performance gate**: `scripts/draw-bench`, `scripts/draw-bench-linux`, `scripts/draw-bench-win.ps1`. Expected: within noise of the 1.1.22 numbers.
- [ ] **Step 3: Live checks**: Task 2 Step 4 and Task 3 Step 4 on each OS; Task 5's announcement on each OS; `kitten icat /abs/path.png` loads and `kitten icat` of a JPEG by `t=f` is refused, on each OS; `scripts/cfg-audit` and `scripts/unix-gui-check`.
- [ ] **Step 4: Commit** `release: v1.1.23`, tag `v1.1.23`, push, and publish the release with the Windows, macOS and Linux (AppImage) builds; verify every asset's SHA-256 after download.
- [ ] **Step 5: Install** on the four release hosts listed in `.superpowers/HANDOFF.md` section 0 (the Windows desktop, the work Mac, the macOS VM and the Linux laptop) and confirm `termurion --version` prints 1.1.23 on each. Do not drive apps on the work Mac.
- [ ] **Step 6: Mac look**: on the macOS VM, open Termurion, take a screenshot of the VM's screen and look at it: the window draws, Settings > Advanced shows the new insecure-sequences help, and an SSH Integration connection to a test host completes. Record the result in `.superpowers/HANDOFF.md`.

---

## Not in this plan

| Item | Why |
|---|---|
| "Resume SSH Integration?" for adopted jobs and tmux panes, with Resume, End Connection and Don't Resume (254b69486, b8d060070) | Termurion never recovers a connection no vouched hook marked, so it never asks; pinned in Task 4 |
| "Connect to This Host Again?" and "Connect to Nested Host Again?" (254b69486, 00c48fba5) | Termurion never replays an unvouched or nested hop; pinned in Task 4 |
| Refusal explanations for Split Pane and Duplicate Session (47098c584) | Not a security change (the refusal is already there): 1.1.24 Task E1 |
| Animation playing, drawing and the refresh scheduler (819d159f8) | 1.1.24 Task C1 |
| Clone Session menu, consent question, `it2 clone`, shell scripts (H2-19) | 1.1.24 Task F2 |
| CSI 13 t | Termurion does not answer it; pinned in Task 1 |
