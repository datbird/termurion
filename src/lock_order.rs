//! The one order Termurion's locks are taken in, and the rule that keeps a thread from waiting on
//! itself.
//!
//! Rule: never call a closure, a callback, a trait object, or anything that may lock while a guard
//! is held. Bind what is needed, drop the guard, then call. A `for` or `while let` head keeps its
//! temporaries (a guard among them) for the whole loop, so a loop over a locked list takes the list
//! out first (`let list = std::mem::take(&mut *m.lock()); for x in list`).
//!
//! Locks that must call out while held are `lock_check::CheckedMutex`: in debug and test builds a
//! second take on one thread panics with the lock's name, and so does a take out of `ORDER` or a
//! take of a second lock of the same name (two slots, two mailboxes) on one thread.
//!
//! Where two locks nest, the outer one comes first in `ORDER`. The pairs that nest today:
//!
//! - A pane's screen cell, then `HOST_SLOT`: the parse thread reads a hosted pty under the cell.
//! - `HOST_WATCHING`, then `HOST_SLOT` and `HOST_SESSIONS`: `Client::watch_prompts`.
//! - `HOST_SLOT`, then a pane's notify (`PARSE_WAKER`, then `PARSE_QUEUE`): the reader wakes the pane
//!   under the slot so a read cannot fall between the bytes and the wake. A notify may look a
//!   session up, so `HOST_SESSIONS` comes after the slot and is never held over one: the slots are
//!   copied out first (`Inner::slots`).
//! - `API_CONNS`, then `API_MAIL`: `api_server` queues a client's message.
//! - `LAUNCH_SERVED`, then `LAUNCH_ACTIVATION`: one launch request at a time, its token just before.
//! - `KEYS_REMAPPER`, then `KEYS_EXEMPTING`, then `KEYS_EXEMPT_MAP`: the Windows keyboard hook.
//! - `PTY_BUDGET`, then `CONSOLE_WANTED`: a Windows reader asks whether its console is wanted.
//! - `AI_KEYS`, then the system credential store's own locks.
//! - A pane's screen cell, then one of `natural_width::Words`' locks (its words, its misses or its
//!   drawn layouts): `scene::build_pane` asks for and records natural-width words while the pane
//!   is read, and the app's pointer cell reads the drawn layouts under the cell. Each `Words`
//!   method takes one of them and drops it before it returns, never two and never over a call.
//! - Within one subsystem only, each with no path the other way: `host` then its output queue or
//!   its gone list (`host.rs`), a session log's ready result then its ready flag, the Linux work
//!   area cache then its failure mark, the global hotkey state then its pause flag, ids and
//!   connection, a web view's inner state then its last log, the log store's save lock then the
//!   path judge's caches, the folder repair list then the protected list (`webhost_win`).
//!
//! The parse thread takes its queue only with no cell held, and the main thread never waits on the
//! parse thread with a cell held (`screen_cell`).

/// `host_client`: the prompt-watch debounce last sent.
pub const HOST_WATCHING: &str = "host_client watching";
/// `host_client`: the map of sessions to their slots.
pub const HOST_SESSIONS: &str = "host_client sessions";
/// `host_client`: one session's incoming output and source.
pub const HOST_SLOT: &str = "host_client slot";
/// `api_server`: the open connections.
pub const API_CONNS: &str = "api_server conns";
/// `api_server`: one connection's mail between its reader and its writer.
pub const API_MAIL: &str = "api_server mail";
/// `url_launch`: the request handler and the ids already served.
pub const LAUNCH_SERVED: &str = "url_launch served";
/// `url_launch`: the activation token handler.
pub const LAUNCH_ACTIVATION: &str = "url_launch activation";
/// `ai_keys`: the cache of vendors' keys.
pub const AI_KEYS: &str = "ai_keys cache";
/// Windows keyboard hook: the remapper.
pub const KEYS_REMAPPER: &str = "keys remapper";
/// Windows keyboard hook: the key exempt from remapping right now.
pub const KEYS_EXEMPTING: &str = "keys exempting";
/// Windows keyboard hook: the chords bound to Do Not Remap Modifiers.
pub const KEYS_EXEMPT_MAP: &str = "keys exempt map";
/// A pty reader's output budget.
pub const PTY_BUDGET: &str = "pty_budget state";
/// Windows: the consoles another thread is waiting to attach to.
pub const CONSOLE_WANTED: &str = "pty console wanted";
/// The update check's running curl, held across its end.
pub const UPDATE_RUNNING: &str = "update_run running";
/// The running Dynamic Profiles watches.
pub const PROFILE_WATCHES: &str = "dynamic_profiles running";
/// `parse_thread`: the thread a pane's notify reaches while it is adopted.
pub const PARSE_WAKER: &str = "parse_thread waker";
/// `parse_thread`: the thread's queue.
pub const PARSE_QUEUE: &str = "parse_thread queue";

/// Every named lock, outer first: a thread holding one may take only those after it.
pub const ORDER: [&str; 17] = [
    HOST_WATCHING,
    HOST_SLOT,
    HOST_SESSIONS,
    API_CONNS,
    API_MAIL,
    LAUNCH_SERVED,
    LAUNCH_ACTIVATION,
    AI_KEYS,
    KEYS_REMAPPER,
    KEYS_EXEMPTING,
    KEYS_EXEMPT_MAP,
    PTY_BUDGET,
    CONSOLE_WANTED,
    PROFILE_WATCHES,
    UPDATE_RUNNING,
    PARSE_WAKER,
    PARSE_QUEUE,
];

#[cfg(test)]
mod tests;
