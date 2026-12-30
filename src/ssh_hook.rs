//! SSH integration's entry (iTerm2's DCS 2000p hook): finds `ESC P 2000 p` in a pane's output
//! (across reads) and hands everything after it to the conductor parser until it unhooks.
//! Bytes before the start and after the unhook go to the screen.

use crate::conductor_parser::{FlowStamp, Parser, Token, AUTOPOLL_PID, NOTIF_PID};
use crate::flow_control::{FlowLedger, FramerRecoveryRefusals, IT2_FLOW};
use crate::side_channel::Reducer;
use crate::ssh_hook_expect::HookExpectations;
use crate::ssh_recovery::Tree as RecoveryTree;
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

pub const START: &[u8] = b"\x1bP2000p";

/// What begins an OSC 134 (framer.py's `send_esc`), which outside a hooked parser means a
/// framer found mid-stream (`T:2742-2759`).
pub const OSC134: &[u8] = b"\x1b]134;";

/// The longest OSC 134 the hook waits for outside a parser (Termurion's, F27): the longest
/// recovery line is a saved value of `ssh_recovery::VALUE_MAX`. A longer one is output.
const RECOVERY_LINE_MAX: usize = crate::ssh_recovery::VALUE_MAX + 4096;

/// The hook's name in iTerm2's DCS parser.
pub const HOOK_DESCRIPTION: &str = "[SSH CONDUCTOR]";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Out {
    /// Ordinary output for the pane's screen.
    Screen(Vec<u8>),
    /// A conductor token and its depth (0 before the framer).
    Ssh(Token, i32),
    /// One piece of a background process's output (`SSH_SIDE_CHANNEL`): never for the screen.
    /// `depth` is the depth of the hook that read the block.
    Side { text: String, pid: i32, channel: i32, depth: i32 },
    /// The raw bytes of a depth 0, channel -1 block, for the coprocess (`VP:405`).
    Raw(Vec<u8>),
    /// Raw bytes emitted on `PANE_CHANNEL` (`channel == 3`) for a workgroup peer `pane` (`pid`).
    Pane { pid: i32, data: Vec<u8>, depth: i32 },
    /// Flow-controlled main output (`bytes` decoded) finished drawing on screen at `depth`.
    FlowExecuted { depth: i32, bytes: usize },
}

/// How many remote processes the hooks at one depth follow at once (F13). A remote can name
/// any pid, at every level; past this the hook that asks lets go rather than keep a parser for
/// each.
pub const MAX_CHILDREN: usize = 256;

/// The deepest a hook nests (Termurion's guard, iTerm2 has none): a remote's cat'd nested DCS
/// 2000p and `%output` could otherwise recurse thousands of levels in one block and overflow
/// the stack. A hook deeper than this never hooks: what it is given is plain output.
pub const MAX_DEPTH: i32 = 8;

/// The depths that can hook, each with its own budget.
const LEVELS: usize = MAX_DEPTH as usize + 1;

/// The most bytes the parsers at one depth hold unfinished at once (an unfinished init line,
/// OSC or `%output` block), all hooks at that depth together.
pub const MAX_PENDING: usize = 16 * 1024 * 1024;

/// Why the hook let go past `MAX_PENDING` (Termurion's).
pub const TOO_MUCH_PENDING: &str = "SSH integration stopped: the remote host sent too much unfinished output";

/// Why the hook let go past `MAX_CHILDREN` (Termurion's).
pub const TOO_MANY_PROCESSES: &str = "SSH integration stopped: the remote host started too many processes";

/// Why the conductor ends when its parser lets go without saying so (Termurion's): a cap, an
/// unknown word, output that is not a reply. Without it the pane would go on framing keys
/// into a session whose output is no longer read.
pub const LOST_OUTPUT: &str = "SSH integration lost the remote's output";

/// A fresh parser id (iTerm2 gives each DCS 2000p hook a new UUID).
pub fn new_dcs_id() -> String {
    uuid::Uuid::new_v4().hyphenated().to_string().to_uppercase()
}

/// What the hooks at one depth hold (F13): the child hooks they made, the unfinished bytes
/// their parsers hold, and which of them owns a conductor (0: none).
#[derive(Default)]
struct Level {
    children: AtomicUsize,
    pending: AtomicUsize,
    owner: AtomicU64,
    /// Whether an OSC 134 read here, outside a parser, may begin an in-band recovery (F27,
    /// iTerm2 254b69486). The pane sets it from its conductors, under the parse state's lock.
    recover: AtomicBool,
}

/// What a whole hook tree shares. Each depth has its own budget, so hooks at one depth never
/// refuse a shallower one: a cat'd file deep in a nested session cannot end the session
/// around it. The root is the only hook at depth 0, so its budget is its own.
struct Tree {
    levels: [Level; LEVELS],
    /// The last hook serial given out (the root is 1).
    serial: AtomicU64,
    /// Arrival/execution timestamps shared with the pane's conductors (never locks ScreenCell).
    ledger: Arc<FlowLedger>,
    /// Connections abandoned with Disconnect whose late framer output must not trigger recovery.
    refusals: Arc<Mutex<FramerRecoveryRefusals>>,
}

impl Default for Tree {
    fn default() -> Self {
        Self {
            levels: std::array::from_fn(|_| Level::default()),
            serial: AtomicU64::new(0),
            ledger: Arc::new(FlowLedger::new()),
            refusals: Arc::new(Mutex::new(FramerRecoveryRefusals::default())),
        }
    }
}

impl Tree {
    fn level(&self, depth: i32) -> Option<&Level> {
        usize::try_from(depth).ok().and_then(|d| self.levels.get(d))
    }

    fn next_serial(&self) -> u64 {
        self.serial.fetch_add(1, Ordering::Relaxed) + 2
    }
}

/// One child hook's place in its maker's depth budget, given back when the child is dropped,
/// however that happens.
struct Slot {
    tree: Arc<Tree>,
    depth: i32,
}

impl Drop for Slot {
    fn drop(&mut self) {
        if let Some(level) = self.tree.level(self.depth) {
            level.children.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

/// The unfinished bytes one hook's parser holds, counted in its depth's budget and given back
/// when the hook is dropped.
#[derive(Default)]
struct Charge {
    tree: Arc<Tree>,
    depth: i32,
    bytes: usize,
}

impl Charge {
    /// Sets what this hook holds; false when it asked for more and its depth now holds more
    /// than `MAX_PENDING` (then it is the one refused, whoever else holds the rest).
    fn set(&mut self, bytes: usize) -> bool {
        let Some(level) = self.tree.level(self.depth) else { return bytes == 0 };
        let grew = bytes > self.bytes;
        if grew {
            level.pending.fetch_add(bytes - self.bytes, Ordering::Relaxed);
        } else {
            level.pending.fetch_sub(self.bytes - bytes, Ordering::Relaxed);
        }
        self.bytes = bytes;
        !grew || level.pending.load(Ordering::Relaxed) <= MAX_PENDING
    }
}

impl Drop for Charge {
    fn drop(&mut self) {
        self.set(0);
    }
}

/// A hook's claim to own the conductor of its depth, given back when its parser ends or the
/// hook is dropped.
struct Owner {
    tree: Arc<Tree>,
    depth: i32,
    serial: u64,
}

impl Drop for Owner {
    fn drop(&mut self) {
        if let Some(level) = self.tree.level(self.depth) {
            let _ = level.owner.compare_exchange(self.serial, 0, Ordering::Relaxed, Ordering::Relaxed);
        }
    }
}

/// Where a hook is in an in-band recovery (`VT100TerminalFramerRecoveryMode`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Recovery {
    #[default]
    None,
    /// The first OSC 134 was seen: the next ones are recovery lines.
    Recovering,
    /// The last line was read: what the hook reads is dropped until the recovered parser
    /// exists (iTerm2 drops what its parser had already read, `T:2761-2767`).
    Syncing,
}

/// The parser of one remote process (`VP:181-275`), and its side channel's reducer.
struct Child {
    hook: Hook,
    reducer: Reducer,
    _slot: Slot,
}

/// The hook tree's rules (Termurion's guards around `VP:181-275`):
/// - A hook at depth d reads the output of one remote process of the hook at d - 1; hooks
///   past `MAX_DEPTH` never hook.
/// - At most one hook per depth owns a conductor: the one whose parser read an init line, on
///   a path of main (channel -1) outputs from the root. Another one's init line at that depth
///   hooks nothing and says nothing (the rest of that read is lost, up to an unhook), and a side channel's
///   hook never owns (its conductor tokens are dropped, `T:1776-1805`). So the owners form one
///   chain from the root, and the app gives each its conductor at the same depth.
/// - A hook's children belong to its current parser: when the parser ends, however it ends,
///   they go, and with them every deeper hook under it.
/// - Each depth has its own budget (`MAX_CHILDREN` hooks made, `MAX_PENDING` bytes held); the
///   hook that asks past it is the one that lets go, with an error at its own depth only when
///   it owns a conductor. The root, alone at depth 0, answers only to its own caps.
pub struct Hook {
    /// 0 for a pane's own hook, one more for each nested hook (a remote ssh inside a framed
    /// session).
    depth: i32,
    /// Whether this hook may own its depth's conductor: the root, and a main output's child
    /// of one that may.
    may_own: bool,
    /// This hook's id in the tree (the root is 1).
    serial: u64,
    /// Held while this hook's parser owns its depth's conductor.
    owner: Option<Owner>,
    /// One parser per remote pid, at depth + 1.
    children: HashMap<i32, Box<Child>>,
    /// The first pid that wrote to the screen with no other process known (`VP:181-275`).
    main_pid: Option<i32>,
    /// The end of the last read that may begin `ESC P 2000 p`.
    held: Vec<u8>,
    parser: Option<Parser>,
    /// What the parser holds unfinished, in its depth's budget.
    charge: Charge,
    /// Where parser ids come from (None: `new_dcs_id`).
    ids: Option<fn() -> String>,
    /// Whether this hook, with no parser, is reading recovery lines.
    recovery: Recovery,
}

impl Default for Hook {
    fn default() -> Hook {
        Hook { depth: 0, may_own: true, serial: 1, owner: None, children: HashMap::new(), main_pid: None, held: Vec::new(), parser: None, charge: Charge::default(), ids: None, recovery: Recovery::None }
    }
}

impl Hook {
    /// A hook whose parsers take their ids from `next` (tests).
    pub fn with_ids(next: fn() -> String) -> Hook {
        Hook { ids: Some(next), ..Default::default() }
    }

    /// A root hook sharing externally constructed flow ledger and refusal state.
    pub fn with_state(ledger: Arc<FlowLedger>, refusals: Arc<Mutex<FramerRecoveryRefusals>>) -> Hook {
        let mut tree = Tree::default();
        tree.ledger = ledger;
        tree.refusals = refusals;
        let mut hook = Hook::default();
        hook.charge.tree = Arc::new(tree);
        hook
    }

    pub fn with_ledger(ledger: Arc<FlowLedger>) -> Hook {
        Self::with_state(ledger, Arc::new(Mutex::new(FramerRecoveryRefusals::default())))
    }

    pub fn ledger(&self) -> &Arc<FlowLedger> {
        &self.charge.tree.ledger
    }

    pub fn refusals(&self) -> &Arc<Mutex<FramerRecoveryRefusals>> {
        &self.charge.tree.refusals
    }

    /// Refuses recovery and stale hooks for an abandoned connection and anything nested under it.
    pub fn refuse_recovery(&self, parent_depth: i32, abandoned_client_ids: &[String]) {
        self.charge.tree.refusals.lock().unwrap_or_else(|e| e.into_inner()).refuse(parent_depth, abandoned_client_ids);
    }

    pub fn clear_recovery_refusals(&self) {
        self.charge.tree.refusals.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    pub fn is_recovery_refused(&self) -> bool {
        self.charge.tree.refusals.lock().unwrap_or_else(|e| e.into_inner()).is_refused(self.depth - 1)
    }

    fn can_accept_hook(&self, client_unique_id: &str) -> bool {
        self.charge
            .tree
            .refusals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .can_accept_hook(self.depth - 1, Some(client_unique_id))
    }

    /// A hook at `depth`: what a child of a hook at `depth - 1` is.
    pub fn with_depth(depth: i32) -> Hook {
        let mut hook = Hook::default();
        hook.depth = depth;
        hook.charge.depth = depth;
        hook
    }

    /// A hook at `depth` following a saved parser tree (`VP:481-532`): the restored pane's
    /// hook, in recovery mode, with a child for each pid the tree names.
    pub fn recovering(dcs_id: &str, tree: &RecoveryTree, depth: i32) -> Hook {
        let mut hook = Hook::with_depth(depth);
        hook.recover(dcs_id, &[], tree);
        hook
    }

    /// Like `recovering`, also seeding `clientUniqueID` so abrupt-death EndSSH unhooks in Output.
    pub fn recovering_with_client(dcs_id: &str, client_unique_id: &str, tree: &RecoveryTree, depth: i32) -> Hook {
        let mut hook = Hook::with_depth(depth);
        hook.recover(dcs_id, &[client_unique_id.to_string()], tree);
        hook
    }

    /// Like `recovering`, seeding per-depth `clientUniqueID`s (outermost first).
    pub fn recovering_with_clients(dcs_id: &str, client_ids: &[String], tree: &RecoveryTree, depth: i32) -> Hook {
        let mut hook = Hook::with_depth(depth);
        hook.recover(dcs_id, client_ids, tree);
        hook
    }

    /// startConductorRecoveryMode (`VP:481-485`): the children go first, then the tree is
    /// followed as `recovering` does. The recovery this hook read lines for is over.
    pub fn start_conductor_recovery(&mut self, dcs_id: &str, tree: &RecoveryTree) {
        self.recovery = Recovery::None;
        self.held.clear();
        self.recover(dcs_id, &[], tree);
    }

    /// `start_conductor_recovery`, also seeding `clientUniqueID`.
    pub fn start_conductor_recovery_with_client(&mut self, dcs_id: &str, client_unique_id: &str, tree: &RecoveryTree) {
        self.start_conductor_recovery_with_clients(dcs_id, &[client_unique_id.to_string()], tree);
    }

    /// `start_conductor_recovery`, seeding per-depth `clientUniqueID`s (outermost first).
    pub fn start_conductor_recovery_with_clients(&mut self, dcs_id: &str, client_ids: &[String], tree: &RecoveryTree) {
        self.recovery = Recovery::None;
        self.held.clear();
        self.recover(dcs_id, client_ids, tree);
    }

    /// reallyStartConductorRecoveryMode (`VP:497-518`). An empty tree does nothing; key 0 means
    /// this node needs no special parsing and the node under it takes its place; otherwise the
    /// node hooks in conductor recovery mode with a child hook per pid, each following its own
    /// subtree. A node past the depth cap or one whose depth another hook owns hooks nothing.
    fn recover(&mut self, dcs_id: &str, client_ids: &[String], tree: &RecoveryTree) {
        self.drop_children();
        if tree.0.is_empty() {
            return;
        }
        let child_ids = client_ids.get(1..).unwrap_or_default();
        if let Some((child_id, child_tree)) = tree.0.get(&0) {
            self.recover(child_id, child_ids, child_tree);
            return;
        }
        if self.depth > MAX_DEPTH {
            return;
        }
        self.end_parser();
        let client_unique_id = client_ids.first().map(String::as_str).filter(|s| !s.is_empty());
        self.parser = Some(match client_unique_id {
            Some(id) => Parser::recovering_with_client(dcs_id, id),
            None => Parser::recovering(dcs_id),
        });
        if !self.claim() {
            self.parser = None;
            return;
        }
        for (pid, (child_id, child_tree)) in &tree.0 {
            if !self.make_child(*pid, -1) {
                break;
            }
            if let Some(child) = self.children.get_mut(pid) {
                child.hook.recover(child_id, child_ids, child_tree);
            }
        }
    }

    /// Lets OSC 134s the tree's hooks at `depth` read outside a parser begin a recovery: a
    /// framer may be running there. Past the depth cap nothing is recorded.
    pub fn allow_recovery_at(&self, depth: i32) {
        if let Some(level) = self.charge.tree.level(depth) {
            level.recover.store(true, Ordering::Relaxed);
        }
    }

    /// Takes the right `allow_recovery_at` gave back: no framer runs at `depth`.
    pub fn forbid_recovery_at(&self, depth: i32) {
        if let Some(level) = self.charge.tree.level(depth) {
            level.recover.store(false, Ordering::Relaxed);
        }
    }

    pub fn recovery_allowed_at(&self, depth: i32) -> bool {
        self.charge.tree.level(depth).is_some_and(|l| l.recover.load(Ordering::Relaxed))
    }

    /// Every depth at once: the tests of the hook's own mechanics.
    #[cfg(test)]
    pub fn allow_recovery(&self) {
        (0..=MAX_DEPTH).for_each(|depth| self.allow_recovery_at(depth));
    }

    /// Puts the hook that reads the output of the last of `pids` (each a framed shell, outermost
    /// first) in recovery mode, making it if need be: its framer is about to be asked to recover,
    /// so its OSC 134s are the answer (iTerm2's `continueNestedFramerRecovery`).
    pub fn await_recovery(&mut self, pids: &[i32]) {
        let Some((pid, rest)) = pids.split_first() else {
            if self.parser.is_none() {
                self.recovery = Recovery::Recovering;
            }
            return;
        };
        if self.make_child(*pid, -1)
            && let Some(child) = self.children.get_mut(pid)
        {
            child.hook.await_recovery(rest);
        }
    }

    /// A recovery that did not finish (no login line, a refused depth): the next OSC 134 begins
    /// one again. Every hook of the tree, since the one that read the lines may be a child.
    pub fn end_recovery(&mut self) {
        self.recovery = Recovery::None;
        for child in self.children.values_mut() {
            child.hook.end_recovery();
        }
    }

    /// The pids that have a child parser now, sorted.
    pub fn child_pids(&self) -> Vec<i32> {
        let mut pids: Vec<i32> = self.children.keys().copied().collect();
        pids.sort_unstable();
        pids
    }

    /// The conductors the screen's output comes through, outermost first: this hook's, then its
    /// login shell's, and so on. With them, what the last hook has read and not yet given on.
    pub fn framing(&self) -> (Vec<crate::conductor_parser::Framing<'_>>, &[u8]) {
        let (mut hook, mut levels) = (self, Vec::new());
        while let Some(parser) = &hook.parser {
            levels.push(crate::conductor_parser::Framing { main: hook.main_pid, ..parser.framing() });
            let Some(child) = hook.main_pid.and_then(|pid| hook.children.get(&pid)) else { break };
            hook = &child.hook;
        }
        // A hooked parser's own `held` is in its `Framing`.
        (levels, if hook.parser.is_some() { &[] } else { &hook.held })
    }

    pub fn active(&self) -> bool {
        self.parser.is_some()
    }

    /// Not hooked, not recovering and holding nothing: output only passes through.
    pub fn idle(&self) -> bool {
        self.parser.is_none() && self.recovery == Recovery::None && self.held.is_empty()
    }

    /// How much of `data`, from its start, this hook would pass to the screen as it is, holding
    /// nothing back and changing nothing: up to a start or a recovery OSC, or the tail that may
    /// begin one. 0 while it holds bytes or reads a conductor.
    pub fn plain_until(&self, data: &[u8]) -> usize {
        if !self.idle() {
            return 0;
        }
        let hooks = self.depth <= MAX_DEPTH;
        let recovers = hooks && self.recovery_allowed_at(self.depth) && !self.is_recovery_refused();
        let (start, osc) = find_triggers(data, hooks, recovers);
        if let Some(k) = [start, osc].into_iter().flatten().min() {
            return k;
        }
        let tail = |prefix: &[u8]| (1..prefix.len()).rev().find(|n| data.ends_with(&prefix[..*n])).unwrap_or(0);
        let keep = if !hooks { 0 } else if recovers { tail(START).max(tail(OSC134)) } else { tail(START) };
        data.len() - keep
    }

    /// Leaves the conductor without an `unhook` (iTerm2's forced unhook): what follows is
    /// output again. The parser's unparsed bytes (a partial init line or OSC) go with it.
    pub fn unhook(&mut self) {
        self.end_parser();
    }

    /// The parser ends: its unfinished bytes, its claim on the depth's conductor and its
    /// children go with it.
    fn end_parser(&mut self) {
        self.parser = None;
        self.charge.set(0);
        self.owner = None;
        self.drop_children();
    }

    /// Lets go of the hook that owns the conductor at `depth`, and so of every hook under it
    /// (a failed or refused conductor: iTerm2 never force-unhooks its parser). The hooks above
    /// it and the other processes of its parent stay. False when no hook owns that depth.
    pub fn let_go_owner(&mut self, depth: i32) -> bool {
        if depth == self.depth {
            if self.owner.is_none() {
                return false;
            }
            self.end_parser();
            return true;
        }
        depth > self.depth && self.children.values_mut().any(|child| child.hook.let_go_owner(depth))
    }

    /// Whether a hook owns the conductor at `depth`.
    pub fn owned(&self, depth: i32) -> bool {
        self.charge.tree.level(depth).is_some_and(|l| l.owner.load(Ordering::Relaxed) != 0)
    }

    /// How many child hooks the whole tree holds.
    pub fn tree_children(&self) -> usize {
        self.charge.tree.levels.iter().map(|l| l.children.load(Ordering::Relaxed)).sum()
    }

    /// The child hooks the hooks at `depth` made (that depth's budget in use).
    pub fn children_at(&self, depth: i32) -> usize {
        self.charge.tree.level(depth).map_or(0, |l| l.children.load(Ordering::Relaxed))
    }

    /// The unfinished parser bytes the whole tree holds.
    pub fn tree_pending(&self) -> usize {
        self.charge.tree.levels.iter().map(|l| l.pending.load(Ordering::Relaxed)).sum()
    }

    /// The unfinished parser bytes the hooks at `depth` hold.
    pub fn pending_at(&self, depth: i32) -> usize {
        self.charge.tree.level(depth).map_or(0, |l| l.pending.load(Ordering::Relaxed))
    }

    fn drop_children(&mut self) {
        self.children.clear();
        self.main_pid = None;
    }

    /// Claims this depth's conductor for the parser that just read its init line. False when
    /// another hook at this depth owns it. A hook that may not own claims nothing.
    fn claim(&mut self) -> bool {
        if !self.may_own {
            return true;
        }
        let Some(level) = self.charge.tree.level(self.depth) else { return false };
        if level.owner.compare_exchange(0, self.serial, Ordering::Relaxed, Ordering::Relaxed).is_err() {
            return false;
        }
        self.owner = Some(Owner { tree: self.charge.tree.clone(), depth: self.depth, serial: self.serial });
        true
    }

    /// The tail of the last read kept because it may begin `ESC P 2000 p`, handed back for
    /// output that no longer goes through the hook (tmux control mode began before it).
    pub fn take_held(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.held)
    }

    /// A `%output` block (`VP:181-275`): its data goes to the child parser of its pid (made
    /// on first use, at depth + 1), and what the child finds goes up. False when this depth
    /// may make no more children.
    fn record_it2_arrival(&self, payload: &str, carrier_ms: Option<i64>) {
        if self.owner.is_none() || !self.charge.tree.ledger.is_active(self.depth) {
            return;
        }
        let mut parts = payload.split(' ');
        let Some(_conn_id) = parts.next() else { return };
        let Some(kind) = parts.next() else { return };
        if kind != "data" {
            return;
        }
        let Some(b64) = parts.next() else { return };
        let Some(send_ms) = parts.next().and_then(|s| s.parse::<i64>().ok()) else { return };
        let Some(flags) = parts.next().and_then(|s| s.parse::<i32>().ok()) else { return };
        if parts.next().is_some() || b64.len() % 4 != 0 {
            return;
        }
        let padding = if b64.ends_with("==") {
            2
        } else if b64.ends_with('=') {
            1
        } else {
            0
        };
        let bytes = (b64.len() / 4).saturating_mul(3).saturating_sub(padding);
        self.charge.tree.ledger.record_arrived(self.depth, IT2_FLOW, send_ms, bytes, flags, carrier_ms);
    }

    #[allow(clippy::too_many_arguments)]
    fn output(&mut self, pid: i32, channel: i32, data: Vec<u8>, flow: Option<FlowStamp>, trusted: bool, expected: &mut HookExpectations, out: &mut Vec<Out>) -> bool {
        if self.owner.is_some()
            && let Some(stamp) = flow
            && self.charge.tree.ledger.is_active(self.depth)
        {
            let flow_code = if channel == 3 { pid } else { 0 };
            self.charge.tree.ledger.record_arrived(self.depth, flow_code, stamp.send_ms, data.len(), stamp.flags, stamp.carrier_ms);
        }
        if channel == 3 {
            out.push(Out::Pane { pid, data, depth: self.depth });
            return true;
        }
        if !self.make_child(pid, channel) {
            return false;
        }
        let Some(child) = self.children.get_mut(&pid) else { return true };
        let carrier = if channel == -1 { flow.map(|s| s.send_ms) } else { None };
        let mut pieces = Vec::new();
        for o in child.hook.read_with_carrier(&data, carrier, trusted, expected) {
            match o {
                Out::Screen(bytes) if channel == -1 => screen(out, &bytes),
                Out::Screen(bytes) => pieces.extend(child.reducer.feed(&bytes)),
                // A side channel keeps only text (`T:1776-1805`), never conductor tokens or flow markers.
                Out::Ssh(..) | Out::FlowExecuted { .. } if channel != -1 => {}
                other => {
                    flush_side(&mut pieces, pid, channel, self.depth, out);
                    out.push(other);
                }
            }
        }
        flush_side(&mut pieces, pid, channel, self.depth, out);
        // Autopoll and notification parsers keep nothing between blocks.
        if pid == AUTOPOLL_PID || pid == NOTIF_PID {
            self.children.remove(&pid);
        }
        let len = data.len();
        // Only depth 0 keeps the block for the coprocess.
        if self.depth == 0 && channel == -1 {
            out.push(Out::Raw(data));
        }
        if self.owner.is_some() && flow.is_some() && channel != 3 {
            out.push(Out::FlowExecuted { depth: self.depth, bytes: len });
        }
        true
    }

    /// The child hook for `pid`, made on first use at depth + 1. False when this depth may
    /// make no more children.
    fn make_child(&mut self, pid: i32, channel: i32) -> bool {
        if self.children.contains_key(&pid) {
            return true;
        }
        let tree = self.charge.tree.clone();
        let Some(level) = tree.level(self.depth) else { return false };
        if level.children.load(Ordering::Relaxed) >= MAX_CHILDREN {
            return false;
        }
        if self.children.is_empty() && channel == -1 {
            self.main_pid = Some(pid);
        }
        level.children.fetch_add(1, Ordering::Relaxed);
        let slot = Slot { tree: tree.clone(), depth: self.depth };
        let depth = self.depth + 1;
        let hook = Hook {
            depth,
            may_own: self.may_own && channel == -1,
            serial: tree.next_serial(),
            ids: self.ids,
            charge: Charge { tree: tree.clone(), depth, bytes: 0 },
            ..Default::default()
        };
        self.children.insert(pid, Box::new(Child { hook, reducer: Reducer::default(), _slot: slot }));
        true
    }

    /// `trusted` is the pane's screen's now: untrusted output starts no conductor and no
    /// recovery, here or in a hook under this one (iTerm2 101705bd9, c95a6f23f). `expected`
    /// is that screen's too: an init line must be one it asked for (254b69486).
    pub fn read(&mut self, bytes: &[u8], trusted: bool, expected: &mut HookExpectations) -> Vec<Out> {
        self.read_with_carrier(bytes, None, trusted, expected)
    }

    /// `read` with every init line expected: the tests of the hook's own mechanics.
    #[cfg(test)]
    pub fn feed(&mut self, bytes: &[u8], trusted: bool) -> Vec<Out> {
        self.read(bytes, trusted, &mut HookExpectations::accept_any())
    }

    #[cfg(test)]
    pub fn feed_vec(&mut self, bytes: Vec<u8>, trusted: bool) -> Vec<Out> {
        self.read_vec(bytes, trusted, &mut HookExpectations::accept_any())
    }

    fn read_with_carrier(&mut self, bytes: &[u8], carrier_ms: Option<i64>, trusted: bool, expected: &mut HookExpectations) -> Vec<Out> {
        let prev = self.parser.as_ref().and_then(|p| p.carrier_send_ms);
        if let Some(parser) = &mut self.parser
            && carrier_ms.is_some()
        {
            parser.carrier_send_ms = carrier_ms;
        }
        let res = if self.held.is_empty() {
            self.feed_data(Cow::Borrowed(bytes), carrier_ms, trusted, expected)
        } else {
            let mut data = std::mem::take(&mut self.held);
            data.extend_from_slice(bytes);
            self.feed_data(Cow::Owned(data), carrier_ms, trusted, expected)
        };
        if let Some(parser) = &mut self.parser {
            parser.carrier_send_ms = prev;
        }
        res
    }

    /// `read` for a read the caller hands over: plain output comes back as the same allocation,
    /// not a copy.
    pub fn read_vec(&mut self, bytes: Vec<u8>, trusted: bool, expected: &mut HookExpectations) -> Vec<Out> {
        let mut data = std::mem::take(&mut self.held);
        if data.is_empty() {
            data = bytes;
        } else {
            data.extend_from_slice(&bytes);
        }
        self.feed_data(Cow::Owned(data), None, trusted, expected)
    }

    fn feed_data(&mut self, mut data: Cow<[u8]>, carrier_ms: Option<i64>, trusted: bool, expected: &mut HookExpectations) -> Vec<Out> {
        // Where the unread bytes begin: the start and the recovery lines are skipped over, not
        // drained out of the front.
        let mut at = 0;
        let mut out = Vec::new();
        loop {
            if let Some(parser) = &mut self.parser {
                if carrier_ms.is_some() {
                    parser.carrier_send_ms = carrier_ms;
                }
                let past_init = parser.past_init();
                // The init line is read on its own, so a refused hook leaves what follows as output.
                let line_end = if past_init { None } else { data[at..].iter().position(|b| *b == b'\n').map(|k| at + k + 1) };
                let end = line_end.unwrap_or(data.len());
                let mut fed = parser.feed(&data[at..end]);
                let pending = if fed.rest.is_some() { 0 } else { parser.pending_bytes() };
                // The setting may have been turned on since the header: iTerm2 asks when the init
                // line is complete (101705bd9). Then whether this screen's SendConductor asked
                // for that line (254b69486): printed text can make a hook.
                let complete = !past_init && fed.tokens.iter().any(|t| matches!(t, Token::Init(_) | Token::InitFailed { .. }));
                let unexpected = complete && trusted && !parser.init_params.take().as_deref().is_some_and(|p| expected.take(p));
                if complete && (!trusted || unexpected) {
                    if unexpected {
                        crate::rlog!("Ignore an SSH hook that this session's conductor.sh didn't make, or that changed what it was sent");
                    } else {
                        ignore_untrusted_hook();
                    }
                    self.end_parser();
                    // Forced unhook (iTerm2's): from the line's newline on is the shell's.
                    at = if line_end.is_some() { end - 1 } else { end };
                    continue;
                }
                // A parser that unhooked in its init line: the rest of the read is output too.
                if let Some(rest) = &mut fed.rest {
                    rest.extend_from_slice(&data[end..]);
                }
                let init_uid = if !past_init {
                    fed.tokens.iter().find_map(|t| if let Token::Init(init) = t { Some(init.unique_id.as_str()) } else { None })
                } else {
                    None
                };
                let hooked_now = init_uid.is_some();
                if let Some(uid) = init_uid {
                    let abandoned = self.may_own && !self.can_accept_hook(uid);
                    if abandoned || !self.claim() {
                        // Abandoned: force-unhooked as above (an accepted line always ends at
                        // `end`). An owned depth (Termurion's guard): the refused parser reads
                        // on, and only what its unhook leaves is output.
                        let rest = match self.parser.as_mut() {
                            Some(parser) if !abandoned => parser.feed(&data[end..]).rest,
                            _ => Some(data[end - 1..].to_vec()),
                        };
                        self.end_parser();
                        match rest {
                            None => break,
                            Some(rest) => {
                                (data, at) = (Cow::Owned(rest), 0);
                                continue;
                            }
                        }
                    }
                }
                // A parser that unhooks with no word of its own gets one here (F28), unless it
                // never read its init line: it has no conductor, and the error would fail the
                // pane's existing one (a cat'd file can hold a broken DCS 2000p).
                let owned = past_init || hooked_now;
                let silent = owned && fed.rest.is_some() && !matches!(fed.tokens.last(), Some(Token::Unhook(_) | Token::Error(_)));
                let mut capped = false;
                for token in fed.tokens {
                    match token {
                        Token::Output { pid, channel, data, flow } => {
                            if !self.output(pid, channel, data, flow, trusted, expected, &mut out) {
                                capped = true;
                                break;
                            }
                        }
                        Token::It2(payload) => {
                            if self.owner.is_some() {
                                self.record_it2_arrival(&payload, carrier_ms);
                                out.push(Out::Ssh(Token::It2(payload), self.depth));
                            }
                        }
                        Token::Terminate { pid, rc } => {
                            self.children.remove(&pid);
                            if self.main_pid == Some(pid) {
                                self.main_pid = None;
                            }
                            out.push(Out::Ssh(Token::Terminate { pid, rc }, self.depth));
                        }
                        Token::Unhook(id) => {
                            self.drop_children();
                            out.push(Out::Ssh(Token::Unhook(id), self.depth));
                        }
                        token => out.push(Out::Ssh(token, self.depth)),
                    }
                }
                if capped {
                    // The rest of the read is lost with the parser; the pane's screen gets
                    // nothing of it (it is a remote's flood).
                    out.push(Out::Ssh(Token::Error(TOO_MANY_PROCESSES.into()), self.depth));
                    self.end_parser();
                    break;
                }
                if silent {
                    out.push(Out::Ssh(Token::Error(LOST_OUTPUT.into()), self.depth));
                }
                if !self.charge.set(pending) {
                    // This depth holds too much unfinished output and this parser asked for
                    // more: it lets go, with what it held.
                    if owned {
                        out.push(Out::Ssh(Token::Error(TOO_MUCH_PENDING.into()), self.depth));
                    }
                    self.end_parser();
                    break;
                }
                match fed.rest {
                    None if end == data.len() => break,
                    None => at = end,
                    Some(rest) => {
                        self.end_parser();
                        (data, at) = (Cow::Owned(rest), 0);
                    }
                }
                continue;
            }
            if self.recovery == Recovery::Syncing {
                // Dropped until the recovered parser exists.
                self.held.clear();
                break;
            }
            // Past the depth cap nothing hooks: the bytes are plain output.
            let hooks = self.depth <= MAX_DEPTH;
            let recovers = hooks && self.recovery_allowed_at(self.depth) && !self.is_recovery_refused();
            let (start, osc) = find_triggers(&data[at..], hooks, recovers);
            match (start, osc) {
                (Some(k), osc) if osc.is_none_or(|j| k < j) => {
                    screen(&mut out, &data[at..at + k]);
                    at += k + START.len();
                    // Refused: the header alone goes, so what follows is output (the screen
                    // would swallow it all as a DCS string if it saw the header).
                    if !trusted {
                        ignore_untrusted_hook();
                        continue;
                    }
                    let id = self.ids.map_or_else(new_dcs_id, |next| next());
                    self.parser = Some(Parser::new(&id));
                }
                (_, Some(k)) => {
                    screen(&mut out, &data[at..at + k]);
                    match recovery_osc(&data[at + k..]) {
                        Found::Wait => {
                            self.held = data[at + k..].to_vec();
                            break;
                        }
                        Found::Plain(n) => {
                            screen(&mut out, &data[at + k..at + k + n]);
                            at += k + n;
                        }
                        Found::Line(text, n) => {
                            at += k + n;
                            if self.recovery == Recovery::None && !trusted {
                                // Recovery types a request into the shell.
                                crate::rlog!("Ignore framer output because the terminal is not trusted");
                            } else if self.recovery == Recovery::None {
                                // The stale block's own OSC is only the sign of it (`T:2743-2745`).
                                out.push(Out::Ssh(Token::BeginFramerRecovery(self.depth - 1), self.depth));
                                self.recovery = Recovery::Recovering;
                            } else {
                                let last = text.starts_with(":end-recovery");
                                out.push(Out::Ssh(Token::RecoveryLine(text), self.depth));
                                if last {
                                    self.recovery = Recovery::Syncing;
                                    self.held.clear();
                                    break;
                                }
                            }
                        }
                    }
                }
                _ => {
                    // A tail that may begin a start sequence waits for the next read.
                    let rest = &data[at..];
                    let tail = |prefix: &[u8]| (1..prefix.len()).rev().find(|n| rest.ends_with(&prefix[..*n])).unwrap_or(0);
                    let keep = if !hooks {
                        0
                    } else if recovers {
                        tail(START).max(tail(OSC134))
                    } else {
                        tail(START)
                    };
                    let end = at + rest.len() - keep;
                    self.held = data[end..].to_vec();
                    match data {
                        // A whole read that is plain output moves on as it is.
                        Cow::Owned(mut all) if at == 0 && !matches!(out.last(), Some(Out::Screen(_))) => {
                            all.truncate(end);
                            if !all.is_empty() {
                                out.push(Out::Screen(all));
                            }
                        }
                        data => screen(&mut out, &data[at..end]),
                    }
                    break;
                }
            }
        }
        out
    }
}

fn ignore_untrusted_hook() {
    crate::rlog!("Ignore an SSH hook because the terminal is not trusted");
}

/// What the app keeps while it runs one batch of a pane's hook output: after it refused a
/// conductor at some depth (its depth did not follow the pane's conductors), everything left
/// in the batch from that depth or deeper came from the refused hook, so it is dropped.
#[derive(Default)]
pub struct Batch {
    refused: Option<i32>,
}

impl Batch {
    /// Whether `out` is dropped: a conductor token or side channel piece from a refused depth.
    pub fn drops(&self, out: &Out) -> bool {
        let depth = match out {
            Out::Ssh(_, depth) | Out::Side { depth, .. } | Out::Pane { depth, .. } | Out::FlowExecuted { depth, .. } => *depth,
            Out::Screen(_) | Out::Raw(_) => return false,
        };
        self.refused.is_some_and(|r| depth >= r)
    }

    /// The conductor an init line at `depth` asked for was made (`true`) or refused.
    pub fn hooked(&mut self, depth: i32, made: bool) {
        if made {
            // A shallower hook's new conductor: the refused hooks were under a parser that
            // ended before it, so nothing of theirs follows.
            if self.refused.is_some_and(|r| depth < r) {
                self.refused = None;
            }
        } else {
            self.refused = Some(self.refused.map_or(depth, |r| r.min(depth)));
        }
    }
}

/// Hands the reduced pieces on. A job's channel 1 is joined into one piece (a conductor
/// joins them with nothing, so the result is the same and a stream of newlines costs one
/// piece); autopoll and notif keep every piece, since autopoll ends on a piece that is exactly
/// "EOF" (`CD:2601`), and another channel's pieces each complete a job.
fn flush_side(pieces: &mut Vec<String>, pid: i32, channel: i32, depth: i32, out: &mut Vec<Out>) {
    if channel == 1 && pid != AUTOPOLL_PID && pid != NOTIF_PID {
        if !pieces.is_empty() {
            out.push(Out::Side { text: pieces.drain(..).collect(), pid, channel, depth });
        }
        return;
    }
    out.extend(pieces.drain(..).map(|text| Out::Side { text, pid, channel, depth }));
}

/// What an OSC 134 that begins some bytes turned out to be.
enum Found {
    /// A whole OSC: the string after "134;" (its leading colon kept, F14) and the bytes it took.
    Line(String, usize),
    /// It may still end in a later read.
    Wait,
    /// Not one (another sequence began inside it, or it is too long): this many bytes are output.
    Plain(usize),
}

/// Reads the OSC 134 that starts `bytes` (the hook's own reader: the parser's drops what comes
/// before the first colon, and recovery lines need it). Either terminator ends it. Only
/// `RECOVERY_LINE_MAX` bytes are looked at, so a remote cannot make each read rescan a flood.
fn recovery_osc(bytes: &[u8]) -> Found {
    let body = &bytes[OSC134.len()..];
    let window = &body[..body.len().min(RECOVERY_LINE_MAX)];
    let text = |n: usize| String::from_utf8_lossy(&body[..n]).into_owned();
    for (i, b) in window.iter().enumerate() {
        match *b {
            0x07 => return Found::Line(text(i), OSC134.len() + i + 1),
            0x1b => {
                return match body.get(i + 1) {
                    Some(b'\\') => Found::Line(text(i), OSC134.len() + i + 2),
                    Some(_) => Found::Plain(OSC134.len() + i),
                    None => Found::Wait,
                }
            }
            _ => {}
        }
    }
    if body.len() >= RECOVERY_LINE_MAX {
        Found::Plain(OSC134.len() + RECOVERY_LINE_MAX)
    } else {
        Found::Wait
    }
}

/// Where the first start (`ESC P 2000 p`) and the first recovery OSC begin in `data`, as the
/// hook asks for each (`hooks`: depth within the cap; `recovers`: an OSC 134 may begin a
/// recovery). A start found makes the OSC search stop at it: only an OSC before it matters.
fn find_triggers(data: &[u8], hooks: bool, recovers: bool) -> (Option<usize>, Option<usize>) {
    let start = if hooks { memchr::memmem::find(data, START) } else { None };
    let osc = if recovers { memchr::memmem::find(&data[..start.unwrap_or(data.len())], OSC134) } else { None };
    (start, osc)
}

/// Adds screen bytes, joined to screen bytes just before them.
fn screen(out: &mut Vec<Out>, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    if let Some(Out::Screen(last)) = out.last_mut() {
        last.extend_from_slice(bytes);
    } else {
        out.push(Out::Screen(bytes.to_vec()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Hook {
        /// `feed` as it was before its scans used memchr and its reads moved: the oracle.
        fn feed_walk(&mut self, bytes: &[u8]) -> Vec<Out> {
            let mut data = std::mem::take(&mut self.held);
            data.extend_from_slice(bytes);
            let mut out = Vec::new();
            loop {
                if let Some(parser) = &mut self.parser {
                    let past_init = parser.past_init();
                    let fed = parser.feed(&data);
                    let pending = if fed.rest.is_some() { 0 } else { parser.pending_bytes() };
                    let hooked_now = !past_init && fed.tokens.iter().any(|t| matches!(t, Token::Init(_)));
                    if hooked_now && !self.claim() {
                        // Another hook at this depth owns its conductor: this one hooks nothing,
                        // and what its parser read is lost with it.
                        self.end_parser();
                        match fed.rest {
                            None => break,
                            Some(rest) => {
                                data = rest;
                                continue;
                            }
                        }
                    }
                    // A parser that unhooks with no word of its own gets one here (F28), unless it
                    // never read its init line: it has no conductor, and the error would fail the
                    // pane's existing one (a cat'd file can hold a broken DCS 2000p).
                    let init_uid = if !past_init {
                        fed.tokens.iter().find_map(|t| if let Token::Init(init) = t { Some(init.unique_id.as_str()) } else { None })
                    } else {
                        None
                    };
                    let hooked_now = init_uid.is_some();
                    if let Some(uid) = init_uid
                        && ((self.may_own && !self.can_accept_hook(uid)) || !self.claim())
                    {
                        self.end_parser();
                        match fed.rest {
                            None => break,
                            Some(rest) => {
                                data = rest;
                                continue;
                            }
                        }
                    }
                    // A parser that unhooks with no word of its own gets one here (F28), unless it
                    // never read its init line: it has no conductor, and the error would fail the
                    // pane's existing one (a cat'd file can hold a broken DCS 2000p).
                    let owned = past_init || hooked_now;
                    let silent = owned && fed.rest.is_some() && !matches!(fed.tokens.last(), Some(Token::Unhook(_) | Token::Error(_)));
                    let mut capped = false;
                    for token in fed.tokens {
                        match token {
                            Token::Output { pid, channel, data, flow } => {
                                if !self.output(pid, channel, data, flow, true, &mut HookExpectations::accept_any(), &mut out) {
                                    capped = true;
                                    break;
                                }
                            }
                            Token::It2(payload) => {
                                if self.owner.is_some() {
                                    self.record_it2_arrival(&payload, None);
                                    out.push(Out::Ssh(Token::It2(payload), self.depth));
                                }
                            }
                            Token::Terminate { pid, rc } => {
                                self.children.remove(&pid);
                                if self.main_pid == Some(pid) {
                                    self.main_pid = None;
                                }
                                out.push(Out::Ssh(Token::Terminate { pid, rc }, self.depth));
                            }
                            Token::Unhook(id) => {
                                self.drop_children();
                                out.push(Out::Ssh(Token::Unhook(id), self.depth));
                            }
                            token => out.push(Out::Ssh(token, self.depth)),
                        }
                    }
                    if capped {
                        // The rest of the read is lost with the parser; the pane's screen gets
                        // nothing of it (it is a remote's flood).
                        out.push(Out::Ssh(Token::Error(TOO_MANY_PROCESSES.into()), self.depth));
                        self.end_parser();
                        break;
                    }
                    if silent {
                        out.push(Out::Ssh(Token::Error(LOST_OUTPUT.into()), self.depth));
                    }
                    if !self.charge.set(pending) {
                        // This depth holds too much unfinished output and this parser asked for
                        // more: it lets go, with what it held.
                        if owned {
                            out.push(Out::Ssh(Token::Error(TOO_MUCH_PENDING.into()), self.depth));
                        }
                        self.end_parser();
                        break;
                    }
                    match fed.rest {
                        None => break,
                        Some(rest) => {
                            self.end_parser();
                            data = rest;
                        }
                    }
                    continue;
                }
                if self.recovery == Recovery::Syncing {
                    // Dropped until the recovered parser exists.
                    self.held.clear();
                    break;
                }
                // Past the depth cap nothing hooks: the bytes are plain output.
                let hooks = self.depth <= MAX_DEPTH;
                let recovers = hooks && self.recovery_allowed_at(self.depth) && !self.is_recovery_refused();
                let start = if hooks { data.windows(START.len()).position(|w| w == START) } else { None };
                let osc = if recovers { data.windows(OSC134.len()).position(|w| w == OSC134) } else { None };
                match (start, osc) {
                    (Some(k), osc) if osc.is_none_or(|j| k < j) => {
                        screen(&mut out, &data[..k]);
                        let id = self.ids.map_or_else(new_dcs_id, |next| next());
                        self.parser = Some(Parser::new(&id));
                        data.drain(..k + START.len());
                    }
                    (_, Some(k)) => {
                        screen(&mut out, &data[..k]);
                        match recovery_osc(&data[k..]) {
                            Found::Wait => {
                                self.held = data[k..].to_vec();
                                break;
                            }
                            Found::Plain(n) => {
                                screen(&mut out, &data[k..k + n]);
                                data.drain(..k + n);
                            }
                            Found::Line(text, n) => {
                                data.drain(..k + n);
                                if self.recovery == Recovery::None {
                                    // The stale block's own OSC is only the sign of it (`T:2743-2745`).
                                    out.push(Out::Ssh(Token::BeginFramerRecovery(self.depth - 1), self.depth));
                                    self.recovery = Recovery::Recovering;
                                } else {
                                    let last = text.starts_with(":end-recovery");
                                    out.push(Out::Ssh(Token::RecoveryLine(text), self.depth));
                                    if last {
                                        self.recovery = Recovery::Syncing;
                                        self.held.clear();
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    _ => {
                        // A tail that may begin a start sequence waits for the next read.
                        let tail = |prefix: &[u8]| (1..prefix.len()).rev().find(|n| data.ends_with(&prefix[..*n])).unwrap_or(0);
                        let keep = if !hooks {
                            0
                        } else if recovers {
                            tail(START).max(tail(OSC134))
                        } else {
                            tail(START)
                        };
                        screen(&mut out, &data[..data.len() - keep]);
                        self.held = data[data.len() - keep..].to_vec();
                        break;
                    }
                }
            }
            out
        }
    }
    use crate::conductor_parser::{parse_end, parse_init, Init};

    fn hook() -> Hook {
        Hook::with_ids(|| "D".into())
    }

    /// The right is per depth; past the cap or below 0 there is none.
    #[test]
    fn recovery_needs_the_right_of_its_own_depth() {
        use crate::ssh_fixtures::osc134;
        let mut h = hook();
        for depth in [-1, i32::MIN, MAX_DEPTH + 1, i32::MAX] {
            h.allow_recovery_at(depth);
            assert!(!h.recovery_allowed_at(depth), "{depth}");
        }
        h.allow_recovery_at(1);
        assert!(h.recovery_allowed_at(1) && !h.recovery_allowed_at(0) && !h.recovery_allowed_at(2));
        let stale = osc134("x");
        assert_eq!(h.feed(&stale, true), vec![Out::Screen(stale.clone())], "depth 0 reads it as output");
        h.allow_recovery_at(0);
        h.forbid_recovery_at(1);
        assert!(h.recovery_allowed_at(0) && !h.recovery_allowed_at(1));
        assert_eq!(h.feed(&stale, true), vec![Out::Ssh(Token::BeginFramerRecovery(-1), 0)], "control");
    }

    fn s(b: &[u8]) -> Out {
        Out::Screen(b.to_vec())
    }

    fn ssh(t: Token) -> Out {
        Out::Ssh(t, 0)
    }

    fn begin(id: &str) -> Out {
        ssh(Token::Begin(id.into()))
    }

    fn line(text: &str) -> Out {
        ssh(Token::Line(text.into()))
    }

    fn end(id: &str, status: u8, kind: &str) -> Out {
        ssh(Token::End { id: id.into(), status, kind: kind.into() })
    }

    fn init(token: &str, unique_id: &str, bool_args: &str, sshargs: &str) -> Out {
        ssh(Token::Init(Init {
            token: token.into(),
            unique_id: unique_id.into(),
            bool_args: bool_args.into(),
            sshargs: sshargs.into(),
            dcs_id: "D".into(),
        }))
    }

    const INIT: &[u8] = b"\x1bP2000pnone 1 YQ== - Yg==\n";

    /// A hook past its init line, in ground.
    fn hooked() -> Hook {
        let mut h = hook();
        assert_eq!(h.feed(INIT, true), vec![init("none", "1", "a", "b")]);
        h
    }

    /// A hook inside the reply to command 1.
    fn in_body() -> Hook {
        let mut h = hooked();
        assert_eq!(h.feed(b"\x1b]135;:begin 1\x1b\\", true), vec![begin("1")]);
        h
    }

    /// An init line as conductor.sh prints it, its nonce made by `expected`.
    fn expected_line(expected: &mut HookExpectations, unique_id: &str) -> Vec<u8> {
        let nonce = expected.make_nonce(unique_id, "YQ==", "Yg==");
        format!("\x1bP2000p{nonce} {unique_id} YQ== - Yg==\n").into_bytes()
    }

    fn inits(out: &[Out]) -> usize {
        out.iter().filter(|o| matches!(o, Out::Ssh(Token::Init(_) | Token::InitFailed { .. }, _))).count()
    }

    /// iTerm2 254b69486: a hook no SendConductor of this screen asked for, or one changed from
    /// what was sent, starts nothing; what follows is output.
    #[test]
    fn hook_with_no_expected_nonce_or_changed_fields_is_refused_and_unhooked() {
        for (from, to) in [("", ""), (" - Yg==", " - ZXZpbA=="), (" 1 ", " 2 "), (" YQ== ", " Yg== "), (" - Yg==", " - %%%")] {
            let mut expected = HookExpectations::default();
            let line = expected_line(&mut expected, "1");
            let forged = match from {
                "" => INIT.to_vec(),
                _ => String::from_utf8(line).unwrap().replace(from, to).into_bytes(),
            };
            let mut h = hook();
            assert_eq!(inits(&h.read(&forged, true, &mut expected)), 0, "{to:?}");
            assert!(!h.active() && !h.owned(0), "{to:?}");
            assert_eq!(h.read(b"hi", true, &mut expected), vec![s(b"hi")], "{to:?}");
            let line = expected_line(&mut expected, "3");
            assert_eq!(inits(&h.read(&line, true, &mut expected)), 1, "control after {to:?}");
            assert!(h.active() && h.owned(0));
        }
    }

    /// An unreadable argument list still needs the nonce: only then does it reach the app,
    /// which tells conductor.sh to quit.
    #[test]
    fn hook_with_unreadable_arguments_needs_the_nonce_too() {
        let mut expected = HookExpectations::default();
        assert_eq!(inits(&hook().read(b"\x1bP2000pnone 1 YQ== - %%%\n", true, &mut expected)), 0);
        let nonce = expected.make_nonce("1", "YQ==", "%%%");
        let line = format!("\x1bP2000p{nonce} 1 YQ== - %%%\n");
        let out = hook().read(line.as_bytes(), true, &mut expected);
        assert!(matches!(&out[..], [Out::Ssh(Token::InitFailed { .. }, 0), Out::Screen(_)]), "control: {}", out.len());
    }

    #[test]
    fn hook_with_a_split_line_is_checked_when_it_completes() {
        let mut expected = HookExpectations::default();
        let line = expected_line(&mut expected, "1");
        let mut h = hook();
        assert_eq!(h.read(&line[..20], true, &mut expected), vec![]);
        assert_eq!(inits(&h.read(&line[20..], true, &mut expected)), 1);
        let mut h = hook();
        assert_eq!(h.read(b"\x1bP2000pnone 1 YQ==", true, &mut expected), vec![]);
        assert_eq!(h.read(b" - Yg==\nls", true, &mut expected), vec![s(b"\nls")]);
        assert!(!h.active());
    }

    /// A nested hop's hook comes through a framed `%output`, and asks the same record.
    #[test]
    fn hook_with_a_nonce_nests_and_without_one_does_not() {
        let mut expected = HookExpectations::default();
        let line = expected_line(&mut expected, "1");
        let mut h = hook();
        h.read(&line, true, &mut expected);
        let block = crate::ssh_fixtures::output("o", 7, -1, 0, b"\x1bP2000pnone 2 YQ== - Yg==\n");
        assert_eq!(inits(&h.read(&block, true, &mut expected)), 0);
        assert!(!h.owned(1));
        let inner = expected_line(&mut expected, "2");
        let block = crate::ssh_fixtures::output("p", 8, -1, 0, &inner);
        assert_eq!(inits(&h.read(&block, true, &mut expected)), 1, "control");
        assert!(h.owned(1));
    }

    fn shown_bytes(out: &[Out]) -> Vec<u8> {
        out.iter().filter_map(|o| if let Out::Screen(b) = o { Some(b.as_slice()) } else { None }).collect::<Vec<_>>().concat()
    }

    const ABANDONED: &[u8] = b"\x1bP2000pnone gone YQ== - Yg==\n\x1b]135;:unhook\x1b\\$ ";

    /// A hook refused as abandoned is force-unhooked: the rest of its read is output, and a
    /// later hook in it is still found.
    #[test]
    fn hook_refused_as_abandoned_leaves_the_rest_of_the_read() {
        let mut h = hook();
        h.refuse_recovery(-1, &["gone".into()]);
        let out = h.feed(ABANDONED, true);
        assert_eq!((shown_bytes(&out), inits(&out)), (ABANDONED[ABANDONED.iter().position(|b| *b == b'\n').unwrap()..].to_vec(), 0));
        assert!(!h.active() && !h.owned(0));
        let mut h = hook();
        h.refuse_recovery(-1, &["gone".into()]);
        let two = [ABANDONED, INIT].concat();
        assert_eq!(inits(&h.feed(&two, true)), 1, "the valid hook after it");
        assert!(h.owned(0));
        let out = hook().feed(ABANDONED, true);
        assert_eq!(inits(&out), 1, "control: not abandoned, it hooks");

        let mut h = hooked();
        h.refuse_recovery(0, &["gone".into()]);
        let out = h.feed(&crate::ssh_fixtures::output("a", 7, -1, 0, ABANDONED), true);
        assert!(shown_bytes(&out).ends_with(b"$ ") && inits(&out) == 0 && !h.owned(1), "nested");
        let inner = b"\x1bP2000pnone new YQ== - Yg==\n";
        let out = h.feed(&crate::ssh_fixtures::output("b", 8, -1, 0, &[ABANDONED, inner].concat()), true);
        assert!(inits(&out) == 1 && h.owned(1), "the valid hook after it, nested");
    }

    /// Another process's hook at an owned depth: an unhook later in the read still gives back
    /// what follows it.
    #[test]
    fn hook_at_an_owned_depth_leaves_what_follows_its_unhook() {
        let mut h = hooked();
        let line: &[u8] = b"\x1bP2000pnone 2 YQ== - Yg==\n\x1b]135;:unhook\x1b\\$ ";
        assert_eq!(inits(&h.feed(&crate::ssh_fixtures::output("a", 7, -1, 0, &line[..26]), true)), 1, "control");
        let out = h.feed(&crate::ssh_fixtures::output("b", 8, -1, 0, line), true);
        assert_eq!((shown_bytes(&out), inits(&out)), (b"$ ".to_vec(), 0));
    }

    #[test]
    fn hook_finds_the_start_follows_iterm2() {
        let mut h = hook();
        let out = h.feed(b"hi\x1bP2000pnone 12345 YmE= - c3NoIGFyZ3M=\n", true);
        assert_eq!(out, vec![s(b"hi"), init("none", "12345", "ba", "ssh args")]);
        assert!(h.active());
        assert_eq!(hook().feed(b"x\x1bP1000py", true), vec![s(b"x\x1bP1000py")], "tmux's DCS is output here");
        assert_eq!(hook().feed(b"\x1bP2001p", true), vec![s(b"\x1bP2001p")], "another DCS is output");
        assert_eq!(HOOK_DESCRIPTION, "[SSH CONDUCTOR]");
        let id = new_dcs_id();
        assert_eq!((id.len(), id.to_uppercase()), (36, id.clone()));
        assert_ne!(new_dcs_id(), new_dcs_id());
    }

    #[test]
    fn hook_survives_chunk_splits() {
        let mut h = hook();
        assert_eq!(h.feed(b"ab\x1bP20", true), vec![s(b"ab")], "a possible start waits");
        assert_eq!(h.feed(b"00pnone 1 YQ== - Yg==\n", true), vec![init("none", "1", "a", "b")]);
        let mut h = hook();
        assert_eq!(h.feed(b"\x1bP2", true), vec![]);
        assert_eq!(h.feed(b"x", true), vec![s(b"\x1bP2x")], "a false start goes to the screen whole");
        let mut h = hook();
        assert_eq!(h.feed(b"\x1bP2000pnone 1 YQ==", true), vec![]);
        assert_eq!(h.feed(b" - Yg==", true), vec![], "the init line waits for its newline");
        assert_eq!(h.feed(b"\n", true), vec![init("none", "1", "a", "b")]);
        assert_eq!(h.feed(b"\x1b]135;:begin 1\x1b", true), vec![]);
        assert_eq!(h.feed(b"\\", true), vec![begin("1")]);
        assert_eq!(h.feed(b"\x1b]135;:first\nsec", true), vec![]);
        assert_eq!(h.feed(b"ond\x1b", true), vec![]);
        assert_eq!(h.feed(b"\\", true), vec![line("first\nsecond")]);
        assert_eq!(h.feed(b"\x1b]135;:end 1 0 r\x1b\\\x1b]135;:unh", true), vec![end("1", 0, "r")]);
        assert_eq!(h.feed(b"ook\x1b\\\x1bP20", true), vec![ssh(Token::Unhook("D".into()))]);
        assert_eq!(h.feed(b"0", true), vec![]);
        assert_eq!(h.feed(b"1", true), vec![s(b"\x1bP2001")], "after the unhook the finder runs again");
    }

    #[test]
    fn init_rules_follow_iterm2() {
        let got = parse_init("t u YmE= x y - c3M=", "D").unwrap();
        assert_eq!(got, Init { token: "t".into(), unique_id: "u".into(), bool_args: "ba".into(), sshargs: "ss".into(), dcs_id: "D".into() });
        assert_eq!(parse_init("t u -", "D"), None, "fewer than 5 words with the id");
        assert_eq!(parse_init("t u YmE= c3M=", "D"), None, "no separator");
        assert_eq!(parse_init("t u Y*E= - c3M=", "D"), None, "bad boolean args");
        assert_eq!(parse_init("t u YmE= - c3M", "D"), None, "bad ssh args");
        assert_eq!(parse_init("t u YmE= -", "D").unwrap().sshargs, "", "the id counts as a word");
        assert_eq!(parse_init("none 1 YmE= - c3M=", "D").unwrap().token, "none");
        let mut h = hook();
        assert_eq!(h.feed(b"\x1bP2000p\xff\xfe - Yg==\nls", true), vec![s(b"\nls")], "a non-UTF-8 line is dropped, silently");
        assert!(!h.active());
        let mut h = hook();
        assert_eq!(h.feed(b"\x1bP2000pbad\nls\r\n", true), vec![s(b"\nls\r\n")], "a rejected line unhooks, silently");
        assert!(!h.active());
    }

    #[test]
    fn osc_reader_follows_iterm2() {
        assert_eq!(hooked().feed(b"\x1b]135;:begin 7\x1b\\", true), vec![begin("7")]);
        assert_eq!(hooked().feed(b"\x1b]135;junk:begin 7\x1b\\", true), vec![begin("7")], "text before the colon is ignored");
        let mut h = hooked();
        assert_eq!(h.feed(b"\x1b]135;begin 7\x1b\\", true), vec![lost()], "no colon: an empty payload unhooks");
        assert!(!h.active());
        assert_eq!(hooked().feed(b"\x1b]135;:begin 7\x07\x1b\\", true), vec![begin("7\u{7}")], "BEL does not end an OSC");
        assert_eq!(hooked().feed(b"\x1b]135;:beg\x1b]135;:begin 9\x1b\\", true), vec![begin("9")], "an interrupted OSC restarts");
        let mut h = hooked();
        assert_eq!(h.feed(b"\n\x1b[31mjunk\x1b]7;:x\x1b\\\x1b]135;:begin 1\x1b\\", true), vec![begin("1")], "ground drops garbage");
        assert!(h.active());
    }

    #[test]
    fn body_follows_iterm2() {
        let mut h = in_body();
        assert_eq!(h.feed(b"\x1b]135;:a\nb\x1b\\", true), vec![line("a\nb")]);
        assert_eq!(h.feed(b"\x1b]135;:end 2 0 r\x1b\\", true), vec![line("end 2 0 r")], "another id is a line");
        assert_eq!(h.feed(b"\x1b]134;:end 1 0 r\x1b\\", true), vec![end("1", 0, "r")]);
        assert_eq!(h.feed(b"\x1b]135;:begin 2\x1b\\", true), vec![begin("2")], "ground again");
        let mut h = in_body();
        assert_eq!(h.feed(b"oops", true), vec![lost(), s(b"oops")]);
        assert!(!h.active());
        let mut h = in_body();
        assert_eq!(h.feed(b"\x1b]7;:x\x1b\\", true), vec![lost(), s(b"\x1b]7;:x\x1b\\")], "another OSC is output");
        assert!(!h.active());
    }

    #[test]
    fn end_rules_follow_iterm2() {
        assert_eq!(parse_end("1 0 r"), Some(("1".into(), 0, "r".into())));
        assert_eq!(parse_end("1 r 0"), Some(("1".into(), 0, "0".into())), "the python bootstrap's swapped fields");
        assert_eq!(parse_end("1 07 r"), Some(("1".into(), 7, "r".into())));
        assert_eq!(parse_end("1 7x r"), Some(("1".into(), 7, "r".into())));
        assert_eq!(parse_end("1 256 r"), None);
        assert_eq!(parse_end("1 99999999999999999999999 r"), None);
        assert_eq!(parse_end("1 0"), None);
        let mut h = in_body();
        assert_eq!(h.feed(b"\x1b]135;:end 1 256 r\x1b\\", true), vec![]);
        assert_eq!(h.feed(b"\x1b]135;:begin 2\x1b\\", true), vec![begin("2")], "a dropped end still returns to ground");
    }

    #[test]
    fn unhook_follows_iterm2() {
        let mut h = hooked();
        assert_eq!(h.feed(b"\x1b]135;:unhook\x1b\\$ ", true), vec![ssh(Token::Unhook("D".into())), s(b"$ ")]);
        assert!(!h.active());
        let mut h = hooked();
        assert_eq!(h.feed(b"\x1b]135;:what\x1b\\x", true), vec![lost(), s(b"x")], "an unknown word unhooks");
        assert!(!h.active());
        let mut h = hooked();
        let out = h.feed(b"\x1b]135;:unhook\x1b\\x\x1bP2000pnone 1 YQ== - Yg==\n", true);
        assert_eq!(out, vec![ssh(Token::Unhook("D".into())), s(b"x"), init("none", "1", "a", "b")]);
        assert!(h.active());
        let mut h = in_body();
        h.unhook();
        assert!(!h.active());
        assert_eq!(h.feed(b"\x1b]135;:end 1 0 r\x1b\\$ ", true), vec![s(b"\x1b]135;:end 1 0 r\x1b\\$ ")]);
    }

    #[test]
    fn framer_ground_follows_iterm2() {
        assert_eq!(hooked().feed(b"\x1b]134;:begin 5\x1b\\", true), vec![begin("5")]);
        let mut h = hooked();
        assert_eq!(h.feed(b"\x1b]134;:%ping\x1b\\", true), vec![]);
        assert!(h.active(), "an unknown notification is ignored");
        let mut h = hooked();
        assert_eq!(h.feed(b"\x1b]134;:nonsense\x1b\\z", true), vec![lost(), s(b"z")]);
        assert!(!h.active());
    }

    #[test]
    fn payloads_decode_as_utf8() {
        assert_eq!(in_body().feed(b"\x1b]135;:caf\xc3\xa9\x1b\\", true), vec![line("caf\u{e9}")]);
        assert_eq!(in_body().feed(b"\x1b]135;:caf\xff\x1b\\", true), vec![line("caf\u{fffd}")]);
        // A character split across reads is whole.
        let mut h = in_body();
        assert_eq!(h.feed(b"\x1b]135;:caf\xc3", true), vec![]);
        assert_eq!(h.feed(b"\xa9\x1b\\", true), vec![line("caf\u{e9}")]);
    }

    /// Feeds `bytes` in chunks of `size` and returns what came out, screen output joined.
    fn trickle(h: &mut Hook, bytes: &[u8], size: usize) -> Vec<Out> {
        let mut out = Vec::new();
        for chunk in bytes.chunks(size) {
            for o in h.feed(chunk, true) {
                match o {
                    Out::Screen(b) => screen(&mut out, &b),
                    o => out.push(o),
                }
            }
        }
        out
    }

    #[test]
    fn held_input_is_capped() {
        use crate::conductor_parser::MAX_HELD;
        let flood = vec![b'a'; MAX_HELD];
        // An init line that never ends: everything after the start comes back as output.
        let mut h = hook();
        assert_eq!(h.feed(START, true), vec![]);
        assert_eq!(trickle(&mut h, &flood, 4096), vec![], "up to the cap it waits");
        assert!(h.active());
        assert_eq!(h.feed(b"a", true), vec![s(&vec![b'a'; MAX_HELD + 1])], "an init line over the cap is not a protocol error");
        assert!(!h.active());
        let mut h = hook();
        assert_eq!(h.feed(b"\x1bP2000p", true), vec![]);
        let out = trickle(&mut h, &[&flood[..], b"a"].concat(), 4095);
        assert_eq!(out, vec![s(&[&flood[..], b"a"].concat())]);
        assert!(!h.active());
        assert_eq!(h.feed(b"\nls", true), vec![s(b"\nls")], "the newline after it is output too");
        // A line that ends inside the read that passes the cap is a line (here a rejected one).
        let mut h = hook();
        assert_eq!(h.feed(START, true), vec![]);
        assert_eq!(trickle(&mut h, &[&flood[..], b"a\nls"].concat(), MAX_HELD), vec![s(b"\nls")]);
        // An OSC that never ends, in ground and in a reply.
        for mut h in [hooked(), in_body()] {
            let osc = [&b"\x1b]135;:"[..], &flood[..]].concat();
            let out = trickle(&mut h, &osc, 4096);
            assert_eq!(out, vec![lost(), s(&osc)]);
            assert!(!h.active());
            assert_eq!(h.feed(b"$ ", true), vec![s(b"$ ")]);
        }
        // A whole stream bigger than the cap in one read is parsed, not cut.
        let big = [&b"\x1b]135;:"[..], &flood[..], b"b\x1b\\"].concat();
        let mut h = in_body();
        assert_eq!(h.feed(&big, true), vec![line(&format!("{}b", "a".repeat(MAX_HELD)))]);
        assert!(h.active());
    }

    #[test]
    fn scans_resume_at_every_split() {
        let stream: &[u8] = b"x\x1bP2000pnone 1 YQ== - Yg==\n\x1b[1mj\x1b]7;:q\x1b\\\x1b]135;:beg\x1b]135;:begin 1\x1b\\\x1b]135;:a\x1b\\\x1b]135;:caf\xc3\xa9\nz\x1b\\\x1b]134;:end 1 0 r\x1b\\zz\x1b[0m\x1b]135;:unhook\x1b\\$ ";
        let whole = trickle(&mut hook(), stream, stream.len());
        for k in 0..=stream.len() {
            let mut h = hook();
            let mut out = trickle(&mut h, &stream[..k], stream.len().max(1));
            for o in trickle(&mut h, &stream[k..], stream.len().max(1)) {
                match o {
                    Out::Screen(b) => screen(&mut out, &b),
                    o => out.push(o),
                }
            }
            assert_eq!(out, whole, "split at {k}");
        }
        for size in 1..8 {
            assert_eq!(trickle(&mut hook(), stream, size), whole, "chunks of {size}");
        }
        assert_eq!(tokens(&whole).last(), Some(&&Token::Unhook("D".into())));
    }

    /// Feeds a recording in chunks, joining screen output across reads.
    fn run(bytes: &[u8], size: usize) -> Vec<Out> {
        let mut h = hook();
        let mut out = Vec::new();
        for chunk in bytes.chunks(size) {
            for o in h.feed(chunk, true) {
                match o {
                    Out::Screen(b) => screen(&mut out, &b),
                    o => out.push(o),
                }
            }
        }
        out
    }

    fn tokens(out: &[Out]) -> Vec<&Token> {
        out.iter().filter_map(|o| if let Out::Ssh(t, _) = o { Some(t) } else { None }).collect()
    }

    fn lines(out: &[Out]) -> Vec<&str> {
        tokens(out).into_iter().filter_map(|t| if let Token::Line(l) = t { Some(l.as_str()) } else { None }).collect()
    }

    #[test]
    fn recordings_parse() {
        let mut all = Vec::new();
        for name in ["level1-nopython", "python36", "python312", "quirks"] {
            let bytes = std::fs::read(format!("tests/fixtures/ssh/{name}.bin")).unwrap();
            let whole = run(&bytes, bytes.len());
            for size in [1, 2, 7, 64] {
                assert_eq!(run(&bytes, size), whole, "{name} in chunks of {size}");
            }
            all.push(whole);
        }
        // level1-nopython: getshell, setenv, write, cd, pythonversion, exec_login_shell.
        let out = &all[0];
        let t = tokens(out);
        assert_eq!(
            t[0],
            &Token::Init(Init {
                token: "none".into(),
                unique_id: "12345".into(),
                bool_args: "46AaCfGgKkMNnqsTtVvXxYy".into(),
                sshargs: "example.com".into(),
                dcs_id: "D".into(),
            })
        );
        // Six commands, each a begin and an end with the same id.
        let mut open = None;
        let mut pairs = 0;
        for token in &t[1..] {
            match token {
                Token::Begin(id) => open = Some(id),
                Token::End { id, status: 0, kind } if Some(id) == open && kind == "r" => pairs += 1,
                _ => {}
            }
        }
        assert_eq!(pairs, 6);
        assert_eq!(t.iter().filter(|t| matches!(t, Token::Begin(_))).count(), 6);
        assert!(matches!(t[1], Token::Begin(_)));
        // With no getent, id, python or perl, conductor.sh calls its undefined using_passwd
        // and the shell's complaint lands inside getshell's reply, before the shell.
        let getshell: Vec<&str> = lines(out)[0].split('\n').collect();
        assert!(getshell[0].ends_with("using_passwd: not found"), "{getshell:?}");
        assert_eq!(getshell[1..], ["/bin/sh", "/home/user", ""]);
        assert!(matches!(t[2], Token::Line(_)) && matches!(t[3], Token::End { .. }));
        assert_eq!(t[t.len() - 1], &Token::Unhook("D".into()));
        assert!(matches!(out.last(), Some(Out::Screen(b)) if String::from_utf8_lossy(b).contains("hi\r\n")));
        assert!(lines(&all[1]).iter().any(|l| l.starts_with("Python 3.6.9")));
        let t = tokens(&all[2]);
        assert!(lines(&all[2]).iter().any(|l| l.starts_with("Python 3.12.1")));
        assert!(matches!(t[t.len() - 2..], [Token::Begin(_), Token::End { .. }]), "ends with the quit pair");
        let t = tokens(&all[3]);
        assert!(lines(&all[3]).contains(&"bad command nosuch"));
        let ends: Vec<u8> = t.iter().filter_map(|t| if let Token::End { status, .. } = t { Some(*status) } else { None }).collect();
        assert_eq!(ends, [0, 0, 0, 0], "every status is 0 (iTerm2 bug B1)");
    }

    fn lost() -> Out {
        ssh(Token::Error(LOST_OUTPUT.into()))
    }

    #[test]
    fn a_silent_unhook_is_an_error() {
        use crate::ssh_fixtures::osc134;
        use crate::conductor_parser::MAX_HELD;
        // Garbage in ground, and an unknown OSC 134 word.
        let mut h = hooked();
        assert_eq!(h.feed(&[osc134("nonsense"), b"z".to_vec()].concat(), true), vec![lost(), s(b"z")]);
        assert!(!h.active());
        let mut h = hooked();
        assert_eq!(h.feed(&[osc134("%output 1 x -1 0"), b"z".to_vec()].concat(), true), vec![lost(), s(b"z")]);
        // The 1 MiB cap.
        let mut h = hooked();
        let osc = [&b"\x1b]134;:"[..], &vec![b'a'; MAX_HELD][..]].concat();
        let out = trickle(&mut h, &osc, 4096);
        assert_eq!(out, vec![lost(), s(&osc)]);
        assert!(!h.active());
        // A reply cut short by output that is not an OSC.
        let mut h = in_body();
        assert_eq!(h.feed(b"oops", true), vec![lost(), s(b"oops")]);
        // A rejected init line has no conductor of its own to fail (see
        // `a_bad_init_leaves_the_conductor_alone`).
        assert_eq!(hook().feed(b"\x1bP2000pbad\nls", true), vec![s(b"\nls")]);
        // A real unhook, and a parser error that already says why, add nothing.
        assert_eq!(hooked().feed(&[osc135("unhook"), b"$ ".to_vec()].concat(), true), vec![ssh(Token::Unhook("D".into())), s(b"$ ")]);
        let long = "7".repeat(crate::conductor_parser::MAX_ID + 1);
        let out = hooked().feed(&osc134(&format!("begin {long}")), true);
        assert_eq!(out, vec![ssh(Token::Error(crate::conductor_parser::ID_TOO_LONG.into()))]);
        // Byte by byte, once.
        let mut h = hooked();
        let out = trickle(&mut h, &[osc134("nonsense"), b"z".to_vec()].concat(), 1);
        assert_eq!(out, vec![lost(), s(b"z")]);
    }

    /// Ordinary output (a cat'd file) holding a broken `DCS 2000p` never fails the conductor
    /// the pane already has: the parser that unhooked never produced an `Init`, so it owns
    /// nothing to fail (iTerm2 only logs a rejected init line).
    #[test]
    fn a_bad_init_leaves_the_conductor_alone() {
        let silent_bad: [&[u8]; 2] = [b"\x1bP2000pbad\nls", b"\x1bP2000p\xff\xfe - Yg==\nls"];
        for bytes in silent_bad {
            // After a level 1 conductor let go, and while a nested hook is being read.
            let mut h = hooked();
            assert_eq!(h.feed(&osc135("unhook"), true), vec![ssh(Token::Unhook("D".into()))]);
            let out = h.feed(bytes, true);
            assert!(out.iter().all(|o| matches!(o, Out::Screen(_))), "{out:?}");
            assert!(!h.active());
            let mut h = hooked();
            let nested = crate::ssh_fixtures::output("1", 9, -1, 0, bytes);
            let out = h.feed(&nested, true);
            assert!(out.iter().all(|o| !matches!(o, Out::Ssh(Token::Error(_), _))), "{out:?}");
            assert!(h.active(), "the parent stays hooked");
            // Split at every byte, the same.
            let mut h = hook();
            let out = trickle(&mut h, bytes, 1);
            assert!(out.iter().all(|o| matches!(o, Out::Screen(_))), "{out:?}");
        }
        // Valid-shape hook with undecodable args emits InitFailed without failing any parent (`e6e13ee0b`).
        let bad_args = b"\x1bP2000pnone 1 Y*== - Yg==\nls";
        let mut h = hook();
        let out = h.feed(bad_args, true);
        assert!(out.iter().any(|o| matches!(o, Out::Ssh(Token::InitFailed { unique_id, .. }, 0) if unique_id == "1")));
        assert!(out.iter().all(|o| !matches!(o, Out::Ssh(Token::Error(_), _))));
        assert!(!h.active());
        // A parser that got past its init line still says so.
        let mut h = hooked();
        assert_eq!(h.feed(b"\x1b]135;:what\x1b\\", true), vec![lost()]);
    }

    fn osc135(p: &str) -> Vec<u8> {
        crate::ssh_fixtures::osc135(p)
    }

    fn side(text: &str, pid: i32, channel: i32, depth: i32) -> Out {
        Out::Side { text: text.into(), pid, channel, depth }
    }

    fn raw(b: &[u8]) -> Out {
        Out::Raw(b.to_vec())
    }

    #[test]
    fn nested_reparse_follows_iterm2() {
        use crate::ssh_fixtures::{autopoll, dcs_hook, notif, output, pre_reply, terminate};
        let mut h = hooked();
        // Depth 0 channel -1: the screen, and the same bytes for the coprocess.
        assert_eq!(h.feed(&output("1", 4242, -1, 0, b"hi\r\n"), true), vec![s(b"hi\r\n"), raw(b"hi\r\n")]);
        // A side channel never reaches the screen or the coprocess.
        assert_eq!(h.feed(&output("2", 4242, 1, 0, b"x\n"), true), vec![side("x\n", 4242, 1, 0)], "a job's pieces of one read are one");
        // A second ssh inside: the child's meta tokens carry the child's depth.
        let mut h = hooked();
        let inner = [dcs_hook("", "u", "YQ==", "Yg=="), pre_reply("1.1", &["zsh"])].concat();
        let got = h.feed(&output("3", 4242, -1, 0, &inner), true);
        let up = |t: Token| Out::Ssh(t, 1);
        assert_eq!(
            got,
            vec![
                up(Token::Init(Init { token: "none".into(), unique_id: "u".into(), bool_args: "a".into(), sshargs: "b".into(), dcs_id: "D".into() })),
                up(Token::Begin("1.1".into())),
                up(Token::Line("zsh".into())),
                up(Token::End { id: "1.1".into(), status: 0, kind: "r".into() }),
                raw(&inner),
            ]
        );
        assert_eq!(h.child_pids(), [4242]);
        // %terminate drops that pid's parser: what follows starts clean.
        assert_eq!(h.feed(&terminate(4242, 0), true), vec![ssh(Token::Terminate { pid: 4242, rc: 0 })]);
        assert_eq!(h.child_pids(), Vec::<i32>::new());
        assert_eq!(h.feed(&output("4", 4242, -1, 0, b"z"), true), vec![s(b"z"), raw(b"z")], "a fresh child, not the hooked one");
        // A side channel reduces per pid, with state across reads.
        let mut h = hooked();
        assert_eq!(h.feed(&output("5", 7, 1, 0, b"a\x1b["), true), vec![side("a", 7, 1, 0)]);
        assert_eq!(h.feed(&output("6", 7, 1, 0, b"1mb"), true), vec![side("b", 7, 1, 0)]);
        // A job's channel 1 comes as one piece per read, not one per newline; autopoll and notif
        // keep every piece (autopoll ends only on a piece that is exactly "EOF").
        let mut h = hooked();
        assert_eq!(h.feed(&output("5a", 8, 1, 0, b"a\r\nb\nc\n\n"), true), vec![side("a\r\nb\nc\n\n", 8, 1, 0)]);
        assert_eq!(h.feed(&output("5b", 8, 2, 0, b"e\nf"), true), vec![side("e", 8, 2, 0), side("\n", 8, 2, 0), side("f", 8, 2, 0)], "stderr completes a job per piece");
        let mut h = hooked();
        // A child's screen bytes of a side channel are reduced, its tokens dropped.
        assert_eq!(h.feed(&output("7", 7, 1, 0, &pre_reply("9", &["q"])), true), vec![]);
        // Autopoll and notif leave no child and keep no state.
        let mut h = hooked();
        let got = h.feed(&autopoll("8", "r\n"), true);
        let text: String = got.iter().map(|o| if let Out::Side { text, pid, channel, depth } = o { assert_eq!((*pid, *channel, *depth), (crate::conductor_parser::AUTOPOLL_PID, 1, 0)); text.as_str() } else { panic!("{o:?}") }).collect();
        assert_eq!(text, "r\n\nEOF\n");
        assert_eq!(got.iter().filter(|o| matches!(o, Out::Side { text, .. } if text == "EOF")).count(), 1, "EOF is a piece of its own");
        assert_eq!(h.child_pids(), Vec::<i32>::new());
        let got = h.feed(&notif("%notif tty -echo"), true);
        assert!(got.iter().all(|o| matches!(o, Out::Side { pid, channel: 1, depth: 0, .. } if *pid == crate::conductor_parser::NOTIF_PID)), "{got:?}");
        assert_eq!(h.child_pids(), Vec::<i32>::new());
        // The unhook at depth 0 drops every child.
        let mut h = hooked();
        h.feed(&output("9", 1, -1, 0, b"a"), true);
        h.feed(&output("10", 2, 1, 0, b"b"), true);
        assert_eq!(h.child_pids(), [1, 2]);
        assert_eq!(h.feed(&osc135("unhook"), true), vec![ssh(Token::Unhook("D".into()))]);
        assert_eq!(h.child_pids(), Vec::<i32>::new());
        let mut h = hooked();
        h.feed(&output("11", 3, -1, 0, b"a"), true);
        h.unhook();
        assert_eq!(h.child_pids(), Vec::<i32>::new(), "a forced unhook too");
    }

    #[test]
    fn a_child_can_nest_again() {
        use crate::ssh_fixtures::{dcs_hook, output, pre_reply};
        let mut h = hooked();
        let innermost = [dcs_hook("", "v", "YQ==", "Yg=="), pre_reply("2.1", &["sh"])].concat();
        let middle = [dcs_hook("", "u", "YQ==", "Yg=="), output("3", 9, -1, 1, &innermost)].concat();
        let got = h.feed(&output("4", 8, -1, 0, &middle), true);
        let depths: Vec<i32> = got.iter().filter_map(|o| if let Out::Ssh(_, d) = o { Some(*d) } else { None }).collect();
        assert_eq!(depths, [1, 2, 2, 2, 2], "each level's meta tokens carry its own depth");
    }

    #[test]
    fn children_are_capped() {
        use crate::ssh_fixtures::output;
        let mut h = hooked();
        let mut errors = 0;
        for pid in 1..=300 {
            for o in h.feed(&output(&pid.to_string(), pid, -1, 0, b"x"), true) {
                if o == ssh(Token::Error(TOO_MANY_PROCESSES.into())) {
                    errors += 1;
                    assert_eq!(pid, MAX_CHILDREN as i32 + 1, "the first pid past the cap");
                }
            }
            if !h.active() {
                break;
            }
        }
        assert_eq!(errors, 1);
        assert!(!h.active(), "past the cap the parser lets go");
        assert_eq!(h.child_pids(), Vec::<i32>::new());
        // Pids that come and go never reach it.
        let mut h = hooked();
        for pid in 1..=1000 {
            h.feed(&output("1", pid, -1, 0, b"x"), true);
            h.feed(&crate::ssh_fixtures::terminate(pid, 0), true);
        }
        assert!(h.active());
        // Autopoll blocks make no children either.
        for _ in 0..1000 {
            h.feed(&crate::ssh_fixtures::autopoll("2", "r\n"), true);
        }
        assert_eq!(h.child_pids(), Vec::<i32>::new());
    }

    fn init_and_reply() -> Vec<u8> {
        use crate::ssh_fixtures::{dcs_hook, pre_reply};
        [dcs_hook("", "v", "YQ==", "Yg=="), pre_reply("1.1", &["sh"])].concat()
    }

    fn depths(outs: &[Out]) -> Vec<i32> {
        outs.iter().filter_map(|o| if let Out::Ssh(_, d) = o { Some(*d) } else { None }).collect()
    }

    #[test]
    fn nesting_depth_is_bounded() {
        use crate::ssh_fixtures::{dcs_hook, output};
        // One block that nests a DCS 2000p and an %output twenty levels deep (a cat'd file).
        let mut h = hooked();
        let mut inner = init_and_reply();
        for i in 0..19 {
            inner = [dcs_hook("", "v", "YQ==", "Yg=="), output(&i.to_string(), 5, -1, 0, &inner)].concat();
        }
        let got = h.feed(&output("o", 5, -1, 0, &inner), true);
        let d = depths(&got);
        assert!(!d.is_empty() && d.iter().all(|d| *d <= MAX_DEPTH), "{d:?}");
        assert_eq!(got.iter().filter(|o| matches!(o, Out::Ssh(Token::Init(_), _))).count(), MAX_DEPTH as usize, "one conductor per allowed level");
        // What is past the cap is plain output, and the depth 0 parser keeps working.
        assert!(got.iter().any(|o| matches!(o, Out::Screen(_))));
        assert!(h.active());
        assert_eq!(h.feed(&output("z", 4242, -1, 0, b"ok"), true), vec![s(b"ok"), raw(b"ok")]);
        // A hook past the cap does not even hold the start of a DCS 2000p back.
        let mut deep = Hook::with_depth(MAX_DEPTH + 1);
        assert_eq!(deep.feed(b"a\x1bP20", true), vec![s(b"a\x1bP20")]);
        assert_eq!(deep.feed(b"00pnone u YQ== - Yg==\n", true), vec![s(b"00pnone u YQ== - Yg==\n")]);
        assert!(!deep.active());
    }

    #[test]
    fn children_are_capped_per_depth() {
        use crate::ssh_fixtures::{dcs_hook, output};
        // Pid 5's parser (depth 1) is sent 300 processes of its own.
        let mut h = hooked();
        let mut errors = error_depths(&h.feed(&output("r", 5, -1, 0, &dcs_hook("", "v", "YQ==", "Yg==")), true));
        for q in 1..=300 {
            errors.extend(error_depths(&h.feed(&output("r", 5, -1, 0, &output("q", q, -1, 1, b"x")), true)));
            assert!(h.children_at(1) <= MAX_CHILDREN, "{}", h.children_at(1));
        }
        assert_eq!(errors, [1], "the depth 1 parser, at its 257th process");
        assert!(h.active(), "the depth 0 parser is not the one that failed");
        assert_eq!((h.children_at(0), h.children_at(1)), (1, 0), "its children went with it");
        // Children given back leave room again.
        let mut h = hooked();
        for pid in 1..=200 {
            h.feed(&output("1", pid, -1, 0, b"x"), true);
        }
        assert_eq!(h.tree_children(), 200);
        h.unhook();
        assert_eq!(h.tree_children(), 0);
    }

    #[test]
    fn pending_bytes_are_capped_per_depth() {
        use crate::ssh_fixtures::{dcs_hook, osc134, output};
        // Twenty children of pid 5's parser each hold 900,000 bytes of an unfinished init line.
        let mut h = hooked();
        let mut errors = error_depths(&h.feed(&output("r", 5, -1, 0, &dcs_hook("", "v", "YQ==", "Yg==")), true));
        let long = [START, &vec![b'a'; 900_000][..]].concat();
        for q in 1..=20 {
            errors.extend(error_depths(&h.feed(&output("r", 5, -1, 0, &output("q", q, -1, 1, &long)), true)));
            assert!(h.pending_at(2) <= MAX_PENDING, "{}", h.pending_at(2));
        }
        assert_eq!(errors, Vec::<i32>::new(), "they own no conductor: refused without a word");
        assert_eq!(h.pending_at(2), 18 * 900_000, "the 19th and the 20th were refused");
        // The depth's owner asking past it is refused with an error at its depth.
        let mut inner = dcs_hook("", "w", "YQ==", "Yg==");
        inner.extend(osc134("%output x 9 1 2"));
        inner.extend(vec![b'b'; 900_000]);
        let got = h.feed(&output("r", 5, -1, 0, &output("q", 30, -1, 1, &inner)), true);
        assert_eq!(error_depths(&got), [2]);
        assert!(!h.owned(2) && h.owned(1) && h.active());
        h.unhook();
        assert_eq!(h.tree_pending(), 0, "given back");
    }

    #[test]
    fn let_go_owner_leaves_the_parents_hooked() {
        use crate::ssh_fixtures::{dcs_hook, output};
        let build = || {
            let mut h = hooked();
            let middle = [dcs_hook("", "u", "YQ==", "Yg=="), output("3", 9, -1, 1, &init_and_reply())].concat();
            assert_eq!(depths(&h.feed(&output("4", 8, -1, 0, &middle), true)), [1, 2, 2, 2, 2]);
            h
        };
        // Depth 2 goes: the depth 1 parser still reads its %output, into a fresh child that
        // may hook again.
        let mut h = build();
        assert_eq!(h.tree_children(), 2);
        assert!(!h.let_go_owner(3), "nothing owns depth 3");
        assert!(h.let_go_owner(2));
        assert_eq!((h.tree_children(), h.child_pids(), h.active(), h.owned(2)), (2, vec![8], true, false));
        let got = h.feed(&output("5", 8, -1, 0, &output("6", 9, -1, 1, b"zz")), true);
        assert_eq!(got, vec![s(b"zz"), raw(&output("6", 9, -1, 1, b"zz"))], "depth 1 still parses, its child shows plain output");
        assert_eq!(depths(&h.feed(&output("7", 8, -1, 0, &output("8", 9, -1, 1, &init_and_reply())), true)), [2, 2, 2, 2]);
        // Depth 1 goes: the depth 0 parser reads on, and the other processes stay.
        let mut h = build();
        h.feed(&output("9", 12, 1, 0, b"side"), true);
        assert!(h.let_go_owner(1));
        assert_eq!((h.tree_children(), h.child_pids(), h.active(), h.owned(1), h.owned(2)), (2, vec![8, 12], true, false, false));
        // Depth 0 is the whole hook.
        let mut h = build();
        assert!(h.let_go_owner(0));
        assert_eq!((h.tree_children(), h.active()), (0, false));
    }

    #[test]
    fn a_refused_depth_drops_the_rest_of_its_batch() {
        let mut b = Batch::default();
        let side = |depth| Out::Side { text: "x".into(), pid: 1, channel: 1, depth };
        let uh = || Token::Unhook("D".into());
        assert!(!b.drops(&Out::Ssh(uh(), 3)));
        b.hooked(1, true);
        assert!(!b.drops(&Out::Ssh(uh(), 3)));
        b.hooked(2, false);
        assert!(b.drops(&Out::Ssh(Token::Line("l".into()), 2)) && b.drops(&Out::Ssh(uh(), 3)) && b.drops(&side(2)));
        assert!(!b.drops(&Out::Ssh(Token::Line("l".into()), 1)) && !b.drops(&side(1)), "shallower ones go on");
        assert!(!b.drops(&s(b"x")) && !b.drops(&raw(b"x")), "output is output");
        b.hooked(1, false);
        assert!(b.drops(&Out::Ssh(uh(), 1)), "the shallowest refusal counts");
        b.hooked(0, true);
        assert!(!b.drops(&Out::Ssh(uh(), 1)), "a new conductor above: nothing of the refused follows");
    }

    /// The depth of every error in `outs`, in order.
    fn error_depths(outs: &[Out]) -> Vec<i32> {
        outs.iter().filter_map(|o| if let Out::Ssh(Token::Error(_), d) = o { Some(*d) } else { None }).collect()
    }

    #[test]
    fn deep_children_never_starve_a_shallower_hook() {
        use crate::ssh_fixtures::{autopoll, dcs_hook, output};
        // Pid 5's parser (depth 1) follows 255 processes of its own: with the root's child for
        // pid 5, 256 hooks below the root.
        let mut h = hooked();
        let mut block = dcs_hook("", "v", "YQ==", "Yg==");
        for q in 1..=255 {
            block.extend(output("q", q, -1, 1, b"x"));
        }
        assert_eq!(error_depths(&h.feed(&output("r", 5, -1, 0, &block), true)), Vec::<i32>::new());
        // The root still makes its autopoll child each second, and a child for a new pid.
        for i in 0..3 {
            assert_eq!(error_depths(&h.feed(&autopoll("a", "r\n"), true)), Vec::<i32>::new(), "autopoll {i}");
            assert_eq!(error_depths(&h.feed(&output("n", 1000 + i, -1, 0, b"z"), true)), Vec::<i32>::new(), "pid {i}");
        }
        assert!(h.active(), "depth 0 keeps framing");
        // Pid 5's parser asks for more than its depth holds: it alone is refused, once.
        let mut errors = Vec::new();
        for q in 256..=300 {
            errors.extend(error_depths(&h.feed(&output("r", 5, -1, 0, &output("q", q, -1, 1, b"x")), true)));
        }
        assert_eq!(errors, [1], "the depth 1 hook that asked");
        assert!(h.active());
        assert_eq!(error_depths(&h.feed(&autopoll("a", "r\n"), true)), Vec::<i32>::new());
        assert_eq!(h.feed(&output("z", 4242, -1, 0, b"ok"), true), vec![s(b"ok"), raw(b"ok")], "the root still parses");
    }

    #[test]
    fn deep_pending_never_starves_a_shallower_hook() {
        use crate::ssh_fixtures::{dcs_hook, osc134, output};
        // Pid 5's parser (depth 1) has 16 children, each holding 1,000,000 bytes of an
        // unfinished init line (under the parser's own 1 MiB cap): 16,000,000 at depth 2.
        let mut h = hooked();
        let mut errors = error_depths(&h.feed(&output("r", 5, -1, 0, &dcs_hook("", "v", "YQ==", "Yg==")), true));
        let long = [START, &vec![b'a'; 1_000_000][..]].concat();
        for q in 1..=16 {
            errors.extend(error_depths(&h.feed(&output("r", 5, -1, 0, &output("q", q, -1, 1, &long)), true)));
        }
        assert_eq!(errors, Vec::<i32>::new());
        // The root holds a block of its own unfinished: it is not refused, and finishes it.
        let mut open = osc134("%output x 9 -1 0");
        open.extend(vec![b'b'; 900_000]);
        assert_eq!(error_depths(&h.feed(&open, true)), Vec::<i32>::new(), "depth 0 is not refused");
        assert!(h.active(), "depth 0 keeps framing");
        let got = h.feed(&osc134("%end x"), true);
        assert_eq!(got.first(), Some(&s(&vec![b'b'; 900_000])));
        // Pid 5's parser holds a block unfinished too: depth 2 being full does not refuse it.
        let mut inner = osc134("%output w 8 1 1");
        inner.extend(vec![b'c'; 500_000]);
        assert_eq!(error_depths(&h.feed(&output("y", 5, -1, 0, &inner), true)), Vec::<i32>::new(), "depth 1 is not refused");
        assert_eq!(error_depths(&h.feed(&output("y", 5, -1, 0, &osc134("%end w")), true)), Vec::<i32>::new());
        // A 17th unfinished init line at depth 2 is refused; it owns no conductor, so no error.
        let got = h.feed(&output("r", 5, -1, 0, &output("q", 17, -1, 1, &long)), true);
        assert_eq!(error_depths(&got), Vec::<i32>::new());
        assert!(h.tree_pending() <= 2 * MAX_PENDING, "{}", h.tree_pending());
        assert!(h.active());
    }

    #[test]
    fn one_hook_per_depth_owns_a_conductor() {
        use crate::ssh_fixtures::output;
        let mut h = hooked();
        assert_eq!(depths(&h.feed(&output("a", 5, -1, 0, &init_and_reply()), true)), [1, 1, 1, 1]);
        // Another process's DCS 2000p at the same depth hooks nothing and says nothing.
        let got = h.feed(&output("b", 6, -1, 0, &init_and_reply()), true);
        assert_eq!(got, vec![raw(&init_and_reply())], "only the coprocess copy");
        // Nor when it tries again.
        assert_eq!(depths(&h.feed(&output("c", 6, -1, 0, &init_and_reply()), true)), Vec::<i32>::new());
        // Once pid 5 unhooks, the depth is free.
        assert_eq!(h.feed(&output("d", 5, -1, 0, &osc135("unhook")), true), vec![Out::Ssh(Token::Unhook("D".into()), 1), raw(&osc135("unhook"))]);
        assert_eq!(depths(&h.feed(&output("e", 6, -1, 0, &init_and_reply()), true)), [1, 1, 1, 1]);
        // A side channel's hook never takes a depth from the one that frames.
        let mut h = hooked();
        assert_eq!(h.feed(&output("f", 7, 1, 0, &init_and_reply()), true), vec![]);
        assert_eq!(depths(&h.feed(&output("g", 5, -1, 0, &init_and_reply()), true)), [1, 1, 1, 1]);
    }

    #[test]
    fn a_parser_that_ends_takes_its_children() {
        use crate::ssh_fixtures::{osc134, output};
        let mut h = hooked();
        h.feed(&output("a", 5, -1, 0, &init_and_reply()), true);
        assert_eq!(h.child_pids(), [5]);
        // The root's parser ends with an error of its own: pid 5's hook goes with it.
        let long = "7".repeat(crate::conductor_parser::MAX_ID + 1);
        assert_eq!(error_depths(&h.feed(&osc134(&format!("begin {long}")), true)), [0]);
        assert!(!h.active());
        assert_eq!(h.child_pids(), Vec::<i32>::new());
        assert_eq!(h.tree_children(), 0);
    }

    fn tree_of(entries: Vec<(i32, &str, crate::ssh_recovery::Tree)>) -> crate::ssh_recovery::Tree {
        crate::ssh_recovery::Tree(entries.into_iter().map(|(pid, id, sub)| (pid, (id.to_string(), sub))).collect())
    }

    #[test]
    fn recovering_hook_follows_iterm2() {
        use crate::ssh_fixtures::{osc134, output};
        use crate::ssh_recovery::Tree;
        // A child that is plain: the top parser is hooked in recovery mode (unknown lines and
        // plain bytes are skipped), and pid 100's output reaches the screen.
        let plain = tree_of(vec![(100, "D0", Tree::default())]);
        let mut h = Hook::recovering("D1", &plain, 0);
        assert!(h.active() && h.owned(0));
        assert_eq!(h.child_pids(), [100]);
        assert_eq!(h.feed(&[b"xx".to_vec(), osc134("junk")].concat(), true), vec![], "recovery mode skips what it does not know");
        assert!(h.active());
        assert_eq!(h.feed(&output("1", 100, -1, 0, b"x"), true), vec![s(b"x"), raw(b"x")], "child 100 is plain");
        assert!(!h.owned(1));
        // Key 0 needs no special parsing at this node (`VP:501-508`): the node below it is
        // hooked in its place, at the same depth, with the child tree.
        let zero = tree_of(vec![(0, "D0", tree_of(vec![(100, "D1", Tree::default())]))]);
        let h = Hook::recovering("D1", &zero, 0);
        assert!(h.active() && h.owned(0));
        assert_eq!(h.child_pids(), [100], "the children of the node under key 0");
        // A nested tree: the child for 100 is hooked in recovery mode, so it reads pid 200's
        // block; 200 is plain.
        let nested = tree_of(vec![(100, "D0", tree_of(vec![(200, "D1", Tree::default())]))]);
        let mut h = Hook::recovering("D2", &nested, 0);
        assert!(h.owned(0) && h.owned(1) && !h.owned(2));
        let inner = output("3", 200, -1, 1, b"z");
        assert_eq!(h.feed(&output("2", 100, -1, 0, &inner), true), vec![s(b"z"), raw(&inner)]);
        // An empty tree leaves the hook as it was.
        let h = Hook::recovering("D", &Tree::default(), 0);
        assert!(!h.active() && h.child_pids().is_empty());
        // Beginning recovery drops the children first, then follows the new tree.
        let mut h = hooked();
        h.feed(&output("a", 7, -1, 0, b"q"), true);
        assert_eq!(h.child_pids(), [7]);
        h.start_conductor_recovery("D3", &plain);
        assert!(h.active());
        assert_eq!(h.child_pids(), [100]);
        h.start_conductor_recovery("D3", &Tree::default());
        assert_eq!(h.child_pids(), Vec::<i32>::new(), "the children go even for an empty tree");
        // A tree deeper than a hook can nest is cut, not followed.
        let mut deep = Tree::default();
        for pid in 1..=30 {
            deep = tree_of(vec![(pid, "D", deep)]);
        }
        let h = Hook::recovering("D", &deep, 0);
        assert!(h.tree_children() <= MAX_DEPTH as usize + 1);
    }

    #[test]
    fn framer_recovery_detection() {
        use crate::ssh_fixtures::{osc134, output};
        // The first OSC 134 outside a hooked parser starts recovery and is consumed; other
        // output still renders (`T:2742-2759`).
        let mut h = hook();
        h.allow_recovery();
        let got = h.feed(&[b"a".to_vec(), osc134("%output 1 2 -1 0"), b"b".to_vec()].concat(), true);
        assert_eq!(got, vec![s(b"a"), ssh(Token::BeginFramerRecovery(-1)), s(b"b")]);
        // The rest come whole, the leading colon kept (the string after "134;", F14).
        assert_eq!(h.feed(&osc134("begin-recovery"), true), vec![ssh(Token::RecoveryLine(":begin-recovery".into()))]);
        assert_eq!(h.feed(&osc134("recovery: login 5"), true), vec![ssh(Token::RecoveryLine(":recovery: login 5".into()))]);
        assert_eq!(h.feed(b"plain", true), vec![s(b"plain")], "other output still renders while recovering");
        // After the end line the rest of that read is dropped, and so is every read until the
        // recovery starts (Syncing).
        let got = h.feed(&[osc134("end-recovery"), b"dropped".to_vec()].concat(), true);
        assert_eq!(got, vec![ssh(Token::RecoveryLine(":end-recovery".into()))]);
        assert_eq!(h.feed(b"more", true), vec![]);
        let tree = tree_of(vec![(5, "D0", crate::ssh_recovery::Tree::default())]);
        h.start_conductor_recovery("D0", &tree);
        assert_eq!(h.feed(&output("1", 5, -1, 0, b"q"), true), vec![s(b"q"), raw(b"q")]);
        // A child hook at depth 2 reports its parent's depth.
        let mut c = Hook::with_depth(2);
        c.allow_recovery();
        assert_eq!(c.feed(&osc134("x"), true), vec![Out::Ssh(Token::BeginFramerRecovery(1), 2)]);
        // Split across reads at any byte, and a BEL terminator.
        let mut h = hook();
        h.allow_recovery();
        assert_eq!(h.feed(b"a\x1b]134;:%out", true), vec![s(b"a")]);
        assert_eq!(h.feed(b"put x\x1b", true), vec![]);
        assert_eq!(h.feed(b"\\", true), vec![ssh(Token::BeginFramerRecovery(-1))]);
        assert_eq!(h.feed(b"\x1b]13", true), vec![]);
        assert_eq!(h.feed(b"4;:end\x07", true), vec![ssh(Token::RecoveryLine(":end".into()))]);
        // A recovery that failed ends its mode: the next OSC 134 begins one again.
        h.end_recovery();
        assert_eq!(h.feed(&osc134("y"), true), vec![ssh(Token::BeginFramerRecovery(-1))]);
    }

    #[test]
    fn recovery_needs_an_ssh_session() {
        use crate::ssh_fixtures::osc134;
        // F27: a hook nobody allowed (a plain local pane) shows the OSC as it does today, so a
        // hostile file cannot make Termurion type into the local shell.
        let mut h = hook();
        let bytes = osc134("%output 1 2 -1 0");
        assert_eq!(h.feed(&bytes, true), vec![s(&bytes)]);
        assert_eq!(h.feed(b"\x1b]134;:begin-rec", true), vec![s(b"\x1b]134;:begin-rec")], "no tail is kept for it either");
        // An OSC that never ends is shown, not kept without limit.
        let mut h = hook();
        h.allow_recovery();
        let long = [b"\x1b]134;".to_vec(), vec![b'a'; 30_000]].concat();
        assert_eq!(h.feed(&long, true), vec![s(&long)]);
        // A tree shares the permission: a child hook made later has it.
        let mut h = hooked();
        h.allow_recovery();
        h.feed(&crate::ssh_fixtures::output("a", 7, -1, 0, b"x"), true);
        assert_eq!(h.child_pids(), [7]);
    }

    /// What the hook's scan finds in a read is what the byte walk found, at the same offsets,
    /// and a read cut anywhere gives the same screen bytes and tokens as the whole one.
    #[test]
    fn ssh_hook_feed_matches_the_byte_walk() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let alphabet = b"ab\n\x1bP2000p]134;[0";
        for round in 0..400 {
            let len = next() as usize % 3000;
            let mut data: Vec<u8> = (0..len).map(|_| alphabet[next() as usize % alphabet.len()]).collect();
            if round % 3 == 0 && len > 40 {
                let at = next() as usize % (len - 20);
                data[at..at + START.len()].copy_from_slice(START);
            }
            if round % 5 == 0 && len > 40 {
                let at = next() as usize % (len - 20);
                data[at..at + OSC134.len()].copy_from_slice(OSC134);
            }
            for (hooks, recovers) in [(true, true), (true, false), (false, false)] {
                let start = if hooks { data.windows(START.len()).position(|w| w == START) } else { None };
                let osc = if recovers { data.windows(OSC134.len()).position(|w| w == OSC134) } else { None };
                // An OSC after the start never mattered (the start is acted on first): not looked for.
                let osc = osc.filter(|j| start.is_none_or(|k| *j < k));
                assert_eq!(find_triggers(&data, hooks, recovers), (start, osc), "round {round}");
            }
        }
        // Cut at every offset, with the pieces fed separately: the same screen bytes and tokens.
        let whole_stream = [&b"before \x1bP20"[..], b"00p", b"rest"].concat();
        let mut recovering = [&b"out\x1b]134"[..], b";:begin-recovery\x07more \x1b]134;:end-recovery\x07"].concat();
        recovering.extend_from_slice(b" after");
        for stream in [whole_stream, recovering, b"no trigger here \x1bP200".to_vec(), [START, b"x".as_slice()].concat()] {
            let joined = |pieces: &[&[u8]]| {
                let mut h = hook();
                h.allow_recovery();
                let mut screen = Vec::new();
                let mut other = Vec::new();
                for piece in pieces {
                    for o in h.feed(piece, true) {
                        match o {
                            Out::Screen(b) => screen.extend(b),
                            o => other.push(o),
                        }
                    }
                }
                (screen, other, h.take_held())
            };
            let whole = joined(&[&stream]);
            for cut in 0..=stream.len() {
                let (head, tail) = stream.split_at(cut);
                assert_eq!(joined(&[head, tail]), whole, "cut at {cut} of {:?}", String::from_utf8_lossy(&stream));
            }
        }
    }

    /// The hook's read, by reference or by value, comes out as the old byte walk made it, in
    /// outputs and held tail, for random streams cut at every split.
    #[test]
    fn ssh_hook_feed_equals_the_old_walk() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let pieces: [&[u8]; 12] = [b"text ", b"\n", b"\x1b", b"\x1bP200", b"\x1bP2000p", b"\x1b]134", b"\x1b]134;:begin-recovery\x07", b"\x1b]134;:end-recovery\x07", b"]134;", b"p", b"\x1b[1m", b"more output "];
        let run = |hook_walk: bool, mode: u8, pieces: &[&[u8]]| {
            let mut h = hook();
            h.allow_recovery();
            let mut all = Vec::new();
            for piece in pieces {
                all.extend(match (hook_walk, mode) {
                    (true, _) => h.feed_walk(piece),
                    (false, 0) => h.feed(piece, true),
                    _ => h.feed_vec(piece.to_vec(), true),
                });
            }
            (all, h.take_held())
        };
        for round in 0..1500 {
            let mut stream = Vec::new();
            for _ in 0..1 + next() % 8 {
                stream.extend_from_slice(pieces[next() as usize % pieces.len()]);
            }
            for cut in 0..=stream.len() {
                let (head, tail) = stream.split_at(cut);
                let walk = run(true, 0, &[head, tail]);
                assert_eq!(run(false, 0, &[head, tail]), walk, "feed, round {round}, cut {cut} of {:?}", String::from_utf8_lossy(&stream));
                assert_eq!(run(false, 1, &[head, tail]), walk, "feed_vec, round {round}, cut {cut} of {:?}", String::from_utf8_lossy(&stream));
            }
        }
    }

    /// A plain read given by value comes out as the same allocation, and one that follows a held
    /// tail joins it.
    #[test]
    fn ssh_hook_feed_vec_moves_a_plain_read() {
        let mut h = hook();
        let plain = vec![b'x'; 5000];
        let at = plain.as_ptr();
        match &h.feed_vec(plain, true)[..] {
            [Out::Screen(bytes)] => assert_eq!((bytes.as_ptr(), bytes.len()), (at, 5000)),
            other => panic!("{other:?}"),
        }
        // A tail that may begin the start is held, and the next read joins it.
        let mut h = hook();
        assert_eq!(h.feed_vec(b"abc\x1bP20".to_vec(), true), vec![s(b"abc")]);
        assert_eq!(h.feed_vec(b"zz".to_vec(), true), vec![s(b"\x1bP20zz")]);
    }

    #[test]
    fn flow_ledger_and_refusals_work_in_hook() {
        use crate::flow_control::LedgerEvent;
        use crate::ssh_fixtures::osc134;
        let mut h = hooked();
        h.ledger().activate(0, 1);
        let mut frame = osc134("%output f1 10 -1 0 500 1");
        frame.extend_from_slice(b"hello");
        frame.extend(osc134("%end f1"));
        let out = h.feed(&frame, true);
        assert_eq!(out, vec![s(b"hello"), raw(b"hello"), Out::FlowExecuted { depth: 0, bytes: 5 }]);
        let events = h.ledger().take_events(0);
        assert!(matches!(
            &events[..],
            [LedgerEvent::Arrived { flow_code: 0, send_ms: 500, bytes: 5, flags: 1, carrier_ms: None, .. }]
        ));
        h.feed(&osc134("%it2 1 data aGk= 600 2"), true);
        let events = h.ledger().take_events(0);
        assert!(matches!(
            &events[..],
            [LedgerEvent::Arrived { flow_code: -1, send_ms: 600, bytes: 2, flags: 2, .. }]
        ));

        // Refused recovery draws stale OSC 134 instead of emitting BeginFramerRecovery.
        let mut h = hook();
        h.allow_recovery();
        h.refuse_recovery(-1, &["abandoned-1".into()]);
        assert_eq!(h.feed(&osc134("%output x 1 -1 0"), true), vec![s(&osc134("%output x 1 -1 0"))]);
        // Stale hook carrying abandoned clientUniqueID is refused; a fresh one lifts the refusal.
        // Forced unhook: what follows is output, and the refused recovery only draws it.
        assert_eq!(h.feed(b"\x1bP2000pnone abandoned-1 YQ== - Yg==\n\x1b]134;:%output 1 2 -1 0\x1b\\", true), vec![s(b"\n\x1b]134;:%output 1 2 -1 0\x1b\\")]);
        assert!(!h.active());
        assert_eq!(h.feed(b"\x1bP2000pnone fresh-2 YQ== - Yg==\n", true), vec![init("none", "fresh-2", "a", "b")]);
        assert!(h.active());
    }

    #[test]
    fn side_channel_and_plain_until_respect_refusals() {
        use crate::ssh_fixtures::{osc134, output};
        let h = hook();
        h.allow_recovery();
        h.refuse_recovery(0, &["abandoned-child".into()]);
        assert_eq!(h.plain_until(b"abc\x1b]134;:x"), 3, "parent depth -1 not refused");
        // Root refused at -1: plain_until skips past OSC 134 trigger without stopping for recovery.
        h.refuse_recovery(-1, &["abandoned-root".into()]);
        assert_eq!(h.plain_until(&osc134("%output 1 2 -1 0")), osc134("%output 1 2 -1 0").len());

        // Side-channel hook (channel 1, !may_own) must not clear refusals.
        let mut h2 = hooked();
        h2.refuse_recovery(0, &["abandoned-child".into()]);
        h2.feed(&output("s", 7, 1, 0, b"\x1bP2000pnone fresh-side YQ== - Yg==\n"), true);
        assert!(h2.refusals().lock().unwrap().has_refusal());
    }

    #[test]
    fn multi_hop_recovery_seeds_client_unique_id_per_depth() {
        use crate::ssh_fixtures::output;
        let mut tree0 = RecoveryTree::default();
        let mut tree1 = RecoveryTree::default();
        let mut tree2 = RecoveryTree::default();
        tree2.0.insert(300, ("D2".into(), RecoveryTree::default()));
        // Insert a non-framing depth (pid = 0) between outer and inner framing hops.
        tree1.0.insert(0, ("D1-nonframe".into(), tree2));
        tree0.0.insert(100, ("D1-frame".into(), tree1));
        let mut h = hook();
        h.start_conductor_recovery_with_clients(
            "D0",
            &["cid-0".into(), "cid-1-nonframe".into(), "cid-2".into()],
            &tree0,
        );
        // EndSSH for inner hop ignores skipped non-framing cid-1-nonframe; depth 1 expects cid-2.
        let inner_wrong = output("o1", 100, -1, 0, b"\x1b]1337;EndSSH=cid-1-nonframe\x07");
        let out_wrong = h.feed(&inner_wrong, true);
        assert!(!out_wrong.iter().any(|o| matches!(o, Out::Ssh(Token::Unhook(_), 1))));
        let inner_right = output("o2", 100, -1, 0, b"\x1b]1337;EndSSH=cid-2\x07after");
        let out_right = h.feed(&inner_right, true);
        assert!(out_right.iter().any(|o| matches!(o, Out::Ssh(Token::Unhook(id), 1) if id == "D1-nonframe")), "{out_right:?}");
        assert!(h.active(), "outer depth-0 hook stays active when inner depth-1 unhooks");
    }

    #[test]
    fn side_channel_hook_cannot_inject_flow_ledger_events() {
        use crate::ssh_fixtures::{dcs_hook, osc134, output};
        let mut h = hooked();
        // Establish real nested conductor at depth 1 and activate its flow ledger.
        let nested_init = output("m", 100, -1, 0, &dcs_hook("", "v1", "YQ==", "Yg=="));
        assert!(h.feed(&nested_init, true).iter().any(|o| matches!(o, Out::Ssh(Token::Init(_), 1))));
        h.ledger().activate(1, 77);

        // Side-channel hook (channel 1, !may_own) at depth 1 tries to spoof DCS + stamped %output + %it2 data.
        let mut spoof = output("s", 7, 1, 0, &dcs_hook("", "spoof", "YQ==", "Yg=="));
        let mut stamped = osc134("%output f 200 -1 1 1000 1");
        stamped.extend_from_slice(b"payload");
        stamped.extend_from_slice(&osc134("%end f"));
        spoof.extend_from_slice(&output("s", 7, 1, 0, &stamped));
        spoof.extend_from_slice(&output("s", 7, 1, 0, &osc134("%it2 c data dGVzdA== 1000 1")));
        let outs = h.feed(&spoof, true);

        assert!(h.ledger().take_events(1).is_empty(), "side-channel hook must not record into active depth-1 ledger");
        assert!(!outs.iter().any(|o| matches!(o, Out::FlowExecuted { depth: 1, .. })), "side-channel must not emit FlowExecuted: {outs:?}");
        assert!(!outs.iter().any(|o| matches!(o, Out::Ssh(Token::It2(_), _))), "side-channel must not inject %it2 into a live conductor: {outs:?}");

        // Owning depth-0 hook DOES forward %it2.
        let own_outs = h.feed(&osc134("%it2 c open"), true);
        assert!(own_outs.iter().any(|o| matches!(o, Out::Ssh(Token::It2(p), 0) if p == "c open")), "{own_outs:?}");
    }

    /// What a screen shows of the hook's plain output.
    fn shown(out: &[Out]) -> String {
        let mut s = crate::screen::Screen::new(80, 24);
        for o in out {
            if let Out::Screen(b) = o {
                s.feed(b);
            }
        }
        s.all_text()
    }

    /// iTerm2 101705bd9: untrusted output starts no conductor, and what follows is drawn.
    #[test]
    fn untrusted_hook_is_refused_and_unhooked() {
        let bytes = [INIT, b"hi".as_slice()].concat();
        let mut h = hook();
        assert_eq!(h.feed(&bytes, true)[0], init("none", "1", "a", "b"), "control");
        assert!(h.active());
        for split in 1..bytes.len() {
            let mut h = hook();
            let mut out = h.feed(&bytes[..split], false);
            out.extend(h.feed(&bytes[split..], false));
            assert!(out.iter().all(|o| matches!(o, Out::Screen(_))), "split {split}: {out:?}");
            assert!(!h.active());
            assert!(shown(&out).contains("hi"), "split {split}: {}", shown(&out));
        }
        let mut h = hook();
        assert!(shown(&h.feed_vec(bytes, false)).contains("hi"));
        assert!(!h.active());
    }

    /// Trust reaches the hooks under a conductor already running.
    #[test]
    fn untrusted_nested_hook_is_refused() {
        let block = crate::ssh_fixtures::output("a", 7, -1, 0, INIT);
        let child_init = |out: &[Out]| out.iter().any(|o| matches!(o, Out::Ssh(Token::Init(_), 1)));
        assert!(child_init(&hooked().feed(&block, true)), "control");
        assert!(!child_init(&hooked().feed(&block, false)));
        assert!(!child_init(&hooked().feed_vec(block, false)));
    }

    /// Both forms of an init line, and whether `out` holds the token it makes at `depth`.
    const INIT_LINES: [&[u8]; 2] = [b"none 1 YQ== - Yg==\n", b"none 1 YQ== - %%%\n"];

    fn hooks_at(out: &[Out], depth: i32) -> bool {
        out.iter().any(|o| matches!(o, Out::Ssh(Token::Init(_) | Token::InitFailed { .. }, d) if *d == depth))
    }

    /// iTerm2 101705bd9 asks for trust when the init line is complete: a hook begun while
    /// trusted starts nothing once trust is gone.
    #[test]
    fn untrusted_init_line_of_a_begun_hook_is_refused() {
        for line in INIT_LINES {
            for cut in [0, 9] {
                let head = [START, &line[..cut]].concat();
                let tail = &line[cut..];
                for (depth, nested) in [(0, false), (1, true)] {
                    let block = |data: &[u8]| if nested { crate::ssh_fixtures::output("a", 7, -1, 0, data) } else { data.to_vec() };
                    let start = || if nested { hooked() } else { hook() };
                    let what = format!("{:?} cut {cut} depth {depth}", String::from_utf8_lossy(line));
                    let mut h = start();
                    assert!(!hooks_at(&h.feed(&block(&head), true), depth), "{what}");
                    assert!(hooks_at(&h.feed(&block(tail), true), depth), "control {what}");
                    let mut h = start();
                    h.feed(&block(&head), true);
                    let mut out = h.feed(&block(tail), false);
                    assert!(!hooks_at(&out, depth), "{what}: {out:?}");
                    out.extend(h.feed(&block(b"after\r\n"), false));
                    assert!(shown(&out).contains("after"), "{what}: {out:?}");
                }
            }
        }
    }

    /// As iTerm2: a conductor past its init line goes on when trust is withdrawn.
    #[test]
    fn untrusted_keeps_a_conductor_already_hooked() {
        assert_eq!(hooked().feed(b"\x1b]135;:begin 1\x1b\\", false), vec![begin("1")]);
        let mut h = hooked();
        let child = |data: &[u8]| crate::ssh_fixtures::output("a", 7, -1, 0, data);
        assert!(hooks_at(&h.feed(&child(INIT), true), 1));
        let out = h.feed(&child(b"\x1b]135;:begin 1\x1b\\"), false);
        assert!(out.contains(&Out::Ssh(Token::Begin("1".into()), 1)), "{out:?}");
    }
}
