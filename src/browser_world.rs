//! Termurion's isolated JavaScript world (milestone 13x2, Task 0): pure. iTerm2 runs its page
//! scripts in `.defaultClient`, a WebKit content world that shares the DOM with the page and
//! nothing else. WebView2 has no such API, but Chromium's DevTools protocol does: a named
//! isolated world, a binding exposed to that world only, and the context events that say which
//! world a call came from. This file holds the calls that set it up (in order), the table of
//! contexts that decides whether a binding call is Termurion's, and the parameters of every later
//! call. Nothing here touches COM or a page.

use std::collections::HashMap;

use serde_json::{Value, json};

/// The isolated world's name: the name its contexts carry (`.defaultClient` in iTerm2).
pub const WORLD_NAME: &str = "termurion-client";
/// The function the world's scripts call (`Runtime.addBinding`); it exists only in that world.
pub const BINDING: &str = "__termurionClient";
/// The DevTools events a view subscribes to.
pub const EVENTS: &[&str] = &[
    "Runtime.executionContextCreated",
    "Runtime.executionContextDestroyed",
    "Runtime.executionContextsCleared",
    "Runtime.bindingCalled",
    "Target.attachedToTarget",
    "Target.detachedFromTarget",
    "Page.frameNavigated",
];
/// Contexts kept at once (a page that makes frames without end cannot grow the table); ruling P12.
pub const MAX_CONTEXTS: usize = 512;
/// Frame ids interned for a view's life.
pub const MAX_FRAME_KEYS: usize = 1024;

pub type Call = (&'static str, Value);

fn common(client_sources: &[String]) -> Vec<Call> {
    let mut v: Vec<Call> = vec![
        ("Page.enable", json!({})),
        ("Runtime.enable", json!({})),
        // Without `executionContextName` the binding would exist in the page's own world too.
        ("Runtime.addBinding", json!({"name": BINDING, "executionContextName": WORLD_NAME})),
    ];
    for s in client_sources {
        v.push(("Page.addScriptToEvaluateOnNewDocument", json!({"source": s, "worldName": WORLD_NAME})));
    }
    v.push(("Target.setAutoAttach", json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true})));
    v
}

/// The calls that make the world for a view's own target, in order; each waits for the previous answer.
pub fn setup_calls(client_sources: &[String]) -> Vec<Call> {
    let mut v = common(client_sources);
    v.push(("Page.getFrameTree", json!({})));
    v
}

/// The same for a child session (an out-of-process frame); `Runtime.runIfWaitingForDebugger` is
/// last, and is sent even when an earlier call failed (the frame then has no Termurion world).
pub fn session_calls(client_sources: &[String]) -> Vec<Call> {
    let mut v = common(client_sources);
    v.push(("Runtime.runIfWaitingForDebugger", json!({})));
    v
}

/// Makes the world in a document that already exists (`addScript...` reaches only new ones).
pub fn create_world_call(frame_id: &str) -> Call {
    // `grantUniveralAccess` is the protocol's own spelling.
    ("Page.createIsolatedWorld", json!({"frameId": frame_id, "worldName": WORLD_NAME, "grantUniveralAccess": false}))
}

/// `Runtime.evaluate` in one context, named by its unique id: a numeric context id is reused when a
/// frame changes process, and CDP's own guard against evaluating in another context is the unique id.
pub fn evaluate_params(unique_context_id: &str, expression: &str) -> Value {
    json!({"expression": expression, "uniqueContextId": unique_context_id, "awaitPromise": true, "returnByValue": true, "userGesture": false})
}

/// `evaluate_params` as JSON text for an expression that holds a secret: built in a `Secret`-owned
/// buffer (the expression escaped into it once more), so the text is wiped when dropped and no
/// `serde_json::Value` or `to_string` copy of it is made.
pub fn evaluate_params_secret(unique_context_id: &str, expression: &crate::pwm::Secret) -> crate::pwm::Secret {
    let mut out = crate::pwm::Secret::new(String::with_capacity(crate::browser_js::json_room(expression.expose().len()) + crate::browser_js::json_room(unique_context_id.len()) + 128));
    out.push_str("{\"expression\":");
    crate::browser_js::push_json_str(&mut out, expression.expose());
    out.push_str(",\"uniqueContextId\":");
    crate::browser_js::push_json_str(&mut out, unique_context_id);
    out.push_str(",\"awaitPromise\":true,\"returnByValue\":true,\"userGesture\":false}");
    out
}

/// The unique id of a `Runtime.executionContextCreated` event's context when it is Termurion's own
/// isolated world (named so and of type "isolated"); None for any other context.
pub fn isolated_unique(json: &str) -> Option<String> {
    let v = serde_json::from_str::<Value>(json).ok()?;
    let c = &v["context"];
    let named = c["name"].as_str() == Some(WORLD_NAME) && c.pointer("/auxData/type").and_then(|t| t.as_str()) == Some("isolated");
    c["uniqueId"].as_str().filter(|_| named).map(str::to_string)
}

/// The value of a `Runtime.evaluate` answer; `undefined` is null, an exception is the error text.
pub fn evaluate_result(json: &str) -> Result<Value, String> {
    let v: Value = serde_json::from_str(json).map_err(|_| "the answer is not JSON".to_string())?;
    if let Some(d) = v.get("exceptionDetails") {
        let text = d.pointer("/exception/description").and_then(Value::as_str).or_else(|| d.get("text").and_then(Value::as_str)).unwrap_or("exception");
        return Err(text.to_string());
    }
    Ok(v.pointer("/result/value").cloned().unwrap_or(Value::Null))
}

/// Child sessions of one view that get a world; the next one is resumed and left alone.
pub const MAX_SESSIONS: usize = 64;
/// The call that lets an auto-attached target run (it waits for a debugger otherwise).
pub const RESUME: &str = "Runtime.runIfWaitingForDebugger";

/// Every DevTools method Termurion ever calls (P22): a new one is added here with its reviewer.
pub const ALLOWED: &[&str] = &[
    "Page.enable",
    "Page.getFrameTree",
    "Page.addScriptToEvaluateOnNewDocument",
    "Page.removeScriptToEvaluateOnNewDocument",
    "Page.createIsolatedWorld",
    "Runtime.enable",
    "Runtime.addBinding",
    "Runtime.evaluate",
    "Target.setAutoAttach",
    "Runtime.runIfWaitingForDebugger",
    // B11: a target that is not a frame is let go once it is resumed.
    "Target.detachFromTarget",
    // Review I1 (reviewer: the controller): clears the back list after the isolation check's
    // about:blank, so Back on a new pane never reaches it. Keeps only the current entry.
    "Page.resetNavigationHistory",
    // Emulation.setFocusEmulationEnabled is NOT here until the console test shows an unfocused
    // target dropping Input.* (Task 8 ruling; final review minor 9).
    "Input.insertText",
    "Input.dispatchKeyEvent",
    "Input.dispatchMouseEvent",
    // 13x4 Task 5, preflight B1 (reviewer: the controller): host-initiated READS only. Termurion's Rust
    // code sends them through `App::devtools_read` (`devtools::refusal` is the narrower second gate,
    // arguments from Termurion's own resource tree read); no page or isolated-world message reaches a
    // DevTools sender, and every reply is size-capped page-derived data (`devtools::Budget`).
    "Page.getResourceTree",
    "Page.getResourceContent",
];

/// A script registration that answers when it is too late (review I3, fail closed): after the setup
/// ended, or in a view whose world is Unavailable, the identifier it answers must be removed at once;
/// otherwise a Client script would stay registered where isolation was never checked. During a
/// running setup the identifier is kept for the setup to manage.
pub fn late_removal(setup_over: bool, state: &ClientWorld, method: &str, result: &Result<Value, String>) -> Option<String> {
    if method != "Page.addScriptToEvaluateOnNewDocument" || !(setup_over || matches!(state, ClientWorld::Unavailable(_))) {
        return None;
    }
    let id = result.as_ref().ok()?.get("identifier")?.as_str()?;
    (id.len() <= 128).then(|| id.to_string())
}

/// Clears the back-forward list but the current entry.
pub const RESET_HISTORY: &str = "Page.resetNavigationHistory";

/// The isolation check navigates to about:blank before the first real load; that entry is cleared
/// once the load that follows has committed (also after a restart's setup).
#[derive(Default, Debug)]
pub struct HistoryReset {
    armed: bool,
}

impl HistoryReset {
    /// A load follows a check.
    pub fn arm(&mut self) {
        self.armed = true;
    }

    /// A page loaded: true once per arming, when the list is to be cleared now.
    pub fn loaded(&mut self) -> bool {
        std::mem::take(&mut self.armed)
    }
}

pub fn method_allowed(method: &str) -> bool {
    ALLOWED.contains(&method)
}

/// What an attached target gets (B11).
#[derive(Clone, Debug, PartialEq)]
pub enum Attach {
    /// An iframe within the session cap: `SessionSetup` makes its world, and resumes it last.
    Frame { session: String },
    /// Anything else (workers, a frame over the cap): resumed at once on its own session, then
    /// detached with `Target.detachFromTarget` on the parent's session.
    Resume { session: String },
    Ignore,
}

/// The plan for one `Target.attachedToTarget` body; `live` is the child sessions the view has now.
/// Host-side only: engines decide target attachment internally without exposing raw CDP targets.
pub fn attached(json: &str, live: usize) -> Attach {
    let Ok(v) = serde_json::from_str::<Value>(json) else { return Attach::Ignore };
    let Some(session) = v.get("sessionId").and_then(Value::as_str).filter(|s| !s.is_empty() && s.len() <= 256) else { return Attach::Ignore };
    let session = session.to_string();
    if v.pointer("/targetInfo/type").and_then(Value::as_str) == Some("iframe") && live < MAX_SESSIONS {
        Attach::Frame { session }
    } else {
        Attach::Resume { session }
    }
}

/// The parameters of `Target.detachFromTarget`.
pub fn detach_params(session: &str) -> Value {
    json!({"sessionId": session})
}

/// One child session's calls, one at a time: after a failed call only the resume still goes (the
/// frame then has no Termurion world, but it is never left paused). Host-side only.
#[derive(Debug)]
pub struct SessionSetup {
    session: String,
    queue: std::collections::VecDeque<Call>,
    in_flight: bool,
}

impl SessionSetup {
    pub fn new(session: &str, client_sources: &[String]) -> SessionSetup {
        SessionSetup { session: session.to_string(), queue: session_calls(client_sources).into(), in_flight: false }
    }

    pub fn session(&self) -> &str {
        &self.session
    }

    pub fn next_call(&mut self) -> Option<Call> {
        if self.in_flight {
            return None;
        }
        let c = self.queue.pop_front()?;
        self.in_flight = true;
        Some(c)
    }

    pub fn answered(&mut self, r: Result<String, String>) {
        self.in_flight = false;
        if r.is_err() {
            self.queue.retain(|(m, _)| *m == RESUME);
        }
    }

    pub fn done(&self) -> bool {
        self.queue.is_empty() && !self.in_flight
    }
}

/// Whether a view has a Termurion world.
#[derive(Clone, Debug, PartialEq)]
pub enum ClientWorld {
    Setting,
    Ready,
    /// No Client script is injected into this view (never moved to the page world).
    Unavailable(String),
}

/// The one gate for every Client-world handler (the frame graph, the selection monitor, the gesture
/// script, the editing detector, each later plan's): nothing acts while the world is being set up or
/// is Unavailable. Only a world whose isolation was proven is trusted with a message (fail closed).
pub fn client_gate(world: &ClientWorld) -> bool {
    *world == ClientWorld::Ready
}

/// Returns the page-world leak check expression for `engine`.
pub fn page_leak_expression(engine: &str) -> &'static str {
    match engine {
        "WebView2" => CHECK_EXPRESSION,
        "WebKit" | "WebKitGTK" => "typeof __termurionClient + '|' + typeof __termurionCanary + '|' + typeof (window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.termurionClient)",
        _ => panic!("unknown browser engine: {engine}"),
    }
}

fn expected_page_leak(engine: &str) -> &'static str {
    match engine {
        "WebView2" => "undefined|undefined",
        "WebKit" | "WebKitGTK" => "undefined|undefined|undefined",
        _ => panic!("unknown browser engine: {engine}"),
    }
}

/// Fail-closed check for a semantic `install_world_script` answer (`{"id": ...}`) that lands after
/// setup ended or in an Unavailable view.
pub fn late_install_removal(setup_over: bool, state: &ClientWorld, result: &Result<Value, String>) -> Option<String> {
    if !(setup_over || matches!(state, ClientWorld::Unavailable(_))) {
        return None;
    }
    let id = result.as_ref().ok()?.get("id")?.as_str()?;
    (id.len() <= 128).then(|| id.to_string())
}

/// One semantic step of setting up a view's isolated world.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Open,
    Install(crate::browser_js::World, String),
}

/// The run-time check, one step at a time: open the isolated world, install the Client scripts,
/// then run the isolation checks. Any failed answer makes the view's world `Unavailable`.
#[derive(Debug)]
pub struct Setup {
    steps: std::collections::VecDeque<Step>,
    step_in_flight: Option<&'static str>,
    state: ClientWorld,
    engine: &'static str,
    /// The isolation checks still to run, and the one in flight.
    checks: std::collections::VecDeque<Check>,
    check_in_flight: Option<Check>,
    #[cfg(test)]
    cdp_queue: std::collections::VecDeque<Call>,
    #[cfg(test)]
    cdp_in_flight: Option<&'static str>,
    #[cfg(test)]
    main: Option<String>,
}

/// The marker a Client source sets in the world the scripts really run in: seeing it only there
/// proves `worldName` was honored.
pub const CANARY: &str = "globalThis.__termurionCanary = 1;";
/// The expression both worlds answer: the binding's type and the marker's.
pub const CHECK_EXPRESSION: &str = "typeof __termurionClient + '|' + typeof __termurionCanary";

/// One isolation check, run once every setup step has answered. The app runs it and answers with
/// `Setup::checked`.
#[derive(Clone, Debug, PartialEq)]
pub enum Check {
    /// Navigate the view to `about:blank` (a new document, so the new-document scripts have run) and
    /// answer when it finished.
    Reload,
    /// Evaluate in the PAGE world: the answer is the JSON text of the value.
    Page(&'static str),
    /// Evaluate in the main frame's Termurion world: the answer is the JSON text of the value.
    World(&'static str),
}

impl Setup {
    /// The setup with the isolation checks: a canary source goes first, and the view is Ready only
    /// when the checks prove the page world holds none of the isolated-world bindings or canary.
    pub fn new(caps: crate::webhost::EngineCaps, client_sources: &[String]) -> Setup {
        let page_expr = page_leak_expression(caps.engine);
        let mut steps = std::collections::VecDeque::from([
            Step::Open,
            Step::Install(crate::browser_js::World::Client, CANARY.to_string()),
        ]);
        for s in client_sources {
            steps.push_back(Step::Install(crate::browser_js::World::Client, s.clone()));
        }
        let mut checks = std::collections::VecDeque::new();
        if caps.check_reload {
            checks.push_back(Check::Reload);
        }
        checks.push_back(Check::Page(page_expr));
        checks.push_back(Check::World(CHECK_EXPRESSION));
        Setup {
            steps,
            step_in_flight: None,
            state: ClientWorld::Setting,
            engine: caps.engine,
            checks,
            check_in_flight: None,
            #[cfg(test)]
            cdp_queue: Default::default(),
            #[cfg(test)]
            cdp_in_flight: None,
            #[cfg(test)]
            main: None,
        }
    }

    /// The legacy CDP calls alone, with no isolation check (kept for `webhost_win::probe` until Task 6).
    #[cfg(test)]
    pub fn unchecked(client_sources: &[String]) -> Setup {
        Setup {
            steps: Default::default(),
            step_in_flight: None,
            state: ClientWorld::Setting,
            engine: "WebView2",
            checks: Default::default(),
            check_in_flight: None,
            cdp_queue: setup_calls(client_sources).into(),
            cdp_in_flight: None,
            main: None,
        }
    }

    /// Ends the setup as Unavailable (a deadline passed): nothing more is sent.
    pub fn fail(&mut self, why: &str) {
        if self.state == ClientWorld::Setting {
            self.state = ClientWorld::Unavailable(why.to_string());
        }
        self.steps.clear();
        self.checks.clear();
        #[cfg(test)]
        self.cdp_queue.clear();
    }

    /// The next isolation check, once every step has answered; None while one is in flight, while
    /// steps remain, when done, or after a failure.
    pub fn next_check(&mut self) -> Option<Check> {
        #[cfg(test)]
        if self.cdp_in_flight.is_some() || !self.cdp_queue.is_empty() {
            return None;
        }
        if self.check_in_flight.is_some() || self.step_in_flight.is_some() || !self.steps.is_empty() || self.state != ClientWorld::Setting {
            return None;
        }
        let c = self.checks.pop_front()?;
        self.check_in_flight = Some(c.clone());
        Some(c)
    }

    /// The answer to the check in flight (see `Check`): anything but the exact expected text fails closed.
    pub fn checked(&mut self, r: Result<String, String>) {
        let Some(check) = self.check_in_flight.take() else { return };
        let text = |r: Result<String, String>| -> Option<String> { serde_json::from_str::<Value>(&r.ok()?).ok()?.as_str().map(str::to_string) };
        let ok = match check {
            Check::Reload => r.is_ok(),
            Check::Page(_) => text(r).as_deref() == Some(expected_page_leak(self.engine)),
            Check::World(_) => text(r).as_deref() == Some("function|number"),
        };
        if !ok {
            self.state = ClientWorld::Unavailable(format!("the isolation check failed ({})", match check { Check::Reload => "reload", Check::Page(_) => "page world", Check::World(_) => "termurion world" }));
        } else if self.checks.is_empty() {
            self.state = ClientWorld::Ready;
        }
    }

    pub fn state(&self) -> &ClientWorld {
        &self.state
    }

    /// The main frame's id, once the tree is read (kept for `webhost_win::probe` until Task 6).
    #[cfg(test)]
    pub fn main_frame(&self) -> Option<&str> {
        self.main.as_deref()
    }

    /// The next semantic setup step to run; None while one is in flight, when done, or after a failure.
    pub fn next_step(&mut self) -> Option<Step> {
        if self.step_in_flight.is_some() || self.state != ClientWorld::Setting {
            return None;
        }
        let s = self.steps.pop_front()?;
        self.step_in_flight = Some(match &s {
            Step::Open => "open_world",
            Step::Install(_, _) => "install_world_script",
        });
        Some(s)
    }

    /// The next legacy CDP call to send (kept for `webhost_win::probe` until Task 6).
    #[cfg(test)]
    pub fn next_call(&mut self) -> Option<Call> {
        if self.cdp_in_flight.is_some() || self.state != ClientWorld::Setting {
            return None;
        }
        let c = self.cdp_queue.pop_front()?;
        self.cdp_in_flight = Some(c.0);
        Some(c)
    }

    /// The answer to the setup step or call in flight.
    pub fn answered(&mut self, r: Result<String, String>) {
        if let Some(step) = self.step_in_flight.take() {
            if let Err(e) = r {
                self.state = ClientWorld::Unavailable(format!("{step} failed: {}", e.chars().take(120).collect::<String>()));
                self.steps.clear();
                self.checks.clear();
            } else if self.state == ClientWorld::Setting && self.steps.is_empty() && self.checks.is_empty() {
                self.state = ClientWorld::Ready;
            }
            return;
        }
        #[cfg(test)]
        if let Some(method) = self.cdp_in_flight.take() {
            match r {
                Err(e) => self.state = ClientWorld::Unavailable(format!("{method} failed: {}", e.chars().take(120).collect::<String>())),
                Ok(body) => {
                    if method == "Page.getFrameTree" {
                        match frame_ids(&body) {
                            Some((main, all)) => {
                                for f in &all {
                                    self.cdp_queue.push_back(create_world_call(f));
                                }
                                self.main = Some(main);
                            }
                            None => self.state = ClientWorld::Unavailable("the frame tree did not parse".into()),
                        }
                    }
                }
            }
            if self.state == ClientWorld::Setting && self.cdp_queue.is_empty() && self.checks.is_empty() {
                self.state = ClientWorld::Ready;
            }
        }
    }
}

/// The main frame id and every frame id of a `Page.getFrameTree` answer (the main frame first).
pub fn frame_ids(json: &str) -> Option<(String, Vec<String>)> {
    fn walk(n: &Value, out: &mut Vec<String>) {
        if out.len() >= MAX_FRAME_KEYS {
            return;
        }
        if let Some(id) = n.pointer("/frame/id").and_then(Value::as_str) {
            out.push(id.to_string());
        }
        if let Some(kids) = n.get("childFrames").and_then(Value::as_array) {
            for k in kids {
                walk(k, out);
            }
        }
    }
    let v: Value = serde_json::from_str(json).ok()?;
    let tree = v.get("frameTree")?;
    let main = tree.pointer("/frame/id")?.as_str()?.to_string();
    let mut all = Vec::new();
    walk(tree, &mut all);
    Some((main, all))
}

/// What the host does with one DevTools event (`EventFilter::offer`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Offer {
    /// Queue it as it is (a binding call: the queue's own caps apply).
    Post,
    /// Held in the filter; post one wake so the app takes what is held.
    Wake,
    /// Held in the filter; a wake is already queued.
    Hold,
    /// The app would ignore it: never queued (counted as dropped).
    Drop,
}

/// The most lifecycle events the host holds for the app at once (a page's Created and attached
/// targets past it are dropped: inert, as past `MAX_CONTEXTS`).
pub const MAX_HELD: usize = 1024;
/// Termurion contexts the host remembers having passed (so their Destroyed is passed too).
const MAX_PASSED: usize = 2 * MAX_CONTEXTS;
/// Past this, even a Destroyed, Cleared or detach is dropped (each is bounded by what was passed;
/// this is the last bound of the queue).
const MAX_HELD_HARD: usize = 4 * MAX_HELD;

const CREATED: &str = "Runtime.executionContextCreated";
const DESTROYED: &str = "Runtime.executionContextDestroyed";
const CLEARED: &str = "Runtime.executionContextsCleared";
const NAVIGATED: &str = "Page.frameNavigated";
const ATTACHED: &str = "Target.attachedToTarget";
const DETACHED: &str = "Target.detachedFromTarget";

#[derive(Debug)]
struct Held {
    session: Option<String>,
    name: &'static str,
    json: String,
    /// A held Created's unique context id (its Destroyed cancels it).
    unique: Option<String>,
}

/// The host's filter of a view's DevTools events (final review I4, the class "caps on every
/// page-driven event"): with `Runtime.enable` on, a page that makes and removes frames or workers in
/// a loop raises lifecycle events at will. The host keeps only what the app acts on (the
/// `Contexts` rules, applied before the queue): a Created of a Termurion-world context, the Destroyed
/// of one it passed, Cleared, the main frame's navigation, attach and detach; every other event is
/// dropped. What it keeps is held here, not queued: one wake is queued at a time and the app takes
/// everything held when it drains it. A Created and its Destroyed that meet here cancel, a newer
/// main-frame navigation replaces the held one, and a Cleared replaces the session's held contexts.
/// A binding call is posted as it is (the queue's message caps apply to it). Host-side only.
#[derive(Default, Debug)]
pub struct EventFilter {
    held: std::collections::VecDeque<Held>,
    /// Termurion contexts passed to the app and not yet told gone: (session, unique id) to numeric id.
    passed: HashMap<(Option<String>, String), i64>,
    /// A wake is queued and not yet taken.
    woken: bool,
}

impl EventFilter {
    pub fn offer(&mut self, session: Option<&str>, name: &str, json: &str) -> Offer {
        if name == crate::webhost::BINDING_EVENT {
            return Offer::Post;
        }
        let Some(name) = EVENTS.iter().copied().find(|e| *e == name) else { return Offer::Drop };
        if self.held.len() >= MAX_HELD_HARD {
            return Offer::Drop;
        }
        let s = session.map(str::to_string);
        let v: Value = match serde_json::from_str(json) {
            Ok(v) => v,
            Err(_) if name == CLEARED => Value::Null,
            Err(_) => return Offer::Drop,
        };
        let mut unique = None;
        match name {
            CREATED => {
                let c = &v["context"];
                if c.get("name").and_then(Value::as_str) != Some(WORLD_NAME) || c.pointer("/auxData/type").and_then(Value::as_str) != Some("isolated") {
                    return Offer::Drop;
                }
                let (Some(id), Some(_), Some(u)) = (c.get("id").and_then(Value::as_i64), c.pointer("/auxData/frameId").and_then(Value::as_str), c.get("uniqueId").and_then(Value::as_str)) else { return Offer::Drop };
                if self.passed.len() >= MAX_PASSED || self.held.len() >= MAX_HELD {
                    return Offer::Drop;
                }
                self.passed.insert((s.clone(), u.to_string()), id);
                unique = Some(u.to_string());
            }
            DESTROYED => {
                let key = match v.get("executionContextUniqueId").and_then(Value::as_str) {
                    Some(u) => Some((s.clone(), u.to_string())).filter(|k| self.passed.contains_key(k)),
                    None => {
                        let id = v.get("executionContextId").and_then(Value::as_i64);
                        self.passed.iter().find(|(k, n)| k.0 == s && Some(**n) == id).map(|(k, _)| k.clone())
                    }
                };
                // A context the app was never told of: nothing to say.
                let Some(key) = key else { return Offer::Drop };
                self.passed.remove(&key);
                // Its Created is still held: the app never needs to see either.
                if let Some(at) = self.held.iter().position(|h| h.name == CREATED && h.session == s && h.unique.as_deref() == Some(key.1.as_str())) {
                    self.held.remove(at);
                    return Offer::Hold;
                }
            }
            CLEARED => {
                self.passed.retain(|k, _| k.0 != s);
                self.held.retain(|h| !(h.session == s && matches!(h.name, CREATED | DESTROYED | CLEARED)));
            }
            NAVIGATED => {
                // Only the view's own main frame matters (`Contexts::navigated`); the newest wins.
                if session.is_some() || v.pointer("/frame/parentId").is_some() || v.pointer("/frame/id").and_then(Value::as_str).is_none() {
                    return Offer::Drop;
                }
                self.held.retain(|h| h.name != NAVIGATED);
            }
            ATTACHED => {
                if self.held.len() >= MAX_HELD {
                    return Offer::Drop;
                }
            }
            DETACHED => {
                if let Some(child) = v.get("sessionId").and_then(Value::as_str) {
                    self.passed.retain(|k, _| k.0.as_deref() != Some(child));
                }
            }
            // The binding is posted above; nothing else is subscribed.
            _ => return Offer::Drop,
        }
        self.held.push_back(Held { session: s, name, json: json.to_string(), unique });
        if self.woken {
            Offer::Hold
        } else {
            self.woken = true;
            Offer::Wake
        }
    }

    /// Everything held, oldest first, as (session, event name, JSON); the next kept event wakes again.
    pub fn take(&mut self) -> Vec<(Option<String>, String, String)> {
        self.woken = false;
        self.held.drain(..).map(|h| (h.session, h.name.to_string(), h.json)).collect()
    }

    pub fn held(&self) -> usize {
        self.held.len()
    }
}

/// A view's Termurion world is usable only when it is Ready and the main frame's context is known.
pub fn world_usable(state: &ClientWorld, contexts: &Contexts) -> bool {
    *state == ClientWorld::Ready && contexts.context_for(None).is_some()
}

#[derive(Debug)]
struct Ctx {
    frame: String,
    origin: String,
    unique: String,
    /// Creation order: the newest context of a frame is the live one.
    seq: u64,
}

/// The execution contexts that are Termurion's world, keyed by session and context id (ids are per
/// session and die with their document). Host-side only.
#[derive(Default, Debug)]
pub struct Contexts {
    main: Option<String>,
    table: HashMap<(Option<String>, i64), Ctx>,
    keys: HashMap<String, u64>,
    frame_names: Vec<String>,
    seq: u64,
}

impl Contexts {
    pub fn set_main_frame(&mut self, frame_id: &str) {
        self.main = Some(frame_id.to_string());
    }

    pub fn len(&self) -> usize {
        self.table.len()
    }

    pub fn is_empty(&self) -> bool {
        self.table.is_empty()
    }

    /// Records a context only when it is an isolated world named `WORLD_NAME`: a page cannot make one
    /// (its own contexts are "default").
    /// True only when this call recorded a context the table did not hold (final review I4: the
    /// pointer table is pushed into a context the table accepted, once).
    pub fn created(&mut self, session: Option<&str>, json: &str) -> bool {
        let Ok(v) = serde_json::from_str::<Value>(json) else { return false };
        let Some(c) = v.get("context") else { return false };
        if c.get("name").and_then(Value::as_str) != Some(WORLD_NAME) || c.pointer("/auxData/type").and_then(Value::as_str) != Some("isolated") {
            return false;
        }
        // No unique id, no entry: nothing is ever evaluated by the reusable numeric id.
        let (Some(id), Some(frame), Some(unique)) = (c.get("id").and_then(Value::as_i64), c.pointer("/auxData/frameId").and_then(Value::as_str), c.get("uniqueId").and_then(Value::as_str)) else { return false };
        let origin = c.get("origin").and_then(Value::as_str).unwrap_or_default().chars().take(crate::webhost::MAX_URL).collect();
        let key = (session.map(str::to_string), id);
        let known = self.table.contains_key(&key);
        if !known && self.table.len() >= MAX_CONTEXTS {
            return false;
        }
        self.seq += 1;
        self.table.insert(key, Ctx { frame: frame.to_string(), origin, unique: unique.chars().take(128).collect(), seq: self.seq });
        !known
    }

    /// Whether a `Runtime.executionContextCreated` is the main frame's (no session, the main frame id).
    pub fn is_main_context(&self, json: &str) -> bool {
        let Ok(v) = serde_json::from_str::<Value>(json) else { return false };
        match (self.main.as_deref(), v.pointer("/context/auxData/frameId").and_then(Value::as_str)) {
            (Some(main), Some(frame)) => main == frame,
            _ => false,
        }
    }

    pub fn destroyed(&mut self, session: Option<&str>, json: &str) {
        let Ok(v) = serde_json::from_str::<Value>(json) else { return };
        let key = |id: i64| (session.map(str::to_string), id);
        // A late Destroyed of an old document names its unique id: it must not remove the new context
        // that reuses the numeric id.
        if let Some(u) = v.get("executionContextUniqueId").and_then(Value::as_str) {
            self.table.retain(|k, c| !(k.0.as_deref() == session && c.unique == u));
            return;
        }
        if let Some(id) = v.get("executionContextId").and_then(Value::as_i64) {
            self.table.remove(&key(id));
        }
    }

    pub fn cleared(&mut self, session: Option<&str>) {
        self.table.retain(|(s, _), _| s.as_deref() != session);
    }

    /// `Page.frameNavigated`: a frame with no parent in the view's own target is the main frame (its
    /// id can change when the main frame changes process).
    pub fn navigated(&mut self, session: Option<&str>, json: &str) {
        if session.is_some() {
            return;
        }
        let Ok(v) = serde_json::from_str::<Value>(json) else { return };
        if v.pointer("/frame/parentId").is_none()
            && let Some(id) = v.pointer("/frame/id").and_then(Value::as_str) {
                self.main = Some(id.to_string());
            }
    }

    pub fn detached(&mut self, session: &str) {
        self.cleared(Some(session));
    }

    /// None for the main frame; any other frame id gets a key that is stable for the view's life
    /// (None too when the table of keys is full).
    pub fn frame_key(&mut self, _session: Option<&str>, frame_id: &str) -> Option<u64> {
        if self.main.as_deref() == Some(frame_id) {
            return None;
        }
        if let Some(k) = self.keys.get(frame_id) {
            return Some(*k);
        }
        if self.frame_names.len() >= MAX_FRAME_KEYS {
            return None;
        }
        let k = self.frame_names.len() as u64 + 1;
        self.keys.insert(frame_id.to_string(), k);
        self.frame_names.push(frame_id.to_string());
        Some(k)
    }

    /// The session and context id of a frame's Termurion world (None for the main frame's own).
    pub fn context_for(&self, frame: Option<u64>) -> Option<(Option<String>, i64)> {
        let name = match frame {
            None => self.main.as_deref()?,
            Some(k) => self.frame_names.get((k as usize).checked_sub(1)?)?.as_str(),
        };
        self.table.iter().filter(|(_, c)| c.frame == name).max_by_key(|(_, c)| c.seq).map(|((s, id), _)| (s.clone(), *id))
    }

    /// The session and unique context id of a frame's Termurion world: what `Runtime.evaluate` names.
    pub fn unique_for(&self, frame: Option<u64>) -> Option<(Option<String>, String)> {
        let name = match frame {
            None => self.main.as_deref()?,
            Some(k) => self.frame_names.get((k as usize).checked_sub(1)?)?.as_str(),
        };
        self.table.iter().filter(|(_, c)| c.frame == name).max_by_key(|(_, c)| c.seq).map(|((s, _), c)| (s.clone(), c.unique.clone()))
    }

    /// The keys of the non-main frames that have a Termurion world.
    pub fn frames(&self) -> Vec<u64> {
        let mut v: Vec<u64> = self.table.values().filter_map(|c| self.keys.get(&c.frame).copied()).collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    /// `Runtime.bindingCalled`: Some((frame, origin, payload)) only for `BINDING` from a recorded
    /// Termurion context of that session; every other call is None.
    pub fn binding_called(&mut self, session: Option<&str>, json: &str) -> Option<(Option<u64>, String, String)> {
        let v: Value = serde_json::from_str(json).ok()?;
        if v.get("name").and_then(Value::as_str) != Some(BINDING) {
            return None;
        }
        let payload = v.get("payload").and_then(Value::as_str)?;
        if payload.len() > crate::webhost::MAX_MESSAGE {
            return None;
        }
        let id = v.get("executionContextId").and_then(Value::as_i64)?;
        let c = self.table.get(&(session.map(str::to_string), id))?;
        let (frame, origin) = (c.frame.clone(), c.origin.clone());
        let key = if self.main.as_deref() == Some(frame.as_str()) && session.is_none() { None } else { Some(self.frame_key(session, &frame)?) };
        Some((key, origin, payload.to_string()))
    }
}

#[cfg(test)]
mod tests {

    /// Task 3 review minor 3: the desktop probe script refuses to start when its run folder already
    /// exists, and only ever removes (or names as a process root) a folder it created itself.
    #[test]
    fn probe_script_never_removes_a_folder_it_did_not_create() {
        let ps = include_str!("../scripts/probe-desktop.ps1");
        let guard = ps.find("if (Test-Path $dir)").expect("a refusal when the folder exists");
        let tryat = ps.find("\ntry {").unwrap();
        assert!(guard < tryat, "the refusal comes before anything that cleans up");
        assert!(ps[guard..tryat].contains("exit 1"), "and it stops the script");
        let created = ps.find("$dirCreated = $true").unwrap();
        assert!(created > ps.find("New-Item -ItemType Directory").unwrap(), "set only once New-Item succeeded");
        assert!(ps.contains("if ($dirCreated -and (Test-Path $dir)) { Remove-Item"), "the folder is removed only when this run made it");
        assert_eq!(ps.matches("$names = @($task)").count(), 2, "both scans name the folder only when it is this run's");
        assert!(!ps.contains("$names = @($dir, $task)"));
    }

    /// Final review minor 7: the probe script's default run is checklist row 5's: every ignored
    /// runtime test of the probe module plus `menu_gets_our_items` (in `webhost_win::tests`), and the
    /// filters go after `--` (cargo takes one test name before it).
    #[test]
    fn the_probe_script_runs_every_row_5_test() {
        let ps = include_str!("../scripts/probe-desktop.ps1");
        assert!(ps.contains("[string[]]$Filters = @('webhost_win::probe::', 'webhost_win::probe::semantic_ops_round_trip', 'webhost_win::tests::menu_gets_our_items')"));
        assert!(ps.contains("cargo test --lib -- $filterText --ignored --test-threads=1 --nocapture"), "several filters after --");
        let host = include_str!("webhost_win.rs");
        let probe = &host[host.find("\nmod probe {").unwrap()..];
        let row5 = include_str!("../docs/acceptance/m13x2-checklist.md");
        let row5 = &row5[row5.find("| 5 |").unwrap()..];
        let row5 = &row5[..row5.find('\n').unwrap()];
        for name in ["bridge_round_trip", "menu_gets_our_items", "hover_reaches_the_router", "send_text_reaches_a_field", "smart_selection_selects_in_a_page", "synthetic_click_runs_nothing", "broadcast_types_into_a_second_view", "probe_page_cannot_reach_evaluate_in_frame"] {
            assert!(row5.contains(name), "row 5 names {name}");
            assert!(probe.contains(&format!("fn {name}()")) || name == "menu_gets_our_items", "{name} runs under the default filter");
        }
        assert!(!row5.contains("are not written"), "row 5 says what exists");
    }
    /// Task 2 review I3 (fail closed): a Client handler acts only on a Ready world.
    #[test]
    fn client_handlers_need_a_ready_world() {
        assert!(client_gate(&ClientWorld::Ready));
        assert!(!client_gate(&ClientWorld::Setting));
        assert!(!client_gate(&ClientWorld::Unavailable("x".into())));
    }

    use super::*;
    use serde_json::json;

    fn names(c: &[(&'static str, serde_json::Value)]) -> Vec<&'static str> {
        c.iter().map(|(n, _)| *n).collect()
    }

    /// Review Focus 0: the setup follows the protocol's own method names, in order.
    #[test]
    fn world_setup_follows_cdp() {
        let calls = setup_calls(&["A".into(), "B".into()]);
        assert_eq!(
            names(&calls),
            ["Page.enable", "Runtime.enable", "Runtime.addBinding", "Page.addScriptToEvaluateOnNewDocument", "Page.addScriptToEvaluateOnNewDocument", "Target.setAutoAttach", "Page.getFrameTree"]
        );
        assert_eq!(calls[2].1, json!({"name": "__termurionClient", "executionContextName": "termurion-client"}));
        assert!(calls[2].1.get("executionContextName").is_some(), "a binding without a context name is exposed to the page");
        assert_eq!(calls[3].1, json!({"source": "A", "worldName": "termurion-client"}));
        assert_eq!(calls[4].1, json!({"source": "B", "worldName": "termurion-client"}));
        assert!(calls[3].1.get("runImmediately").is_none());
        assert_eq!(calls[5].1, json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true}));
        let s = session_calls(&["A".into()]);
        assert_eq!(names(&s), ["Page.enable", "Runtime.enable", "Runtime.addBinding", "Page.addScriptToEvaluateOnNewDocument", "Target.setAutoAttach", "Runtime.runIfWaitingForDebugger"]);
        let (m, p) = create_world_call("F");
        assert_eq!(m, "Page.createIsolatedWorld");
        assert_eq!(p, json!({"frameId": "F", "worldName": "termurion-client", "grantUniveralAccess": false}));
        let e = evaluate_params("U5", "1");
        assert_eq!((e["uniqueContextId"].as_str(), e["awaitPromise"].as_bool(), e["returnByValue"].as_bool(), e["userGesture"].as_bool()), (Some("U5"), Some(true), Some(true), Some(false)));
        assert!(e.get("contextId").is_none(), "never the reusable numeric id");
        assert_eq!(e["expression"], "1");
        assert_eq!(evaluate_result(r#"{"result":{"type":"number","value":42}}"#), Ok(json!(42)));
        assert_eq!(evaluate_result(r#"{"result":{"type":"undefined"}}"#), Ok(serde_json::Value::Null));
        assert_eq!(evaluate_result(r#"{"result":{"type":"object"},"exceptionDetails":{"text":"Uncaught","exception":{"description":"Error: E"}}}"#), Err("Error: E".into()));
        assert_eq!(evaluate_result(r#"{"result":{},"exceptionDetails":{"text":"Uncaught"}}"#), Err("Uncaught".into()));
        assert!(evaluate_result("not json").is_err());
    }

    fn created(id: i64, name: &str, kind: &str, frame: &str, origin: &str) -> String {
        json!({"context": {"id": id, "origin": origin, "name": name, "uniqueId": format!("u{id}"), "auxData": {"frameId": frame, "isDefault": false, "type": kind}}}).to_string()
    }

    /// B8: the reader resets on the main frame's new Termurion context, not on a child frame's.
    #[test]
    fn main_context_is_the_main_frames() {
        let mut c = Contexts::default();
        assert!(!c.is_main_context(&created(3, "termurion-client", "isolated", "M", "https://a.invalid")), "no main frame known");
        c.set_main_frame("M");
        assert!(c.is_main_context(&created(3, "termurion-client", "isolated", "M", "https://a.invalid")));
        assert!(!c.is_main_context(&created(4, "termurion-client", "isolated", "C", "https://a.invalid")));
        assert!(!c.is_main_context("not json"));
    }

    #[test]
    fn contexts_follow_cdp() {
        let mut c = Contexts::default();
        c.set_main_frame("M");
        c.created(None, &created(3, "termurion-client", "isolated", "M", "https://a.invalid"));
        assert_eq!(c.context_for(None), Some((None, 3)));
        // A page cannot name its own world: a default context, or any other name, is ignored.
        c.created(None, &created(4, "termurion-client", "default", "M", "https://evil.invalid"));
        c.created(None, &created(5, "other", "isolated", "M", "https://evil.invalid"));
        assert_eq!(c.context_for(None), Some((None, 3)));
        let k = c.frame_key(Some("S1"), "C").expect("a child frame has a key");
        assert_eq!(c.frame_key(Some("S1"), "C"), Some(k));
        assert_eq!(c.frame_key(None, "M"), None);
        c.created(Some("S1"), &created(7, "termurion-client", "isolated", "C", "https://b.invalid"));
        assert_eq!(c.context_for(Some(k)), Some((Some("S1".into()), 7)));
        assert_eq!(c.frames(), vec![k]);
        let call = |name: &str, id: i64| json!({"name": name, "payload": "{}", "executionContextId": id}).to_string();
        assert_eq!(c.binding_called(None, &call("__termurionClient", 3)), Some((None, "https://a.invalid".into(), "{}".into())));
        assert_eq!(c.binding_called(Some("S1"), &call("__termurionClient", 7)), Some((Some(k), "https://b.invalid".into(), "{}".into())));
        // The page's own contexts, an unknown id, another session's id and another name are not Termurion's.
        assert_eq!(c.binding_called(None, &call("__termurionClient", 4)), None);
        assert_eq!(c.binding_called(None, &call("__termurionClient", 5)), None);
        assert_eq!(c.binding_called(None, &call("__termurionClient", 99)), None);
        assert_eq!(c.binding_called(Some("S1"), &call("__termurionClient", 3)), None);
        assert_eq!(c.binding_called(None, &call("__termurionClient", 7)), None);
        assert_eq!(c.binding_called(None, &call("other", 3)), None);
        assert_eq!(c.binding_called(None, "garbage"), None);
        assert_eq!(c.binding_called(None, &json!({"name": "__termurionClient", "executionContextId": 3}).to_string()), None);
        c.destroyed(None, &json!({"executionContextId": 3}).to_string());
        assert_eq!(c.context_for(None), None);
        assert_eq!(c.binding_called(None, &call("__termurionClient", 3)), None);
        c.created(None, &created(8, "termurion-client", "isolated", "M", "https://a.invalid"));
        assert_eq!(c.context_for(None), Some((None, 8)));
        c.cleared(None);
        assert_eq!(c.context_for(None), None);
        assert_eq!(c.context_for(Some(k)), Some((Some("S1".into()), 7)), "another session's contexts survive");
        c.detached("S1");
        assert_eq!(c.context_for(Some(k)), None);
        // The main frame is the one frame with no parent in the view's own target.
        c.navigated(Some("S1"), r#"{"frame":{"id":"Z"}}"#);
        c.navigated(None, r#"{"frame":{"id":"Q","parentId":"M"}}"#);
        c.created(None, &created(9, "termurion-client", "isolated", "M", "o"));
        assert_eq!(c.context_for(None), Some((None, 9)));
        c.navigated(None, r#"{"frame":{"id":"N"}}"#);
        assert_eq!(c.context_for(None), None);
        assert_eq!(c.frame_key(Some("S1"), "C"), Some(k), "the key is stable for the view's life");
    }

    /// Fix round 1, item 1: a process swap reuses numeric ids; the stale context is never picked and a
    /// late Destroyed of the old one never removes the new one. Evaluation names the unique id.
    #[test]
    fn a_reused_id_never_picks_the_stale_context() {
        let mut c = Contexts::default();
        c.set_main_frame("M");
        let made = |id: i64, unique: &str, frame: &str| json!({"context": {"id": id, "origin": "o", "name": "termurion-client", "uniqueId": unique, "auxData": {"frameId": frame, "type": "isolated"}}}).to_string();
        c.created(None, &made(3, "OLD", "M"));
        // The old document's Destroyed was lost; the new renderer reuses id 3 and a lower id 2 is stale.
        c.created(None, &made(2, "STALE", "M"));
        c.created(None, &made(3, "NEW", "M"));
        assert_eq!(c.unique_for(None), Some((None, "NEW".to_string())), "the newest context wins, never the lowest id");
        // A late Destroyed that names the old unique id removes only the old one.
        c.destroyed(None, &json!({"executionContextId": 3, "executionContextUniqueId": "OLD"}).to_string());
        assert_eq!(c.unique_for(None), Some((None, "NEW".to_string())));
        let call = json!({"name": "__termurionClient", "payload": "{}", "executionContextId": 3}).to_string();
        assert!(c.binding_called(None, &call).is_some());
        c.destroyed(None, &json!({"executionContextId": 3, "executionContextUniqueId": "NEW"}).to_string());
        assert!(c.binding_called(None, &call).is_none());
        // A context with no unique id is never recorded.
        let mut d = Contexts::default();
        d.set_main_frame("M");
        d.created(None, &json!({"context": {"id": 1, "origin": "o", "name": "termurion-client", "auxData": {"frameId": "M", "type": "isolated"}}}).to_string());
        assert!(d.is_empty());
    }

    /// Final review I4: a page that makes and removes frames without end never grows the UI queue.
    /// The host drops what the app ignores (a page's own contexts, a subframe's navigation, a
    /// Destroyed of a context it never passed, any other event name), holds the lifecycle it keeps
    /// with one wake queued at a time, and a Created and its Destroyed that meet in the filter cancel.
    #[test]
    fn a_flood_of_page_contexts_never_reaches_the_queue() {
        let mut f = EventFilter::default();
        let mut queued = 0usize;
        let mut count = |o: Offer| if matches!(o, Offer::Post | Offer::Wake) { queued += 1 };
        for i in 0..10_000i64 {
            count(f.offer(None, "Runtime.executionContextCreated", &created(i, "", "default", &format!("F{i}"), "https://evil.invalid")));
            count(f.offer(None, "Runtime.executionContextCreated", &created(i + 20_000, "worker-ish", "isolated", &format!("F{i}"), "https://evil.invalid")));
            count(f.offer(None, "Runtime.executionContextDestroyed", &json!({"executionContextId": i, "executionContextUniqueId": format!("u{i}")}).to_string()));
            count(f.offer(None, "Page.frameNavigated", &json!({"frame": {"id": format!("F{i}"), "parentId": "M", "url": "https://evil.invalid/"}}).to_string()));
            count(f.offer(Some("S"), "Page.frameNavigated", &json!({"frame": {"id": "C"}}).to_string()));
            count(f.offer(None, "Network.requestWillBeSent", "{}"));
        }
        assert_eq!(queued, 0, "nothing the app ignores is queued");
        assert_eq!(f.held(), 0);
        // 10,000 Termurion contexts made and gone between two drains: one wake, nothing left held.
        let mut wakes = 0;
        for i in 0..10_000i64 {
            let c = created(i, "termurion-client", "isolated", &format!("F{i}"), "https://evil.invalid");
            match f.offer(None, "Runtime.executionContextCreated", &c) {
                Offer::Wake => wakes += 1,
                Offer::Hold => {}
                o => panic!("{o:?}"),
            }
            assert_ne!(f.offer(None, "Runtime.executionContextDestroyed", &json!({"executionContextId": i, "executionContextUniqueId": format!("u{i}")}).to_string()), Offer::Post);
        }
        assert_eq!(wakes, 1, "one wake at a time");
        assert!(f.held() <= 1, "a Created and its Destroyed cancel: {}", f.held());
        f.take();
        // 10,000 live Termurion contexts: the filter holds at most its bound; the main frame's
        // navigation is kept (the latest only); a binding call is posted as it is.
        for i in 0..10_000i64 {
            f.offer(None, "Runtime.executionContextCreated", &created(i, "termurion-client", "isolated", &format!("F{i}"), "https://evil.invalid"));
            f.offer(None, "Page.frameNavigated", &json!({"frame": {"id": "M"}}).to_string());
        }
        let held = f.take();
        assert!(held.len() <= MAX_HELD, "{}", held.len());
        assert_eq!(held.iter().filter(|(_, n, _)| n == "Page.frameNavigated").count(), 1);
        assert_eq!(f.offer(None, crate::webhost::BINDING_EVENT, "{}"), Offer::Post);
        // Lifecycle the app needs: Cleared, attach and detach, and the Destroyed of a passed context.
        assert_eq!(f.offer(None, "Runtime.executionContextsCleared", "{}"), Offer::Wake);
        assert_eq!(f.offer(None, "Target.attachedToTarget", r#"{"sessionId":"S"}"#), Offer::Hold);
        assert_eq!(f.offer(None, "Target.detachedFromTarget", r#"{"sessionId":"S"}"#), Offer::Hold);
        assert_eq!(f.take().len(), 3);
        f.offer(None, "Runtime.executionContextCreated", &created(7, "termurion-client", "isolated", "M", "https://a.invalid"));
        f.take();
        assert_eq!(f.offer(None, "Runtime.executionContextDestroyed", r#"{"executionContextId":7,"executionContextUniqueId":"u7"}"#), Offer::Wake, "a context the app knows is told gone");
        assert_eq!(f.take().len(), 1);
        assert_eq!(f.offer(None, "Runtime.executionContextDestroyed", r#"{"executionContextId":7,"executionContextUniqueId":"u7"}"#), Offer::Drop, "once");
    }

    /// Final review I4, the wiring: the host's one DevTools receiver asks the filter before it queues
    /// anything, and decodes held lifecycle and binding events through `cdp::world_events` inside the host.
    #[test]
    fn the_host_filters_devtools_events() {
        let host = include_str!("webhost_win.rs");
        let live_host = host.split("#[cfg(test)]\nmod tests").next().unwrap();
        let sub = &live_host[live_host.find("fn devtools_subscribe(").unwrap()..live_host.find("pub fn watch_frames(").unwrap()];
        assert!(sub.contains("devtools_filter.offer(") && sub.contains("gate.note_dropped()"), "dropped before the queue");
        assert!(sub.contains("drain_held_world(") && sub.contains("handle_world_event("), "semantic host path decodes events");
        let decode_start = live_host.find("fn handle_world_event(").expect("handle_world_event");
        let decode = &live_host[decode_start..decode_start + live_host[decode_start..].find("\n}\n").unwrap()];
        assert!(decode.contains("browser_world::cdp::world_events(&mut i.contexts"), "host decodes events through cdp::world_events");
        let app = include_str!("app/browser_scripts_app.rs");
        let app = &app[..app.find("#[cfg(test)]").unwrap()];
        assert!(app.contains("Event::WorldFrame { frame, alive: true, .. } =>"));
        assert!(app.contains("Event::WorldFrame { frame, alive: false, .. } =>"));
        assert!(app.contains("Event::WorldReset { .. } =>"));
        let cdp_code = &include_str!("browser_world.rs")[include_str!("browser_world.rs").find("pub fn world_events(").unwrap()..];
        let created = &cdp_code[cdp_code.find("\"Runtime.executionContextCreated\" => {").unwrap()..cdp_code.find("\"Runtime.executionContextDestroyed\"").unwrap()];
        assert!(created.contains("if !contexts.created("), "a refused or known context emits no WorldFrame");
    }

    /// Final review I4: the table says whether it recorded a context, so the pointer table is pushed
    /// only into a context it accepted, and once per context.
    #[test]
    fn created_says_whether_it_recorded() {
        let mut c = Contexts::default();
        assert!(c.created(None, &created(1, "termurion-client", "isolated", "M", "https://a.invalid")));
        assert!(!c.created(None, &created(1, "termurion-client", "isolated", "M", "https://a.invalid")), "once per context");
        assert!(!c.created(None, &created(2, "", "default", "M", "https://a.invalid")), "a page's own context");
        assert!(!c.created(None, "not json"));
        let mut accepted = 1;
        for i in 10..10_010i64 {
            accepted += usize::from(c.created(None, &created(i, "termurion-client", "isolated", &format!("F{i}"), "https://a.invalid")));
        }
        assert_eq!(accepted, MAX_CONTEXTS, "a refused context is never reported recorded");
    }

    #[test]
    fn the_table_is_bounded() {
        let mut c = Contexts::default();
        for i in 0..(MAX_CONTEXTS as i64 + 50) {
            c.created(None, &created(i, "termurion-client", "isolated", &format!("F{i}"), "https://x.invalid"));
        }
        assert!(c.len() <= MAX_CONTEXTS);
        for i in 0..(MAX_FRAME_KEYS as u32 + 50) {
            let _ = c.frame_key(None, &format!("G{i}"));
        }
        assert_eq!(c.frame_key(None, "G-new-one-too-many"), None);
    }

    fn caps(engine: &'static str, check_reload: bool) -> crate::webhost::EngineCaps {
        crate::webhost::EngineCaps {
            engine,
            check_reload,
            native_mute: false,
            native_permission_store: false,
            extensions: crate::webhost::ExtensionSupport::Unsupported("n/a"),
        }
    }

    /// Drives a semantic setup to its end: Open, Install steps, then the checks.
    fn drive(s: &mut Setup, page: Result<&str, &str>, world: Result<&str, &str>) -> Vec<String> {
        let mut sent = Vec::new();
        while let Some(step) = s.next_step() {
            assert!(s.next_step().is_none(), "one step at a time");
            let label = match &step {
                Step::Open => {
                    sent.push("Open".into());
                    "{}"
                }
                Step::Install(w, src) => {
                    sent.push(format!("Install({w:?}, {src})"));
                    r#"{"id":"1"}"#
                }
            };
            let _ = label;
            s.answered(Ok(match step {
                Step::Open => "{}".into(),
                Step::Install(_, _) => r#"{"id":"1"}"#.into(),
            }));
        }
        let owned = |r: Result<&str, &str>| r.map(str::to_string).map_err(str::to_string);
        while let Some(check) = s.next_check() {
            assert!(s.next_check().is_none(), "one check at a time");
            sent.push(format!("{check:?}"));
            match check {
                Check::Reload => s.checked(Ok(String::new())),
                Check::Page(_) => s.checked(owned(page)),
                Check::World(_) => s.checked(owned(world)),
            }
        }
        sent
    }

    /// The run-time check, one step at a time: Open, canary + Client installs, then the isolation
    /// checks. A failed answer makes the world unavailable.
    #[test]
    fn setup_decides_per_view() {
        let mut s = Setup::new(caps("WebView2", true), &["A".into()]);
        assert_eq!(*s.state(), ClientWorld::Setting);
        let sent = drive(&mut s, Ok("\"undefined|undefined\""), Ok("\"function|number\""));
        assert_eq!(*s.state(), ClientWorld::Ready);
        assert_eq!(
            sent,
            vec![
                "Open".to_string(),
                format!("Install(Client, {CANARY})"),
                "Install(Client, A)".to_string(),
                "Reload".into(),
                "Page(\"typeof __termurionClient + '|' + typeof __termurionCanary\")".into(),
                "World(\"typeof __termurionClient + '|' + typeof __termurionCanary\")".into(),
            ],
            "{sent:?}"
        );

        let mut f = Setup::new(caps("WebView2", true), &["A".into()]);
        let _ = f.next_step();
        f.answered(Err("no".into()));
        assert!(matches!(f.state(), ClientWorld::Unavailable(_)));
        assert!(f.next_step().is_none() && f.next_check().is_none(), "nothing more is sent after a failure");

        let mut wk = Setup::new(caps("WebKit", false), &["A".into()]);
        let wk_sent = drive(&mut wk, Ok("\"undefined|undefined|undefined\""), Ok("\"function|number\""));
        assert_eq!(*wk.state(), ClientWorld::Ready);
        assert!(!wk_sent.iter().any(|x| x == "Reload"));
    }

    /// Fix round 1, item 2: answers alone prove nothing, so the view is Ready only when the page world
    /// has neither the binding nor the world's marker and the isolated world has both. Any doubt is
    /// Unavailable.
    #[test]
    fn setup_fails_closed_when_the_world_is_not_isolated() {
        let case = |page: Result<&str, &str>, world: Result<&str, &str>| {
            let mut s = Setup::new(caps("WebView2", true), &[]);
            drive(&mut s, page, world);
            s.state().clone()
        };
        let (p, w) = ("\"undefined|undefined\"", "\"function|number\"");
        assert_eq!(case(Ok(p), Ok(w)), ClientWorld::Ready);
        for (name, page, world) in [
            ("the binding exists in the page world", Ok("\"function|undefined\""), Ok(w)),
            ("the marker exists in the page world", Ok("\"undefined|number\""), Ok(w)),
            ("the binding is missing in the world", Ok(p), Ok("\"undefined|number\"")),
            ("the marker is missing in the world", Ok(p), Ok("\"function|undefined\"")),
            ("the page check failed", Err("boom"), Ok(w)),
            ("the world check failed", Ok(p), Err("boom")),
            ("the page answer is not a string", Ok("5"), Ok(w)),
            ("the world answer is not JSON", Ok(p), Ok("nope")),
        ] {
            assert!(matches!(case(page, world), ClientWorld::Unavailable(_)), "{name}");
        }
        // WebKit fails closed if the 3rd webkit handler check leaks or returns only 2 fields.
        let mut wk_leak = Setup::new(caps("WebKit", false), &[]);
        drive(&mut wk_leak, Ok("\"undefined|undefined|object\""), Ok(w));
        assert!(matches!(wk_leak.state(), ClientWorld::Unavailable(_)));
        let mut wk_short = Setup::new(caps("WebKit", false), &[]);
        drive(&mut wk_short, Ok("\"undefined|undefined\""), Ok(w));
        assert!(matches!(wk_short.state(), ClientWorld::Unavailable(_)));

        // A deadline ends it, and nothing more is sent.
        let mut d = Setup::new(caps("WebView2", true), &[]);
        let _ = d.next_step();
        d.fail("late");
        assert!(matches!(d.state(), ClientWorld::Unavailable(_)) && d.next_step().is_none() && d.next_check().is_none());
        // Legacy probe harness keeps its unchecked CDP sequence until Task 6.
        let mut u = Setup::unchecked(&[]);
        let mut n = 0;
        while let Some((m, _)) = u.next_call() {
            n += 1;
            u.answered(Ok(if m == "Page.getFrameTree" { r#"{"frameTree":{"frame":{"id":"M"}}}"#.into() } else { "{}".into() }));
        }
        assert!(n > 0);
        assert_eq!(*u.state(), ClientWorld::Ready);
        assert!(u.next_check().is_none());
    }


    fn attach_json(session: &str, ty: &str, waiting: bool) -> String {
        json!({"sessionId": session, "targetInfo": {"targetId": "T", "type": ty, "url": "https://x.invalid/"}, "waitingForDebugger": waiting}).to_string()
    }

    /// B11/P11: every auto-attached target ends with exactly one `Runtime.runIfWaitingForDebugger` on
    /// its own session, whatever its type and even when its setup fails; a target that is not an
    /// iframe is then detached (on the parent's session); a view has at most 64 child sessions.
    #[test]
    fn attached_targets_are_resumed() {
        let sources = vec!["A".to_string()];
        for ty in ["iframe", "worker", "service_worker", "shared_worker", "page", "other"] {
            for fail_first in [false, true] {
                let mut sent: Vec<(String, &str)> = Vec::new();
                match attached(&attach_json("S1", ty, true), 0) {
                    Attach::Frame { session } => {
                        assert_eq!(ty, "iframe");
                        let mut s = SessionSetup::new(&session, &sources);
                        let mut first = true;
                        while let Some((m, _)) = s.next_call() {
                            sent.push((session.clone(), m));
                            s.answered(if first && fail_first { Err("boom".into()) } else { Ok("{}".into()) });
                            first = false;
                        }
                    }
                    Attach::Resume { session } => {
                        assert_ne!(ty, "iframe");
                        sent.push((session.clone(), RESUME));
                        sent.push(("parent".into(), "Target.detachFromTarget"));
                    }
                    Attach::Ignore => panic!("{ty} is ignored"),
                }
                let resumes: Vec<_> = sent.iter().filter(|(_, m)| *m == RESUME).collect();
                assert_eq!(resumes.len(), 1, "{ty} fail_first={fail_first}: {sent:?}");
                assert_eq!(resumes[0].0, "S1");
                if ty == "iframe" {
                    assert_eq!(sent.last().map(|(_, m)| *m), Some(RESUME), "the resume is last: {sent:?}");
                    assert!(!sent.iter().any(|(_, m)| *m == "Target.detachFromTarget"), "a frame keeps its session");
                } else {
                    assert!(sent.iter().any(|(_, m)| *m == "Target.detachFromTarget"));
                }
            }
        }
        // The 65th session is resumed and never set up, even an iframe.
        assert_eq!(attached(&attach_json("S65", "iframe", true), MAX_SESSIONS), Attach::Resume { session: "S65".into() });
        assert!(matches!(attached(&attach_json("S64", "iframe", true), MAX_SESSIONS - 1), Attach::Frame { .. }));
        // No session id, no target info or a garbled body: nothing to resume.
        assert_eq!(attached("{}", 0), Attach::Ignore);
        assert_eq!(attached("nope", 0), Attach::Ignore);
        assert_eq!(detach_params("S1"), json!({"sessionId": "S1"}));
    }

    /// P22: the DevTools protocol is Rust-only and a closed set of methods; no debugging port or
    /// origin flag exists anywhere in the program.
    #[test]
    fn devtools_methods_are_a_closed_set() {
        for m in ["Page.enable", "Page.getFrameTree", "Page.addScriptToEvaluateOnNewDocument", "Page.removeScriptToEvaluateOnNewDocument", "Page.createIsolatedWorld", "Runtime.enable", "Runtime.addBinding", "Runtime.evaluate", "Target.setAutoAttach", "Runtime.runIfWaitingForDebugger", "Target.detachFromTarget", "Page.resetNavigationHistory", "Input.insertText", "Input.dispatchKeyEvent", "Input.dispatchMouseEvent", "Page.getResourceTree", "Page.getResourceContent"] {
            assert!(method_allowed(m), "{m}");
        }
        assert_eq!(ALLOWED.len(), 17);
        // Final review minor 9 (least privilege): not until the console test shows a need.
        assert!(!method_allowed("Emulation.setFocusEmulationEnabled"));
        // Final review minor 8: the table bound ruling P12 states.
        assert_eq!(MAX_CONTEXTS, 512);
        for m in ["Page.navigate", "Network.getCookies", "Runtime.callFunctionOn", "Browser.close", "Storage.getCookies", "Target.createTarget", "Fetch.enable", "Page.enable ", "page.enable", ""] {
            assert!(!method_allowed(m), "{m}");
        }
        // Every setup and session call is allowed.
        for (m, _) in setup_calls(&["x".into()]).into_iter().chain(session_calls(&["x".into()])) {
            assert!(method_allowed(m), "{m}");
        }
        // The host refuses anything else before the call is made, and no flag opens a port.
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let host = std::fs::read_to_string(root.join("webhost_win.rs")).unwrap();
        let host = host.split("#[cfg(test)]\nmod tests").next().unwrap();
        assert!(host.contains("browser_world::method_allowed(method)"), "the one DevTools sender checks the allow-list");
        let mut dirs = vec![root];
        let flag = ["remote", "-debugging"].concat();
        let origin = ["remote", "-allow-origins"].concat();
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    dirs.push(p);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    let t = std::fs::read_to_string(&p).unwrap();
                    let live = t.split("#[cfg(test)]").next().unwrap();
                    assert!(!live.contains(&flag) && !live.contains(&origin), "{p:?} names a debugging flag");
                }
            }
        }
    }

    #[test]
    fn a_world_is_only_usable_with_a_context() {
        let mut c = Contexts::default();
        c.set_main_frame("M");
        assert!(!world_usable(&ClientWorld::Ready, &c));
        c.created(None, &created(3, "termurion-client", "isolated", "M", "o"));
        assert!(world_usable(&ClientWorld::Ready, &c));
        assert!(!world_usable(&ClientWorld::Setting, &c));
        assert!(!world_usable(&ClientWorld::Unavailable("x".into()), &c));
    }

    /// Review I1: the isolation check's about:blank is not a history entry the person can go back to:
    /// after the first load that follows a check the back list is cleared, once.
    #[test]
    fn the_check_leaves_no_history_entry() {
        let mut h = HistoryReset::default();
        assert!(!h.loaded(), "nothing is cleared before a check ran");
        h.arm();
        assert!(h.loaded(), "the first load after the check clears the list");
        assert!(!h.loaded(), "only once");
        h.arm();
        h.arm();
        assert!(h.loaded() && !h.loaded());
        assert!(method_allowed(RESET_HISTORY) && RESET_HISTORY == "Page.resetNavigationHistory");
    }

    /// Review I3 (fail closed): a script registration that answers after the setup ended, or in a view
    /// whose world is Unavailable, is taken off again at once; one that answers during a running
    /// setup is kept for the setup to manage.
    #[test]
    fn late_scripts_are_removed() {
        let ok = |id: &str| Ok(json!({"identifier": id}));
        let add = "Page.addScriptToEvaluateOnNewDocument";
        assert_eq!(late_removal(true, &ClientWorld::Unavailable("timeout".into()), add, &ok("7")), Some("7".to_string()), "fail, then a late identifier");
        assert_eq!(late_removal(true, &ClientWorld::Ready, add, &ok("8")), Some("8".to_string()), "any answer after the end is late");
        assert_eq!(late_removal(false, &ClientWorld::Setting, add, &ok("9")), None, "during the setup the identifier is kept");
        assert_eq!(late_removal(false, &ClientWorld::Unavailable("x".into()), add, &ok("10")), Some("10".to_string()), "an Unavailable view keeps no script");
        assert_eq!(late_removal(true, &ClientWorld::Unavailable("x".into()), "Runtime.addBinding", &ok("11")), None);
        assert_eq!(late_removal(true, &ClientWorld::Unavailable("x".into()), add, &Err("boom".into())), None);
        assert_eq!(late_removal(true, &ClientWorld::Unavailable("x".into()), add, &Ok(json!({}))), None);
        assert_eq!(late_removal(true, &ClientWorld::Unavailable("x".into()), add, &Ok(json!({"identifier": "x".repeat(200)}))), None, "an identifier is bounded");

        let ok_id = |id: &str| Ok(json!({"id": id}));
        assert_eq!(late_install_removal(true, &ClientWorld::Unavailable("timeout".into()), &ok_id("7")), Some("7".to_string()));
        assert_eq!(late_install_removal(true, &ClientWorld::Ready, &ok_id("8")), Some("8".to_string()));
        assert_eq!(late_install_removal(false, &ClientWorld::Setting, &ok_id("9")), None);
        assert_eq!(late_install_removal(false, &ClientWorld::Unavailable("x".into()), &ok_id("10")), Some("10".to_string()));
        assert_eq!(late_install_removal(true, &ClientWorld::Unavailable("x".into()), &Err("boom".into())), None);
        assert_eq!(late_install_removal(true, &ClientWorld::Unavailable("x".into()), &Ok(json!({"id": "x".repeat(200)}))), None);
    }

    /// B10: the secret parameters are the same JSON as `evaluate_params` for the same expression.
    #[test]
    fn evaluate_params_secret_matches_evaluate_params() {
        for e in ["(async () => { const t = \"a\\\"b\"; })()", "x\ny\u{2028}\\", "</script>"] {
            let want = evaluate_params("U-1\"", e);
            let got = evaluate_params_secret("U-1\"", &crate::pwm::Secret::new(e.to_string()));
            let back: Value = serde_json::from_str(got.expose()).unwrap();
            assert_eq!(back, want, "{e:?}");
        }
    }

    #[test]
    fn page_leak_expression_names_every_engine() {
        assert!(!page_leak_expression("WebView2").is_empty());
        assert!(!page_leak_expression("WebKit").is_empty());
        assert!(!page_leak_expression("WebKitGTK").is_empty());
        assert_eq!(page_leak_expression("WebView2"), CHECK_EXPRESSION);
        assert_eq!(
            page_leak_expression("WebKit"),
            "typeof __termurionClient + '|' + typeof __termurionCanary + '|' + typeof (window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.termurionClient)"
        );
        assert!(std::panic::catch_unwind(|| page_leak_expression("UnknownEngine")).is_err());
    }
}

/// Pure CDP translation tables for `WebEngine` semantic operations (Phase 4A).
pub mod cdp {
    use serde_json::{Value, json};

    use super::{Call, Contexts, WORLD_NAME};
    use crate::browser_js::World;
    use crate::webhost::{Event, FrameId, FrameResources, KeyEvent, KeyKind, MouseButton, MouseEvent, MouseKind, PageEval};

    /// The calls that open Termurion's isolated world for a view's main target, in order.
    pub fn open_world_calls() -> Vec<Call> {
        super::setup_calls(&[])
    }

    /// `Page.addScriptToEvaluateOnNewDocument` for `world` (`worldName` only for `World::Client`).
    pub fn install_calls(world: World, source: &str) -> Call {
        let params = match world {
            World::Client => json!({"source": source, "worldName": WORLD_NAME}),
            World::Page => json!({"source": source}),
        };
        ("Page.addScriptToEvaluateOnNewDocument", params)
    }

    /// `Runtime.evaluate` parameters for an isolated world context (`uniqueContextId`).
    pub fn eval_world_params(unique: &str, script: &str) -> Value {
        super::evaluate_params(unique, script)
    }

    /// Secret-buffered `Runtime.evaluate` parameters for an isolated world context.
    pub fn eval_world_params_secret(unique: &str, script: &crate::pwm::Secret) -> crate::pwm::Secret {
        super::evaluate_params_secret(unique, script)
    }

    /// `Runtime.evaluate` parameters in the page world with explicit CSP override flag.
    pub fn eval_page_params(script: &str, how: PageEval) -> Value {
        json!({
            "expression": script,
            "awaitPromise": how.await_promise,
            "returnByValue": true,
            "userGesture": false,
            "allowUnsafeEvalBlockedByCSP": how.allow_unsafe_eval,
        })
    }

    /// `Input.dispatchKeyEvent` parameters for `e`.
    pub fn key_params(e: &KeyEvent) -> Value {
        let kind = match e.kind {
            KeyKind::Down => "keyDown",
            KeyKind::RawDown => "rawKeyDown",
            KeyKind::Up => "keyUp",
        };
        let mut v = json!({
            "type": kind,
            "key": e.key,
            "code": e.code,
            "windowsVirtualKeyCode": e.vk,
            "nativeVirtualKeyCode": e.vk,
            "modifiers": crate::browser_keys::devtools_modifiers(e.mods),
        });
        if let Some(text) = &e.text {
            v["text"] = json!(text);
            v["unmodifiedText"] = json!(text);
        }
        v
    }

    /// `Input.dispatchMouseEvent` parameters for `e`.
    pub fn mouse_params(e: &MouseEvent) -> Value {
        let kind = match e.kind {
            MouseKind::Pressed => "mousePressed",
            MouseKind::Released => "mouseReleased",
            MouseKind::Moved => "mouseMoved",
        };
        let button = match e.button {
            MouseButton::None => "none",
            MouseButton::Left => "left",
            MouseButton::Middle => "middle",
            MouseButton::Right => "right",
        };
        json!({
            "type": kind,
            "x": e.x,
            "y": e.y,
            "button": button,
            "clickCount": e.clicks,
            "modifiers": crate::browser_keys::devtools_modifiers(e.mods),
        })
    }

    /// `Input.insertText` parameters.
    pub fn insert_params(text: &str) -> Value {
        json!({ "text": text })
    }

    /// Decodes one CDP lifecycle or binding event into semantic `Event`s using `contexts`.
    pub fn world_events(contexts: &mut Contexts, session: Option<&str>, name: &str, json: &str) -> Vec<Event> {
        match name {
            "Runtime.executionContextCreated" => {
                if !contexts.created(session, json) {
                    return Vec::new();
                }
                if session.is_none() && contexts.is_main_context(json) {
                    return vec![Event::WorldFrame { view: 0, frame: None, alive: true }];
                }
                let frame_id = serde_json::from_str::<Value>(json)
                    .ok()
                    .and_then(|v| v.pointer("/context/auxData/frameId").and_then(Value::as_str).map(str::to_string));
                if let Some(fid) = frame_id
                    && let Some(k) = contexts.frame_key(session, &fid) {
                        return vec![Event::WorldFrame { view: 0, frame: Some(FrameId(k)), alive: true }];
                    }
                Vec::new()
            }
            "Runtime.executionContextDestroyed" => {
                let had_main = contexts.unique_for(None).is_some();
                let before = contexts.frames();
                contexts.destroyed(session, json);
                let now = contexts.frames();
                let mut events = Vec::new();
                if had_main && contexts.unique_for(None).is_none() {
                    events.push(Event::WorldFrame { view: 0, frame: None, alive: false });
                }
                for lost in before {
                    if !now.contains(&lost) {
                        events.push(Event::WorldFrame { view: 0, frame: Some(FrameId(lost)), alive: false });
                    }
                }
                events
            }
            "Runtime.executionContextsCleared" => {
                let before = contexts.frames();
                contexts.cleared(session);
                if session.is_none() {
                    return vec![Event::WorldReset { view: 0 }];
                }
                let now = contexts.frames();
                before
                    .into_iter()
                    .filter(|k| !now.contains(k))
                    .map(|k| Event::WorldFrame { view: 0, frame: Some(FrameId(k)), alive: false })
                    .collect()
            }
            "Page.frameNavigated" => {
                contexts.navigated(session, json);
                Vec::new()
            }
            "Target.detachedFromTarget" => {
                let Some(s) = serde_json::from_str::<Value>(json)
                    .ok()
                    .and_then(|v| v.get("sessionId").and_then(Value::as_str).map(str::to_string)) else {
                    return Vec::new();
                };
                let before = contexts.frames();
                contexts.detached(&s);
                let now = contexts.frames();
                before
                    .into_iter()
                    .filter(|k| !now.contains(k))
                    .map(|k| Event::WorldFrame { view: 0, frame: Some(FrameId(k)), alive: false })
                    .collect()
            }
            "Runtime.bindingCalled" => {
                // Frame and origin always come from the context table, never from the payload JSON.
                if let Some((frame, origin, payload)) = contexts.binding_called(session, json) {
                    vec![Event::WorldMessage {
                        view: 0,
                        frame: frame.map(FrameId),
                        origin,
                        payload,
                    }]
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        }
    }

    /// Decodes a `Page.getResourceTree` answer into bounded frame resource entries.
    pub fn resource_tree(json: &str) -> Result<Vec<FrameResources>, String> {
        crate::devtools::parse_resource_tree(json)
    }

    /// Decodes a `Page.getResourceContent` answer, enforcing `cap`.
    pub fn resource_body(json: &str, cap: usize) -> Result<Vec<u8>, String> {
        crate::devtools::decode_resource_body(json, cap)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::browser_keys::{ALT, BROADCAST_KEYS, BroadcastEvent, CTRL, ReplayStep, SHIFT, WIN, devtools_modifiers, replay_events};

        fn legacy_replay_calls(e: &BroadcastEvent) -> Vec<(&'static str, Value)> {
            match e {
                BroadcastEvent::Insert(text) => vec![("Input.insertText", json!({ "text": text }))],
                BroadcastEvent::Key { key, code, key_code, mods } => {
                    let event = |kind: &str| {
                        json!({ "type": kind, "key": key, "code": code, "windowsVirtualKeyCode": key_code, "nativeVirtualKeyCode": key_code, "modifiers": devtools_modifiers(*mods) })
                    };
                    let mut down = event(if *key == "Enter" { "keyDown" } else { "rawKeyDown" });
                    if *key == "Enter" {
                        down["text"] = json!("\r");
                        down["unmodifiedText"] = json!("\r");
                    }
                    vec![("Input.dispatchKeyEvent", down), ("Input.dispatchKeyEvent", event("keyUp"))]
                }
            }
        }

        #[test]
        fn setup_plan_matches_the_1_1_17_order() {
            let open: Vec<&'static str> = open_world_calls().into_iter().map(|(m, _)| m).collect();
            assert_eq!(open, ["Page.enable", "Runtime.enable", "Runtime.addBinding", "Target.setAutoAttach", "Page.getFrameTree"]);
            let (m1, p1) = install_calls(World::Client, "A");
            let (m2, p2) = install_calls(World::Client, "B");
            let (mp, pp) = install_calls(World::Page, "P");
            assert_eq!(m1, "Page.addScriptToEvaluateOnNewDocument");
            assert_eq!(p1, json!({"source": "A", "worldName": WORLD_NAME}));
            assert_eq!(p2, json!({"source": "B", "worldName": WORLD_NAME}));
            assert_eq!(mp, "Page.addScriptToEvaluateOnNewDocument");
            assert_eq!(pp, json!({"source": "P"}));
            let (mc, _) = super::super::create_world_call("M");
            let mut plan = open;
            plan.splice(3..3, [m1, m2]);
            plan.push(mc);
            assert_eq!(plan, ["Page.enable", "Runtime.enable", "Runtime.addBinding", "Page.addScriptToEvaluateOnNewDocument", "Page.addScriptToEvaluateOnNewDocument", "Target.setAutoAttach", "Page.getFrameTree", "Page.createIsolatedWorld"]);
            assert_eq!(eval_world_params("U5", "1"), super::super::evaluate_params("U5", "1"));
            assert_eq!(eval_world_params_secret("U5", &crate::pwm::Secret::new("1".into())).expose(), super::super::evaluate_params_secret("U5", &crate::pwm::Secret::new("1".into())).expose());
            assert_eq!(insert_params("hi"), json!({"text": "hi"}));
            assert_eq!(mouse_params(&MouseEvent { kind: MouseKind::Pressed, x: 10.0, y: 20.0, button: MouseButton::Right, clicks: 1, mods: SHIFT }), json!({"type": "mousePressed", "x": 10.0, "y": 20.0, "button": "right", "clickCount": 1, "modifiers": 8}));
        }

        #[test]
        fn page_eval_sets_csp_override_only_when_asked() {
            let with_csp = eval_page_params("1", PageEval { await_promise: true, allow_unsafe_eval: true });
            assert_eq!(with_csp["allowUnsafeEvalBlockedByCSP"], true);
            assert_eq!(with_csp["awaitPromise"], true);
            assert_eq!(with_csp["returnByValue"], true);
            assert_eq!(with_csp["userGesture"], false);
            assert_eq!(with_csp["expression"], "1");
            let default_eval = eval_page_params("1", PageEval::default());
            assert_eq!(default_eval["allowUnsafeEvalBlockedByCSP"], false);
            assert_eq!(default_eval["awaitPromise"], false);
        }

        #[test]
        fn key_params_match_replay_calls() {
            let mut events = vec![BroadcastEvent::Insert("hello".into())];
            for (key, key_code) in BROADCAST_KEYS {
                for mods in [0, SHIFT, CTRL, ALT, WIN, SHIFT | CTRL | ALT | WIN] {
                    events.push(BroadcastEvent::Key { key: (*key).to_string(), code: (*key).to_string(), key_code: *key_code, mods });
                }
            }
            for e in &events {
                let expected = legacy_replay_calls(e);
                let actual: Vec<Call> = replay_events(e)
                    .into_iter()
                    .map(|step| match step {
                        ReplayStep::Insert(text) => ("Input.insertText", insert_params(&text)),
                        ReplayStep::Key(k) => ("Input.dispatchKeyEvent", key_params(&k)),
                    })
                    .collect();
                assert_eq!(actual, expected, "{e:?}");
            }
        }

        #[test]
        fn binding_call_from_page_context_is_not_a_world_message() {
            let mut c = Contexts::default();
            c.set_main_frame("M");
            let default_ctx = json!({"context": {"id": 4, "origin": "https://page.invalid", "name": WORLD_NAME, "uniqueId": "u4", "auxData": {"frameId": "M", "isDefault": true, "type": "default"}}}).to_string();
            assert!(world_events(&mut c, None, "Runtime.executionContextCreated", &default_ctx).is_empty());
            let call = json!({"name": super::super::BINDING, "payload": "{\"t\":\"x\"}", "executionContextId": 4}).to_string();
            assert!(world_events(&mut c, None, "Runtime.bindingCalled", &call).is_empty());
        }

        #[test]
        fn binding_call_from_client_context_carries_table_origin() {
            let mut c = Contexts::default();
            c.set_main_frame("M");
            let client_ctx = json!({"context": {"id": 3, "origin": "https://real.invalid", "name": WORLD_NAME, "uniqueId": "u3", "auxData": {"frameId": "M", "isDefault": false, "type": "isolated"}}}).to_string();
            assert_eq!(
                world_events(&mut c, None, "Runtime.executionContextCreated", &client_ctx),
                vec![Event::WorldFrame { view: 0, frame: None, alive: true }]
            );
            let payload = r#"{"origin":"https://evil","t":"hi"}"#;
            let call = json!({"name": super::super::BINDING, "payload": payload, "executionContextId": 3}).to_string();
            assert_eq!(
                world_events(&mut c, None, "Runtime.bindingCalled", &call),
                vec![Event::WorldMessage { view: 0, frame: None, origin: "https://real.invalid".into(), payload: payload.into() }]
            );
            let child_ctx = json!({"context": {"id": 7, "origin": "https://sub.invalid", "name": WORLD_NAME, "uniqueId": "u7", "auxData": {"frameId": "C", "isDefault": false, "type": "isolated"}}}).to_string();
            let created = world_events(&mut c, Some("S1"), "Runtime.executionContextCreated", &child_ctx);
            let Some(Event::WorldFrame { frame: Some(fid), alive: true, .. }) = created.first().cloned() else {
                panic!("expected child WorldFrame, got {created:?}");
            };
            let child_call = json!({"name": super::super::BINDING, "payload": payload, "executionContextId": 7}).to_string();
            assert_eq!(
                world_events(&mut c, Some("S1"), "Runtime.bindingCalled", &child_call),
                vec![Event::WorldMessage { view: 0, frame: Some(fid), origin: "https://sub.invalid".into(), payload: payload.into() }]
            );
        }

        #[test]
        fn context_cleared_is_world_reset() {
            let mut c = Contexts::default();
            c.set_main_frame("M");
            let client_ctx = json!({"context": {"id": 3, "origin": "https://real.invalid", "name": WORLD_NAME, "uniqueId": "u3", "auxData": {"frameId": "M", "isDefault": false, "type": "isolated"}}}).to_string();
            world_events(&mut c, None, "Runtime.executionContextCreated", &client_ctx);
            assert_eq!(
                world_events(&mut c, None, "Runtime.executionContextsCleared", "{}"),
                vec![Event::WorldReset { view: 0 }]
            );
            assert_eq!(c.unique_for(None), None);
        }

        #[test]
        fn resource_tree_is_bounded() {
            let kids: Vec<Value> = (1..300)
                .map(|i| json!({"frame": {"id": format!("F{i}"), "url": format!("https://x.invalid/{i}")}}))
                .collect();
            let tree = json!({"frameTree": {"frame": {"id": "F0", "url": "https://x.invalid/", "mimeType": "text/html"}, "childFrames": kids}}).to_string();
            let frames = resource_tree(&tree).expect("valid tree");
            assert_eq!(frames.len(), crate::devtools::MAX_FRAMES);
            assert_eq!(frames[0].frame, None);
            assert_eq!(frames[1].frame, Some(FrameId(1)));
        }

        #[test]
        fn resource_body_decodes_base64_and_caps() {
            let b64 = json!({"content": "aGk=", "base64Encoded": true}).to_string();
            assert_eq!(resource_body(&b64, 1024), Ok(b"hi".to_vec()));
            let plain = json!({"content": "hello", "base64Encoded": false}).to_string();
            assert_eq!(resource_body(&plain, 1024), Ok(b"hello".to_vec()));
            let over = json!({"content": "a".repeat(200), "base64Encoded": false}).to_string();
            assert!(resource_body(&over, 100).is_err());
            let bad_b64 = json!({"content": "!!", "base64Encoded": true}).to_string();
            assert!(resource_body(&bad_b64, 1024).is_err());
        }

        #[test]
        fn world_events_cover_destroy_detach_and_navigated() {
            let mut c = Contexts::default();
            assert!(world_events(&mut c, None, "Page.frameNavigated", r#"{"frame":{"id":"M"}}"#).is_empty());
            let main_ctx = json!({"context": {"id": 1, "origin": "https://a.invalid", "name": WORLD_NAME, "uniqueId": "u1", "auxData": {"frameId": "M", "isDefault": false, "type": "isolated"}}}).to_string();
            assert_eq!(
                world_events(&mut c, None, "Runtime.executionContextCreated", &main_ctx),
                vec![Event::WorldFrame { view: 0, frame: None, alive: true }]
            );
            let child_ctx = json!({"context": {"id": 2, "origin": "https://b.invalid", "name": WORLD_NAME, "uniqueId": "u2", "auxData": {"frameId": "C", "isDefault": false, "type": "isolated"}}}).to_string();
            let created = world_events(&mut c, Some("S1"), "Runtime.executionContextCreated", &child_ctx);
            let Some(Event::WorldFrame { frame: Some(fid), alive: true, .. }) = created.first().cloned() else {
                panic!("expected child frame, got {created:?}");
            };
            assert_eq!(
                world_events(&mut c, None, "Runtime.executionContextDestroyed", r#"{"executionContextId":1,"executionContextUniqueId":"u1"}"#),
                vec![Event::WorldFrame { view: 0, frame: None, alive: false }]
            );
            assert_eq!(
                world_events(&mut c, Some("S1"), "Target.detachedFromTarget", r#"{"sessionId":"S1"}"#),
                vec![Event::WorldFrame { view: 0, frame: Some(fid), alive: false }]
            );
        }
    }
}
