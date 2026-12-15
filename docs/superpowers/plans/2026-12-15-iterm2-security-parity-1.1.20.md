# iTerm2 Security Parity (1.1.20) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Termurion 1.1.20 has every security, privacy and crash fix iTerm2 made through upstream `e91d51295` (2026-12-15), on Windows, macOS and Linux, and nothing else.

**Architecture:** Five small waves, most dangerous first: S1 tmux command injection, S2 browser bridge secrets, S3 kitty graphics input limits, S4 retrospective log privacy, S5 release. Each fix is a pure function or a small state record with unit tests, wired into the one call site that needs it. No new settings, no UI changes, no feature work (that is the 1.1.21 plan).

**Tech Stack:** Rust 2024; vendored `vte` and `alacritty_terminal`; JavaScript user scripts under `resources/browser/`; WKWebView on macOS (`tests/webkit_probe.rs` harness).

**Spec:** `.superpowers/research/parity-2026-12-15-SUMMARY.md` plus `parity-2026-12-15-upstream-part1.md` and `-upstream-part2.md` (security rows). Upstream source: `target/iterm2-upstream`. Read each named commit with `git -c gc.auto=0 -C target/iterm2-upstream show <sha>` before coding its task; its test file is the list of cases to copy.

## Global Constraints

- Release: 1.1.20, a patch bump from 1.1.19. The feature plan (`2026-12-15-iterm2-feature-parity-1.1.21.md`) starts only after this ships.
- Each fix copies iTerm2's rule exactly, including error texts (`"ETOODEEP:Too many levels of parent references"`). Where Termurion is already stricter, keep the stricter rule and add a test that pins it.
- Every fix applies on Windows, macOS and Linux unless the task says the code is OS-only.
- `localfs` path judge for every file probe (`every_path_probe_goes_through_the_judge` stays green). `scripts/cfg-audit` stays clean.
- Vendored crate changes go in that crate's `TERMURION-PATCHES.md`.
- Commit subjects name the upstream commits, as `(iTerm2 c9f1ca0f0)`. No em dashes, no emoji, no host or user names, no Claude attribution or `Co-Authored-By` lines (public repo). Work on main, one commit per Commit step.
- If a task's first test already passes on main, the protection was already there: keep the test, say so in the report, go on. Never weaken a test.
- Tests: Linux `scripts/check-unix --linux-only --test [FILTER]`; macOS `scripts/check-unix --mac-only --test [FILTER]`; Windows `scripts/xt test --lib -- [FILTER]` (never two `scripts/xt` at once). Known failures are the 1.1.19 baselines in `.superpowers/HANDOFF.md`.
- Long runs: never end a turn waiting on a background signal. Log to a file that ends with an `EXIT=` line and wait in the foreground in `timeout 540 ... until grep -q ^EXIT=` chunks.
- Implementers do not push, bump the version or edit `docs/FIXES.md`; the controller does at S5.

## Review Focus

1. **A tmux name or folder that holds every special character at once** (`'`, `"`, `\`, `#(`, `#{`, `##[`, `;`, a newline): tmux receives one argument that is exactly the text. Test: S1 `quoted_name_round_trips_hostile_text`.
2. **An old tmux that does not report its version** (1.8, or a build with no `-V`): names are still format-escaped, because a doubled `#` is harmless and a run command is not. Test: S1 `unknown_version_escapes_formats`.
3. **A page that is shown again from the back-forward cache** after its scripts reported "installed": Termurion makes no unasked call into it. Test: S2 `commit_without_report_stops_unasked_calls`.
4. **A kitty upload split across many APC strings**, each under the limit but together over it: each chunk is judged on its own and the image loads (the cap is per string, not per image). Test: S3 `chunked_upload_over_1_mib_total_loads`.
5. **Debug logging turned on after the fact**: the opt-in debug log still gets the full values; only the always-on ring is redacted. Test: S4 `debug_log_keeps_full_values_ring_does_not`.

---

## File Structure

- S1: Create `src/tmux_quote.rs` (all tmux quoting and format escaping, one place). Modify `src/tmux_edits.rs:24-31,83-97`, `src/tmux_dashboard.rs:105-114`, `src/tmux_monitor.rs:15-21`, `src/tmux_controller.rs:618-646`, `src/workgroup.rs:1115-1128`. Pins in `src/prompted.rs`, `src/tab_content.rs`, `src/interp.rs` tests.
- S2: Modify `resources/browser/notification-bridge.js`, `resources/browser/geolocation-bridge.js`, `src/platform/macos/browser/perms.rs` (every `if(window.iTerm...Handler)` call, lines 614-1337). Create `src/browser_bridge_state.rs` (pure "did our script install" record). Test page `tests/pages/bridge-hostile.html`, run by `tests/webkit_probe.rs`.
- S3: Modify `src/osc.rs:300-310,560-580,636-645,725-742` (APC collection), `src/kitty.rs` (`read_file` :343, `read_open` :316, parent chains :675-770, quota and eviction :640-670), `src/localfs.rs:294` (`Stat` gains `dev` and `ino`).
- S4: Modify `src/dlog.rs` (new `LogSafe` types), every `rlog!` call that passes a private value (about 152 calls today).
- S5: `Cargo.toml` version, `docs/FIXES.md`, `docs/port/iterm2-upstream-2026-12-15.md` (security section only).

---

## Wave S1: tmux command injection (iTerm2 c9f1ca0f0, df2fd8a6c)

Today `escape_name` (`src/tmux_edits.rs:83-85`) leaves `"` alone inside a double-quoted argument, and `dir_arg` (`:24-31`) writes `\'` inside single quotes, where tmux treats `\` as a plain character. Both let text end the argument and add a tmux command. tmux 2.7 and later also expand formats in names and folders, so `#(cmd)` runs a shell command on the tmux host.

### Task 1 (S1.1): One quoting module, used by every tmux command that carries text

**Files:**
- Create: `src/tmux_quote.rs` (add `pub mod tmux_quote;` in `src/lib.rs`)
- Modify: `src/tmux_edits.rs:24-31` (`dir_arg`), `:83-97` (`escape_name`, `rename_window`, `rename_pane`); `src/tmux_dashboard.rs:105-114` (`rename_session`, `new_session`); `src/tmux_monitor.rs:15-17` (`escape_format`)
- Test: `src/tmux_quote.rs` tests, plus the existing pinned tests in `src/tmux_edits.rs` and `src/tmux_dashboard.rs` (update them to the new forms; that is the intended change)

**Interfaces:**
- Produces:
  - `pub fn single_quoted(s: &str) -> String`: newlines (`\n`, `\r`, U+2028, U+2029) become one space each; every `'` becomes `'"'"'`; result wrapped in `'...'`.
  - `pub fn escape_formats(s: &str) -> String`: every run of `#` not followed by `[` is doubled (iTerm2's regex `#++(?!\[)`, replacement `$0$0`). Runs followed by `[` stay as they are.
  - `pub fn expands_formats(version: Option<f64>) -> bool`: `version.is_none() || version < 2.4 || version >= 2.7`. (Below 2.4 tmux does not report a version, so treat it as unknown.)
  - `pub fn quoted_name(name: &str, version: Option<f64>) -> String`: `single_quoted(escape_formats(name))` when `expands_formats(version)`, else `single_quoted(name)`.
  - `pub fn pair_hashes_before_expressions(format: &str) -> String`: for a profile's own folder template, an odd run of `#` just before a `\(` gets one more `#` (iTerm2 `directoryFormatByPairingHashesBeforeExpressions`). Literal text keeps its `#`s.
- Consumes: nothing new.

- [ ] **Step 1: Write the failing tests** in `src/tmux_quote.rs`, copied from upstream `ModernTests/TmuxQuotingTests.m` (`git -C target/iterm2-upstream show c9f1ca0f0 -- ModernTests/TmuxQuotingTests.m`). At least:

```rust
#[test] fn single_quote_is_closed_and_reopened() { assert_eq!(single_quoted("a'b"), r#"'a'"'"'b'"#); }
#[test] fn newlines_become_spaces() { assert_eq!(single_quoted("a\nb\r\nc"), "'a b  c'"); }
#[test] fn backslash_and_double_quote_stay_literal() { assert_eq!(single_quoted(r#"a\"b"#), r#"'a\"b'"#); }
#[test] fn hash_runs_double_except_before_bracket() {
    assert_eq!(escape_formats("#(rm x)"), "##(rm x)");
    assert_eq!(escape_formats("a##b"), "a####b");
    assert_eq!(escape_formats("##[fg=red]"), "##[fg=red]");
}
#[test] fn unknown_version_escapes_formats() { assert_eq!(quoted_name("#(id)", None), "'##(id)'"); }
#[test] fn tmux_2_6_does_not_expand() { assert_eq!(quoted_name("#(id)", Some(2.6)), "'#(id)'"); }
#[test] fn quoted_name_round_trips_hostile_text() {
    // One argument that tmux unquotes back to the text: no unescaped ' inside, formats paired.
    let hostile = "x'\"; kill-server; #(touch /tmp/p) \\ ##[a]\nz";
    let q = quoted_name(hostile, Some(3.4));
    assert!(q.starts_with('\'') && q.ends_with('\''));
    assert_eq!(tmux_unquote_for_test(&q), escape_formats(&hostile.replace('\n', " ")));
}
#[test] fn hashes_pair_only_before_expressions() {
    assert_eq!(pair_hashes_before_expressions(r"~/#\(user.name)"), r"~/##\(user.name)");
    assert_eq!(pair_hashes_before_expressions(r"~/##\(x)"), r"~/##\(x)");
    assert_eq!(pair_hashes_before_expressions("~/#plain"), "~/#plain");
}
```

`tmux_unquote_for_test` is a test helper implementing tmux's single-quote rules (`'...'` literal, `"..."` with `\` escapes, juxtaposed parts join).

- [ ] **Step 2: Run them to see them fail**

Run: `scripts/check-unix --linux-only --test tmux_quote`
Expected: FAIL, unresolved module `tmux_quote`.

- [ ] **Step 3: Implement `src/tmux_quote.rs`** with the five functions above. Use a hand loop for `escape_formats` (the `regex` crate has no possessive quantifier): scan a run of `#`, look at the next char, double the run unless it is `[`.

- [ ] **Step 4: Wire it in**
  - `rename_window(window, session, name, version)` and `rename_pane(pane, title, version)`: `quoted_name(...)` replaces `"\"{}\""` + `escape_name`. Delete `escape_name`. Callers already hold the gateway version; pass it through.
  - `rename_session(session, name, version)` and `new_session(name, version)`: `quoted_name`.
  - `dir_arg`: a custom folder is the evaluated value of the profile's template. Evaluate `pair_hashes_before_expressions(template)` with each `\(...)` value passed through `escape_formats` (`interp` already evaluates each part; add an `escape: fn(&str) -> String` parameter to the evaluation used by `start_dir`, or escape the part values in `start_dir.rs:479`). Then `-c ` + `single_quoted(value)`. `Dir::Recycle` stays `-c '#{pane_current_path}'` (our own format).
  - `escape_format` in `tmux_monitor.rs`: becomes `single_quoted` of the format, and `subscribe_command` drops its own quotes around it. Subscription formats are ours, so no format escaping.

- [ ] **Step 5: Update the pinned tests** in `tmux_edits.rs` and `tmux_dashboard.rs` (for example `rename_session(3, "a\"b")` now gives `rename-session -t "$3" 'a"b'`). Add `rename_window_cannot_add_a_command`: the output for name `x"; kill-server; "` contains exactly one tmux command when split by tmux's rules (use `tmux_unquote_for_test`).

- [ ] **Step 6: Run the tests on all three OSes**

Run: `scripts/check-unix --linux-only --test tmux`, `scripts/check-unix --mac-only --test tmux`, `scripts/xt test --lib -- tmux`
Expected: PASS.

- [ ] **Step 7: Live check** against real tmux 3.4 on Linux: rename a window to `a'b"c #(touch /tmp/tmux-pwn) d` from Edit Session. Expected: the window name shows exactly that text and `/tmp/tmux-pwn` does not exist. Start a pane in a folder named `it's #(x)` and check `pane_current_path`.

- [ ] **Step 8: Commit** `fix(tmux): quote names, folders and formats as one argument (iTerm2 c9f1ca0f0)`

### Task 2 (S1.2): No `%*` or `@*` subscriptions before tmux 3.7

A detaching client makes tmux before 3.7 check every-pane and every-window subscriptions with no session, and the tmux server crashes.

**Files:**
- Modify: `src/tmux_controller.rs:618-646` (`supports_subscriptions`, `start_workgroup_attacher`), `src/workgroup.rs:1115-1128`
- Test: `src/tmux_controller.rs` tests

**Interfaces:**
- Produces: `pub const ALL_TARGETS_MIN_VERSION: f64 = 3.7;` and `pub fn allows_all_targets_subscription(version: Option<f64>) -> bool` in `src/tmux_controller.rs`.
- Consumes: `tmux_monitor::subscribe_command` (unchanged signature).

- [ ] **Step 1: Write the failing tests** (ports `TmuxAllPanesSubscriptionGatingTests`):
  - `workgroup_attacher_makes_no_all_pane_subscription_before_3_7`: a rig at tmux 3.4 starts the attacher; no sent command contains `:%*:` or `:@*:`; the workgroups are still read once (`show-options` of `@iterm2_wg` was sent).
  - `workgroup_attacher_subscribes_on_3_7`: at 3.7 the `%*` subscription is sent.
  - `no_all_target_subscription_anywhere_before_3_7`: grep every `subscribe_command` call site through the rig at 3.2, 3.4, 3.6: none uses `%*` or `@*`.
- [ ] **Step 2: Run and see them fail.** Run: `scripts/check-unix --linux-only --test workgroup_attacher`. Expected: FAIL on the 3.4 case.
- [ ] **Step 3: Implement.** In `start_workgroup_attacher`, subscribe only when `allows_all_targets_subscription(self.version)`; otherwise call `refresh_workgroups(gw)` once at connect and set no subscription. Keep `supports_subscriptions` (3.2) for single-target subscriptions.
- [ ] **Step 4: Run the tmux tests on all three OSes.** Expected: PASS.
- [ ] **Step 5: Commit** `fix(tmux): follow workgroups by subscription only on tmux 3.7+ (iTerm2 df2fd8a6c)`

### Task 3 (S1.3): Pin the "untrusted text never calls a function" rules

Upstream's other half of c9f1ca0f0 stops untrusted text from calling functions. Termurion already evaluates these sources without calls. This task adds tests so that stays true, and fixes any source the tests find.

**Files:**
- Test: `src/prompted.rs`, `src/tab_content.rs`, `src/interp.rs`, `src/app/tmux_tabs_ui.rs` tests; `src/bin/it2.rs` (or the module that builds `window new --command`)

- [ ] **Step 1: Write the tests.** Each one must pass on main; any that fails is a real hole, fixed in Step 2 with the smallest change.
  - `program_cannot_set_dict_profile_keys`: `prompted::valid("Status Bar Layout", &json!({...}))` is `None`; same for every `type = "dict"` key in `schema/profile.toml` (loop over the schema).
  - `program_cannot_set_typed_back_keys`: `Initial Text` and `Answerback String` are `None`.
  - `badge_from_a_program_cannot_call`: a badge `\(f())` set by OSC 1337 SetBadgeFormat evaluates to the failure text, never calls.
  - `tmux_server_title_cannot_call`: a tab title read from the tmux server (`@iterm2` title option or window name) that holds `\(iterm2.f())` is shown with calls failing (`tab_content` uses `PureCalls`; a non-pure function fails).
  - `set_title_trigger_value_cannot_call`: a Set Title trigger whose match text contains `\(f())` puts the literal text in the title.
  - `ssh_url_profile_name_cannot_call`: a profile name built from an `ssh://` URL holding `\(f())` stays literal.
  - `set_user_var_cannot_bind_a_function`: OSC 1337 SetUserVar with a value like `\(f())` stores text; nothing evaluates it with calls.
  - `it2_window_new_command_is_escaped` (iTerm2 da64e995c): `it2 window new --command 'a"b; c'` sends one command whose text is exactly `a"b; c`; an empty `--command ""` is refused with iTerm2's text from `it2cli/Sources/it2core/Commands/WindowCommand.swift`.
- [ ] **Step 2: Fix any failing source** (expected: none, or the it2 case).
- [ ] **Step 3: Run the tests on all three OSes.** Expected: PASS.
- [ ] **Step 4: Commit** `test: pin that untrusted text never calls functions (iTerm2 c9f1ca0f0, da64e995c)`

---

## Wave S2: browser bridge secrets (iTerm2 0ca3b2fe7, 96165d13b, 90fa1579c)

The bridges load only on macOS (`src/platform/macos/browser/perms.rs:429,436`). A hostile page can replace `Array.prototype.slice`, `Function.prototype.apply` or `postMessage`, or add a getter on `Object.prototype`, and read the secret. A page that looks like a Cloudflare challenge (a `__cf_chl_` query key) makes the scripts skip themselves, so the page can define `window.iTermNotificationHandler` and receive both secrets from Termurion's unasked calls.

### Task 4 (S2.1): Scripts that cannot leak the secret

**Files:**
- Modify: `resources/browser/notification-bridge.js` (`createSecureHandler` :308-321, `postMessage` sites :136,217,249), `resources/browser/geolocation-bridge.js` (:164, :445-455, the object the secret is assigned to)
- Create: `tests/pages/bridge-hostile.html` (from upstream `ModernTests/WebNotificationFrames/hostile-page.html` at `96165d13b`)
- Test: `tests/webkit_probe.rs` (new cases), `src/browser_js.rs` tests (static checks)

**Interfaces:**
- Produces: in each script, `const post = window.webkit.messageHandlers.<name>.postMessage.bind(window.webkit.messageHandlers.<name>)` captured at install time; every message is built as `Object.assign(Object.create(null), { sessionSecret, ... })`; each handler method takes named parameters `(secret, a, b, ...)` and calls its implementation directly.

- [ ] **Step 1: Write the failing tests.**
  - Static, all OSes, in `src/browser_js.rs`: `bridges_never_use_patchable_builtins_on_the_secret`: neither script text contains `Array.prototype.slice`, `.apply(`, `arguments[`, or a `messageHandlers.` lookup outside the install-time `bind`.
  - Live, macOS, in `tests/webkit_probe.rs`: `hostile_page_cannot_learn_the_notification_secret` and `hostile_page_cannot_learn_the_geolocation_secret`. The page replaces `Array.prototype.slice`, `Function.prototype.apply`, `postMessage`, and adds an enumerable getter on `Object.prototype`, then triggers a permission response and a notification click. Assert the page's captured list holds no string equal to either secret.
- [ ] **Step 2: Run and see them fail.** Run: `scripts/check-unix --mac-only --test bridges_never_use` and the webkit probe. Expected: FAIL.
- [ ] **Step 3: Implement** the script changes, following upstream's diff of `sources/Browser/Polyfills/*-bridge.js` in the three commits.
- [ ] **Step 4: Run the tests.** Expected: PASS. Run the existing notification and geolocation probes too: permission ask, show, click and position still work.
- [ ] **Step 5: Commit** `fix(browser): keep the bridge secrets from hostile pages (iTerm2 0ca3b2fe7, 96165d13b)`

### Task 5 (S2.2): Unasked calls only into pages where our script installed

**Files:**
- Create: `src/browser_bridge_state.rs` (pure, all OSes)
- Modify: both bridge scripts (post `{installed: true|false}` before any page script runs, including the challenge-skip path); `src/platform/macos/browser/perms.rs` (the unasked calls at :1167 and :1181 after load, and the click relay to the main frame at :687/:1024)
- Test: `src/browser_bridge_state.rs` tests; `tests/webkit_probe.rs`

**Interfaces:**
- Produces: `pub struct BridgeState { notification: bool, geolocation: bool }` with `fn on_report(&mut self, bridge: Bridge, installed: bool)`, `fn on_main_frame_commit(&mut self)` (clears both), `fn may_call(&self, bridge: Bridge) -> bool`. `pub enum Bridge { Notification, Geolocation }`.

- [ ] **Step 1: Write the failing tests.**
  - `no_report_means_no_call`: a new state, `may_call` is false for both.
  - `installed_report_allows_calls`: `on_report(Notification, true)` makes `may_call(Notification)` true and leaves geolocation false.
  - `skipped_report_blocks_calls`: `on_report(_, false)` keeps it false.
  - `commit_without_report_stops_unasked_calls`: report true, then `on_main_frame_commit`, then `may_call` is false.
  - Live, macOS: `secrets_do_not_reach_a_page_the_scripts_left_alone`: load `tests/pages/challenge-lookalike.html` (from upstream `90fa1579c`) with `?__cf_chl_x=1`; it defines both handler objects and records arguments; grant permissions and click a notification; the page records no secret.
- [ ] **Step 2: Run and see them fail.**
- [ ] **Step 3: Implement.** Gate every unasked `evaluate` in `perms.rs` on `may_call`. Calls that answer the page's own request (permission response to its request id, position success or error) keep working because the script that made the request installed.
- [ ] **Step 4: Run the tests.** Expected: PASS.
- [ ] **Step 5: Commit** `fix(browser): make unasked bridge calls only where our script installed (iTerm2 90fa1579c)`

---

## Wave S3: kitty graphics input limits (iTerm2 1a5c95f58, 7ae95b41a, bf47a10db, 40a45b3ec)

Termurion already refuses FIFOs and devices (`src/kitty.rs:316-338`, test at :1221), checks for parent cycles (`ECYCLE`, :675) and caps an APC at 64 MiB (`DCS_LIMIT`, `src/osc.rs:205,736`).

### Task 6 (S3.1): APC strings as kitty reads them

**Files:**
- Modify: `src/osc.rs` (`Str::Apc` collection :735-741, `end_apc` :636-645, the state change at :566-578)
- Test: `src/osc.rs` tests

**Interfaces:**
- Produces: `const APC_LIMIT: usize = 1 << 20;` in `src/osc.rs`.

- [ ] **Step 1: Write the failing tests** (ports `testAPCOfExactlyTheLimitIsExecuted`, `testByteCrossingTheLimitIsPrinted` and the `7ae95b41a` parser cases):
  - `apc_of_exactly_1_mib_is_executed`
  - `apc_over_1_mib_is_dropped_and_the_crossing_byte_is_printed`: the byte that crosses the limit and the rest go back to the screen as output, as upstream does.
  - `esc_bracket_inside_apc_is_data`: `ESC _ G a=q; ESC ] x ESC \` gives a kitty body that holds `ESC ] x`.
  - `esc_bracket_crossing_the_limit_is_given_back_as_a_pair`
  - `apc_ends_at_bel`: `ESC _ G ... BEL` is a kitty command.
  - `invalid_utf8_in_apc_decodes_up_to_the_first_bad_byte`: the payload before the bad byte loads; no silent drop.
  - `chunked_upload_over_1_mib_total_loads`: 300 chunks of 4 KiB with `m=1`, then `m=0`: the image loads.
- [ ] **Step 2: Run and see them fail.** Run: `scripts/check-unix --linux-only --test apc_`. Expected: FAIL.
- [ ] **Step 3: Implement.** Replace `DCS_LIMIT` with `APC_LIMIT` for APC only. Keep APC in its own scanner state so `ESC ]` and C1 `0x9D` stay data. `ESC \` and BEL end it. OSC handling stays unchanged (assert with the existing OSC tests).
- [ ] **Step 4: Run the osc and kitty tests on all three OSes.** Expected: PASS. Run `scripts/draw-bench-linux` once: no throughput change.
- [ ] **Step 5: Commit** `fix(kitty): read APC strings as kitty does, 1 MiB cap (iTerm2 1a5c95f58, 7ae95b41a)`

### Task 7 (S3.2): File, temp file and shared memory reads

**Files:**
- Modify: `src/localfs.rs:294` (`Stat` gains `pub dev: u64, pub ino: u64`; Windows fills them from `GetFileInformationByHandle` volume serial and file index), `src/kitty.rs:316-370`
- Test: `src/kitty.rs` tests

- [ ] **Step 1: Write the failing tests** (from `KittyGraphicsFileMediaTests` at `bf47a10db`):
  - `file_replaced_after_check_is_refused`: stat the path, swap the file for another before `read_open` (test hook), expect refusal because `dev`/`ino` differ.
  - `directory_replaced_after_opening_is_refused`
  - `size_and_offset_read_only_that_range` (`S` and `O` keys) and `size_alone_reads_from_the_start`
  - `compressed_file_media_is_inflated` (`o=z` for `t=f`, `t=t`, `t=s`)
  - `temporary_file_is_removed_after_a_failed_read`
  - `temp_and_shared_memory_over_the_budget_read_up_to_the_bound` (upstream changed these from refused to bounded read)
  - Reply texts for `t=t` and `t=s` failures equal kitty's, copied from the upstream test.
- [ ] **Step 2: Run and see them fail.**
- [ ] **Step 3: Implement.** Compare `(dev, ino)` from the pre-open `stat` with `file_stat` of the opened handle; refuse on mismatch. Honor `S`, `O`, `o=z`. Keep `O_NONBLOCK` and the `is_file` check.
- [ ] **Step 4: Run the kitty and localfs tests on all three OSes.** Expected: PASS.
- [ ] **Step 5: Commit** `fix(kitty): re-check the opened file and read media as kitty does (iTerm2 bf47a10db)`

### Task 8 (S3.3): Image lifetimes: depth limit, quota and eviction

**Files:**
- Modify: `src/kitty.rs` (placement parents :67-87, put :713-770, eviction :640-670, delete paths :832-920)
- Test: `src/kitty.rs` tests

**Interfaces:**
- Produces: `const MAX_PARENT_DEPTH: usize = 9;` and the reply text `"ETOODEEP:Too many levels of parent references"`.

- [ ] **Step 1: Write the failing tests** (from `KittyPlacementLifetimeTests` at `40a45b3ec`):
  - `parent_chain_of_ten_gets_etoodeep`; `parent_chain_of_nine_is_placed`
  - `eviction_of_a_parent_takes_its_children_without_recursion`: a chain of 9 plus 10,000 sibling placements evicts without stack growth (run in a thread with a 64 KiB stack).
  - `retransmit_frees_the_old_image_at_the_start`: memory in use after a retransmit is one image, not two.
  - `id_less_images_count_against_the_quota`
  - `placements_go_when_their_rows_leave_scrollback`
- [ ] **Step 2: Run and see them fail.**
- [ ] **Step 3: Implement.** Placements belong to their image (one per placement id); parents are held by store id, not re-resolved by id pair; chain depth checked at put; eviction walks dependents with an explicit stack; every stored bitmap is counted in the quota.
- [ ] **Step 4: Run the kitty tests on all three OSes.** Expected: PASS. Run `scripts/draw-bench-linux`: no regression.
- [ ] **Step 5: Commit** `fix(kitty): bound parent chains and count every image (iTerm2 40a45b3ec)`

---

## Wave S4: retrospective log privacy (iTerm2 d482a3091, 45d303615, 8ad56fb32, 1f244fff8, 5a8bb341f, 575a318e4)

`rlog!` lines always go to a 10 MiB ring that Save Retrospective Debug Logs writes out. Termurion's `LogSafe` already refuses `String` and `&str`, but `dlog::name(s)` lets up to 64 safe characters of a title, path or host through.

### Task 9 (S4.1): Redact private values in the ring, keep them in the opt-in log

**Files:**
- Modify: `src/dlog.rs` (new types, `emit_retro`), each `rlog!` call that passes a private value
- Test: `src/dlog.rs` tests

**Interfaces:**
- Produces: `pub fn private(s: &str) -> Private` (a `LogSafe` type): `emit` (debug log on) writes `name(s)`; `emit_retro` with logging off writes `<private, N chars>`. `pub fn set(o: Option<&str>) -> bool` stays plain bool.

- [ ] **Step 1: Write the failing tests.**
  - `ring_redacts_private_values`: `rlog!("dir {}", dlog::private("/home/x/secret"))` with logging off; `ring_text()` holds `<private, 14 chars>` and not `secret`.
  - `debug_log_keeps_full_values_ring_does_not`: with logging on, the debug log line holds `/home/x/secret`.
  - `rlog_never_names_private_values` (source scan, like upstream's): no `rlog!` line in `src/` passes `name(` of an identifier matching `(?i)title|path|dir|folder|host|user|url|origin|command|cmd|query|text|profile|notification|status|regex|subject|job`. Allow list: error text, as upstream decided.
- [ ] **Step 2: Run and see them fail.** Run: `scripts/check-unix --linux-only --test dlog`. Expected: the scan lists the offending lines.
- [ ] **Step 3: Implement** `Private`, then change each listed `rlog!` argument to `dlog::private(..)` or to a length or a bool. Cover upstream's list: trigger directory, host, user and job values; OSC 9 and OSC 777 notification title and body; invalid filter regex; save panel and SSH file panel folders; undo-close archive path; expectation regex; window, tab, group and profile names; working folders; socket and program paths; tab status text; tmux lines and queued commands; file names from the terminal; script, key, transfer and history paths; SCP hosts and users; URLs opened with the system; password manager command output; API request bodies; OSC 8 parameters; AI chat paths, browser URLs and origins, proxy and relay hosts.
- [ ] **Step 4: Run the full lib tests on all three OSes.** Expected: PASS.
- [ ] **Step 5: Commit** `fix(log): keep private values out of the retrospective ring (iTerm2 d482a3091 and 5 more)`

---

## Wave S5: release 1.1.20

### Task 10 (S5.1): Docs, version, release on all three OSes

**Files:**
- Modify: `Cargo.toml` (`version = "1.1.20"`), `docs/FIXES.md` (one entry per wave, in the file's style), `docs/help/` release notes page if the release flow uses one
- Create: `docs/port/iterm2-upstream-2026-12-15.md` with the security section only (the 1.1.21 plan adds the rest)

- [ ] **Step 1: Full test runs** on Linux, macOS and Windows with no filter. Expected: only the 1.1.19 baseline failures.
- [ ] **Step 2: Performance gate**: `scripts/draw-bench`, `scripts/draw-bench-linux`, `scripts/draw-bench-win.ps1`. Expected: within noise of the 1.1.19 numbers in `.superpowers/HANDOFF.md`.
- [ ] **Step 3: Live checks**: S1 Step 7 on Linux and macOS; the S2 webkit probes on macOS; a kitty image (`kitten icat`) and a chunked upload on all three OSes.
- [ ] **Step 4: Commit** `release: v1.1.20`, tag `v1.1.20`, push, and publish the release with the usual Windows, macOS and Linux (AppImage) builds.
- [ ] **Step 5: Install** the new build on every machine the release rule names (Windows desktop, Windows laptop, Mac) and confirm `termurion --version` prints 1.1.20 on each.

---

## Not in this plan

| Item | Why |
|---|---|
| kitty FIFO hang (iTerm2 bf47a10db, first half) | Already fixed: `O_NONBLOCK`, `is_file` check, test at `src/kitty.rs:1221` |
| it2 retry without a refused cookie (786cf4b01, 806e1c216) | A usability fix, not a security fix: 1.1.21 |
| tmux set-tab-layout with an unknown session (54ea7980e) | Termurion already answers `WRONG_TREE` |
| Crashes from macOS input timing (48de2db24, a2c28f795) | Cocoa-only code paths that Termurion does not have |
