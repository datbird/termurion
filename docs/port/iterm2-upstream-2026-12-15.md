# iTerm2 upstream since 2026-11-30 (triage, 2026-12-15)

Window: `c9b64756b..e91d51295`, 442 commits (2026-12-01 to 2026-12-15, through the 3.7.11beta1 notes and the v20261215 nightly). Sync point: `e91d51295`. 1.1.20 took the security, privacy and crash fixes; 1.1.21 took the rest.

## Classes

Counts are by commit and accurate to a few percent. The first half is entries 1 to 221 (through 2026-12-09), the second entries 222 to 442.

| Class | First half | Second half | Total |
|---|---|---|---|
| A, port or check | about 98 | about 30 | about 128 |
| B, new feature or setting | about 14 | about 28 | about 42 |
| C, not relevant (Cocoa and GPU renderer drawing, Swift ports, new Settings window work, tests, notes, iPhone, build) | about 109 | about 163 | about 272 |

The A and B commits group into 60 items (41 and 19). The triage found 44 lacking and 16 already present or not needed.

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

## Landed in 1.1.21

| Upstream | Change | Termurion commits |
|---|---|---|
| 7e24c5c3c, be1e24bf2, 4cb0915ad, 6859ddb03, 4a3f1eedc | tmux paste buffer tolerated, Triggers Menu emptiness and indexes, floating layout subscriptions | 1df459d0 |
| 676b15478, 0422b8dda, 2c16debcc | Hotkey siblings share any key; warnings cover additional hotkeys | e53c7a52 |
| f7b909e01 | Session variable `note` and the ReportVariable name list | 8dad768a |
| 0b4164d32, 815d6472c | Set Tab Status trigger choices; imported triggers saved | 08812212 |
| 82615ac4b, 1d74cd699, cf638e6d6 | Snippets tool options, AI/ML API preset, Fetch Models once | 1da02945 |
| 95e20174f, 338ea67a0, 3b07fd212, 7c35dfc06, a064a1ca4, 3178f9879, 83e4be7e4 | Scroll offer, wheel on the horizontal tab bar, CSI 16 t, XTGETXRES, replies in hidden tabs | 342c4251 |
| 19ccaa4a4, 2691c25c1, 010f6fafa, e2bb999fa, dafc41550, d72fd2390, d59143d08, 2d81857ec, 0170b6983, 0b9cc5d98, 786cf4b01, 806e1c216, c26cda3d7 | Profiles, presets, Open Quickly, workgroups, save panels, it2 cookie retry | a955f212, b4cba1b9 |
| 515ec4aec, 8491ed4ed | XTSAVE and XTRESTORE | e846716d |
| abda4180e, 460b882f0 | Overline SGR 53/55 | ad17a835 |
| d6e14191b, 1945353fd | DECSCA, SPA and EPA protection | 442f8c9a |
| 29a67ae8f, 9bb64a674, 2b2223314, b0f8dda90, f7b26c134, b49a1fbe6, ac7cb1f9d, bcd7c915d, 3068f9224, dcf638705, 876219284 | DECCARA, DECRARA, DECSACE, esctest2 and selective erase fixes | fcdaab7e, d1c867a1 |
| 60cedbc00 | Images count as drawn before a cursor-up save; sixel display mode | f1598ff2 |
| c45fd6568, ca1157b8c, bd7639cfb, faec569a0, a1734487c, 5ad4a4a28, 96f92bde1, 5d6262291 | Marks and prompt ranges follow a scrollback clear | 58043673 |
| 5df732685, cc4b52d37, bf904c0ff, d86793950, 786be555c, 535b6be45, 7b3871ed3 | kitty delete semantics and reply texts | cc34d850, fd70e01c |
| 9f9fe2648, 6662aff1f | kitty feature queries and indexed formats | ce96ea75 |
| 7aca7c555, 85c707f07, 8f2c8bbe3, 203e70c1e, a80828c90, 65f23799c | kitty z-index, pixel offsets, geometry, placeholders | 02f3e065, 0a72d665 |
| bc7b32306, 3c0402872, 66fba5e68, 1bdee2236, 6321329b6, 608830078, 58d3b00e4, e05147608, c1dc62dd7 | kitty images follow the screen | dace912f, 0820ef72 |
| 98069181d, 762b87a65, e3afd67a2, 68c08a6cd, 942683520, 6a79cb906, f63a8bd6d | Multi-tab selection | 4e43bf64, 4634d8f8 |
| 4838e5ab2 | Vertical tab bar Group By and Sort By | b027be00, d8b7aa1c |
| 857e6facc | Cascade Windows (z-order and minimum size after 1.1.21) | 5d04b026, 2483dccd, 62484c58, e11b6701 |
| 3095d1d69, 98339d24f, eb1658e3c | Global Search over peers, the LLM setting hides AI, API profile_guid | b7192deb, e35d3e86 |
| 2bc844723, 1b7b50018, 476467213, db075165a, 32127a1f9, 7383bf467, 9a61dea7c | Web notification and location correctness, Control-Tab switcher over a page | 6409fee1, f8664b9a, 6e1b6f48, dd412efc |
| 89ed9c888, 4059f0fa9, 00d501628, 33ea85c75, 6d7dafcb5, 2ac0efa2e, 944ac95c8 | Natural-width complex scripts behind upstream's setting | b1fdc014, ce6c8044, f82c1636 |
| 3d08ff7c9, 438e97e06 (parts) | Find tags, note boxes, Find Cursor and screenshot boxes follow the drawn columns | bfcf434f, 80e7b151 |
| 97a204edb, f161880a6, d35b3de3b | "Reset to <default>" on Settings fields | 391a688e, 67ee2c7e |

Also in 1.1.21, from the inventory check and older upstream features rather than this window: kitty drag and drop offers and drags out, status bar meters, Secure Keyboard Entry, URL scheme registration, see-through windows and blur, macOS window behavior and input, Unix Run Command, screen readers on macOS and Linux, DECSTR, saved cursor and DEC 47/1047/1048/1049 parity, the Windows crash helper and the whole-window hotkey fade.

## Checked and not needed, or left out

| Upstream | Why |
|---|---|
| 032945321 | Cocoa save panel code that Termurion does not have |
| 806e1c216 (Apple Event trusted-parent grant) | macOS AppleScript only; the Unix socket backlog half is in a955f212 |
| 7922f0713, 77f764166, 30a2dbc0b, 904d0c525 | Color preset reset already keeps the light and dark toggle (tested) |
| 260b1f8d0, fddb08449, 648fc74d4, fc8926368 | Already implemented |
| 7b6360b1e | Termurion never asked for dismissal responses |
| b60b56916 | Bridge messages already reach the app in order |
| 5e7cc84ed | Not ported: diagnostic logging of why a session's output stopped being processed |
| 689f9ab4b, d3d3ee714 | Not ported yet: they change how rows draw with natural width off (00-roadmap.md) |
| c9f1ca0f0 (function calls half) | Titles and badges already evaluate with no calls |
| 68449bfde, 1c07c823e, 36a758170, e91d51295, 01163b456 | The log takes only safe values; global search never switches screens; percent edge styles are sized from the screen each time |
| 0323c1290, 0e311be6d, a2092c4e3 | macOS keyDown specifics; Termurion keeps its own dead key state |
| 3d887f97e, 3fd3001d8, dd4ceeb23, f7c70e821, a2c28f795, c9d47ed32, 8fdcf7785 | iTermServer, Cocoa menus, event tap and Metal code with no counterpart |
| 3faac4e17, 6253bac39 | Upstream docs and a typo |
| bdfd83374, 36bde3e22, 01443d85a, 54ea7980e, ca9907a22, 9e31d4dbc | Already present |
