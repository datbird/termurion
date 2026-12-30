use super::*;
use crate::trigger_eval::TriggerPrefs;
use crate::triggers::Trigger;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize};

const PREP: PumpPrep = PumpPrep { auto_composer: false, smart_logging: false, always_line_marks: false };

fn trig(regex: &str, action: &str, parameter: &str) -> Trigger {
    Trigger { regex: regex.into(), action: action.into(), parameter: parameter.into(), instant: false, enabled: true, name: String::new(), job: String::new(), match_type: 0, extra: toml::Table::new() }
}

/// 200 chunks of colored text, titles and marks, with a highlight, a mark and an alert trigger.
fn flood_pane(id: PaneId) -> Pane {
    let chunks = (0..200)
        .map(|i| {
            let mark = if i % 37 == 0 { "\x1b]1337;SetMark\x07" } else { "" };
            format!("\x1b[3{}mline {i} of pane {id} ERROR\x1b[0m done\r\n\x1b]0;pane {id} at {i}\x07{mark}", i % 8).into_bytes()
        })
        .collect();
    let p = Pane::chunked_for_test(id, chunks);
    p.screen().set_triggers(vec![trig("ERROR", "HighlightTrigger", "{#ff0000,#000000}"), trig("line 1[0-9]5 ", "MarkTrigger", ""), trig("line 7[0-9] ", "AlertTrigger", "seen")], TriggerPrefs::default());
    p
}

fn picture(p: &mut Pane) -> String {
    let mut screen = p.screen();
    let requests = screen.take_requests();
    let text = format!("{:?}\n{:?}\n{:?}\n{:?}", screen.term().grid(), screen.marks.records, screen.title(), requests);
    drop(screen);
    untimed(&text)
}

/// Each row keeps the second it was written: two copies may straddle one.
fn untimed(text: &str) -> String {
    let mut parts = text.split("time: ");
    let mut out = parts.next().unwrap_or_default().to_string();
    for part in parts {
        out.push_str("time: _");
        out.push_str(part.trim_start_matches(|c: char| c.is_ascii_digit()));
    }
    out
}

/// The main thread's side of one turn, as `App::pump_panes` and `App::pump_tail` run it: the
/// thread's results and exits, a slice for every pane the thread does not have, then the hand
/// over. `act` sees the requests of each pane that got output, as the tail's `take_requests`.
fn main_turn(t: &ParseThread, panes: &mut HashMap<PaneId, Pane>, mut act: impl FnMut(PaneId, &mut Pane)) -> bool {
    let mut parsed = Parsed::new(0, Instant::now());
    thread_turn(t, panes, &mut parsed);
    let mut more = false;
    let mut ids: Vec<PaneId> = panes.keys().copied().collect();
    ids.sort_unstable();
    for id in ids {
        if t.has(id) {
            continue;
        }
        let p = panes.get_mut(&id).unwrap();
        prep_for_pump(p, &PREP);
        let r = p.pump_until(Instant::now() + PARSE_SLICE);
        more |= r.more;
        parsed.note(0, id, r);
    }
    for (id, _) in &parsed.results {
        act(*id, panes.get_mut(id).unwrap());
    }
    more | reconcile(t, panes, &PREP)
}

/// Turns until nothing is owed anywhere and the thread has caught up.
fn run_out(t: &ParseThread, panes: &mut HashMap<PaneId, Pane>, mut act: impl FnMut(PaneId, &mut Pane)) {
    reconcile(t, panes, &PREP);
    let end = Instant::now() + Duration::from_secs(120);
    loop {
        assert!(Instant::now() < end, "the panes never caught up");
        t.drain_for_test();
        let more = main_turn(t, panes, &mut act);
        let left = panes.iter().any(|(id, p)| t.has(*id) && !t.caught_up(*id) || p.waiting_chunks_for_test() > 0 || !p.state().carry.is_empty());
        if !more && !left {
            t.drain_for_test();
            if !main_turn(t, panes, &mut act) {
                return;
            }
        }
    }
}

#[test]
fn the_thread_parses_like_the_slices() {
    let ids = [1, 2];
    let t = ParseThread::start_with(|| {});
    let mut threaded: HashMap<PaneId, Pane> = ids.iter().map(|id| (*id, flood_pane(*id))).collect();
    let mut sliced: HashMap<PaneId, Pane> = ids.iter().map(|id| (*id, flood_pane(*id))).collect();
    reconcile(&t, &mut threaded, &PREP);
    assert!(ids.iter().all(|id| t.has(*id)), "both panes parse on the thread");
    run_out(&t, &mut threaded, |_, _| {});
    loop {
        let mut more = false;
        for id in ids {
            let p = sliced.get_mut(&id).unwrap();
            prep_for_pump(p, &PREP);
            more |= p.pump_until(Instant::now() + PARSE_SLICE).more;
        }
        if !more {
            break;
        }
    }
    for id in ids {
        let (a, b) = (picture(threaded.get_mut(&id).unwrap()), picture(sliced.get_mut(&id).unwrap()));
        assert!(a.contains("Alert"), "the alert trigger fired");
        assert_eq!(a, b, "pane {id}");
    }
    // The golden inputs: every recorded pane frame, fed on the thread and directly.
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/tmux-agents/");
    let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().filter_map(|e| e.ok()?.file_name().to_str()?.strip_suffix(".raw").map(String::from)).collect();
    names.sort();
    assert!(!names.is_empty());
    for name in names {
        let raw = std::fs::read(format!("{dir}{name}.raw")).unwrap();
        let (mut on, mut off) = (crate::screen::Screen::new(120, 40), crate::screen::Screen::new(120, 40));
        test_feed(&mut on, &raw);
        off.feed(&raw);
        assert_eq!(untimed(&format!("{:?}", on.term().grid())), untimed(&format!("{:?}", off.term().grid())), "{name}");
    }
}

#[test]
fn only_plain_panes_are_eligible() {
    let plain = || Pane::chunked_for_test(1, vec![b"x".to_vec()]);
    let alive = |p: Pane| {
        // The test pane's shell has exited; the thread takes only a live one.
        let mut p = p;
        p.exited = None;
        p
    };
    let p = alive(plain());
    assert!(p.parses_alone());
    let mut gateway = plain();
    gateway.gateway = true;
    assert!(!gateway.thread_may_parse(), "a tmux gateway");
    let mut tmux = plain();
    tmux.hook_output_for_test(b"\x1bP1000p");
    assert!(!tmux.thread_may_parse(), "tmux integration");
    let mut ssh = plain();
    ssh.own_mut().ssh_hooks = crate::ssh_hook_expect::HookExpectations::accept_any();
    ssh.hook_output_for_test(b"\x1bP2000pnone 1 YQ== - Yg==\n");
    assert!(!ssh.thread_may_parse(), "SSH integration");
    let mut conductor = plain();
    conductor.conductor = Some(Box::new(crate::conductor::Conductor::new(crate::conductor::Setup::default(), None, "U")));
    assert!(!conductor.thread_may_parse(), "a conductor");
    let mut exited = plain();
    exited.exited = Some(0);
    assert!(!exited.thread_may_parse(), "an exited shell");
    let dir = crate::test_tmp::TempDir::new("parse-thread");
    let mut co = plain();
    // Only Windows runs coprocesses.
    match co.run_coprocess("echo x", false, dir.path(), std::sync::Arc::new(|| {})) {
        Ok(()) => {
            assert!(!co.thread_may_parse(), "a coprocess");
            co.stop_coprocess();
        }
        Err(e) => assert!(cfg!(unix), "{e}"),
    }
    assert!(!Pane::browser(1, 80, 24, crate::browser::BrowserIo::default()).thread_may_parse(), "a browser pane");
}

#[test]
fn an_exit_seen_by_the_thread_waits_for_the_tail() {
    let mut pane = flood_pane(1);
    // The drain cap would record the exit however much is unread once it passed.
    pane.hold_exit_cap_for_test();
    let mut panes: HashMap<PaneId, Pane> = HashMap::from([(1, pane)]);
    let t = ParseThread::start_with(|| {});
    // Held off for the first look, so it finds output unread however fast the thread is.
    let mut hold = Some(t.hold_off());
    reconcile(&t, &mut panes, &PREP);
    assert!(t.has(1));
    let mut cut_short = 0;
    let end = Instant::now() + Duration::from_secs(60);
    loop {
        assert!(Instant::now() < end, "the thread never caught up");
        let mut parsed = Parsed::new(0, Instant::now());
        thread_turn(&t, &mut panes, &mut parsed);
        let p = &panes[&1];
        let unread = p.state().source.as_ref().is_some_and(|s| (&**s as &dyn Any).downcast_ref::<crate::pane::ChunkSource>().is_some_and(|c| c.len() > 0));
        if unread {
            cut_short += 1;
            assert_eq!(p.exited, None, "no exit while output is unread");
        }
        if p.exited.is_some() {
            break;
        }
        hold = None;
        std::thread::sleep(Duration::from_micros(100));
    }
    drop(hold);
    assert!(cut_short >= 1, "the main thread looked while the thread still parsed");
    let p = &panes[&1];
    assert_eq!(p.exited, Some(0), "seen once everything was read");
    assert!(!p.ended, "the thread never handles the end");
    reconcile(&t, &mut panes, &PREP);
    assert!(!t.has(1), "an exited pane goes back to the main thread for its end");
    // The end action runs only on the main thread, after a turn's output: in pump_tail and
    // the end timer, never on the thread.
    let live = include_str!("../mod.rs").split("#[cfg(test)]\nmod tests").next().unwrap();
    let tail = live.split("fn pump_tail(").nth(1).unwrap().split("\n    }\n").next().unwrap();
    assert!(tail.contains("self.handle_ended(event_loop)"));
    let thread = include_str!("../parse_thread.rs").split("#[cfg(test)]\nmod tests").next().unwrap();
    assert!(!thread.contains("handle_ended") && !thread.contains("session_exited"));
}

fn live_mod() -> &'static str {
    include_str!("../mod.rs").split("#[cfg(test)]\nmod tests").next().unwrap()
}

fn fn_text<'a>(src: &'a str, head: &str) -> &'a str {
    let rest = src.split(head).nth(1).unwrap_or_else(|| panic!("{head}"));
    rest.split("\n    }\n").next().unwrap()
}

#[test]
fn the_draw_reads_no_pane() {
    let live = live_mod();
    let render = fn_text(live, "fn render_frame(&mut self, timing: bool)");
    // The frame is built with the thread held off every cell, and let go before the draw.
    let hold = render.find("let hold = self.frame_hold.take().or_else(|| self.parse_thread.as_ref().map(ParseThread::hold_off));").expect("the hold");
    let build = render.find("self.build_frame()").expect("the build");
    let free = render.find("drop(hold);").expect("the hold ends");
    let draw = render.find("let draw = ").expect("the draw closure");
    assert!(hold < build && build < free && free < draw, "held over the build, free over the draw");
    // The drawing and the present read no pane at all.
    let closure = &render[draw..];
    let closure = &closure[..closure.find("\n        };\n").expect("the closure ends")];
    for banned in ["self.panes", "focused_pane(", "pane_cell(", "self.tabs", ".screen()", ".state()", ".own()"] {
        assert!(!closure.contains(banned), "the drawing reads {banned}");
    }
    // The thread writes only what is behind a cell's lock: it names no pane field, and reaches
    // a pane's state through `ScreenCell::lock` alone.
    let thread = include_str!("../parse_thread.rs");
    let run = thread.split("fn run(s: &Shared)").nth(1).unwrap().split("pub(super) fn reconcile(").next().unwrap();
    for banned in ["Pane", ".pty", "self.", ".state()", ".screen()"] {
        assert!(!run.contains(banned), "the thread's loop reaches {banned}");
    }
    assert!(run.contains("cell.lock_for_parse()"));
    // `ParseState` holds everything the thread's read path writes: `parse_plain` takes only it.
    let pane = include_str!("../../pane.rs");
    let plain = pane.split("pub fn parse_plain(st: &mut ParseState, mut chunk: Vec<u8>, fresh: usize) -> PlainRead {").nth(1).unwrap().split("\n}\n").next().unwrap();
    assert!(!plain.contains("self"), "parse_plain reads no pane");
}

#[test]
fn the_switch_restores_the_old_path() {
    let live = live_mod();
    // The thread starts in one place, under the switch.
    assert_eq!(live.matches("ParseThread::start(").count(), 1, "one way in");
    let sync = fn_text(live, "fn sync_parse_thread(&mut self)");
    let (on, start) = (sync.find("parse_while_drawing").expect("the switch"), sync.find("ParseThread::start(").unwrap());
    assert!(on < start, "the thread only under the switch");
    assert!(sync.contains("give_back_all"), "turned off, every pane comes back first");
    // Off: no thread, and the slices read every pane before the tail.
    let pump = fn_text(live, "fn pump_panes(&mut self, event_loop: &ActiveEventLoop) {");
    assert!(pump.trim_end().ends_with("self.pump_tail(parsed, event_loop);"), "pump_panes ends in the tail");
    assert!(pump.contains("if let Some(t) = &self.parse_thread"), "the thread's turn only when it runs");
    // No worker is lent the panes during a frame any more.
    assert!(!live.contains("spawn_scoped") && !live.contains("parse_meanwhile"));
}

#[test]
fn a_parse_thread_panic_still_tears_down() {
    struct Boom;
    impl crate::screen_cell::OutputSource for Boom {
        fn try_read(&self) -> Read {
            panic!("a parse went wrong");
        }
        fn output_settled(&self) -> bool {
            true
        }
        fn rearm_notify(&self) {}
        fn signal(&self) -> u64 {
            0
        }
    }
    let posts = Arc::new(AtomicUsize::new(0));
    let n = posts.clone();
    let t = ParseThread::start_with(move || {
        n.fetch_add(1, Ordering::SeqCst);
    });
    let mut st = ParseState::new(crate::screen::Screen::new(10, 4));
    st.source = Some(Box::new(Boom));
    t.adopt(1, ScreenCell::new(st), PREP);
    let end = Instant::now() + Duration::from_secs(10);
    while !t.is_dead() {
        assert!(Instant::now() < end, "the panic never reached the queue");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(posts.load(Ordering::SeqCst) >= 1, "the main thread is woken for it");
    assert!(t.take_panic_for_test().is_some(), "the panic is kept for the main thread");
    // Nothing waits on a dead thread.
    // Must return on a dead thread.
    let _ = t.give_back(1);
    drop(t.hold_off());
    // The main thread re-raises it through rejoin, which tears down first.
    let thread = include_str!("../parse_thread.rs");
    let take = thread.split("pub fn take_parsed(&self) -> Parsed {").nth(1).unwrap().split("\n    }\n").next().unwrap();
    assert!(take.contains("super::rejoin::<()>(Err(e));"));
    let live = live_mod();
    let rejoin = live.split("fn rejoin<T>(").nth(1).unwrap().split("\n}\n").next().unwrap();
    let (down, up) = (rejoin.find("teardown_process();").expect("teardown"), rejoin.find("resume_unwind(e)").expect("re-raise"));
    assert!(down < up, "teardown before the re-raise, which skips the hook");
    assert_eq!(live.matches("resume_unwind(").count(), 1, "no other re-raise skips it");
}

/// The text of a request whose trigger parameter is `\0`, or its kind.
fn req_text(r: &Request) -> String {
    match r {
        Request::Trigger(t) => format!("{t:?}"),
        other => format!("{other:?}"),
    }
}

/// The line a request's text names (`L12`), if any.
fn line_of(text: &str) -> Option<usize> {
    let at = text.find(" L")?;
    text[at + 2..].split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
}

fn trigger_pane() -> Pane {
    // One line a read; the triggers fire on their words, and each names its line. Inject Data
    // comes last: its text starts the next line, so it matches again on every line after it.
    let words = ["HL", "SEND", "RUN", "CAP", "ALERT", "COPROC", "BUF", "PROF", "RPC", "plain"];
    let chunks = (0..400).map(|i| format!("row L{i} {} end\r\n", if i == 395 { "INJ" } else { words[i % words.len()] }).into_bytes()).collect();
    let mut p = Pane::chunked_for_test(1, chunks);
    // A chunked pane's shell has ended from the start: the drain cap would record that mid
    // flood on a slow run and hand the pane back, where the slices act after a slice.
    p.hold_exit_cap_for_test();
    p.screen().set_triggers(
        vec![
            trig(r"L\d+ HL", "HighlightTrigger", "{#ff0000,#000000}"),
            trig(r"L\d+ INJ", "iTermInjectTrigger", "[\\0]"),
            trig(r"L\d+ SEND", "SendTextTrigger", "\\0"),
            trig(r"L\d+ RUN", "ScriptTrigger", "echo \\0"),
            trig(r"L\d+ CAP", "CaptureTrigger", ""),
            trig(r"L\d+ ALERT", "AlertTrigger", "\\0"),
            trig(r"L\d+ COPROC", "CoprocessTrigger", "cat \\0"),
            trig(r"(L\d+) BUF", "iTermBufferInputTrigger", "0"),
            trig(r"(L\d+) PROF", "iTermSetProfileBooleanTrigger", "Silence Bell\u{1}1"),
            trig(r"(L\d+) RPC", "iTermRPCTrigger", "f()"),
        ],
        TriggerPrefs::default(),
    );
    p
}

/// Every `TriggerRequest` variant, and whether the thread stops for it (`must_act`).
#[test]
fn a_flood_with_triggers_gives_the_1_1_12_action_order() {
    use TriggerRequest as T;
    let s = String::new;
    let all = [
        (T::Alert { trigger: 0, text: s() }, false),
        (T::Notify { trigger: 0, text: s() }, false),
        (T::Bell, false),
        (T::Bounce { until_active: false }, false),
        (T::SendText(s()), true),
        (T::RunCommand(s()), false),
        (T::SetTitle(s()), false),
        (T::TabStatus { status: s(), dot: s(), text: s() }, false),
        (T::BufferInput(true), true),
        (T::ProfileSetting { key: s(), on: true }, true),
        (T::Coprocess { cmd: s(), silent: false }, true),
        (T::Captured { needs_shell_integration: false }, false),
        (T::CapturedCleared, false),
        (T::OpenPasswordManager(s()), false),
        (T::Unavailable { trigger: 0, title: s(), milestone: 0 }, false),
        (T::EnterWorkgroup { param: s() }, false),
        (T::ExitWorkgroup { leader_only: false }, false),
        (T::Invoke { invocation: s(), captures: vec![], ranges: vec![], input: s(), line: 0 }, true),
        (T::ParameterError { trigger: 0, text: s() }, false),
        (T::TooSlow, false),
        (T::SlowOffer { stats: s() }, false),
        (T::PatternTooSlow { trigger: 0 }, false),
    ];
    for (r, stops) in &all {
        assert_eq!(must_act(&Request::Trigger(r.clone())), *stops, "{r:?}");
    }
    // The slice path (1.1.12): the requests of each slice, taken after it.
    let mut sliced = trigger_pane();
    let mut want = Vec::new();
    loop {
        prep_for_pump(&mut sliced, &PREP);
        let more = sliced.pump_until(Instant::now() + PARSE_SLICE).more;
        want.extend(sliced.own_mut().take_requests().iter().map(req_text));
        if !more {
            break;
        }
    }
    let kinds = ["Alert", "SendText", "RunCommand", "Captured", "Coprocess", "BufferInput", "ProfileSetting", "Invoke"];
    for k in kinds {
        assert!(want.iter().any(|w| w.contains(k)), "{k} fired: {:?}", &want[..want.len().min(12)]);
    }
    // The thread: the same requests in the same order, and one that must act is taken before
    // the next line parses.
    let t = ParseThread::start_with(|| {});
    let mut panes = HashMap::from([(1, trigger_pane())]);
    let mut got = Vec::new();
    let mut late = Vec::new();
    run_out(&t, &mut panes, |_, p| {
        let asked = p.own_mut().take_requests();
        let shown = p.own().text();
        let last = shown.lines().filter(|l| l.contains("row L")).last().and_then(line_of);
        for r in &asked {
            let text = req_text(r);
            if must_act(r) {
                let at = line_of(&text).or_else(|| if let Request::Trigger(T::Invoke { input, .. }) = r { line_of(&format!(" {input}")) } else { None });
                if at.is_some() && at != last {
                    late.push((text.clone(), last));
                }
            }
            got.push(text);
        }
    });
    assert_eq!(got, want, "the same actions in the same order");
    assert!(late.is_empty(), "acted after more output parsed: {late:?}");
    let (a, b) = (picture(panes.get_mut(&1).unwrap()), picture(&mut sliced));
    assert_eq!(a, b, "the highlights and the injected text land alike");
    assert!(panes[&1].own().text().contains("[L395 INJ]"), "the injected text is on the screen");
}

/// The stream of a flood with `entry` at `at`, then `after`, cut in 16 KiB reads, and the bytes
/// before the entry.
fn entry_flood(at: usize, entry: &[u8], after: &[u8]) -> (Vec<Vec<u8>>, Vec<u8>) {
    let mut before = Vec::new();
    let mut n = 0;
    while before.len() < at {
        before.extend_from_slice(format!("flood line {n}\r\n").as_bytes());
        n += 1;
    }
    before.truncate(at);
    let mut all = before.clone();
    all.extend_from_slice(entry);
    all.extend_from_slice(after);
    (all.chunks(16 * 1024).map(<[u8]>::to_vec).collect(), before)
}

/// `entry_flood` for tmux: `ESC P 1000 p`, then two control-mode lines.
fn tmux_flood(at: usize) -> (Vec<Vec<u8>>, Vec<u8>) {
    entry_flood(at, crate::tmux_hook::START, b"%begin 1 1 0\n%end 1 1 0\n%output %1 after\n")
}

#[test]
fn a_tmux_entry_mid_flood_hands_the_pane_back() {
    for at in [1, 4096, 1024 * 1024] {
        let (chunks, before) = tmux_flood(at);
        let mut p = Pane::chunked_for_test(1, chunks);
        p.exited = None;
        p.state().tap = Some(Vec::new());
        let mut panes = HashMap::from([(1, p)]);
        let t = ParseThread::start_with(|| {});
        reconcile(&t, &mut panes, &PREP);
        assert!(t.has(1));
        run_out(&t, &mut panes, |_, _| {});
        assert!(!t.has(1), "tmux integration took the pane back to the main thread");
        let p = panes.get_mut(&1).unwrap();
        let fed = p.state().tap.take().unwrap();
        assert!(fed == before, "the screen got exactly the bytes before the entry (at {at}: {} of {})", fed.len(), before.len());
        let tmux: Vec<String> = p.take_tmux().iter().map(|o| format!("{o:?}")).collect();
        assert_eq!(tmux.first().map(String::as_str), Some("Enter"), "at {at}");
        let lines: Vec<String> = tmux.iter().skip(1).cloned().collect();
        assert!(lines.iter().any(|l| l.contains("37, 98, 101, 103, 105, 110")), "the %begin line came: {lines:?}");
        assert!(lines.last().is_some_and(|l| l.contains("97, 102, 116, 101, 114")), "and the %output after it, last: {lines:?}");
    }
}

/// A read that ends in what may begin an entry (a lone ESC, `ESC P 10`) keeps that end for the
/// next read and stays on the thread, as the hooks would hold it.
/// `ESC P 2000 p` (SSH integration) at 1, 4096 and 1 MiB into a flood: the pane goes back to
/// the main thread there, the screen got exactly the bytes before it, and the hook the rest.
#[test]
fn an_ssh_entry_mid_flood_hands_the_pane_back() {
    for at in [1, 4096, 1024 * 1024] {
        let (chunks, before) = entry_flood(at, crate::ssh_hook::START, b"none 1 YQ== - Yg==\n");
        let mut p = Pane::chunked_for_test(1, chunks);
        p.exited = None;
        p.own_mut().ssh_hooks = crate::ssh_hook_expect::HookExpectations::accept_any();
        p.state().tap = Some(Vec::new());
        let mut panes = HashMap::from([(1, p)]);
        let t = ParseThread::start_with(|| {});
        run_out(&t, &mut panes, |_, _| {});
        assert!(!t.has(1), "SSH integration took the pane back (at {at})");
        let p = panes.get_mut(&1).unwrap();
        assert!(p.state().tap.take().unwrap() == before, "the screen got exactly the bytes before the entry (at {at})");
        assert!(p.state().ssh_hook.active() || p.has_ssh(), "the hook took the rest (at {at})");
    }
}

/// A framer's OSC 134 in a pane where SSH recovery is allowed: back to the main thread at the
/// OSC, the screen got the bytes before it. Where recovery is not allowed it is plain output and
/// the pane stays on the thread.
#[test]
fn an_osc_134_mid_flood_hands_the_pane_back_where_recovery_is_allowed() {
    for at in [1, 4096, 1024 * 1024] {
        for allowed in [true, false] {
            let (chunks, before) = entry_flood(at, b"\x1b]134;", b":begin-recovery\x07");
            let all: Vec<u8> = chunks.concat();
            let mut p = Pane::chunked_for_test(1, chunks);
            p.exited = None;
            if allowed {
                p.state().ssh_hook.allow_recovery_at(0);
            }
            p.state().tap = Some(Vec::new());
            let mut panes = HashMap::from([(1, p)]);
            let t = ParseThread::start_with(|| {});
            reconcile(&t, &mut panes, &PREP);
            t.drain_for_test();
            if allowed {
                run_out(&t, &mut panes, |_, _| {});
                assert!(!t.has(1), "at {at}");
                let got = panes[&1].state().tap.clone().unwrap();
                assert!(got.starts_with(&before) && !got[before.len()..].starts_with(b"\x1b]134;"), "the screen got the bytes before the OSC, not the OSC (at {at})");
            } else {
                reconcile(&t, &mut panes, &PREP);
                assert!(t.has(1), "plain output stays on the thread (at {at})");
                assert!(panes[&1].state().tap.clone().unwrap() == all, "every byte reached the screen (at {at})");
            }
        }
    }
}

#[test]
fn a_read_ending_in_a_possible_entry_stays_on_the_thread() {
    let chunks: Vec<Vec<u8>> = vec![b"one \x1b".to_vec(), b"[31mred\x1b[0m two \x1bP10".to_vec(), b"x three\r\n".to_vec()];
    let mut direct = crate::screen::Screen::new(80, 24);
    direct.feed(&chunks.concat());
    let mut p = Pane::chunked_for_test(1, chunks);
    p.exited = None;
    let mut panes = HashMap::from([(1, p)]);
    let t = ParseThread::start_with(|| {});
    reconcile(&t, &mut panes, &PREP);
    t.drain_for_test();
    reconcile(&t, &mut panes, &PREP);
    assert!(t.has(1), "no entry began: the pane stays on the thread");
    assert_eq!(untimed(&format!("{:?}", panes[&1].own().term().grid())), untimed(&format!("{:?}", direct.term().grid())));
}

/// A flood source that counts the reads made after the pane was told to leave.
struct Counted {
    left: Arc<Mutex<usize>>,
    leave: Arc<Shared>,
    after: Arc<AtomicUsize>,
}

impl crate::screen_cell::OutputSource for Counted {
    fn try_read(&self) -> Read {
        let mut n = self.left.lock().unwrap();
        if *n == 0 {
            return Read::Empty;
        }
        *n -= 1;
        if self.leave.leave.load(Ordering::Acquire) != 0 {
            self.after.fetch_add(1, Ordering::SeqCst);
        }
        Read::Data(("x".repeat(16 * 1024 - 2) + "\r\n").into_bytes())
    }
    fn output_settled(&self) -> bool {
        true
    }
    fn rearm_notify(&self) {}
    fn signal(&self) -> u64 {
        0
    }
}

#[test]
fn closing_a_pane_mid_parse_waits_one_slice_at_most() {
    let t = ParseThread::start_with(|| {});
    let (left, after) = (Arc::new(Mutex::new(4000)), Arc::new(AtomicUsize::new(0)));
    let mut st = ParseState::new(crate::screen::Screen::new(80, 24));
    st.source = Some(Box::new(Counted { left: left.clone(), leave: t.shared.clone(), after: after.clone() }));
    let cell = ScreenCell::new(st);
    t.adopt(7, cell.clone(), PREP);
    t.wake(7);
    let end = Instant::now() + Duration::from_secs(10);
    while t.shared.lock().busy != Some(7) {
        assert!(Instant::now() < end, "the thread never started on the pane");
        std::thread::yield_now();
    }
    let started = Instant::now();
    assert!(t.give_back(7));
    let took = started.elapsed();
    // The slice ends after the chunk it is in: at most that read overlaps the ask. The
    // time is only a loose check (a loaded machine can hold any thread off for a while).
    assert!(after.load(Ordering::SeqCst) <= 1, "reads began after the close asked: {}", after.load(Ordering::SeqCst));
    assert!(took < Duration::from_secs(2), "the close waited {took:?}");
    let now = *left.lock().unwrap();
    assert!(now > 0, "it was mid-flood");
    std::thread::sleep(Duration::from_millis(30));
    assert_eq!(*left.lock().unwrap(), now, "nothing parses into a pane given back");
    assert!(!t.has(7));
    drop(cell);
}

/// The main thread's locks of a pane the thread floods: typing, the tail's reads (requests,
/// output flags, replies, the hand-over check) and a screen read. Each waits at most for the
/// chunk the thread is in, since the thread ends its slice and does not take the cell again while
/// one waits. The bound asserted is the longer of one `PARSE_SLICE` and this thread's longest
/// read, plus the waiter's wake-up; the median must be near zero.
#[test]
fn the_main_thread_waits_one_chunk_at_most() {
    let line = "\x1b[32mz\x1b[0m".repeat(9) + "\r\n";
    let chunk = line.repeat(16 * 1024 / line.len()).into_bytes();
    let mut p = Pane::chunked_for_test(1, vec![chunk; 3000]);
    p.exited = None;
    let mut panes = HashMap::from([(1, p)]);
    let t = ParseThread::start_with(|| {});
    reconcile(&t, &mut panes, &PREP);
    assert!(t.has(1));
    crate::screen_cell::waits::record();
    let mut turns = 0;
    let end = Instant::now() + Duration::from_secs(60);
    while turns < 300 && !t.caught_up(1) {
        assert!(Instant::now() < end, "the flood never ended");
        let p = panes.get_mut(&1).unwrap();
        // Typing, then what a tail does with the pane.
        p.input(b"k");
        let _ = p.own_mut().take_requests();
        let _ = p.state().got_output;
        let _ = p.screen().watched_output();
        // A frame takes the damage, as the window does between turns.
        let _ = p.screen().take_render_damage();
        let mut parsed = Parsed::new(0, Instant::now());
        thread_turn(&t, &mut panes, &mut parsed);
        reconcile(&t, &mut panes, &PREP);
        turns += 1;
        std::thread::sleep(Duration::from_micros(300));
    }
    let mut waits = crate::screen_cell::waits::take();
    assert!(turns >= 50 && waits.len() >= 300, "{turns} turns, {} locks: the flood ended too soon to measure", waits.len());
    waits.sort();
    let (median, worst) = (waits[waits.len() / 2], *waits.last().unwrap());
    let chunk = t.longest_read_for_test();
    eprintln!("lock waits: median {median:?}, worst {worst:?}, longest read {chunk:?}, {} locks", waits.len());
    // The margin is the waiter's wake-up after the thread lets go: a few ms when the machine
    // runs the whole suite at once.
    assert!(worst < PARSE_SLICE.max(chunk) + Duration::from_millis(10), "a lock waited {worst:?} (median {median:?}, longest read {chunk:?}, {} locks, top {:?})", waits.len(), &waits[waits.len().saturating_sub(8)..]);
    assert!(median < Duration::from_millis(1), "median wait {median:?}");
    // The tail on a quiet machine: waits of two or three slices would show here.
    let p99 = waits[waits.len() * 99 / 100];
    assert!(p99 < PARSE_SLICE.max(chunk) + Duration::from_millis(2), "the 99th percentile wait is {p99:?} (longest read {chunk:?})");
}

/// A hold that ends just as the thread decides to wait: the thread is stopped at its wait
/// (after it saw the hold, before it waits) while the hold is let go on another thread. The owed
/// pane's source sends no notify, as a reader parked at a full budget sends none, so only the
/// hold's own release (or the timed look) can wake the thread. The pane must parse soon.
#[test]
fn a_hold_released_at_the_wait_still_wakes_the_thread() {
    // A hard limit: a regression fails here instead of hanging the run.
    let t = Arc::new(ParseThread::start_with(|| {}));
    let (done, finished) = std::sync::mpsc::channel();
    let body = {
        let t = t.clone();
        std::thread::spawn(move || {
            hold_race(&t);
            let _ = done.send(());
        })
    };
    match finished.recv_timeout(Duration::from_secs(30)) {
        Ok(()) => body.join().unwrap(),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => std::panic::resume_unwind(body.join().unwrap_err()),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            t.gate_for_test(false);
            panic!("the hold race test did not finish within 30 s");
        }
    }
}

fn hold_race(t: &Arc<ParseThread>) {
    let mut st = ParseState::new(crate::screen::Screen::new(80, 24));
    st.source = Some(Box::new(crate::pane::ChunkSource::new(vec![b"after the hold\r\n".to_vec(); 50])));
    let cell = ScreenCell::new(st);
    t.gate_for_test(true);
    let hold = t.hold_off();
    t.adopt(1, cell.clone(), PREP);
    t.at_gate_for_test();
    // The release runs while the thread stands between its look and its wait.
    let release = std::thread::spawn(move || drop(hold));
    std::thread::sleep(Duration::from_millis(50));
    t.gate_for_test(false);
    release.join().unwrap();
    let left = || (&**cell.lock().source.as_ref().unwrap() as &dyn Any).downcast_ref::<crate::pane::ChunkSource>().unwrap().len();
    let end = Instant::now() + Duration::from_secs(2);
    while left() > 0 {
        assert!(Instant::now() < end, "the owed pane was never parsed after the hold ended: {} reads left", left());
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// A source another thread fills, as a pty reader does: empty whenever the parse has caught up.
struct Trickle(Arc<Mutex<VecDeque<Vec<u8>>>>);

impl crate::screen_cell::OutputSource for Trickle {
    fn try_read(&self) -> Read {
        self.0.lock().unwrap().pop_front().map_or(Read::Empty, Read::Data)
    }
    fn output_settled(&self) -> bool {
        true
    }
    fn rearm_notify(&self) {}
    fn signal(&self) -> u64 {
        0
    }
}

#[test]
fn a_flood_in_small_pieces_posts_once_a_gap() {
    // macOS reads a flood about 1 KiB at a time, and the thread catches up after nearly every
    // read. Each catch-up posted at once: 2,400 main-thread wakes a second (Task 14b).
    let queue = Arc::new(Mutex::new(VecDeque::new()));
    let mut st = ParseState::new(crate::screen::Screen::new(128, 24));
    st.source = Some(Box::new(Trickle(queue.clone())));
    let posts = Arc::new(AtomicUsize::new(0));
    let n = posts.clone();
    let t = ParseThread::start_with(move || {
        n.fetch_add(1, Ordering::SeqCst);
    });
    t.adopt(1, ScreenCell::new(st), PREP);
    t.drain_for_test();
    let _ = t.take_parsed();
    let before = posts.load(Ordering::SeqCst);
    let line = ("z".repeat(62) + "\r\n").into_bytes();
    let started = Instant::now();
    let mut pieces = 0;
    while started.elapsed() < Duration::from_millis(600) {
        queue.lock().unwrap().push_back(line.clone());
        t.wake(1);
        pieces += 1;
        // A main thread that takes every result at once, so only the thread's own pacing holds.
        let _ = t.take_parsed();
        std::thread::sleep(Duration::from_micros(100));
    }
    let gaps = started.elapsed().as_secs_f64() / POST_GAP.as_secs_f64();
    let posted = posts.load(Ordering::SeqCst) - before;
    assert!(posted as f64 <= gaps + 2.0, "{posted} posts for {pieces} pieces in {gaps:.0} gaps");
    assert!(posted >= 1);
    // The last batch is posted at the gap's end, with nothing more coming and nobody asking.
    let _ = t.take_parsed();
    let held = posts.load(Ordering::SeqCst);
    queue.lock().unwrap().push_back(line.clone());
    t.wake(1);
    let end = Instant::now() + Duration::from_secs(5);
    while posts.load(Ordering::SeqCst) == held {
        assert!(Instant::now() < end, "a batch the gap held back was never posted");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// The gap the timed tests use: far longer than any scheduling stall, so "at once" (under
/// `SOON`) and "at the gap's end" (over `HELD`) cannot be mistaken for each other.
const TEST_GAP: Duration = Duration::from_millis(200);
const SOON: Duration = Duration::from_millis(100);
const HELD: Duration = Duration::from_millis(150);

/// A thread whose posts are timed, over a source the test fills.
fn timed_thread(line_trigger: bool) -> (ParseThread, Arc<Mutex<VecDeque<Vec<u8>>>>, Arc<Mutex<Vec<Instant>>>) {
    let queue = Arc::new(Mutex::new(VecDeque::new()));
    let mut screen = crate::screen::Screen::new(128, 24);
    if line_trigger {
        screen.set_triggers(vec![trig("^z", "SendTextTrigger", "x")], TriggerPrefs::default());
    }
    let mut st = ParseState::new(screen);
    st.source = Some(Box::new(Trickle(queue.clone())));
    let times = Arc::new(Mutex::new(Vec::new()));
    let sink = times.clone();
    let t = ParseThread::start_gap(move || sink.lock().unwrap().push(Instant::now()), TEST_GAP);
    t.adopt(1, ScreenCell::new(st), PREP);
    t.drain_for_test();
    let _ = t.take_parsed();
    times.lock().unwrap().clear();
    (t, queue, times)
}

fn wait_posts(times: &Mutex<Vec<Instant>>, n: usize) {
    let end = Instant::now() + Duration::from_secs(5);
    while times.lock().unwrap().len() < n {
        assert!(Instant::now() < end, "post {n} never came");
        std::thread::sleep(Duration::from_micros(200));
    }
}

fn push(t: &ParseThread, queue: &Mutex<VecDeque<Vec<u8>>>, bytes: &[u8]) -> Instant {
    queue.lock().unwrap().push_back(bytes.to_vec());
    let at = Instant::now();
    t.wake(1);
    at
}

/// The first post, after a quiet spell and taken, so the next batch is inside the gap.
fn first_post_taken(t: &ParseThread, queue: &Mutex<VecDeque<Vec<u8>>>, times: &Mutex<Vec<Instant>>) {
    std::thread::sleep(TEST_GAP + Duration::from_millis(50));
    push(t, queue, b"aaa\r\n");
    wait_posts(times, 1);
    let _ = t.take_parsed();
}

#[test]
fn the_first_batch_after_a_quiet_spell_posts_at_once() {
    let (t, queue, times) = timed_thread(false);
    std::thread::sleep(TEST_GAP + Duration::from_millis(50));
    let pushed = push(&t, &queue, b"zzz\r\n");
    wait_posts(&times, 1);
    let late = times.lock().unwrap()[0] - pushed;
    assert!(late < SOON, "the first batch waited {late:?}");
}

#[test]
fn a_batch_inside_the_gap_waits_for_its_end() {
    let (t, queue, times) = timed_thread(false);
    first_post_taken(&t, &queue, &times);
    let pushed = push(&t, &queue, b"zzz\r\n");
    wait_posts(&times, 2);
    let late = times.lock().unwrap()[1] - pushed;
    let apart = { let v = times.lock().unwrap(); v[1] - v[0] };
    assert!(late >= HELD || apart >= HELD, "the second batch posted {late:?} after it was pushed, {apart:?} after the first");
}

#[test]
fn a_typed_echo_posts_at_once_inside_the_gap() {
    let (t, queue, times) = timed_thread(false);
    first_post_taken(&t, &queue, &times);
    t.note_typed();
    let pushed = push(&t, &queue, b"echo\r\n");
    wait_posts(&times, 2);
    let late = times.lock().unwrap()[1] - pushed;
    assert!(late < SOON, "the echo waited {late:?}");
}

#[test]
fn a_typed_echo_after_an_unrelated_flood_post_still_posts_at_once() {
    let (t, queue, times) = timed_thread(false);
    first_post_taken(&t, &queue, &times);
    // The key, then flood output whose post lands first and is taken; the echo follows inside
    // the window and must not wait for the gap (a flag the flood's post cleared made it wait).
    t.note_typed();
    push(&t, &queue, b"flood\r\n");
    wait_posts(&times, 2);
    let _ = t.take_parsed();
    let pushed = push(&t, &queue, b"echo\r\n");
    wait_posts(&times, 3);
    let late = times.lock().unwrap()[2] - pushed;
    assert!(late < SOON, "the echo waited {late:?} after a flood post");
}

#[test]
fn a_held_key_does_not_make_every_wake_a_post() {
    let (t, queue, times) = timed_thread(false);
    first_post_taken(&t, &queue, &times);
    times.lock().unwrap().clear();
    let started = Instant::now();
    let mut last_key = started - Duration::from_secs(1);
    while started.elapsed() < Duration::from_millis(600) {
        // Auto-repeat: the key refreshes the window every 30 ms.
        if last_key.elapsed() >= Duration::from_millis(30) {
            t.note_typed();
            last_key = Instant::now();
        }
        push(&t, &queue, b"flood\r\n");
        let _ = t.take_parsed();
        std::thread::sleep(Duration::from_micros(100));
    }
    let posted = times.lock().unwrap().len();
    let limit = (250.0 * started.elapsed().as_secs_f64()) as usize + 2;
    assert!(posted <= limit, "{posted} posts in {:?} under a held key (limit {limit})", started.elapsed());
    assert!(posted >= 20, "a held key still posts: {posted}");
}

#[test]
fn the_typed_window_ends() {
    let (t, queue, times) = timed_thread(false);
    first_post_taken(&t, &queue, &times);
    t.note_typed();
    std::thread::sleep(TYPED_WINDOW + Duration::from_millis(30));
    let pushed = push(&t, &queue, b"flood\r\n");
    wait_posts(&times, 2);
    let (late, apart) = { let v = times.lock().unwrap(); (v[1] - pushed, v[1] - v[0]) };
    assert!(late >= Duration::from_millis(50) || apart >= HELD, "a flood after the window posted {late:?} after it was pushed");
}

#[test]
fn a_pane_stopped_for_a_trigger_posts_at_once_inside_the_gap() {
    let (t, queue, times) = timed_thread(true);
    first_post_taken(&t, &queue, &times);
    let pushed = push(&t, &queue, b"zzz\r\n");
    wait_posts(&times, 2);
    let late = times.lock().unwrap()[1] - pushed;
    assert!(late < SOON, "the stopped pane waited {late:?}");
}

#[test]
fn post_at_rules() {
    let mut q = Queue { gap: TEST_GAP, ..Queue::default() };
    assert!(q.post_at().is_none());
    q.results.push((1, Pump { changed: true, more: false }));
    q.last_post = Some(Instant::now());
    assert!(q.post_at().unwrap() > Instant::now() + SOON, "a batch inside the gap is held");
    q.typed_at = Some(Instant::now());
    q.last_post = Some(Instant::now() - TYPED_SPACING);
    assert!(q.post_at().unwrap() <= Instant::now());
    // A key's window is not one-shot, and posts inside it keep their spacing.
    q.last_post = Some(Instant::now());
    let at = q.post_at().unwrap();
    assert!(at > Instant::now() && at <= Instant::now() + TYPED_SPACING, "spaced, not held to the gap");
    q.typed_at = Some(Instant::now() - TYPED_WINDOW - Duration::from_millis(10));
    assert!(q.post_at().unwrap() > Instant::now() + SOON);
    // A stopped pane with no adopted entry is not stopped; with one, it is.
    q.panes.push_back(Adopted { id: 1, cell: ScreenCell::new(ParseState::new(crate::screen::Screen::new(8, 2))), prep: PREP, owed: false, stopped: true, signal: 0, visible: false, vtime: 0.0 });
    assert!(q.post_at().unwrap() <= Instant::now());
    // A changed signal (an exit) goes at once, inside the gap.
    q.panes[0].stopped = false;
    assert!(q.post_at().unwrap() > Instant::now() + SOON);
    q.urgent = true;
    assert!(q.post_at().unwrap() <= Instant::now());
    q.posted = true;
    assert!(q.post_at().is_none());
}

#[test]
fn one_wake_per_batch() {
    // 64 MB in 16 KiB reads.
    let line = "y".repeat(126) + "\r\n";
    let chunk = line.repeat(128).into_bytes();
    let mut st = ParseState::new(crate::screen::Screen::new(128, 24));
    st.source = Some(Box::new(crate::pane::ChunkSource::new(vec![chunk; 4096])));
    let posts = Arc::new(AtomicUsize::new(0));
    let n = posts.clone();
    let t = ParseThread::start_with(move || {
        n.fetch_add(1, Ordering::SeqCst);
    });
    let started = Instant::now();
    t.adopt(1, ScreenCell::new(st), PREP);
    let mut takes = 0;
    let end = Instant::now() + Duration::from_secs(300);
    loop {
        assert!(Instant::now() < end, "the flood never parsed");
        // A main thread that takes every result at once, so only the thread's own pacing holds.
        std::thread::sleep(Duration::from_millis(1));
        let parsed = t.take_parsed();
        takes += 1;
        if t.caught_up(1) && parsed.results.is_empty() {
            break;
        }
    }
    let frames = started.elapsed().as_secs_f64() / POST_GAP.as_secs_f64();
    let posted = posts.load(Ordering::SeqCst);
    assert!(posted as f64 <= frames + 2.0, "{posted} posts in {frames:.0} frame intervals ({takes} takes)");
    assert!(posted >= 1);
}

#[cfg(unix)]
#[test]
fn direct_bytes_reach_the_screen_once_with_the_thread() {
    use crate::host_client::tests::{reconnect, wait_direct};
    for thread in [true, false] {
        let (name, _host) = crate::host::tests::start_host(Duration::from_secs(1));
        let t = thread.then(|| ParseThread::start_with(|| {}));
        let waker = Waker::default();
        waker.set(t.as_ref());
        let notify = || -> crate::platform::pty::Notify {
            let w = waker.clone();
            Arc::new(move || {
                w.wake(1);
            })
        };
        let mut c = reconnect(&name);
        c.set_direct(true);
        let hp = c.launch("/bin/sh -c 'stty -opost; i=0; while :; do i=$((i+1)); echo $i; done'", None, &[], 80, 24, notify()).unwrap();
        let (id, pid) = (hp.id(), hp.pid());
        // The shell dies with the test, however it ends.
        crate::test_tmp::track(pid);
        let mut all = Vec::new();
        let mut hp = Some(hp);
        for round in 0..=20 {
            let h = hp.take().unwrap();
            wait_direct(&h);
            let p = Pane::io_for_test(1, crate::pane::Io::Hosted(h), 80, 24);
            p.state().tap = Some(Vec::new());
            let mut panes = HashMap::from([(1, p)]);
            if let Some(t) = &t {
                reconcile(t, &mut panes, &PREP);
                assert!(t.has(1), "the hosted pane parses on the thread");
            }
            // At least 64 KiB reach the screen, from the thread or from the slices.
            let end = Instant::now() + Duration::from_secs(60);
            while panes[&1].state().tap.as_ref().unwrap().len() < 64 * 1024 {
                assert!(Instant::now() < end, "the output never came");
                match &t {
                    Some(_) => std::thread::sleep(Duration::from_millis(2)),
                    None => {
                        panes.get_mut(&1).unwrap().pump_until(Instant::now() + PARSE_SLICE);
                    }
                }
            }
            let mut p = panes.remove(&1).unwrap();
            if let Some(t) = &t {
                // A closing or quitting pane: the thread lets go before the read is handed back.
                t.give_back(1);
                p.take_source_back();
            }
            if round == 20 {
                c.kill_all();
                all.extend(p.state().tap.take().unwrap());
                break;
            }
            assert!(p.hand_back_direct_read(), "round {round}");
            all.extend(p.state().tap.take().unwrap());
            let Some(crate::pane::Io::Hosted(h)) = p.take_pty_for_test() else { unreachable!() };
            let at = h.offset();
            let mut h = h;
            h.detach();
            drop(h);
            c.close();
            c = reconnect(&name);
            c.set_direct(true);
            let (q, from, dropped) = c.attach(id, pid, at, notify()).unwrap();
            assert_eq!((from, dropped), (at, false));
            hp = Some(q);
        }
        let text = String::from_utf8(all).unwrap();
        let lines: Vec<&str> = text.split('\n').collect();
        // The last line may still be coming.
        for (i, l) in lines[..lines.len() - 1].iter().enumerate() {
            assert_eq!(*l, (i + 1).to_string(), "line {} (thread {thread})", i + 1);
        }
        assert!(lines.len() > 20_000, "{} lines (thread {thread})", lines.len());
    }
}

/// The real wake path as `App` wires it: the parse thread's posts and the main loop's own notify
/// both land in one queue, the main loop's events (`UserEvent::Parsed`, `UserEvent::Wake`).
#[cfg(unix)]
fn wake_path() -> (ParseThread, Waker, crate::platform::pty::Notify, std::sync::mpsc::Receiver<&'static str>) {
    let (tx, rx) = std::sync::mpsc::channel();
    let posted = Mutex::new(tx.clone());
    let t = ParseThread::start_with(move || {
        let _ = posted.lock().unwrap().send("parsed");
    });
    let waker = Waker::default();
    waker.set(Some(&t));
    let main = Mutex::new(tx);
    let main: crate::platform::pty::Notify = Arc::new(move || {
        let _ = main.lock().unwrap().send("wake");
    });
    (t, waker, main, rx)
}

/// What `App::pump_panes` does with one event: the thread's results and exits, a slice for a
/// pane the thread does not have, then the hand over.
#[cfg(unix)]
fn event_turn(t: &ParseThread, panes: &mut HashMap<PaneId, Pane>) {
    let mut parsed = Parsed::new(0, Instant::now());
    thread_turn(t, panes, &mut parsed);
    for (id, p) in panes.iter_mut() {
        if !t.has(*id) {
            prep_for_pump(p, &PREP);
            p.pump_until(Instant::now() + PARSE_SLICE);
        }
    }
    reconcile(t, panes, &PREP);
}

#[cfg(unix)]
#[test]
fn an_exit_with_no_output_wakes_the_main_loop_at_once() {
    // The shell prints, waits, marks the moment it ends, and exits with nothing more to show:
    // only the exit (the waiter's notify and the reader's end) can wake the main loop.
    let dir = crate::test_tmp::TempDir::new("exit-wake");
    let mark = dir.file("ending");
    let (t, waker, main, rx) = wake_path();
    let cmd = format!("/bin/sh -c 'printf ready; sleep 0.3; : > \"{}\"; exit 0'", mark.display());
    // When the pty last notified: the exit's own notifies come last, from its reader and waiter.
    let notified = Arc::new(Mutex::new(Instant::now()));
    let notify = {
        let (inner, at) = (pane_notify(&waker, &main, 1), notified.clone());
        Arc::new(move || {
            *at.lock().unwrap() = Instant::now();
            inner();
        })
    };
    let p = Pane::start(1, &crate::platform::pty::PtyApi, &cmd, None, &[], 80, 24, notify).unwrap();
    crate::test_tmp::track(p.shell_pid().unwrap());
    let mut panes = HashMap::from([(1, p)]);
    reconcile(&t, &mut panes, &PREP);
    assert!(t.has(1), "the thread parses the plain pane");
    let end = Instant::now() + Duration::from_secs(10);
    // Only the queue moves this loop: no key, no mouse, no timer.
    while panes[&1].exited.is_none() {
        let left = end.saturating_duration_since(Instant::now());
        if rx.recv_timeout(left).is_err() {
            let shown = panes[&1].screen().all_text().contains("ready");
            panic!("the main loop was never woken for the exit (output shown: {shown}, shell ended: {})", mark.exists());
        }
        event_turn(&t, &mut panes);
    }
    let (seen, since_notify) = (std::time::SystemTime::now(), notified.lock().unwrap().elapsed());
    let ending = std::fs::metadata(&mark).and_then(|m| m.modified()).expect("the shell marks its end before it exits");
    // The wake path itself: from the exit's last notify to the main loop's end of the pane.
    // No timer drives this loop: a missed wake is the 10 s panic above, so 1 s only leaves a loaded host room.
    assert!(since_notify < Duration::from_secs(1), "the pane ended {since_notify:?} after the exit's notify");
    // And the shell's end drove it (a loaded machine may be slow to run the shell's exit itself).
    let late = seen.duration_since(ending).unwrap_or_default();
    assert!(late < Duration::from_secs(1), "the pane ended {late:?} after the shell");
    assert!(panes[&1].screen().all_text().contains("ready"));
}

#[cfg(unix)]
#[test]
fn a_flood_through_the_wake_path_posts_about_120_a_second() {
    let (t, waker, main, rx) = wake_path();
    let p = Pane::start(1, &crate::platform::pty::PtyApi, "/bin/sh -c 'exec yes 0123456789abcdef0123456789abcdef'", None, &[], 80, 24, pane_notify(&waker, &main, 1)).unwrap();
    crate::test_tmp::track(p.shell_pid().unwrap());
    let mut panes = HashMap::from([(1, p)]);
    reconcile(&t, &mut panes, &PREP);
    assert!(t.has(1));
    while rx.try_recv().is_ok() {}
    let (mut posts, mut wakes) = (0usize, 0usize);
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(1) {
        match rx.recv_timeout(Duration::from_millis(10)) {
            Ok("parsed") => posts += 1,
            Ok(_) => wakes += 1,
            Err(_) => {}
        }
        event_turn(&t, &mut panes);
    }
    let gaps = started.elapsed().as_secs_f64() / POST_GAP.as_secs_f64();
    assert!(posts as f64 <= gaps + 3.0, "{posts} posts in {gaps:.0} gaps");
    assert!(posts >= 10, "the flood posts: {posts}");
    assert_eq!(wakes, 0, "the thread's pane never wakes the main loop itself");
}

#[test]
fn a_wake_with_no_bytes_still_posts() {
    // A wake that finds nothing still tells the main thread: it may carry an exit.
    let (t, _queue, times) = timed_thread(false);
    t.wake(1);
    wait_posts(&times, 1);
}

/// A source whose signal the test sets, as an exit or a lost host sets a real one's.
struct Flagged(Arc<AtomicU64>);

impl crate::screen_cell::OutputSource for Flagged {
    fn try_read(&self) -> Read {
        Read::Empty
    }
    fn output_settled(&self) -> bool {
        true
    }
    fn rearm_notify(&self) {}
    fn signal(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

#[test]
fn a_changed_signal_posts_at_once_inside_the_gap() {
    let flag = Arc::new(AtomicU64::new(0));
    let mut st = ParseState::new(crate::screen::Screen::new(80, 24));
    st.source = Some(Box::new(Flagged(flag.clone())));
    let times = Arc::new(Mutex::new(Vec::new()));
    let sink = times.clone();
    let t = ParseThread::start_gap(move || sink.lock().unwrap().push(Instant::now()), TEST_GAP);
    t.adopt(1, ScreenCell::new(st), PREP);
    wait_posts(&times, 1);
    let _ = t.take_parsed();
    // Inside the gap: a wake with no news waits for the gap's end, a changed signal does not.
    t.wake(1);
    wait_posts(&times, 2);
    let _ = t.take_parsed();
    let (first, second) = { let v = times.lock().unwrap(); (v[0], v[1]) };
    assert!(second - first >= HELD, "a wake with no news posted {:?} after the last post", second - first);
    flag.store(1, Ordering::SeqCst);
    let changed = Instant::now();
    t.wake(1);
    wait_posts(&times, 3);
    let late = times.lock().unwrap()[2] - changed;
    assert!(late < SOON, "the exit waited {late:?} for the gap");
}

#[test]
fn a_writer_that_outlives_the_shell_cannot_hold_the_end_on_the_thread() {
    // The shell has ended (a chunked pane's has), and output keeps coming faster than it parses.
    let chunk = ("w".repeat(126) + "\r\n").repeat(32).into_bytes();
    let mut panes: HashMap<PaneId, Pane> = HashMap::from([(1, Pane::chunked_for_test(1, vec![chunk; 20_000]))]);
    let t = ParseThread::start_with(|| {});
    reconcile(&t, &mut panes, &PREP);
    assert!(t.has(1));
    let started = Instant::now();
    while panes[&1].exited.is_none() {
        assert!(started.elapsed() < Duration::from_secs(5), "the end waited for all of the output");
        let mut parsed = Parsed::new(0, Instant::now());
        thread_turn(&t, &mut panes, &mut parsed);
        std::thread::sleep(Duration::from_millis(5));
    }
    let left = panes[&1].state().source.as_ref().map_or(0, |s| (&**s as &dyn Any).downcast_ref::<crate::pane::ChunkSource>().map_or(0, |c| c.len()));
    assert!(left > 0, "the output ran out first: the cap was not what ended it");
}

#[cfg(unix)]
#[test]
fn a_handover_that_fails_after_the_exit_still_ends_the_pane() {
    // A command that exits at once: the host says Exited while Direct is in flight, then
    // refuses the handover ("the session has ended"). Nothing else wakes the main loop.
    use crate::host_proto::Msg;
    let (name, _host) = crate::host::tests::start_host(Duration::from_secs(1));
    let c = crate::host_client::tests::reconnect(&name);
    let (t, waker, main, rx) = wake_path();
    let h = c.launch("cat", None, &[], 80, 24, pane_notify(&waker, &main, 1)).unwrap();
    crate::test_tmp::track(h.pid());
    let id = h.id();
    h.ask_for_test();
    let mut panes = HashMap::from([(1, Pane::io_for_test(1, crate::pane::Io::Hosted(h), 80, 24))]);
    reconcile(&t, &mut panes, &PREP);
    assert!(t.has(1));
    let run = |panes: &mut HashMap<PaneId, Pane>, until: Instant| {
        while panes[&1].exited.is_none() {
            match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(_) => event_turn(&t, panes),
                Err(_) => return,
            }
        }
    };
    let host_pty = |panes: &HashMap<PaneId, Pane>, m: Msg| match panes[&1].pty_for_test() {
        Some(crate::pane::Io::Hosted(h)) => h.arrive_for_test(m),
        _ => unreachable!(),
    };
    host_pty(&panes, Msg::Exited { id, code: 3 });
    run(&mut panes, Instant::now() + Duration::from_millis(300));
    assert_eq!(panes[&1].exited, None, "no end while the answer may still bring output");
    let failed = Instant::now();
    host_pty(&panes, Msg::HandoverFailed { id, reason: "the session has ended".into() });
    run(&mut panes, failed + Duration::from_secs(5));
    let took = failed.elapsed();
    assert_eq!(panes[&1].exited, Some(3), "the main loop was never woken for the end");
    // A missed wake shows as the full 5 s wait above; a loaded host only adds scheduling delay.
    assert!(took < Duration::from_secs(1), "the pane ended {took:?} after the refusal");
    c.kill_all();
}

/// The first bytes a new session writes are on its screen however the main thread and the parse
/// thread race for them: a pane handed to the thread with its first chunk waiting, over and over
/// (iTerm2 8f3ecc772 lost a new session's first tokens in a lazily made queue). Termurion's reader
/// has no such lazy state; this keeps the handoff that way, and adds no lock or copy per read.
#[test]
fn first_output_is_never_lost() {
    use alacritty_terminal::grid::Dimensions;
    let t = ParseThread::start_with(|| {});
    let mut panes: HashMap<PaneId, Pane> = HashMap::new();
    for round in 0..200u64 {
        let id = 1000 + round;
        panes.insert(id, Pane::chunked_for_test(id, vec![format!("first {round}\r\n").into_bytes(), b"second\r\n".to_vec()]));
        run_out(&t, &mut panes, |_, _| {});
        let p = panes.get_mut(&id).unwrap();
        let screen = p.screen();
        let g = screen.term().grid();
        let text: String = (0..g.screen_lines() as i32).map(|l| (0..g.columns()).map(|c| g[alacritty_terminal::index::Line(l)][alacritty_terminal::index::Column(c)].c).collect::<String>().trim_end().to_string() + "\n").collect();
        assert!(text.contains(&format!("first {round}\nsecond")), "round {round}: {text:?}");
        drop(screen);
        panes.remove(&id);
    }
}

/// A stop that comes while the thread posts what the gap held back (the queue is unlocked then) is
/// seen before it waits again: else the drop joins a thread that nothing wakes, and Termurion
/// hangs as it quits.
#[test]
fn a_stop_during_a_post_ends_the_thread() {
    use std::sync::{OnceLock, Weak};
    let shared: Arc<OnceLock<Weak<Shared>>> = Arc::default();
    let (posting, posts) = std::sync::mpsc::channel();
    let (s, posting) = (shared.clone(), Mutex::new(posting));
    let count = AtomicUsize::new(0);
    let t = ParseThread::start_gap(move || {
        let _ = posting.lock().unwrap().send(());
        if count.fetch_add(1, Ordering::Relaxed) == 0 {
            return;
        }
        // The held post returns only once the stop is set and its notify has gone by.
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end {
            if s.get().and_then(Weak::upgrade).is_some_and(|s| s.lock().stop && s.pause.load(Ordering::Acquire) > 0) {
                std::thread::sleep(Duration::from_millis(100));
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }, Duration::from_millis(500));
    let _ = shared.set(Arc::downgrade(&t.shared));
    let mut panes = HashMap::from([(1, Pane::chunked_for_test(1, vec![b"x\r\n".to_vec()]))]);
    reconcile(&t, &mut panes, &PREP);
    posts.recv_timeout(Duration::from_secs(10)).expect("the first post, at once");
    let _ = t.take_parsed();
    panes.insert(2, Pane::chunked_for_test(2, vec![b"y\r\n".to_vec()]));
    reconcile(&t, &mut panes, &PREP);
    posts.recv_timeout(Duration::from_secs(10)).expect("the post at the gap's end");
    let (ended, end) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        drop(t);
        let _ = ended.send(());
    });
    assert!(end.recv_timeout(Duration::from_secs(20)).is_ok(), "the thread never saw the stop");
}

#[test]
fn visible_pane_gets_weighted_fairness_over_hidden_flood() {
    use std::sync::atomic::AtomicBool;

    struct PacedFlood {
        reads: Arc<AtomicUsize>,
        running: Arc<AtomicBool>,
    }

    impl crate::screen_cell::OutputSource for PacedFlood {
        fn try_read(&self) -> Read {
            if !self.running.load(Ordering::Acquire) {
                return Read::Empty;
            }
            std::thread::sleep(Duration::from_micros(200));
            self.reads.fetch_add(1, Ordering::Relaxed);
            Read::Data(b"fairness flood line\r\n".to_vec())
        }
        fn output_settled(&self) -> bool {
            true
        }
        fn rearm_notify(&self) {}
        fn signal(&self) -> u64 {
            0
        }
    }

    let running = Arc::new(AtomicBool::new(true));
    let reads_vis = Arc::new(AtomicUsize::new(0));
    let reads_hid = Arc::new(AtomicUsize::new(0));

    let make_cell = |reads: Arc<AtomicUsize>| {
        let mut st = ParseState::new(crate::screen::Screen::new(80, 24));
        st.source = Some(Box::new(PacedFlood { reads, running: running.clone() }));
        ScreenCell::new(st)
    };

    let t = ParseThread::start_with(|| {});
    t.set_visible_panes(&[1]);
    t.adopt(1, make_cell(reads_vis.clone()), PREP);
    t.adopt(2, make_cell(reads_hid.clone()), PREP);

    let deadline = Instant::now() + Duration::from_secs(10);
    while (reads_vis.load(Ordering::Relaxed) + reads_hid.load(Ordering::Relaxed)) < 600 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    running.store(false, Ordering::Release);
    t.give_back(1);
    t.give_back(2);
    drop(t);

    let vis = reads_vis.load(Ordering::Relaxed);
    let hid = reads_hid.load(Ordering::Relaxed);
    assert!(hid >= 10, "hidden pane must not starve (vis={vis}, hid={hid})");
    assert!(vis >= hid * 2, "visible pane should get ~4x slices over hidden flood (vis={vis}, hid={hid})");
    assert!(vis <= hid * 8, "hidden pane should still get its ~1/5 share (vis={vis}, hid={hid})");
}

#[test]
fn queries_answer_in_unselected_tabs() {
    let (t, queue, times) = timed_thread(false);
    // Mark pane 1 as not visible (in an unselected/hidden tab).
    t.set_visible_panes(&[2]);
    first_post_taken(&t, &queue, &times);
    // Send DA1 inside the batching gap: the reply must wake immediately, not wait out TEST_GAP.
    let pushed = push(&t, &queue, b"\x1b[c");
    wait_posts(&times, 2);
    let late = times.lock().unwrap()[1] - pushed;
    assert!(late < SOON, "hidden tab query waited {late:?}");
    let parsed = t.take_parsed();
    assert!(!parsed.results.is_empty());
    let adopted = t.adopted();
    let (_, cell) = adopted.into_iter().find(|(id, _)| *id == 1).unwrap();
    let replies = std::mem::take(&mut cell.lock().replies);
    assert_eq!(replies, b"\x1b[?64;1;2;4;6;17;18;21;22;52c");

    // Also verify a direct Pane pump answers DA1 within one pump.
    crate::pane::CHUNK_WRITES.with(|w| w.borrow_mut().clear());
    let mut pane = Pane::chunked_for_test(1, vec![b"\x1b[c".to_vec()]);
    let r = pane.pump_until(Instant::now() + PARSE_SLICE);
    assert!(r.changed && !r.more);
    assert_eq!(pane.waiting_chunks_for_test(), 0);
    assert_eq!(crate::pane::CHUNK_WRITES.with(|w| std::mem::take(&mut *w.borrow_mut())), b"\x1b[?64;1;2;4;6;17;18;21;22;52c");
}
