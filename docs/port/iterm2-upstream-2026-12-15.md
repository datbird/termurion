# iTerm2 upstream since 2026-11-30 (security section, 2026-12-15)

Upstream master was read through `e91d51295` (2026-12-15). This page lists the security, privacy and crash fixes that Termurion 1.1.20 took from it, and the Termurion commit for each. The rest of the triage (features and behavior) is for 1.1.21.

## Security fixes in 1.1.20

| Upstream | Change | Termurion commits |
|---|---|---|
| c9f1ca0f0 | tmux names, folders and formats are quoted as one argument; untrusted text never calls functions | 0929bfbe, 0ae860c3, 2c397ee6, 76db3945, 0a0a6a6a |
| df2fd8a6c | tmux workgroups follow a session by subscription only on tmux 3.7+ | f59f5350, 76aa00ef |
| 0ca3b2fe7, 96165d13b | browser bridge secrets stay out of reach of hostile pages | b6f88ecc, 99fc66cb, 7d868447 |
| 90fa1579c | unasked bridge calls only where our script installed; stale calls dropped after a commit | 8e7962a6, c52d9f92, 7704019a, c95f8f83 |
| 1a5c95f58 | kitty APC strings read as kitty reads them, 1 MiB cap | b47e7038 |
| 7ae95b41a | APC content never reaches the emulator | 2034bdca, 9b6014f0, 108615c8 |
| bf47a10db | kitty file media re-checked after open, kitty reply texts | 7667fa4e, efa7d8b5, b1e02d42 |
| 40a45b3ec | kitty parent chains bounded, every image counted, replaced and unplaced images freed | 90b7f839, 142eda5d, b55345d5 |
| d482a3091, 45d303615, 8ad56fb32, 1f244fff8, 5a8bb341f, 575a318e4 | retrospective log keeps private values out of its lines | 7546e99b, 56cb55b0, 107e7c71, bc96e30a |

## Checked and not needed

| Upstream | Why |
|---|---|
| bf47a10db (first half, FIFO hang) | Already fixed: `O_NONBLOCK`, `is_file` check, test in `src/kitty.rs` |
| da64e995c (it2 `window new --command`) | Termurion's `it2` has no window verb group, so there is nothing to escape |
| 54ea7980e (set-tab-layout, unknown session) | Termurion already answers `WRONG_TREE` |
| 48de2db24, a2c28f795 (macOS input timing crashes) | Cocoa-only code paths that Termurion does not have |
| 786cf4b01, 806e1c216 (it2 retry without a refused cookie) | A usability fix, not a security fix: 1.1.21 |

Also in 1.1.20, not from upstream: freed image tiles mark their rows (`908a4250`), and mute works with browser permissions off (`7704019a`).
