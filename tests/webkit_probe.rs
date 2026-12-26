#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    std::process::exit(macos::run());
}

#[cfg(target_os = "macos")]
mod macos {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::process::Command;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{Receiver, channel};
    use std::thread;
    use std::time::{Duration, Instant};

    use block2::RcBlock;
    use objc2::runtime::AnyObject;
    use objc2::{MainThreadMarker, MainThreadOnly, msg_send};
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSScreen, NSView,
        NSWindow, NSWindowStyleMask,
    };
    use objc2_foundation::{
        NSArray, NSDate, NSDefaultRunLoopMode, NSError, NSPoint, NSRect, NSRunLoop,
        NSRunLoopCommonModes, NSSize, NSString, NSURL, NSURLRequest,
    };
    use objc2_web_kit::{WKContentWorld, WKWebView, WKWebViewConfiguration};
    use serde_json::{Value, json};
    use termurion::browser_js::{self, Inject, UserScript, World};
    use termurion::browser_keys;
    use termurion::browser_perms;
    use termurion::browser_world::{self, Check, ClientWorld, Setup, Step};
    use termurion::platform::browser::{
        Env, NoteReport, Rasterizer, ViewSetup, WebEngine, WebPopover, WebView, focus_window,
        foreground_root, html_setup,
    };
    use termurion::pwm::Secret;
    use termurion::webhost::{
        self, Answer, EnvOptions, Event, FrameId, KeyEvent, KeyGate, KeyKind, KeyTable, MenuEntry,
        MouseButton, MouseEvent, MouseKind, PageEval, PermAnswer, Posted, Store,
    };

    const HOSTILE: &str = include_str!("pages/hostile.html");

    fn hostile_page(body: &str, guess: &str) -> String {
        format!(
            "<!doctype html><html><head><title>hostile</title>{}</head><body>{body}</body></html>",
            HOSTILE.replace("{{GUESS}}", guess)
        )
    }

    fn hex32() -> String {
        let mut b = [0u8; 16];
        getrandom::fill(&mut b).expect("random");
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    fn wrapped_client(code: &str) -> String {
        browser_js::wrap(&UserScript {
            id: "probe",
            code: code.to_string(),
            inject: Inject::DocumentStart,
            main_frame_only: false,
            world: World::Client,
        })
    }

    fn has_gui_session(mtm: MainThreadMarker) -> Result<(), String> {
        let out = Command::new("launchctl")
            .arg("managername")
            .output()
            .map_err(|e| format!("launchctl managername failed: {e}"))?;
        let mgr = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if mgr != "Aqua" {
            return Err(format!("launchctl managername is {mgr:?}, expected \"Aqua\""));
        }
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        if NSScreen::screens(mtm).is_empty() {
            return Err("NSScreen.screens is empty".to_string());
        }
        Ok(())
    }

    fn pump_until(timeout: Duration, mut done: impl FnMut() -> bool) -> bool {
        let start = Instant::now();
        let rl = NSRunLoop::currentRunLoop();
        while !done() {
            if start.elapsed() >= timeout {
                return false;
            }
            let date = NSDate::dateWithTimeIntervalSinceNow(0.01);
            unsafe {
                rl.runMode_beforeDate(NSDefaultRunLoopMode, &date);
            }
        }
        true
    }

    fn drain_events(rx: &Receiver<Posted>, out: &mut Vec<Event>) {
        while let Ok(p) = rx.try_recv() {
            if let Some(ev) = p.event {
                out.push(ev);
            }
        }
    }

    fn pump_events_until(
        rx: &Receiver<Posted>,
        out: &mut Vec<Event>,
        timeout: Duration,
        mut pred: impl FnMut(&[Event]) -> bool,
    ) -> bool {
        pump_until(timeout, || {
            drain_events(rx, out);
            pred(out)
        })
    }

    fn make_window(mtm: MainThreadMarker) -> Result<(objc2::rc::Retained<NSWindow>, isize), String> {
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(800.0, 600.0));
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                frame,
                NSWindowStyleMask::Titled,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        let content = window.contentView().ok_or("window has no contentView")?;
        let ptr = objc2::rc::Retained::as_ptr(&content) as isize;
        Ok((window, ptr))
    }

    fn make_env() -> Result<Env, String> {
        let got: Rc<RefCell<Option<Result<Env, String>>>> = Rc::new(RefCell::new(None));
        let g = got.clone();
        Env::create(
            Store::BrowserDevNull,
            std::path::Path::new("/tmp"),
            None,
            &EnvOptions::default(),
            Box::new(move |r| *g.borrow_mut() = Some(r)),
        );
        got.borrow_mut().take().unwrap_or_else(|| Err("Env::create did not run".to_string()))
    }

    fn start_http_server(html: &'static str) -> (String, Arc<AtomicBool>, thread::JoinHandle<()>) {
        start_http_server_string(html.to_string())
    }

    fn start_http_server_string(html: String) -> (String, Arc<AtomicBool>, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).ok();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_t = stop.clone();
        let handle = thread::spawn(move || {
            let body = html.into_bytes();
            while !stop_t.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let mut buf = [0u8; 1024];
                        let _ = stream.read(&mut buf);
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.write_all(&body);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        (format!("http://127.0.0.1:{}/", addr.port()), stop, handle)
    }

    fn origin_of_url(url: &str) -> String {
        url.trim_end_matches('/').to_string()
    }

    struct ProbeHarness<'a> {
        view: &'a WebView,
        rx: &'a Receiver<Posted>,
        events: Vec<Event>,
        next_tok: u64,
        main_ready: bool,
        world_frames: Vec<FrameId>,
        script_done: HashMap<u64, Result<String, String>>,
        world_messages: Vec<(Option<FrameId>, String, String)>,
        page_messages: Vec<(String, String)>,
    }

    impl<'a> ProbeHarness<'a> {
        fn new(view: &'a WebView, rx: &'a Receiver<Posted>) -> Self {
            Self {
                view,
                rx,
                events: Vec::new(),
                next_tok: 100,
                main_ready: false,
                world_frames: Vec::new(),
                script_done: HashMap::new(),
                world_messages: Vec::new(),
                page_messages: Vec::new(),
            }
        }

        fn tok(&mut self) -> u64 {
            self.next_tok += 1;
            self.next_tok
        }

        fn drain(&mut self) {
            while let Ok(p) = self.rx.try_recv() {
                if let Some(ev) = p.event {
                    match &ev {
                        Event::WorldFrame { frame: None, alive, .. } => {
                            self.main_ready = *alive;
                        }
                        Event::WorldFrame { frame: Some(f), alive: true, .. } => {
                            if !self.world_frames.contains(f) {
                                self.world_frames.push(*f);
                            }
                        }
                        Event::WorldFrame { frame: Some(f), alive: false, .. } => {
                            self.world_frames.retain(|x| x != f);
                        }
                        Event::WorldReset { .. } => {
                            self.main_ready = false;
                            self.world_frames.clear();
                        }
                        Event::ScriptDone { token, json, .. } => {
                            self.script_done.insert(*token, json.clone());
                        }
                        Event::WorldMessage { frame, origin, payload, .. } => {
                            self.world_messages.push((*frame, origin.clone(), payload.clone()));
                        }
                        Event::Message { json, source, .. } => {
                            self.page_messages.push((source.clone(), json.clone()));
                        }
                        _ => {}
                    }
                    self.events.push(ev);
                }
            }
        }

        fn wait(&mut self, timeout: Duration, mut pred: impl FnMut(&Self) -> bool) -> bool {
            pump_until(timeout, || {
                self.drain();
                pred(self)
            })
        }

        fn eval_world(&mut self, frame: Option<FrameId>, script: &str) -> Result<Value, String> {
            let t = self.tok();
            self.view.eval_in_world(frame, script, t);
            if !self.wait(Duration::from_secs(10), |h| h.script_done.contains_key(&t)) {
                return Err("eval_in_world timed out".to_string());
            }
            let raw = self.script_done.remove(&t).unwrap()?;
            serde_json::from_str(&raw).map_err(|e| format!("bad eval_world JSON ({e}): {raw}"))
        }

        fn eval_page(&mut self, script: &str) -> Result<Value, String> {
            let t = self.tok();
            self.view.eval_in_page(None, script, PageEval::default(), t);
            if !self.wait(Duration::from_secs(10), |h| h.script_done.contains_key(&t)) {
                return Err("eval_in_page timed out".to_string());
            }
            let raw = self.script_done.remove(&t).unwrap()?;
            serde_json::from_str(&raw).map_err(|e| format!("bad eval_page JSON ({e}): {raw}"))
        }

        fn drive_setup(&mut self, client_sources: &[String]) -> Result<(), String> {
            let mut setup = Setup::new(self.view.caps(), client_sources);
            while *setup.state() == ClientWorld::Setting {
                if let Some(step) = setup.next_step() {
                    let t = self.tok();
                    match step {
                        Step::Open => self.view.open_world(t),
                        Step::Install(world, src) => {
                            self.view.install_world_script(world, &src, true, t);
                        }
                    }
                    if !self.wait(Duration::from_secs(10), |h| h.script_done.contains_key(&t)) {
                        return Err("setup step timed out".to_string());
                    }
                    let res = self.script_done.remove(&t).unwrap();
                    setup.answered(res);
                    continue;
                }
                let Some(check) = setup.next_check() else {
                    return Err("setup stalled with no next_step or next_check".to_string());
                };
                match check {
                    Check::Reload => {
                        return Err("WebKit caps.check_reload must not yield Check::Reload".to_string());
                    }
                    Check::Page(expr) => {
                        let t = self.tok();
                        self.view.eval_in_page(None, expr, PageEval::default(), t);
                        if !self.wait(Duration::from_secs(10), |h| h.script_done.contains_key(&t)) {
                            return Err("Check::Page timed out".to_string());
                        }
                        let res = self.script_done.remove(&t).unwrap();
                        setup.checked(res);
                    }
                    Check::World(expr) => {
                        if !self.wait(Duration::from_secs(10), |h| h.main_ready) {
                            return Err("timed out waiting for main_ready in Check::World".to_string());
                        }
                        let t = self.tok();
                        self.view.eval_in_world(None, expr, t);
                        if !self.wait(Duration::from_secs(10), |h| h.script_done.contains_key(&t)) {
                            return Err("Check::World timed out".to_string());
                        }
                        let res = self.script_done.remove(&t).unwrap();
                        setup.checked(res);
                    }
                }
            }
            if *setup.state() != ClientWorld::Ready {
                return Err(format!("setup ended in {:?}, expected Ready", setup.state()));
            }
            self.view.set_world_open(true);
            Ok(())
        }
    }

    fn test_hello(mtm: MainThreadMarker) -> Result<(), String> {
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(800.0, 600.0));
        let (window, _) = make_window(mtm)?;
        let content = window.contentView().ok_or("window has no contentView")?;
        let config = unsafe { WKWebViewConfiguration::new(mtm) };
        let web_view = unsafe {
            WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), frame, &config)
        };
        content.addSubview(&web_view);

        let url = NSURL::URLWithString(&NSString::from_str("about:blank"))
            .ok_or("bad about:blank NSURL")?;
        let req = unsafe { NSURLRequest::requestWithURL(&url) };
        unsafe {
            let _ = web_view.loadRequest(&req);
        }

        let loaded = pump_until(Duration::from_secs(10), || unsafe { !web_view.isLoading() });
        if !loaded {
            return Err("timed out waiting for about:blank to finish loading".to_string());
        }

        let answer: Rc<RefCell<Option<Result<i32, String>>>> = Rc::new(RefCell::new(None));
        let answer_cb = answer.clone();
        let block = RcBlock::new(move |val: *mut AnyObject, err: *mut NSError| {
            let res = if !err.is_null() {
                let e = unsafe { &*err };
                Err(format!("JS error: {}", e.localizedDescription()))
            } else if val.is_null() {
                Err("JS returned null".to_string())
            } else {
                let obj = unsafe { &*val };
                let n: i32 = unsafe { msg_send![obj, intValue] };
                Ok(n)
            };
            *answer_cb.borrow_mut() = Some(res);
        });

        let body = NSString::from_str("return 1+1");
        let page_world = unsafe { WKContentWorld::pageWorld(mtm) };
        unsafe {
            web_view.callAsyncJavaScript_arguments_inFrame_inContentWorld_completionHandler(
                &body,
                None,
                None,
                &page_world,
                Some(&block),
            );
        }

        let got = pump_until(Duration::from_secs(10), || answer.borrow().is_some());
        if !got {
            return Err("timed out waiting for callAsyncJavaScript".to_string());
        }
        match answer.borrow_mut().take().unwrap() {
            Ok(2) => Ok(()),
            Ok(other) => Err(format!("expected 2, got {other}")),
            Err(e) => Err(e),
        }
    }

    fn test_navigates_and_reports(mtm: MainThreadMarker) -> Result<(), String> {
        let (url, stop, srv) = start_http_server("<!doctype html><html><head><title>Probe Title</title></head><body>ok</body></html>");
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                main_responses: true,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 1, (0, 0, 800, 600), setup, tx);
            view.navigate(&url);
            let mut events = Vec::new();
            let ok = pump_events_until(&rx, &mut events, Duration::from_secs(10), |evs| {
                evs.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
                    && evs.iter().any(|e| matches!(e, Event::Title(_, t) if t == "Probe Title"))
            });
            if !ok {
                return Err(format!("missing expected events: {events:?}"));
            }
            let pos_start = events.iter().position(|e| matches!(e, Event::Starting { .. })).ok_or("no Starting")?;
            let pos_commit = events.iter().position(|e| matches!(e, Event::Committed { .. })).ok_or("no Committed")?;
            let pos_nav = events.iter().position(|e| matches!(e, Event::Navigated { ok: true, http: 200, .. })).ok_or(format!("no Navigated ok/200 in {events:?}"))?;
            let pos_title = events.iter().position(|e| matches!(e, Event::Title(_, t) if t == "Probe Title")).ok_or("no Title")?;
            if !(pos_start < pos_commit && pos_commit < pos_nav) {
                return Err(format!("wrong order: start={pos_start}, commit={pos_commit}, nav={pos_nav}"));
            }
            if pos_title < pos_commit {
                return Err(format!("title arrived before commit: title={pos_title}, commit={pos_commit}"));
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    fn test_refused_navigation_is_cancelled(mtm: MainThreadMarker) -> Result<(), String> {
        let (url, stop, srv) = start_http_server("<!doctype html><html><head><title>Safe Page</title></head><body>safe</body></html>");
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                allowed_schemes: Some(vec!["http".into(), "https".into()]),
                main_responses: true,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 2, (0, 0, 800, 600), setup, tx);
            view.navigate(&url);
            let mut events = Vec::new();
            let loaded = pump_events_until(&rx, &mut events, Duration::from_secs(10), |evs| {
                evs.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            });
            if !loaded {
                return Err(format!("initial page did not load: {events:?}"));
            }
            events.clear();

            // From a web page, both `javascript:` and `file:` must never commit.
            view.navigate("javascript:document.title='hacked'");
            view.navigate("file:///etc/passwd");
            let _ = pump_until(Duration::from_millis(800), || {
                drain_events(&rx, &mut events);
                false
            });
            if events.iter().any(|e| matches!(e, Event::Committed { .. } | Event::Navigated { ok: true, .. })) {
                return Err(format!("refused navigation committed: {events:?}"));
            }
            if events.iter().any(|e| matches!(e, Event::Title(_, t) if t == "hacked")) {
                return Err(format!("javascript: navigation ran: {events:?}"));
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    fn test_parked_navigation_waits_for_the_gate(mtm: MainThreadMarker) -> Result<(), String> {
        let (url, stop, srv) = start_http_server("<!doctype html><html><head><title>Gated</title></head><body>ok</body></html>");
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let gate = Arc::new(AtomicBool::new(false));
            let setup = ViewSetup {
                nav_gate: Some(gate.clone()),
                guard_local_schemes: true,
                main_responses: true,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 3, (0, 0, 800, 600), setup, tx);
            view.navigate(&url);
            let mut events = Vec::new();
            let parked = pump_events_until(&rx, &mut events, Duration::from_secs(5), |evs| {
                evs.iter().any(|e| matches!(e, Event::Parked { .. }))
            });
            if !parked {
                return Err(format!("expected Event::Parked, got {events:?}"));
            }
            if events.iter().any(|e| matches!(e, Event::Starting { .. } | Event::Committed { .. } | Event::Navigated { .. })) {
                return Err(format!("parked navigation started/committed early: {events:?}"));
            }
            let parked_url = events.iter().find_map(|e| match e {
                Event::Parked { url, .. } => Some(url.clone()),
                _ => None,
            }).unwrap();

            events.clear();
            gate.store(true, Ordering::SeqCst);
            view.navigate(&parked_url);
            let loaded = pump_events_until(&rx, &mut events, Duration::from_secs(10), |evs| {
                evs.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            });
            if !loaded {
                return Err(format!("unparked navigation did not complete: {events:?}"));
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    fn test_hidden_tab_view_is_hidden(mtm: MainThreadMarker) -> Result<(), String> {
        let (url, stop, srv) = start_http_server("<!doctype html><html><head><title>Tab Kept</title></head><body>kept</body></html>");
        let res = (|| {
            let env = make_env()?;
            let (win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                main_responses: true,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 4, (0, 0, 800, 600), setup, tx);
            view.navigate(&url);
            let mut events = Vec::new();
            let loaded = pump_events_until(&rx, &mut events, Duration::from_secs(10), |evs| {
                evs.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            });
            if !loaded {
                return Err(format!("page did not load: {events:?}"));
            }

            let content = win.contentView().ok_or("no contentView")?;
            let subviews = content.subviews();
            if subviews.count() == 0 {
                return Err("WKWebView was not added as subview".to_string());
            }
            let sub: objc2::rc::Retained<NSView> = subviews.objectAtIndex(0);

            view.set_visible(false);
            if !sub.isHidden() {
                return Err("expected subview.isHidden() == true after set_visible(false)".to_string());
            }
            // Subview stays in hierarchy and keeps its URL.
            if content.subviews().count() == 0 {
                return Err("subview was removed instead of hidden".to_string());
            }
            let wv: &WKWebView = sub.downcast_ref::<WKWebView>().ok_or("subview is not WKWebView")?;
            let kept = unsafe { wv.URL() }.and_then(|u| u.absoluteString()).map(|s| s.to_string());
            if kept.as_deref() != Some(url.as_str()) {
                return Err(format!("hidden view lost URL: {kept:?} vs {url}"));
            }

            view.set_visible(true);
            if sub.isHidden() {
                return Err("expected subview.isHidden() == false after set_visible(true)".to_string());
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    fn test_page_cannot_reach_client_world(mtm: MainThreadMarker) -> Result<(), String> {
        let html = hostile_page("<p>hostile</p>", &hex32());
        let (url, stop, srv) = start_http_server_string(html);
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                web_message: true,
                main_responses: true,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 10, (0, 0, 800, 600), setup, tx);
            let mut h = ProbeHarness::new(&view, &rx);
            h.drive_setup(&[wrapped_client("globalThis.__probeInstalled = 1;")])?;
            h.main_ready = false;
            view.navigate(&url);
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err(format!("hostile page did not load with main_ready: {:?}", h.events));
            }
            if h.eval_page("typeof __termurionClient")? != json!("undefined") {
                return Err("page sees __termurionClient".to_string());
            }
            if h.eval_page("typeof __termurionCanary")? != json!("undefined") {
                return Err("page sees __termurionCanary".to_string());
            }
            if h.eval_page("typeof (window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.termurionClient)")? != json!("undefined") {
                return Err("page sees window.webkit.messageHandlers.termurionClient".to_string());
            }
            if h.eval_page(browser_world::page_leak_expression("WebKit"))? != json!("undefined|undefined|undefined") {
                return Err("page_leak_expression failed".to_string());
            }
            // Page's planted Object.prototype.toJSON & sessionSecret getter must not affect client world.
            let c0_str = h.eval_page("window.__counts()")?;
            let c0: Value = serde_json::from_str(c0_str.as_str().ok_or("counts not string")?)
                .map_err(|e| format!("bad counts JSON: {e}"))?;
            let client_json = h.eval_world(None, "JSON.stringify({a: 1, sessionSecret: 'ok'})")?;
            if client_json != json!("{\"a\":1,\"sessionSecret\":\"ok\"}") {
                return Err(format!("page prototype polluted client JSON.stringify: {client_json}"));
            }
            for _ in 0..5 {
                if h.eval_world(None, "(async () => { const a = 21; return await Promise.resolve(a).then(x => x * 2); })()")? != json!(42) {
                    return Err("client async eval failed".to_string());
                }
            }
            let c1_str = h.eval_page("window.__counts()")?;
            let c1: Value = serde_json::from_str(c1_str.as_str().ok_or("counts not string")?)
                .map_err(|e| format!("bad counts JSON: {e}"))?;
            // Page's eval_in_page (!await_promise) uses evaluateJavaScript:inFrame:inContentWorld:,
            // so reading c0 does not trigger Promise.prototype.then, and client eval must not either.
            let then0 = c0["then"].as_u64().unwrap_or(0);
            let then1 = c1["then"].as_u64().unwrap_or(0);
            if then1 != then0 {
                return Err(format!("client .then() leaked to page recorder: c0={c0}, c1={c1}"));
            }
            for k in ["slice", "join", "stringify", "toString", "indexOf", "toJSON", "getter", "setter"] {
                if c1[k] != json!(0) {
                    return Err(format!("client eval triggered page recorder {k}: c1={c1}"));
                }
            }
            if h.eval_world(None, "globalThis.__probeInstalled")? != json!(1) {
                return Err("client script did not install".to_string());
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    fn test_page_message_is_never_a_world_message(mtm: MainThreadMarker) -> Result<(), String> {
        let html = hostile_page("<p>forge</p>", &hex32());
        let (url, stop, srv) = start_http_server_string(html);
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                web_message: true,
                main_responses: true,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 11, (0, 0, 800, 600), setup, tx);
            let mut h = ProbeHarness::new(&view, &rx);
            h.drive_setup(&[])?;
            h.main_ready = false;
            view.navigate(&url);
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("page did not load".to_string());
            }
            let wm_before = h.world_messages.len();
            let pm_before = h.page_messages.len();
            let got = h.eval_page("(function(){ window.__forge(); window.chrome.webview.postMessage({ world: 'Client', h: 'probeEcho', b: { forged: true } }); return 'ok'; })()")?;
            if got != json!("ok") {
                return Err(format!("forge eval returned {got}"));
            }
            if !h.wait(Duration::from_secs(5), |h| {
                h.page_messages[pm_before..].iter().any(|(_, j)| j.contains("forged"))
            }) {
                return Err(format!("forged page postMessage did not arrive as Event::Message: {:?}", &h.page_messages[pm_before..]));
            }
            let _ = h.wait(Duration::from_millis(250), |_| false);
            if h.world_messages.len() != wm_before {
                return Err(format!("page postMessage became Event::WorldMessage: {:?}", &h.world_messages[wm_before..]));
            }
            if !h.page_messages[pm_before..].iter().all(|(src, _)| src.starts_with(&url)) {
                return Err(format!("unexpected page message source: {:?}", &h.page_messages[pm_before..]));
            }

            // When setup.web_message is false, termurionPage is not registered at all.
            let (tx2, rx2) = channel();
            let setup2 = ViewSetup {
                guard_local_schemes: true,
                web_message: false,
                main_responses: true,
                ..Default::default()
            };
            let view2 = WebView::create(&env, parent, 12, (0, 0, 800, 600), setup2, tx2);
            let mut h2 = ProbeHarness::new(&view2, &rx2);
            h2.drive_setup(&[])?;
            view2.navigate(&url);
            if !h2.wait(Duration::from_secs(10), |h| {
                h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("view2 did not load".to_string());
            }
            if h2.eval_page("typeof (window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.termurionPage)")? != json!("undefined") {
                return Err("termurionPage registered when web_message=false".to_string());
            }
            let _ = h2.eval_page("(function(){ window.__forge(); return 'ok'; })()");
            let _ = h2.wait(Duration::from_millis(250), |_| false);
            if !h2.page_messages.is_empty() || !h2.world_messages.is_empty() {
                return Err("messages arrived when web_message=false".to_string());
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    fn test_frame_message_carries_its_own_origin(mtm: MainThreadMarker) -> Result<(), String> {
        let (cross_url, stop_c, srv_c) = start_http_server("<!doctype html><html><head><title>cross</title></head><body><p>cross</p></body></html>");
        let main_html = hostile_page(&format!("<iframe id=\"cf\" src=\"{cross_url}\"></iframe>"), &hex32());
        let (main_url, stop_m, srv_m) = start_http_server_string(main_html);
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                web_message: true,
                main_responses: true,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 13, (0, 0, 800, 600), setup, tx);
            let mut h = ProbeHarness::new(&view, &rx);
            let script = wrapped_client("if (window.top !== window) { window.webkit.messageHandlers.probeEcho.postMessage({ where: location.origin, origin: 'https://spoofed.invalid' }); }");
            h.drive_setup(&[script])?;
            h.main_ready = false;
            h.world_frames.clear();
            view.navigate(&main_url);
            let want_origin = origin_of_url(&cross_url);
            if !h.wait(Duration::from_secs(10), |h| {
                h.world_messages.iter().any(|(f, _, body)| f.is_some() && body.contains("probeEcho"))
            }) {
                return Err(format!("missing subframe WorldMessage: frames={:?}, msgs={:?}", h.world_frames, h.world_messages));
            }
            let (frame, origin, _) = h.world_messages.iter().find(|(f, _, b)| f.is_some() && b.contains("probeEcho")).unwrap();
            if *origin != want_origin {
                return Err(format!("expected subframe origin {want_origin:?}, got {origin:?}"));
            }
            let fid = frame.unwrap();
            if !view.list_frames().contains(&fid) {
                return Err(format!("list_frames {:?} missing {fid:?}", view.list_frames()));
            }
            Ok(())
        })();
        stop_m.store(true, Ordering::Relaxed);
        stop_c.store(true, Ordering::Relaxed);
        let _ = srv_m.join();
        let _ = srv_c.join();
        res
    }

    fn test_eval_reaches_a_cross_origin_frame(mtm: MainThreadMarker) -> Result<(), String> {
        let (cross_url, stop_c, srv_c) = start_http_server("<!doctype html><html><head><title>cross-title</title></head><body><p>cross</p></body></html>");
        let main_html = hostile_page(&format!("<iframe id=\"cf\" src=\"{cross_url}\"></iframe>"), &hex32());
        let (main_url, stop_m, srv_m) = start_http_server_string(main_html);
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                web_message: true,
                main_responses: true,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 14, (0, 0, 800, 600), setup, tx);
            let mut h = ProbeHarness::new(&view, &rx);
            h.drive_setup(&[wrapped_client("globalThis.__frameTag = 'world';")])?;
            h.main_ready = false;
            h.world_frames.clear();
            view.navigate(&main_url);
            if !h.wait(Duration::from_secs(10), |h| h.main_ready && !view.list_frames().is_empty()) {
                return Err("cross-origin iframe did not register".to_string());
            }
            let frames = view.list_frames();
            let cross_frame = frames[0];
            let got = h.eval_world(Some(cross_frame), "location.origin + '|' + document.title + '|' + globalThis.__frameTag")?;
            let want = format!("{}|cross-title|world", origin_of_url(&cross_url));
            if got != json!(want) {
                return Err(format!("cross-origin frame eval expected {want:?}, got {got:?}"));
            }
            if h.eval_world(Some(FrameId(999_999)), "1").is_ok() {
                return Err("unknown FrameId should fail".to_string());
            }
            Ok(())
        })();
        stop_m.store(true, Ordering::Relaxed);
        stop_c.store(true, Ordering::Relaxed);
        let _ = srv_m.join();
        let _ = srv_c.join();
        res
    }

    fn test_world_survives_navigation(mtm: MainThreadMarker) -> Result<(), String> {
        let html1 = hostile_page("<p>page1</p>", &hex32());
        let (url1, stop1, srv1) = start_http_server_string(html1);
        let (url2, stop2, srv2) = start_http_server("<!doctype html><html><head><title>Page Two</title></head><body><p>page2</p></body></html>");
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                web_message: true,
                main_responses: true,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 15, (0, 0, 800, 600), setup, tx);
            let mut h = ProbeHarness::new(&view, &rx);
            h.drive_setup(&[wrapped_client("globalThis.__probeAlive = 7;")])?;
            h.main_ready = false;
            view.navigate(&url1);
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("first navigation did not finish".to_string());
            }
            if h.eval_world(None, "21 * 2")? != json!(42) {
                return Err("first page world eval failed".to_string());
            }

            h.events.clear();
            h.main_ready = false;
            view.navigate(&url2);
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready
                    && h.events.iter().any(|e| matches!(e, Event::WorldReset { .. }))
                    && h.events.iter().any(|e| matches!(e, Event::WorldFrame { frame: None, alive: true, .. }))
                    && h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err(format!("second navigation missing WorldReset/WorldFrame/Navigated: {:?}", h.events));
            }
            if h.eval_world(None, "globalThis.__probeAlive")? != json!(7) {
                return Err("installed client script missing after second navigation".to_string());
            }
            if h.eval_world(None, "document.title")? != json!("Page Two") {
                return Err("eval_in_world(None) failed after second navigation".to_string());
            }
            Ok(())
        })();
        stop1.store(true, Ordering::Relaxed);
        stop2.store(true, Ordering::Relaxed);
        let _ = srv1.join();
        let _ = srv2.join();
        res
    }

    fn test_isolation_check_reaches_ready(mtm: MainThreadMarker) -> Result<(), String> {
        let html = hostile_page("<p>ready</p>", &hex32());
        let (url, stop, srv) = start_http_server_string(html);
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                web_message: true,
                main_responses: true,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 16, (0, 0, 800, 600), setup, tx);
            let mut h = ProbeHarness::new(&view, &rx);
            // Drive Setup on a brand-new WebView before any navigation, matching browser_app.rs.
            h.drive_setup(&[wrapped_client("globalThis.__setupRan = 1;")])?;
            h.main_ready = false;
            view.navigate(&url);
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("navigation after setup did not finish".to_string());
            }
            if h.eval_world(None, "globalThis.__setupRan")? != json!(1) {
                return Err("script installed during Setup did not run after navigate".to_string());
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    fn test_secret_eval_leaves_no_page_trace(mtm: MainThreadMarker) -> Result<(), String> {
        let html = hostile_page("<p>secret</p>", &hex32());
        let (url, stop, srv) = start_http_server_string(html);
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                web_message: true,
                main_responses: true,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 17, (0, 0, 800, 600), setup, tx);
            let mut h = ProbeHarness::new(&view, &rx);
            h.drive_setup(&[])?;
            h.main_ready = false;
            view.navigate(&url);
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("hostile page did not load".to_string());
            }
            let secret = hex32();
            let expr = browser_js::call_js_secret(
                "window.webkit.messageHandlers.probeEcho.postMessage({ sessionSecret: s }); return typeof s + ':' + s.length;",
                &json!({}),
                "s",
                &Secret::new(secret.clone()),
            )?;
            let t = h.tok();
            let wm_before = h.world_messages.len();
            view.eval_in_world_secret(None, &expr, t);
            drop(expr);
            if !h.wait(Duration::from_secs(10), |h| h.script_done.contains_key(&t)) {
                return Err("eval_in_world_secret timed out".to_string());
            }
            let res_json = h.script_done.remove(&t).unwrap()?;
            if res_json != "\"string:32\"" {
                return Err(format!("unexpected eval_in_world_secret result: {res_json}"));
            }
            if !h.wait(Duration::from_secs(5), |h| {
                h.world_messages[wm_before..].iter().any(|(_, _, body)| body.contains(&secret))
            }) {
                return Err("client-world secret message did not arrive".to_string());
            }
            let _ = h.wait(Duration::from_millis(250), |_| false);
            let report = h.eval_page("window.__report()")?;
            let report_str = report.as_str().ok_or("window.__report() did not return string")?;
            if report_str.len() <= 100 {
                return Err(format!("page report too short: {}", report_str.len()));
            }
            if report_str.contains(&secret) {
                return Err("secret leaked into hostile page report".to_string());
            }
            if h.page_messages.iter().any(|(_, j)| j.contains(&secret)) {
                return Err("secret leaked into page Event::Message".to_string());
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    fn test_page_shim_survives_webkit_replacement(mtm: MainThreadMarker) -> Result<(), String> {
        let html = "<!doctype html><html><head><title>shim</title></head><body>ok</body></html>";
        let (url, stop, srv) = start_http_server(html);
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                web_message: true,
                main_responses: true,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 18, (0, 0, 800, 600), setup, tx);
            let mut h = ProbeHarness::new(&view, &rx);
            view.navigate(&url);
            if !h.wait(Duration::from_secs(10), |h| {
                h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("page did not load".to_string());
            }
            // Replace window.webkit (or window.webkit.messageHandlers when window.webkit is
            // non-configurable in WebKit) with a Proxy calling window.chrome.webview.postMessage.
            let got = h.eval_page(
                "const post = window.chrome.webview.postMessage.bind(window.chrome.webview); \
                 const proxyHandlers = new Proxy({}, { get: function(_t, n) { return { postMessage: function(b) { return post({ h: String(n), b: b }); } }; } }); \
                 try { Object.defineProperty(window, 'webkit', { value: { messageHandlers: proxyHandlers }, configurable: true }); } \
                 catch (_e) { Object.defineProperty(window.webkit, 'messageHandlers', { value: proxyHandlers, configurable: true }); } \
                 window.webkit.messageHandlers.localTest.postMessage({ ok: 1 }); \
                 'sent'",
            )?;
            if got != json!("sent") {
                return Err(format!("shim replacement eval returned {got}"));
            }
            if !h.wait(Duration::from_secs(5), |h| {
                h.page_messages
                    .iter()
                    .any(|(_, j)| j.contains("localTest") && j.contains("\"ok\":1"))
            }) {
                return Err(format!("replaced webkit message did not arrive: {:?}", h.page_messages));
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    fn test_world_open_gates_client_messages(mtm: MainThreadMarker) -> Result<(), String> {
        let html = "<!doctype html><html><head><title>gate</title></head><body>gate</body></html>";
        let (url, stop, srv) = start_http_server(html);
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                web_message: true,
                main_responses: true,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 19, (0, 0, 800, 600), setup, tx);
            let mut h = ProbeHarness::new(&view, &rx);

            let t0 = h.tok();
            view.open_world(t0);
            if !h.wait(Duration::from_secs(5), |h| h.script_done.contains_key(&t0)) {
                return Err("open_world timed out".to_string());
            }
            let _ = h.script_done.remove(&t0);
            if !h.wait(Duration::from_secs(5), |h| h.main_ready) {
                return Err("hello did not fire on open_world".to_string());
            }

            // Install a secret-bearing script while world_open == false: it must NOT execute
            // immediately on the unverified document.
            let t1 = h.tok();
            view.install_world_script(
                World::Client,
                &wrapped_client("globalThis.__ranSecret = 1; window.webkit.messageHandlers.probeEcho.postMessage({ secret: 'topsecret' });"),
                true,
                t1,
            );
            if !h.wait(Duration::from_secs(5), |h| h.script_done.contains_key(&t1)) {
                return Err("install_world_script timed out".to_string());
            }
            let _ = h.script_done.remove(&t1);
            if h.eval_world(None, "typeof globalThis.__ranSecret")? != json!("undefined") {
                return Err("secret-bearing client script executed immediately while world_open=false".to_string());
            }

            // Non-hello client messages must be dropped while world_open == false.
            let _ = h.eval_world(
                None,
                "globalThis.__termurionClient('{\"h\":\"probeEcho\",\"b\":{\"closed\":true}}'); 'ok'",
            )?;
            let _ = h.wait(Duration::from_millis(250), |_| false);
            if !h.world_messages.is_empty() {
                return Err(format!("WorldMessage arrived while world_open=false: {:?}", h.world_messages));
            }

            // Navigate while world_open == false: hello arrives, but non-hello script messages are dropped.
            h.main_ready = false;
            view.navigate(&url);
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("page did not load".to_string());
            }
            let _ = h.wait(Duration::from_millis(250), |_| false);
            if !h.world_messages.is_empty() {
                return Err(format!("document-start WorldMessage arrived while world_open=false: {:?}", h.world_messages));
            }

            // Once set_world_open(true) is called, client messages are delivered.
            view.set_world_open(true);
            let _ = h.eval_world(
                None,
                "globalThis.__termurionClient('{\"h\":\"probeEcho\",\"b\":{\"open\":true}}'); 'ok'",
            )?;
            if !h.wait(Duration::from_secs(5), |h| {
                h.world_messages.iter().any(|(_, _, p)| p.contains("\"open\":true"))
            }) {
                return Err("WorldMessage did not arrive after set_world_open(true)".to_string());
            }

            // Removing the last script while !world_open also removes world-hello.js.
            let (tx2, rx2) = channel();
            let setup2 = ViewSetup {
                guard_local_schemes: true,
                main_responses: true,
                ..Default::default()
            };
            let view2 = WebView::create(&env, parent, 20, (0, 0, 800, 600), setup2, tx2);
            let mut h2 = ProbeHarness::new(&view2, &rx2);
            let to = h2.tok();
            view2.open_world(to);
            h2.wait(Duration::from_secs(5), |h| h.script_done.contains_key(&to));
            let _ = h2.script_done.remove(&to);
            let ti = h2.tok();
            view2.install_world_script(World::Client, browser_world::CANARY, true, ti);
            if !h2.wait(Duration::from_secs(5), |h| h.script_done.contains_key(&ti)) {
                return Err("canary install timed out".to_string());
            }
            let id_json = h2.script_done.remove(&ti).unwrap()?;
            let id_val: Value = serde_json::from_str(&id_json).map_err(|e| e.to_string())?;
            let id = id_val["id"].as_str().ok_or("missing id")?;
            view2.remove_world_script(id);
            h2.events.clear();
            h2.main_ready = false;
            view2.navigate(&url);
            if !h2.wait(Duration::from_secs(10), |h| {
                h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("view2 navigation did not finish".to_string());
            }
            let _ = h2.wait(Duration::from_millis(250), |_| false);
            if h2.main_ready {
                return Err("WORLD_HELLO_JS still ran after remove_world_script emptied scripts while !world_open".to_string());
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    fn test_eval_handles_statements_and_promises(mtm: MainThreadMarker) -> Result<(), String> {
        let html = "<!doctype html><html><head><title>eval</title></head><body>ok</body></html>";
        let (url, stop, srv) = start_http_server(html);
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                main_responses: true,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 21, (0, 0, 800, 600), setup, tx);
            let mut h = ProbeHarness::new(&view, &rx);
            h.drive_setup(&[])?;
            h.main_ready = false;
            view.navigate(&url);
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("page did not load".to_string());
            }

            // eval_in_page with await_promise: false (evaluateJavaScript:inFrame:inContentWorld:).
            if h.eval_page("const a = 20; let b = 22; a + b")? != json!(42) {
                return Err("eval_in_page const/let failed".to_string());
            }
            if h.eval_page("window.__p1 = 10; window.__p2 = 32; window.__p1 + window.__p2")? != json!(42) {
                return Err("eval_in_page multi-statement failed".to_string());
            }

            // eval_in_page with await_promise: true (callAsyncJavaScript:).
            let t_async1 = h.tok();
            view.eval_in_page(
                None,
                "const a = 21; return await Promise.resolve(a * 2);",
                PageEval { await_promise: true, allow_unsafe_eval: true },
                t_async1,
            );
            if !h.wait(Duration::from_secs(5), |h| h.script_done.contains_key(&t_async1)) {
                return Err("eval_in_page await_promise statement timed out".to_string());
            }
            if h.script_done.remove(&t_async1).unwrap()? != "42" {
                return Err("eval_in_page await_promise statement failed".to_string());
            }

            let t_async2 = h.tok();
            view.eval_in_page(
                None,
                "Promise.resolve(99)",
                PageEval { await_promise: true, allow_unsafe_eval: false },
                t_async2,
            );
            if !h.wait(Duration::from_secs(5), |h| h.script_done.contains_key(&t_async2)) {
                return Err("eval_in_page await_promise expr timed out".to_string());
            }
            if h.script_done.remove(&t_async2).unwrap()? != "99" {
                return Err("eval_in_page await_promise expr failed".to_string());
            }

            // eval_in_world statements and async statements.
            if h.eval_world(None, "const x = 19; let y = 23; x + y")? != json!(42) {
                return Err("eval_in_world const/let failed".to_string());
            }
            if h.eval_world(None, "const x = 21; return await Promise.resolve(x * 2);")? != json!(42) {
                return Err("eval_in_world async statement failed".to_string());
            }

            // eval_in_world_secret SyncProgram must return its completion value, not undefined.
            let t_sec_sync = h.tok();
            let sec_sync = Secret::new("const sx = 40; sx + 2".to_string());
            view.eval_in_world_secret(None, &sec_sync, t_sec_sync);
            if !h.wait(Duration::from_secs(5), |h| h.script_done.contains_key(&t_sec_sync)) {
                return Err("eval_in_world_secret sync program timed out".to_string());
            }
            if h.script_done.remove(&t_sec_sync).unwrap()? != "42" {
                return Err("eval_in_world_secret sync program failed".to_string());
            }

            // execute_script.
            let t_exec = h.tok();
            view.execute_script("const s = 'exec'; s + 'ok'", t_exec);
            if !h.wait(Duration::from_secs(5), |h| h.script_done.contains_key(&t_exec)) {
                return Err("execute_script timed out".to_string());
            }
            if h.script_done.remove(&t_exec).unwrap()? != "\"execok\"" {
                return Err("execute_script statement failed".to_string());
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    fn test_scheme_serves_termurion_page(mtm: MainThreadMarker) -> Result<(), String> {
        let env = make_env()?;
        let (_win, parent) = make_window(mtm)?;
        let (tx, rx) = channel();
        let setup = ViewSetup {
            guard_local_schemes: true,
            web_message: true,
            main_responses: true,
            resource_filters: vec![
                "iterm2-about:*".into(),
                "iterm2-file:*".into(),
                "iterm2-ssh:*".into(),
            ],
            ..Default::default()
        };
        let view = WebView::create(&env, parent, 22, (0, 0, 800, 600), setup, tx);
        let mut h = ProbeHarness::new(&view, &rx);
        view.navigate_termurion("iterm2-about:settings");
        if !h.wait(Duration::from_secs(5), |h| {
            h.events.iter().any(|e| matches!(e, Event::Request { .. }))
        }) {
            return Err(format!("expected Event::Request for iterm2-about:settings: {:?}", h.events));
        }
        let (token, url, context, _top_url) = h.events.iter().find_map(|e| match e {
            Event::Request { token, url, context, top_url, .. } => Some((*token, url.clone(), *context, top_url.clone())),
            _ => None,
        }).unwrap();
        if url != "iterm2-about:settings" || context != webhost::CONTEXT_DOCUMENT {
            return Err(format!("unexpected Request: url={url}, context={context}"));
        }
        let nonce = termurion::browser_pages::new_nonce();
        let html = termurion::browser_settings_page::document(
            &termurion::browser_settings_page::PageState {
                adblock_enabled: false,
                adblock_url: String::new(),
                dev_null: false,
                show_extensions: false,
            },
            &nonce,
        ).ok_or("settings document failed")?;
        view.answer_request(token, Answer::Respond {
            status: 200,
            mime: "text/html; charset=utf-8".into(),
            body: html.into_bytes(),
            headers: termurion::browser_pages::response_headers(&nonce),
        });
        if !h.wait(Duration::from_secs(10), |h| {
            h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
        }) {
            return Err(format!("iterm2-about:settings did not navigate ok: {:?}", h.events));
        }
        let title = h.eval_page("document.title")?;
        if title.as_str().is_none_or(|t| t.is_empty()) {
            return Err(format!("settings page did not render title: {title}"));
        }

        // A view without scheme filters (e.g. popover/tool with "*") must not register handlers.
        let (tx_no, rx_no) = channel();
        let setup_no = ViewSetup {
            guard_local_schemes: true,
            resource_filters: vec!["*".into()],
            main_responses: true,
            ..Default::default()
        };
        let view_no = WebView::create(&env, parent, 29, (0, 0, 800, 600), setup_no, tx_no);
        let mut h_no = ProbeHarness::new(&view_no, &rx_no);
        view_no.navigate_termurion("iterm2-about:settings");
        if !h_no.wait(Duration::from_secs(5), |h| {
            h.events.iter().any(|e| matches!(e, Event::Navigated { ok: false, .. }))
        }) {
            return Err(format!("unfiltered view did not fail custom scheme load: {:?}", h_no.events));
        }
        if h_no.events.iter().any(|e| matches!(e, Event::Request { .. })) {
            return Err(format!("unfiltered view emitted Event::Request: {:?}", h_no.events));
        }
        Ok(())
    }

    fn test_scheme_request_from_web_page_is_blocked(mtm: MainThreadMarker) -> Result<(), String> {
        let html = "<!doctype html><html><head><title>WebPage</title></head><body>\
            <iframe id=\"f\" src=\"iterm2-file:///etc/hosts\"></iframe>\
            <img id=\"im\" src=\"iterm2-about:settings\">\
            </body></html>";
        let (url, stop, srv) = start_http_server(html);
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                main_responses: true,
                resource_filters: vec![
                    "iterm2-about:*".into(),
                    "iterm2-file:*".into(),
                    "iterm2-ssh:*".into(),
                ],
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 23, (0, 0, 800, 600), setup, tx);
            let mut h = ProbeHarness::new(&view, &rx);
            view.navigate(&url);
            let mut answered = std::collections::HashSet::new();
            let mut seen_requests = Vec::new();
            let _ = h.wait(Duration::from_secs(5), |h| {
                for ev in &h.events {
                    if let Event::Request { token, url: rurl, context, top_url, .. } = ev
                        && answered.insert(*token)
                    {
                        seen_requests.push((rurl.clone(), *context, top_url.clone()));
                        view.answer_request(*token, Answer::Block);
                    }
                }
                h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
                    && seen_requests.iter().any(|(u, _, _)| u == "iterm2-about:settings")
            });
            if !seen_requests.iter().any(|(u, _, _)| u == "iterm2-about:settings") {
                return Err(format!("img request for iterm2-about:settings never reached app: {seen_requests:?}"));
            }
            for (rurl, ctx, top) in &seen_requests {
                if *ctx == webhost::CONTEXT_DOCUMENT {
                    return Err(format!("subresource {rurl} got CONTEXT_DOCUMENT from {top}"));
                }
                if top != &url {
                    return Err(format!("expected top_url {url:?}, got {top:?} for {rurl}"));
                }
            }
            let check = h.eval_page("JSON.stringify({ w: document.getElementById('im').naturalWidth, f: (function(){ try { return document.getElementById('f').contentDocument ? document.getElementById('f').contentDocument.body.innerText : ''; } catch(e) { return 'blocked'; } })() })")?;
            let parsed: Value = serde_json::from_str(check.as_str().unwrap_or("{}")).unwrap_or(json!({}));
            if parsed["w"] != json!(0) {
                return Err(format!("blocked image rendered with width: {parsed}"));
            }
            if parsed["f"].as_str().is_some_and(|s| s.contains("localhost")) {
                return Err(format!("blocked iframe rendered local hosts file: {parsed}"));
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    fn test_stopped_scheme_task_is_never_answered(mtm: MainThreadMarker) -> Result<(), String> {
        let (url, stop, srv) = start_http_server("<!doctype html><html><head><title>AfterStop</title></head><body>ok</body></html>");
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                main_responses: true,
                resource_filters: vec!["iterm2-about:*".into()],
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 24, (0, 0, 800, 600), setup, tx);
            let mut h = ProbeHarness::new(&view, &rx);
            view.navigate_termurion("iterm2-about:settings");
            if !h.wait(Duration::from_secs(5), |h| {
                h.events.iter().any(|e| matches!(e, Event::Request { .. }))
            }) {
                return Err("expected held Event::Request".to_string());
            }
            let held_tok = h.events.iter().find_map(|e| match e {
                Event::Request { token, .. } => Some(*token),
                _ => None,
            }).unwrap();

            // Navigate away while the scheme task is still held, triggering stopURLSchemeTask:.
            h.events.clear();
            view.navigate(&url);
            if !h.wait(Duration::from_secs(10), |h| {
                h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
                    && h.events.iter().any(|e| matches!(e, Event::Title(_, t) if t == "AfterStop"))
            }) {
                return Err(format!("navigation away did not finish: {:?}", h.events));
            }
            let _ = h.wait(Duration::from_millis(100), |_| false);

            // Answering the stopped task later must be a silent no-op (no crash/exception/event).
            let ev_before = h.events.len();
            view.answer_request(held_tok, Answer::Respond {
                status: 200,
                mime: "text/html; charset=utf-8".into(),
                body: b"<html><body>late</body></html>".to_vec(),
                headers: vec![],
            });
            let _ = h.wait(Duration::from_millis(250), |_| false);
            if h.events.len() != ev_before {
                return Err(format!("answering stopped task posted events: {:?}", &h.events[ev_before..]));
            }
            if h.eval_page("document.title")? != json!("AfterStop")
                || h.eval_page("document.body.textContent")? != json!("ok")
            {
                return Err("stopped task overwrote current page".to_string());
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    fn test_scheme_body_is_chunked(mtm: MainThreadMarker) -> Result<(), String> {
        let env = make_env()?;
        let (_win, parent) = make_window(mtm)?;
        let (tx, rx) = channel();
        let setup = ViewSetup {
            guard_local_schemes: true,
            main_responses: true,
            resource_filters: vec!["iterm2-about:*".into()],
            ..Default::default()
        };
        let view = WebView::create(&env, parent, 25, (0, 0, 800, 600), setup, tx);
        let mut h = ProbeHarness::new(&view, &rx);
        view.navigate_termurion("iterm2-about:chunked");
        if !h.wait(Duration::from_secs(5), |h| {
            h.events.iter().any(|e| matches!(e, Event::Request { .. }))
        }) {
            return Err("expected Event::Request".to_string());
        }
        let tok = h.events.iter().find_map(|e| match e {
            Event::Request { token, .. } => Some(*token),
            _ => None,
        }).unwrap();
        let target_len = 3 * 1024 * 1024;
        let mut payload = Vec::with_capacity(target_len);
        let line = [b'A'; 1023];
        for _ in 0..(target_len / 1024) {
            payload.extend_from_slice(&line);
            payload.push(b'\n');
        }
        assert_eq!(payload.len(), target_len);
        view.answer_request(tok, Answer::Respond {
            status: 200,
            mime: "text/plain; charset=utf-8".into(),
            body: payload,
            headers: vec![],
        });
        if !h.wait(Duration::from_secs(15), |h| {
            h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
        }) {
            return Err(format!("3 MiB scheme page did not finish: {:?}", h.events));
        }
        let got = h.eval_page("document.body.textContent.length")?;
        if got != json!(target_len) {
            return Err(format!("expected 3 MiB ({target_len}), got {got}"));
        }
        Ok(())
    }

    fn test_view_source_reads_main_document(mtm: MainThreadMarker) -> Result<(), String> {
        let raw_html = "<!DOCTYPE html><html><head><title>ViewSource</title></head><body><p>original-body</p></body></html>";
        let (url, stop, srv) = start_http_server(raw_html);
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                main_responses: true,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 26, (0, 0, 800, 600), setup, tx);
            let mut h = ProbeHarness::new(&view, &rx);
            h.drive_setup(&[])?;
            h.main_ready = false;
            view.navigate(&url);
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("page did not load".to_string());
            }
            let rt_tok = h.tok();
            view.resource_tree(rt_tok);
            if !h.wait(Duration::from_secs(10), |h| {
                h.events.iter().any(|e| matches!(e, Event::ResourceTree { token, .. } if *token == rt_tok))
            }) {
                return Err("resource_tree timed out".to_string());
            }
            let tree = h.events.iter().find_map(|e| match e {
                Event::ResourceTree { token, result, .. } if *token == rt_tok => Some(result.clone()),
                _ => None,
            }).unwrap()?;
            let main = tree.iter().find(|f| f.frame.is_none()).ok_or("missing main frame in resource_tree")?;

            let rr_tok = h.tok();
            view.read_frame_resource(None, &main.url, termurion::devtools::MAX_RESOURCE, rr_tok);
            if !h.wait(Duration::from_secs(10), |h| {
                h.events.iter().any(|e| matches!(e, Event::ResourceRead { token, .. } if *token == rr_tok))
            }) {
                return Err("read_frame_resource timed out".to_string());
            }
            let bytes = h.events.iter().find_map(|e| match e {
                Event::ResourceRead { token, result, .. } if *token == rr_tok => Some(result.clone()),
                _ => None,
            }).unwrap()?;
            if bytes != raw_html.as_bytes() {
                return Err(format!("read_frame_resource bytes mismatch: got {:?}, want {:?}", String::from_utf8_lossy(&bytes), raw_html));
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    fn test_save_page_reads_subresources(mtm: MainThreadMarker) -> Result<(), String> {
        let css_body = b"body { color: rgb(1, 2, 3); }\n".to_vec();
        // Minimal valid 1x1 PNG.
        let png_body: Vec<u8> = vec![
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D,
            0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01,
            0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00,
            0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
            0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
            0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let html_body = b"<!doctype html><html><head><link rel=\"stylesheet\" href=\"/app.css\"></head><body><img id=\"im\" src=\"/dot.png\"></body></html>".to_vec();

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).ok();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_t = stop.clone();
        let css_srv = css_body.clone();
        let png_srv = png_body.clone();
        let html_srv = html_body.clone();
        let mut srv = Some(thread::spawn(move || {
            while !stop_t.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let mut buf = [0u8; 1024];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req.split_whitespace().nth(1).unwrap_or("/");
                        let (ct, body) = match path {
                            "/app.css" => ("text/css; charset=utf-8", &css_srv),
                            "/dot.png" => ("image/png", &png_srv),
                            _ => ("text/html; charset=utf-8", &html_srv),
                        };
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.write_all(body);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        }));
        let base_url = format!("http://127.0.0.1:{}/", addr.port());
        let css_url = format!("{base_url}app.css");
        let img_url = format!("{base_url}dot.png");

        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                main_responses: true,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 27, (0, 0, 800, 600), setup, tx);
            let mut h = ProbeHarness::new(&view, &rx);
            h.drive_setup(&[])?;
            h.main_ready = false;
            view.navigate(&base_url);
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("page did not load".to_string());
            }
            if h.eval_page("document.getElementById('im').complete && document.getElementById('im').naturalWidth === 1")? != json!(true) {
                return Err("subresource image did not finish loading".to_string());
            }

            // Stop the HTTP server before reading subresources so read_frame_resource must serve
            // /app.css and /dot.png from the loaded WebArchive, not a live network fetch fallback.
            stop.store(true, Ordering::Relaxed);
            if let Some(handle) = srv.take() {
                let _ = handle.join();
            }

            let rt_tok = h.tok();
            view.resource_tree(rt_tok);
            if !h.wait(Duration::from_secs(10), |h| {
                h.events.iter().any(|e| matches!(e, Event::ResourceTree { token, .. } if *token == rt_tok))
            }) {
                return Err("resource_tree timed out".to_string());
            }
            let tree = h.events.iter().find_map(|e| match e {
                Event::ResourceTree { token, result, .. } if *token == rt_tok => Some(result.clone()),
                _ => None,
            }).unwrap()?;
            if termurion::devtools::frame_for_url(&tree, &css_url).is_none() {
                return Err(format!("missing css in resource_tree: {tree:?}"));
            }
            if termurion::devtools::frame_for_url(&tree, &img_url).is_none() {
                return Err(format!("missing img in resource_tree: {tree:?}"));
            }

            let t_css = h.tok();
            view.read_frame_resource(None, &css_url, termurion::devtools::MAX_RESOURCE, t_css);
            if !h.wait(Duration::from_secs(10), |h| {
                h.events.iter().any(|e| matches!(e, Event::ResourceRead { token, .. } if *token == t_css))
            }) {
                return Err("read_frame_resource css timed out".to_string());
            }
            let got_css = h.events.iter().find_map(|e| match e {
                Event::ResourceRead { token, result, .. } if *token == t_css => Some(result.clone()),
                _ => None,
            }).unwrap()?;
            if got_css != css_body {
                return Err(format!("css bytes mismatch: {got_css:?}"));
            }

            let t_img = h.tok();
            view.read_frame_resource(None, &img_url, termurion::devtools::MAX_RESOURCE, t_img);
            if !h.wait(Duration::from_secs(10), |h| {
                h.events.iter().any(|e| matches!(e, Event::ResourceRead { token, .. } if *token == t_img))
            }) {
                return Err("read_frame_resource img timed out".to_string());
            }
            let got_img = h.events.iter().find_map(|e| match e {
                Event::ResourceRead { token, result, .. } if *token == t_img => Some(result.clone()),
                _ => None,
            }).unwrap()?;
            if got_img != png_body {
                return Err(format!("img bytes mismatch: {got_img:?}"));
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        if let Some(handle) = srv {
            let _ = handle.join();
        }
        res
    }

    fn test_cross_origin_fetch_fallback_is_refused(mtm: MainThreadMarker) -> Result<(), String> {
        let (main_url, stop_m, srv_m) = start_http_server("<!doctype html><html><head><title>Main</title></head><body>main</body></html>");
        let (cross_url, stop_c, srv_c) = start_http_server("cross-origin-secret");
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                main_responses: true,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 28, (0, 0, 800, 600), setup, tx);
            let mut h = ProbeHarness::new(&view, &rx);
            h.drive_setup(&[])?;
            h.main_ready = false;
            view.navigate(&main_url);
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("main page did not load".to_string());
            }
            let tok = h.tok();
            view.read_frame_resource(None, &cross_url, termurion::devtools::MAX_RESOURCE, tok);
            if !h.wait(Duration::from_secs(10), |h| {
                h.events.iter().any(|e| matches!(e, Event::ResourceRead { token, .. } if *token == tok))
            }) {
                return Err("read_frame_resource did not answer".to_string());
            }
            let got = h.events.iter().find_map(|e| match e {
                Event::ResourceRead { token, result, .. } if *token == tok => Some(result.clone()),
                _ => None,
            }).unwrap();
            if got.is_ok() {
                return Err(format!("cross-origin fetch fallback succeeded unexpectedly: {:?}", got));
            }
            Ok(())
        })();
        stop_m.store(true, Ordering::Relaxed);
        stop_c.store(true, Ordering::Relaxed);
        let _ = srv_m.join();
        let _ = srv_c.join();
        res
    }

    fn test_typed_text_reaches_the_page(mtm: MainThreadMarker) -> Result<(), String> {
        let html = "<!doctype html><html><body><input id=\"inp\" type=\"text\"></body></html>";
        let (url, stop, srv) = start_http_server(html);
        let res = (|| {
            let env = make_env()?;
            let (win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                main_responses: true,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 29, (0, 0, 800, 600), setup, tx);
            let mut h = ProbeHarness::new(&view, &rx);
            h.drive_setup(&[])?;
            h.main_ready = false;
            view.navigate(&url);
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("page did not load".to_string());
            }
            let _ = h.eval_page("document.getElementById('inp').focus(); 'ok'")?;
            focus_window(parent);
            let before_resp = win.firstResponder().map(|r| objc2::rc::Retained::as_ptr(&r) as usize);

            let t1 = h.tok();
            view.insert_text("hello world", t1);
            if !h.wait(Duration::from_secs(5), |h| h.script_done.contains_key(&t1)) {
                return Err("insert_text timed out".to_string());
            }
            let _ = h.script_done.remove(&t1).unwrap()?;
            let after_resp = win.firstResponder().map(|r| objc2::rc::Retained::as_ptr(&r) as usize);
            if before_resp != after_resp {
                return Err(format!("insert_text did not restore first responder: {before_resp:?} -> {after_resp:?}"));
            }

            let val = h.eval_page("document.getElementById('inp').value")?;
            if val != json!("hello world") {
                return Err(format!("expected input value \"hello world\", got {val:?}"));
            }

            // Also verify dispatch_key types into the focused field.
            view.focus();
            let t2 = h.tok();
            view.dispatch_key(&KeyEvent {
                kind: KeyKind::Down,
                key: "!".into(),
                code: "Digit1".into(),
                vk: 0x31,
                text: Some("!".into()),
                mods: browser_keys::SHIFT,
            }, t2);
            let t3 = h.tok();
            view.dispatch_key(&KeyEvent {
                kind: KeyKind::Up,
                key: "!".into(),
                code: "Digit1".into(),
                vk: 0x31,
                text: None,
                mods: browser_keys::SHIFT,
            }, t3);
            if !h.wait(Duration::from_secs(5), |h| {
                h.script_done.contains_key(&t2) && h.script_done.contains_key(&t3)
            }) {
                return Err("dispatch_key timed out".to_string());
            }
            let mut got_bang = false;
            for _ in 0..20 {
                if h.eval_page("document.getElementById('inp').value")? == json!("hello world!") {
                    got_bang = true;
                    break;
                }
                let _ = h.wait(Duration::from_millis(50), |_| false);
            }
            if !got_bang {
                let v = h.eval_page("document.getElementById('inp').value")?;
                return Err(format!("dispatch_key did not append '!': {v:?}"));
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    fn test_shortcut_never_reaches_the_page(mtm: MainThreadMarker) -> Result<(), String> {
        let html = "<!doctype html><html><body><script>window.__keys = []; window.addEventListener('keydown', e => window.__keys.push({key: e.key, meta: e.metaKey}));</script></body></html>";
        let (url, stop, srv) = start_http_server(html);
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                main_responses: true,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 30, (0, 0, 800, 600), setup, tx);
            view.set_key_gate(KeyGate(Rc::new(RefCell::new(KeyTable {
                take: Box::new(|vk, mods| vk == 0x54 && mods == browser_keys::WIN),
            }))));
            let mut h = ProbeHarness::new(&view, &rx);
            h.drive_setup(&[])?;
            h.main_ready = false;
            view.navigate(&url);
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("page did not load".to_string());
            }

            let ev_before = h.events.len();
            view.focus();
            if !h.wait(Duration::from_secs(3), |h| {
                h.events[ev_before..].iter().any(|e| matches!(e, Event::Focus(_, true)))
            }) {
                return Err("view.focus() did not post Focus(true)".to_string());
            }

            let t_cmd = h.tok();
            view.dispatch_key(&KeyEvent {
                kind: KeyKind::Down,
                key: "t".into(),
                code: "KeyT".into(),
                vk: 0x54,
                text: Some("t".into()),
                mods: browser_keys::WIN,
            }, t_cmd);
            if !h.wait(Duration::from_secs(5), |h| {
                h.script_done.contains_key(&t_cmd)
                    && h.events.iter().any(|e| matches!(e, Event::Key { vk: 0x54, mods, taken: true, .. } if *mods == browser_keys::WIN))
            }) {
                return Err(format!("Cmd+T was not taken by KeyGate: {:?}", h.events));
            }
            let _ = h.wait(Duration::from_millis(150), |_| false);
            let page_keys = h.eval_page("window.__keys")?;
            if page_keys != json!([]) {
                return Err(format!("taken shortcut reached the page: {page_keys:?}"));
            }

            // Plain 'a' is not in the gate and passes to the page.
            let t_a = h.tok();
            view.dispatch_key(&KeyEvent {
                kind: KeyKind::Down,
                key: "a".into(),
                code: "KeyA".into(),
                vk: 0x41,
                text: Some("a".into()),
                mods: 0,
            }, t_a);
            if !h.wait(Duration::from_secs(5), |h| {
                h.script_done.contains_key(&t_a)
                    && h.events.iter().any(|e| matches!(e, Event::Key { vk: 0x41, mods: 0, taken: false, .. }))
            }) {
                return Err("plain 'a' did not post Key { taken: false }".to_string());
            }
            let mut got_a = false;
            for _ in 0..20 {
                let keys = h.eval_page("window.__keys")?;
                if keys.as_array().is_some_and(|arr| arr.iter().any(|k| k["key"] == json!("a"))) {
                    got_a = true;
                    break;
                }
                let _ = h.wait(Duration::from_millis(50), |_| false);
            }
            if !got_a {
                return Err("plain 'a' did not reach the page".to_string());
            }

            let ev_unfocus = h.events.len();
            focus_window(parent);
            if !h.wait(Duration::from_secs(3), |h| {
                h.events[ev_unfocus..].iter().any(|e| matches!(e, Event::Focus(_, false)))
            }) {
                return Err("focus_window did not post Focus(false)".to_string());
            }
            let _ = foreground_root();
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    fn test_right_press_opens_termurion_menu(mtm: MainThreadMarker) -> Result<(), String> {
        let html = "<!doctype html><html><body style=\"margin:0\"><a id=\"lnk\" href=\"https://example.com/target\" style=\"position:fixed;left:20px;top:20px;width:200px;height:60px;display:block\">Probe Link</a></body></html>";
        let (url, stop, srv) = start_http_server(html);
        let res = (|| {
            let env = make_env()?;
            let (win, parent) = make_window(mtm)?;
            win.orderBack(None);
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                main_responses: true,
                context_menu: true,
                ..Default::default()
            };
            let view = Rc::new(WebView::create(&env, parent, 31, (0, 0, 800, 600), setup, tx));
            let mut h = ProbeHarness::new(&view, &rx);
            h.drive_setup(&[])?;
            h.main_ready = false;
            view.navigate(&url);
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("page did not load".to_string());
            }

            let td = h.tok();
            view.dispatch_mouse(&MouseEvent {
                kind: MouseKind::Pressed,
                x: 50.0,
                y: 40.0,
                button: MouseButton::Right,
                clicks: 1,
                mods: 0,
            }, td);
            let tu = h.tok();
            view.dispatch_mouse(&MouseEvent {
                kind: MouseKind::Released,
                x: 50.0,
                y: 40.0,
                button: MouseButton::Right,
                clicks: 1,
                mods: 0,
            }, tu);

            if !h.wait(Duration::from_secs(10), |h| {
                h.events.iter().any(|e| matches!(e, Event::ContextMenu { .. }))
            }) {
                return Err(format!("expected Event::ContextMenu, got {:?}", h.events));
            }
            let (menu_tok, target) = h.events.iter().find_map(|e| match e {
                Event::ContextMenu { token, target, .. } => Some((*token, target.clone())),
                _ => None,
            }).unwrap();
            if target.link.as_deref() != Some("https://example.com/target") {
                return Err(format!("expected link target, got {target:?}"));
            }
            if !target.frame_uri.starts_with(&url) || !target.main_frame {
                return Err(format!("unexpected frame target: {target:?}"));
            }

            // Schedule menu item pick + tracking cancel on NSRunLoopCommonModes so NSMenu never hangs.
            let view_pick = view.clone();
            let picked_labels: Rc<RefCell<Option<Vec<String>>>> = Rc::new(RefCell::new(None));
            let labels_out = picked_labels.clone();
            let pick_block = RcBlock::new(move || {
                let got = view_pick.probe_pick_active_menu(0);
                *labels_out.borrow_mut() = got;
            });
            let modes = NSArray::from_slice(&[unsafe { NSRunLoopCommonModes }]);
            unsafe {
                NSRunLoop::mainRunLoop().performInModes_block(&modes, &pick_block);
            }

            view.answer_context_menu(
                menu_tok,
                vec![
                    MenuEntry::Custom {
                        id: 7,
                        label: "Probe Custom".into(),
                        enabled: true,
                        icon_png: None,
                    },
                    MenuEntry::Separator,
                    MenuEntry::Native,
                ],
            );

            if !h.wait(Duration::from_secs(5), |h| {
                h.events.iter().any(|e| matches!(e, Event::ContextMenuPicked { token, id: 7, .. } if *token == menu_tok))
            }) {
                return Err(format!("expected ContextMenuPicked(id=7), labels={:?}, events={:?}", *picked_labels.borrow(), h.events));
            }
            let labels = picked_labels.borrow().clone().ok_or("active menu was not observed")?;
            if labels.first().map(String::as_str) != Some("Probe Custom") {
                return Err(format!("unexpected menu labels: {labels:?}"));
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    fn test_zoom_scales_the_page(mtm: MainThreadMarker) -> Result<(), String> {
        let html = "<!doctype html><html><body><p>zoom</p></body></html>";
        let (url, stop, srv) = start_http_server(html);
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                main_responses: true,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 32, (0, 0, 800, 600), setup, tx);
            let mut h = ProbeHarness::new(&view, &rx);
            h.drive_setup(&[])?;
            h.main_ready = false;
            view.navigate(&url);
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("page did not load".to_string());
            }
            let w1 = h.eval_page("window.innerWidth")?.as_f64().ok_or("innerWidth not number")?;
            view.set_zoom(1.5);
            let mut w2 = w1;
            for _ in 0..20 {
                let _ = h.wait(Duration::from_millis(50), |_| false);
                w2 = h.eval_page("window.innerWidth")?.as_f64().ok_or("innerWidth not number")?;
                if (w2 - w1).abs() > 1.0 {
                    break;
                }
            }
            let want = w1 / 1.5;
            if (w2 - want).abs() > 1.0 {
                return Err(format!("zoom(1.5) innerWidth={w2}, expected ~{want} (from {w1})"));
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    fn silent_wav_bytes() -> Vec<u8> {
        let data_len: u32 = 8000;
        let mut out = Vec::with_capacity(44 + data_len as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&8000u32.to_le_bytes());
        out.extend_from_slice(&8000u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&8u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        out.resize(44 + data_len as usize, 128);
        out
    }

    fn start_audio_server(html: String) -> (String, Arc<AtomicBool>, thread::JoinHandle<()>) {
        let wav = silent_wav_bytes();
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).ok();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_t = stop.clone();
        let handle = thread::spawn(move || {
            let html_bytes = html.into_bytes();
            while !stop_t.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let mut buf = [0u8; 1024];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req.split_whitespace().nth(1).unwrap_or("/");
                        let (ct, body) = if path == "/tone.wav" {
                            ("audio/wav", wav.as_slice())
                        } else {
                            ("text/html; charset=utf-8", html_bytes.as_slice())
                        };
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.write_all(body);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        (format!("http://127.0.0.1:{}/", addr.port()), stop, handle)
    }

    fn test_camera_request_waits_for_the_app(mtm: MainThreadMarker) -> Result<(), String> {
        let html = "<!doctype html><html><body><script>window.__gum = 'idle'; window.__ask = function() { if (!navigator.mediaDevices || typeof navigator.mediaDevices.getUserMedia !== 'function') { return 'no-md:secure=' + window.isSecureContext + ',href=' + location.href + ',md=' + typeof navigator.mediaDevices; } window.__gum = 'pending'; navigator.mediaDevices.getUserMedia({ video: true }).then(function() { window.__gum = 'ok'; }).catch(function(e) { window.__gum = e && e.name ? e.name : String(e); }); return 'started'; };</script></body></html>";
        let env = make_env()?;
        let (win, parent) = make_window(mtm)?;
        win.makeKeyAndOrderFront(None);
        let (tx, rx) = channel();
        let setup = ViewSetup {
            guard_local_schemes: true,
            main_responses: true,
            permissions: true,
            ..Default::default()
        };
        let view = WebView::create(&env, parent, 33, (0, 0, 800, 600), setup, tx);
        if let Some(wv) = view.probe_web_view() {
            // Headless test VM has no Info.plist usage descriptions or physical camera.
            unsafe {
                let prefs = wv.configuration().preferences();
                let yes = objc2_foundation::NSNumber::new_bool(true);
                let _: () = msg_send![&*prefs, setValue: &*yes, forKey: &*NSString::from_str("mediaDevicesEnabled")];
                let _: () = msg_send![&*prefs, setValue: &*yes, forKey: &*NSString::from_str("mockCaptureDevicesEnabled")];
            }
        }
        let mut h = ProbeHarness::new(&view, &rx);
        h.drive_setup(&[])?;
        h.main_ready = false;
        let url = "https://probe.test/";
        view.probe_load_simulated_html(url, html);
        if !h.wait(Duration::from_secs(10), |h| {
            h.main_ready && h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
        }) {
            return Err(format!("https test page did not load: {:?}", h.events));
        }
        let started = h.eval_page("window.__ask()")?;
        if started != json!("started") {
            return Err(format!("unexpected __ask result: {started}"));
        }
        if !h.wait(Duration::from_secs(5), |h| {
            h.events.iter().any(|e| matches!(e, Event::Permission { kind: 2, .. }))
        }) {
            let gum = h.eval_page("window.__gum")?;
            return Err(format!("expected Event::Permission kind=2, gum={gum}, events={:?}", h.events));
        }
        let (tok, uri) = h.events.iter().find_map(|e| match e {
            Event::Permission { token, kind: 2, uri, .. } => Some((*token, uri.clone())),
            _ => None,
        }).unwrap();
        if uri != "https://probe.test" {
            return Err(format!("expected permission origin https://probe.test, got {uri}"));
        }
        let _ = h.wait(Duration::from_millis(250), |_| false);
        let still_pending = h.eval_page("window.__gum")?;
        if still_pending != json!("pending") {
            return Err(format!("getUserMedia resolved before answer_permission: {still_pending}"));
        }
        view.answer_permission(tok, PermAnswer::Deny);
        let mut got = json!("pending");
        for _ in 0..40 {
            let _ = h.wait(Duration::from_millis(50), |_| false);
            got = h.eval_page("window.__gum")?;
            if got != json!("pending") {
                break;
            }
        }
        if got != json!("NotAllowedError") {
            return Err(format!("expected NotAllowedError after Deny, got {got}"));
        }
        Ok(())
    }

    fn test_notification_goes_through_termurion(mtm: MainThreadMarker) -> Result<(), String> {
        let html = "<!doctype html><html><body><script>window.__perm = 'none'; window.__ask = function() { Notification.requestPermission().then(function(r) { window.__perm = r; }); return 'ok'; };</script></body></html>";
        let (url, stop, srv) = start_http_server(html);
        let before_shown = termurion::platform::notify::shown_count();
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                main_responses: true,
                permissions: true,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 34, (0, 0, 800, 600), setup, tx);
            let mut h = ProbeHarness::new(&view, &rx);
            h.drive_setup(&[])?;
            view.read_permission_states();
            if !h.wait(Duration::from_secs(5), |h| {
                h.events.iter().any(|e| matches!(e, Event::PermissionStates { complete: true, workers_cleared: true, .. }))
            }) {
                return Err(format!("expected PermissionStates complete/workers_cleared: {:?}", h.events));
            }

            h.main_ready = false;
            view.navigate(&url);
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("page did not load".to_string());
            }

            let _ = h.eval_page("window.__ask()")?;
            if !h.wait(Duration::from_secs(5), |h| {
                h.events.iter().any(|e| matches!(e, Event::Permission { kind: 4, .. }))
            }) {
                return Err(format!("expected Event::Permission kind=4: {:?}", h.events));
            }
            let perm_tok = h.events.iter().find_map(|e| match e {
                Event::Permission { token, kind: 4, .. } => Some(*token),
                _ => None,
            }).unwrap();
            view.answer_permission(
                perm_tok,
                PermAnswer::State {
                    state: browser_perms::STATE_ALLOW,
                    saves: true,
                },
            );
            let mut perm_val = json!("none");
            for _ in 0..40 {
                let _ = h.wait(Duration::from_millis(50), |_| false);
                perm_val = h.eval_page("window.__perm")?;
                if perm_val == json!("granted") {
                    break;
                }
            }
            if perm_val != json!("granted") {
                return Err(format!("expected Notification.permission 'granted', got {perm_val}"));
            }

            let _ = h.eval_page("window.__n = new Notification('Hello Title', { body: 'Hello Body' }); 'ok'")?;
            if !h.wait(Duration::from_secs(5), |h| {
                h.events.iter().any(|e| matches!(e, Event::NotificationShown { .. }))
            }) {
                return Err(format!("expected Event::NotificationShown: {:?}", h.events));
            }
            let (note_tok, note_origin, title, body) = h.events.iter().find_map(|e| match e {
                Event::NotificationShown { token, origin, title, body, .. } => {
                    Some((*token, origin.clone(), title.clone(), body.clone()))
                }
                _ => None,
            }).unwrap();
            if note_origin != origin_of_url(&url) || title != "Hello Title" || body != "Hello Body" {
                return Err(format!("unexpected NotificationShown: origin={note_origin}, title={title}, body={body}"));
            }
            view.notification_report(note_tok, NoteReport::Shown);
            if termurion::platform::notify::shown_count() != before_shown {
                return Err("notification touched native macOS Notification Center".to_string());
            }
            let _ = h.eval_page("window.__n.close(); 'ok'")?;
            if !h.wait(Duration::from_secs(5), |h| {
                h.events.iter().any(|e| matches!(e, Event::NotificationClosed { token, .. } if *token == note_tok))
            }) {
                return Err(format!("expected Event::NotificationClosed: {:?}", h.events));
            }
            view.notification_report(note_tok, NoteReport::Closed);

            // set_permission_state mirrors pre-granted origins on commit as well.
            view.set_permission_state(77, 4, &origin_of_url(&url), browser_perms::STATE_ALLOW);
            if !h.wait(Duration::from_secs(5), |h| {
                h.events.iter().any(|e| matches!(e, Event::PermissionWritten { seq: 77, ok: true, .. }))
            }) {
                return Err(format!("expected PermissionWritten seq=77 ok=true: {:?}", h.events));
            }
            h.main_ready = false;
            view.navigate(&url);
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("second load did not finish".to_string());
            }
            let mut mirrored = json!("default");
            for _ in 0..40 {
                mirrored = h.eval_page("Notification.permission")?;
                if mirrored == json!("granted") {
                    break;
                }
                let _ = h.wait(Duration::from_millis(50), |_| false);
            }
            if mirrored != json!("granted") {
                return Err(format!("expected mirrored Notification.permission 'granted', got {mirrored}"));
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    fn test_page_cannot_forge_a_notification_report(mtm: MainThreadMarker) -> Result<(), String> {
        let html = "<!doctype html><html><body><p>forge-note</p></body></html>";
        let (url, stop, srv) = start_http_server(html);
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                main_responses: true,
                permissions: true,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 35, (0, 0, 800, 600), setup, tx);
            let mut h = ProbeHarness::new(&view, &rx);
            h.drive_setup(&[])?;
            h.main_ready = false;
            view.navigate(&url);
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("page did not load".to_string());
            }
            let _ = h.eval_page(
                "(function() { \
                    if (window.iTermNotificationHandler) { \
                        window.iTermNotificationHandler.setPermission('forged', 'granted'); \
                        window.iTermNotificationHandler.handlePermissionResponse('forged', 1, 'granted'); \
                    } \
                    if (window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.iTermNotification) { \
                        window.webkit.messageHandlers.iTermNotification.postMessage({ type: 'show', id: 'f1', title: 'Forged', body: 'Forged', sessionSecret: 'forged' }); \
                        window.webkit.messageHandlers.iTermNotification.postMessage({ type: 'requestPermission', requestId: 99, sessionSecret: '' }); \
                    } \
                    return Notification.permission; \
                })()",
            )?;
            let _ = h.wait(Duration::from_millis(300), |_| false);
            if h.eval_page("Notification.permission")? != json!("default") {
                return Err("forged setPermission changed Notification.permission".to_string());
            }
            if h.events.iter().any(|e| {
                matches!(
                    e,
                    Event::NotificationShown { .. }
                        | Event::NotificationClosed { .. }
                        | Event::Permission { .. }
                )
            }) {
                return Err(format!("forged notification message produced event: {:?}", h.events));
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    fn test_mute_silences_media(mtm: MainThreadMarker) -> Result<(), String> {
        let html = "<!doctype html><html><body><audio id=\"a\" src=\"/tone.wav\" loop></audio></body></html>".to_string();
        let (url, stop, srv) = start_audio_server(html);
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                main_responses: true,
                permissions: true,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 36, (0, 0, 800, 600), setup, tx);
            let mut h = ProbeHarness::new(&view, &rx);
            h.drive_setup(&[])?;
            h.main_ready = false;
            view.navigate(&url);
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("page did not load".to_string());
            }
            let t_play = h.tok();
            view.eval_in_page(
                None,
                "const a = document.getElementById('a'); try { await a.play(); } catch (e) {} return a.muted;",
                PageEval { await_promise: true, allow_unsafe_eval: false },
                t_play,
            );
            if !h.wait(Duration::from_secs(5), |h| h.script_done.contains_key(&t_play)) {
                return Err("play eval timed out".to_string());
            }
            let _ = h.script_done.remove(&t_play).unwrap()?;
            if h.eval_world(None, "document.getElementById('a').muted")? != json!(false) {
                return Err("audio started muted unexpectedly".to_string());
            }

            view.set_muted(true);
            if !view.is_muted() {
                return Err("is_muted() returned false after set_muted(true)".to_string());
            }
            let mut muted = json!(false);
            for _ in 0..40 {
                let _ = h.wait(Duration::from_millis(50), |_| false);
                muted = h.eval_world(None, "document.getElementById('a').muted")?;
                if muted == json!(true) {
                    break;
                }
            }
            if muted != json!(true) {
                return Err(format!("expected client world muted === true, got {muted}"));
            }

            view.set_muted(false);
            if view.is_muted() {
                return Err("is_muted() returned true after set_muted(false)".to_string());
            }
            let mut unmuted = json!(true);
            for _ in 0..40 {
                let _ = h.wait(Duration::from_millis(50), |_| false);
                unmuted = h.eval_world(None, "document.getElementById('a').muted")?;
                if unmuted == json!(false) {
                    break;
                }
            }
            if unmuted != json!(false) {
                return Err(format!("expected client world muted === false after unmute, got {unmuted}"));
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    fn test_audio_playing_is_reported(mtm: MainThreadMarker) -> Result<(), String> {
        let html = "<!doctype html><html><body><audio id=\"a\" src=\"/tone.wav\"></audio></body></html>".to_string();
        let (url, stop, srv) = start_audio_server(html);
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                main_responses: true,
                permissions: true,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 37, (0, 0, 800, 600), setup.clone(), tx);
            let mut h = ProbeHarness::new(&view, &rx);
            h.drive_setup(&[])?;
            h.main_ready = false;
            view.navigate(&url);
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("page did not load".to_string());
            }
            let t_play = h.tok();
            view.eval_in_page(
                None,
                "const a = document.getElementById('a'); try { await a.play(); } catch (e) {} return 'ok';",
                PageEval { await_promise: true, allow_unsafe_eval: false },
                t_play,
            );
            if !h.wait(Duration::from_secs(5), |h| h.script_done.contains_key(&t_play)) {
                return Err("play eval timed out".to_string());
            }
            let _ = h.script_done.remove(&t_play).unwrap()?;
            if !h.wait(Duration::from_secs(5), |h| {
                h.events.iter().any(|e| matches!(e, Event::AudioPlaying { playing: true, .. }))
            }) {
                return Err(format!("expected Event::AudioPlaying(true): {:?}", h.events));
            }
            // Also verify Web Audio (AudioContext) in pageWorld fires AudioPlaying when wrapped after mute-audio.js.
            let (_win2, parent2) = make_window(mtm)?;
            let (tx2, rx2) = channel();
            let view2 = WebView::create(&env, parent2, 38, (0, 0, 800, 600), setup, tx2);
            let mut h2 = ProbeHarness::new(&view2, &rx2);
            h2.drive_setup(&[])?;
            h2.main_ready = false;
            view2.navigate(&url);
            if !h2.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("second audio page did not load".to_string());
            }
            let ac_res = h2.eval_page(
                "(() => { const ctx = new AudioContext(); const g = ctx.createGain(); const d = Object.getOwnPropertyDescriptor(window, 'AudioContext'); return g && d && d.configurable === false ? 'ok' : 'bad'; })()",
            )?;
            if ac_res != json!("ok") {
                return Err(format!("expected wrapped & frozen AudioContext + GainNode in pageWorld, got {ac_res}"));
            }
            if !h2.wait(Duration::from_secs(5), |h| {
                h.events.iter().any(|e| matches!(e, Event::AudioPlaying { playing: true, .. }))
            }) {
                return Err(format!("expected AudioContext Event::AudioPlaying(true): {:?}", h2.events));
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    fn quarantine_xattr(p: &std::path::Path) -> Option<String> {
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(p.as_os_str().as_bytes()).ok()?;
        let name = std::ffi::CString::new("com.apple.quarantine").ok()?;
        let mut buf = [0u8; 512];
        let n = unsafe { libc::getxattr(c.as_ptr(), name.as_ptr(), buf.as_mut_ptr().cast(), buf.len(), 0, 0) };
        (n >= 0).then(|| String::from_utf8_lossy(&buf[..n as usize]).into_owned())
    }

    fn test_download_waits_for_a_destination(mtm: MainThreadMarker) -> Result<(), String> {
        let payload = b"hello-webkit!".to_vec();
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).ok();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_t = stop.clone();
        let body_t = payload.clone();
        let srv = thread::spawn(move || {
            while !stop_t.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let mut buf = [0u8; 1024];
                        let _ = stream.read(&mut buf);
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Disposition: attachment; filename=\"probe.txt\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body_t.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.write_all(&body_t);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        let url = format!("http://127.0.0.1:{}/attachment", addr.port());
        let dir = std::env::temp_dir().join(format!("termurion-dl-probe-{}", hex32()));
        std::fs::create_dir_all(&dir).map_err(|e| format!("mkdir: {e}"))?;
        let dest1 = dir.join("probe-1.bin");
        let dest2 = dir.join("probe-2.bin");

        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                main_responses: true,
                downloads: true,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 38, (0, 0, 800, 600), setup, tx);
            let mut h = ProbeHarness::new(&view, &rx);
            view.navigate(&url);
            if !h.wait(Duration::from_secs(10), |h| {
                h.events.iter().any(|e| matches!(e, Event::DownloadStarting { .. }))
            }) {
                return Err(format!("expected Event::DownloadStarting, got {:?}", h.events));
            }
            let (tok1, dl_url, total) = h.events.iter().find_map(|e| match e {
                Event::DownloadStarting { token, url, total, .. } => Some((*token, url.clone(), *total)),
                _ => None,
            }).unwrap();
            if !dl_url.ends_with("/attachment") || total != Some(payload.len() as u64) {
                return Err(format!("unexpected DownloadStarting: url={dl_url}, total={total:?}"));
            }
            let _ = h.wait(Duration::from_millis(150), |_| false);
            if dest1.exists() {
                return Err("download wrote file before answer_download".to_string());
            }
            view.answer_download(tok1, 1, Some(&dest1));
            if !h.wait(Duration::from_secs(10), |h| {
                h.events.iter().any(|e| matches!(e, Event::DownloadDone { id: 1, .. }))
            }) {
                return Err(format!("expected Event::DownloadDone for id=1, got {:?}", h.events));
            }
            let done_res = h.events.iter().find_map(|e| match e {
                Event::DownloadDone { id: 1, result, .. } => Some(result.clone()),
                _ => None,
            }).unwrap();
            if let Err(why) = done_res {
                return Err(format!("download 1 failed: {why}"));
            }
            let got_bytes = std::fs::read(&dest1).map_err(|e| format!("read dest1: {e}"))?;
            if got_bytes != payload {
                return Err(format!("downloaded bytes mismatch: {got_bytes:?}"));
            }
            let q = quarantine_xattr(&dest1).ok_or("missing com.apple.quarantine xattr on downloaded file")?;
            if !q.contains("Termurion") {
                return Err(format!("unexpected quarantine xattr: {q:?}"));
            }

            // Answering None cancels without creating a file.
            let ev_len = h.events.len();
            view.navigate(&url);
            if !h.wait(Duration::from_secs(10), |h| {
                h.events[ev_len..].iter().any(|e| matches!(e, Event::DownloadStarting { .. }))
            }) {
                return Err(format!("expected second Event::DownloadStarting, got {:?}", &h.events[ev_len..]));
            }
            let tok2 = h.events[ev_len..].iter().find_map(|e| match e {
                Event::DownloadStarting { token, .. } => Some(*token),
                _ => None,
            }).unwrap();
            view.answer_download(tok2, 2, None);
            let _ = h.wait(Duration::from_millis(300), |_| false);
            if dest2.exists() {
                return Err("answering None left a file on disk".to_string());
            }
            if h.events.iter().any(|e| matches!(e, Event::DownloadDone { id: 2, .. })) {
                return Err("cancelled pending download should not emit DownloadDone".to_string());
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        let _ = std::fs::remove_dir_all(&dir);
        res
    }

    fn start_basic_auth_server() -> (String, Arc<AtomicBool>, thread::JoinHandle<()>) {
        // Basic base64("alice:s3cr3t!") = "YWxpY2U6czNjcjN0IQ=="
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).ok();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_t = stop.clone();
        let handle = thread::spawn(move || {
            while !stop_t.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let mut buf = [0u8; 2048];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let authed = req.lines().any(|l| {
                            let low = l.to_ascii_lowercase();
                            low.starts_with("authorization:") && l.contains("Basic YWxpY2U6czNjcjN0IQ==")
                        });
                        if authed {
                            let body = "<!doctype html><html><body>authed!</body></html>";
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes());
                        } else {
                            let body = "Unauthorized";
                            let resp = format!(
                                "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"ProbeRealm\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes());
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        (format!("http://127.0.0.1:{}/", addr.port()), stop, handle)
    }

    fn test_basic_auth_round_trip(mtm: MainThreadMarker) -> Result<(), String> {
        let (url1, stop1, srv1) = start_basic_auth_server();
        let (url2, stop2, srv2) = start_basic_auth_server();
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                main_responses: true,
                basic_auth: true,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 39, (0, 0, 800, 600), setup.clone(), tx);
            let mut h = ProbeHarness::new(&view, &rx);
            h.drive_setup(&[])?;
            h.main_ready = false;
            view.navigate(&url1);
            if !h.wait(Duration::from_secs(10), |h| {
                h.events.iter().any(|e| matches!(e, Event::BasicAuth { .. }))
            }) {
                return Err(format!("expected Event::BasicAuth, got {:?}", h.events));
            }
            let (tok1, uri1, chal1) = h.events.iter().find_map(|e| match e {
                Event::BasicAuth { token, uri, challenge, .. } => Some((*token, uri.clone(), challenge.clone())),
                _ => None,
            }).unwrap();
            let (scheme, realm) = termurion::browser_basic_auth::parse_challenge(&chal1);
            if !scheme.eq_ignore_ascii_case("basic") || realm != "ProbeRealm" {
                return Err(format!("unexpected parsed challenge: ({scheme:?}, {realm:?}) from {chal1:?}"));
            }
            if termurion::browser_basic_auth::space_of(&uri1, &realm).is_none() {
                return Err(format!("basic auth uri failed space_of: {uri1:?}"));
            }
            view.answer_basic_auth(tok1, Some(("alice".to_string(), Secret::new("s3cr3t!".to_string()))));
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, http: 200, .. }))
            }) {
                return Err(format!("expected Navigated ok after auth answer, got {:?}", h.events));
            }
            let body = h.eval_page("document.body.textContent")?;
            if body != json!("authed!") {
                return Err(format!("expected authed body, got {body:?}"));
            }

            // Answering None cancels the challenge so the app's failure path runs.
            let (_win2, parent2) = make_window(mtm)?;
            let (tx2, rx2) = channel();
            let view2 = WebView::create(&env, parent2, 40, (0, 0, 800, 600), setup, tx2);
            let mut h2 = ProbeHarness::new(&view2, &rx2);
            h2.drive_setup(&[])?;
            h2.main_ready = false;
            view2.navigate(&url2);
            if !h2.wait(Duration::from_secs(10), |h| {
                h.events.iter().any(|e| matches!(e, Event::BasicAuth { .. }))
            }) {
                return Err(format!("expected Event::BasicAuth on view2, got {:?}", h2.events));
            }
            let tok2 = h2.events.iter().find_map(|e| match e {
                Event::BasicAuth { token, .. } => Some(*token),
                _ => None,
            }).unwrap();
            view2.answer_basic_auth(tok2, None);
            if !h2.wait(Duration::from_secs(10), |h| {
                h.events.iter().any(|e| matches!(e, Event::Navigated { ok: false, .. }))
            }) {
                return Err(format!("expected Navigated ok=false after cancelling auth, got {:?}", h2.events));
            }
            if h2.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. })) {
                return Err(format!("cancelled auth unexpectedly loaded ok=true: {:?}", h2.events));
            }
            Ok(())
        })();
        stop1.store(true, Ordering::Relaxed);
        stop2.store(true, Ordering::Relaxed);
        let _ = srv1.join();
        let _ = srv2.join();
        res
    }

    fn test_bad_certificate_fails_the_load(mtm: MainThreadMarker) -> Result<(), String> {
        let dir = std::env::temp_dir().join(format!("termurion-cert-probe-{}", hex32()));
        std::fs::create_dir_all(&dir).map_err(|e| format!("mkdir: {e}"))?;
        let key_path = dir.join("key.pem");
        let cert_path = dir.join("cert.pem");
        let cert_gen = Command::new("/usr/bin/openssl")
            .args([
                "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1",
                "-keyout", key_path.to_str().unwrap(),
                "-out", cert_path.to_str().unwrap(),
                "-days", "1", "-nodes", "-subj", "/CN=127.0.0.1",
            ])
            .output()
            .map_err(|e| format!("openssl failed: {e}"))?;
        if !cert_gen.status.success() {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(format!("openssl exited {}: {}", cert_gen.status, String::from_utf8_lossy(&cert_gen.stderr)));
        }

        let py_script = r#"
import http.server, ssl, sys
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        b = b"<!doctype html><html><body>secret-tls</body></html>"
        self.send_response(200)
        self.send_header("Content-Type", "text/html")
        self.send_header("Content-Length", str(len(b)))
        self.end_headers()
        self.wfile.write(b)
    def log_message(self, *a): pass
srv = http.server.HTTPServer(("127.0.0.1", 0), H)
ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
ctx.load_cert_chain(sys.argv[1], sys.argv[2])
srv.socket = ctx.wrap_socket(srv.socket, server_side=True)
print(f"PORT={srv.server_address[1]}", flush=True)
srv.serve_forever()
"#;
        let mut child = Command::new("/usr/bin/python3")
            .args(["-c", py_script, cert_path.to_str().unwrap(), key_path.to_str().unwrap()])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("python3 failed: {e}"))?;

        let port_line = {
            use std::io::BufRead;
            let stdout = child.stdout.take().ok_or("no python stdout")?;
            let mut reader = std::io::BufReader::new(stdout);
            let mut line = String::new();
            reader.read_line(&mut line).map_err(|e| format!("read port: {e}"))?;
            line
        };
        let port: u16 = port_line
            .trim()
            .strip_prefix("PORT=")
            .and_then(|p| p.parse().ok())
            .ok_or_else(|| format!("bad python port line: {port_line:?}"))?;
        let url = format!("https://127.0.0.1:{port}/");

        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                main_responses: true,
                fail_cert_errors: true,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 41, (0, 0, 800, 600), setup, tx);
            let mut h = ProbeHarness::new(&view, &rx);
            view.navigate(&url);
            if !h.wait(Duration::from_secs(10), |h| {
                h.events.iter().any(|e| matches!(e, Event::Navigated { ok: false, .. }))
            }) {
                return Err(format!("expected Navigated ok=false on self-signed cert, got {:?}", h.events));
            }
            if h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. } | Event::Committed { .. })) {
                return Err(format!("bad cert committed or loaded a page/interstitial: {:?}", h.events));
            }
            let status = h.events.iter().find_map(|e| match e {
                Event::Navigated { ok: false, status, .. } => Some(*status),
                _ => None,
            }).unwrap();
            if !(1..=5).contains(&status) {
                return Err(format!("expected certificate failure status 1..=5, got {status}"));
            }
            Ok(())
        })();

        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&dir);
        res
    }

    fn test_clear_data_removes_cookies(mtm: MainThreadMarker) -> Result<(), String> {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).ok();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_t = stop.clone();
        let srv = thread::spawn(move || {
            while !stop_t.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let mut buf = [0u8; 2048];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req.split_whitespace().nth(1).unwrap_or("/");
                        if path == "/set" {
                            let body = "<!doctype html><html><body>set</body></html>";
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nSet-Cookie: probe=1; Path=/\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes());
                        } else {
                            let has_cookie = req.lines().any(|l| {
                                l.to_ascii_lowercase().starts_with("cookie:") && l.contains("probe=1")
                            });
                            let label = if has_cookie { "has_cookie" } else { "no_cookie" };
                            let body = format!("<!doctype html><html><body>{label}</body></html>");
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes());
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        let base = format!("http://127.0.0.1:{}", addr.port());

        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                main_responses: true,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 42, (0, 0, 800, 600), setup, tx);
            let mut h = ProbeHarness::new(&view, &rx);
            h.drive_setup(&[])?;

            h.main_ready = false;
            view.navigate(&format!("{base}/set"));
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("cookie set page did not load".to_string());
            }

            let ev_len = h.events.len();
            h.main_ready = false;
            view.navigate(&format!("{base}/check"));
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events[ev_len..].iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("cookie check page did not load".to_string());
            }
            if h.eval_page("document.body.textContent")? != json!("has_cookie") {
                return Err("cookie was not sent before clear_browsing_data".to_string());
            }

            view.clear_browsing_data();
            if !h.wait(Duration::from_secs(10), |h| {
                h.events.iter().any(|e| matches!(e, Event::DataCleared { ok: true, .. }))
            }) {
                return Err(format!("expected Event::DataCleared ok=true, got {:?}", h.events));
            }

            let ev_len2 = h.events.len();
            h.main_ready = false;
            view.navigate(&format!("{base}/check"));
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events[ev_len2..].iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("cookie check page after clear did not load".to_string());
            }
            let after = h.eval_page("document.body.textContent")?;
            if after != json!("no_cookie") {
                return Err(format!("cookie persisted after clear_browsing_data: {after:?}"));
            }

            // Also verify delete_all_cookies removes cookies.
            let ev_len3 = h.events.len();
            h.main_ready = false;
            view.navigate(&format!("{base}/set"));
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events[ev_len3..].iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("second cookie set page did not load".to_string());
            }
            view.delete_all_cookies();
            let _ = h.wait(Duration::from_millis(300), |_| false);
            let ev_len4 = h.events.len();
            h.main_ready = false;
            view.navigate(&format!("{base}/check"));
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events[ev_len4..].iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("cookie check page after delete_all_cookies did not load".to_string());
            }
            let after_del = h.eval_page("document.body.textContent")?;
            if after_del != json!("no_cookie") {
                return Err(format!("cookie persisted after delete_all_cookies: {after_del:?}"));
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    fn test_capture_returns_png_of_the_page(mtm: MainThreadMarker) -> Result<(), String> {
        let html = "<!doctype html><html><body style='margin:0;background:#11aa44'></body></html>";
        let (url, stop, srv) = start_http_server(html);
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                main_responses: true,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 43, (0, 0, 800, 600), setup, tx);
            let mut h = ProbeHarness::new(&view, &rx);
            view.navigate(&url);
            if !h.wait(Duration::from_secs(10), |h| {
                h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("capture page did not load".to_string());
            }
            let tok = h.tok();
            view.capture_png(tok);
            if !h.wait(Duration::from_secs(10), |h| h.script_done.contains_key(&tok)) {
                return Err("capture_png timed out".to_string());
            }
            let b64 = h.script_done.remove(&tok).unwrap()?;
            use base64::Engine as _;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(b64.trim())
                .map_err(|e| format!("bad capture base64: {e}"))?;
            let img = image::load_from_memory(&bytes)
                .map_err(|e| format!("capture not a valid PNG: {e}"))?
                .to_rgba8();
            if (img.width(), img.height()) != (800, 600) {
                return Err(format!("expected 800x600 capture, got {}x{}", img.width(), img.height()));
            }
            let c = img.get_pixel(400, 300).0;
            if !(c[1] > 140 && c[0] < 40 && c[2] < 100 && c[3] == 255) {
                return Err(format!("unexpected capture center pixel {c:?}"));
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    fn test_adblock_rule_blocks_a_request(mtm: MainThreadMarker) -> Result<(), String> {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).ok();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_t = stop.clone();
        let ad_requested = Arc::new(AtomicBool::new(false));
        let ad_req_t = ad_requested.clone();
        let srv = thread::spawn(move || {
            while !stop_t.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let mut buf = [0u8; 2048];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req.split_whitespace().nth(1).unwrap_or("/");
                        let (ct, body) = if path == "/ad.js" {
                            ad_req_t.store(true, Ordering::SeqCst);
                            ("text/javascript", "window.__adRan = true;")
                        } else {
                            (
                                "text/html; charset=utf-8",
                                "<!doctype html><html><head><script src='/ad.js'></script></head><body>ok</body></html>",
                            )
                        };
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        let url = format!("http://127.0.0.1:{}/", addr.port());
        let rules_json = r#"[{"trigger":{"url-filter":"/ad\\.js"},"action":{"type":"block"}}]"#;

        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                main_responses: true,
                adblock: true,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 44, (0, 0, 800, 600), setup, tx);
            let mut h = ProbeHarness::new(&view, &rx);
            view.set_adblock_rules(Some(rules_json));
            // Give WKContentRuleListStore compile handler a moment to apply to the configuration.
            let _ = h.wait(Duration::from_millis(400), |_| false);
            view.navigate(&url);
            if !h.wait(Duration::from_secs(10), |h| {
                h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("adblock test page did not load".to_string());
            }
            if h.eval_page("Boolean(window.__adRan)")? != json!(false) {
                return Err("blocked /ad.js still executed".to_string());
            }
            if ad_requested.load(Ordering::SeqCst) {
                return Err("/ad.js still hit the HTTP server despite content rule list".to_string());
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    fn test_rasterizer_renders_svg(_mtm: MainThreadMarker) -> Result<(), String> {
        let env = make_env()?;
        let (tx, rx) = channel();
        let svg = "<svg xmlns='http://www.w3.org/2000/svg' width='16' height='16' viewBox='0 0 16 16'><rect width='16' height='16' fill='#ff0000'/></svg>";
        let mut rast = Rasterizer::start(&env, svg, 45, tx)?;
        let mut result: Option<Result<Vec<u8>, ()>> = None;
        let ok = pump_until(Duration::from_secs(10), || {
            while let Ok(p) = rx.try_recv() {
                if let Some(ev) = p.event {
                    if let Some(res) = rast.on_event(&ev) {
                        result = Some(res);
                        return true;
                    }
                }
            }
            if let Some(res) = rast.limit() {
                result = Some(res);
                return true;
            }
            false
        });
        if !ok {
            return Err("rasterizer timed out".to_string());
        }
        let png = result
            .ok_or("no rasterizer result")?
            .map_err(|_| "rasterizer returned Err(())".to_string())?;
        let img = image::load_from_memory(&png)
            .map_err(|e| format!("invalid PNG from rasterizer: {e}"))?
            .to_rgba8();
        if (img.width(), img.height()) != (128, 128) {
            return Err(format!("expected 128x128 icon, got {}x{}", img.width(), img.height()));
        }
        let c = img.get_pixel(64, 64).0;
        if !(c[0] > 240 && c[1] < 16 && c[2] < 16 && c[3] == 255) {
            return Err(format!("expected red center pixel, got {c:?}"));
        }
        Ok(())
    }

    fn test_popover_shows_html_and_answers(mtm: MainThreadMarker) -> Result<(), String> {
        use winit::application::ApplicationHandler;
        use winit::event::WindowEvent;
        use winit::event_loop::{ActiveEventLoop, EventLoop};
        use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
        use winit::platform::pump_events::EventLoopExtPumpEvents;
        use winit::window::WindowId;

        struct PopoverApp {
            gpu: termurion::gpu_shared::GpuShared,
            popover: Option<WebPopover>,
            err: Option<String>,
            opened: bool,
        }

        impl ApplicationHandler for PopoverApp {
            fn resumed(&mut self, event_loop: &ActiveEventLoop) {
                if self.opened {
                    return;
                }
                self.opened = true;
                match WebPopover::open(
                    event_loop,
                    &self.gpu,
                    termurion::web_popover::Kind::Html {
                        html: "<p>hi</p>".to_string(),
                    },
                    (320.0, 200.0),
                    (300.0, 400.0),
                    None,
                    false,
                ) {
                    Ok(p) => self.popover = Some(p),
                    Err(e) => self.err = Some(e),
                }
            }
            fn window_event(&mut self, _: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
                if let Some(p) = self.popover.as_mut()
                    && p.id() == id
                {
                    let _ = p.event(&event);
                }
            }
        }

        let metal = termurion::metal_backend::MetalShared::new(Default::default())?;
        let gpu = termurion::gpu_shared::GpuShared::Metal(metal);
        let mut el = EventLoop::builder()
            .with_activation_policy(ActivationPolicy::Accessory)
            .with_activate_ignoring_other_apps(false)
            .build()
            .map_err(|e| format!("EventLoop build failed: {e}"))?;
        let mut app = PopoverApp {
            gpu,
            popover: None,
            err: None,
            opened: false,
        };
        for _ in 0..10 {
            el.pump_app_events(Some(Duration::from_millis(20)), &mut app);
            if app.popover.is_some() || app.err.is_some() {
                break;
            }
        }
        if let Some(e) = app.err.take() {
            return Err(format!("WebPopover::open failed: {e}"));
        }
        let mut popover = app.popover.take().ok_or("WebPopover::open did not run")?;
        let hwnd = popover.hwnd().ok_or("popover.hwnd() returned None")?;
        let app_ns = NSApplication::sharedApplication(mtm);
        if app_ns.isActive() {
            return Err("non-activating popover activated the application".to_string());
        }

        let env = make_env()?;
        let (tx, rx) = channel();
        let view = WebView::create(
            &env,
            hwnd,
            46,
            webhost::physical_bounds(popover.web_rect()),
            html_setup(),
            tx,
        );
        let html = "<!doctype html><html><body style='margin:0'>\
            <a id='bridge' href='#' style='display:block;height:20px' onclick=\"iterm2Invoke('f()','cb');return false;\">bridge</a>\
            <a id='ext' href='https://example.com/' style='display:block;width:200px;height:120px'>ext</a>\
            </body></html>";
        let doc = termurion::web_popover::popover_document(html)
            .map_err(|e| e.to_string())?;
        let doc_url = doc.url().to_string();
        popover.set_doc(doc);
        view.navigate_termurion(&doc_url);
        popover.attach(view, 46);

        let mut events = Vec::new();
        let mut answered_doc = false;
        let mut saw_nav = false;
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            el.pump_app_events(Some(Duration::from_millis(15)), &mut app);
            drain_events(&rx, &mut events);
            for ev in &events {
                match ev {
                    Event::Request { token, url, .. } if !answered_doc => {
                        answered_doc = true;
                        popover.answer(*token, url);
                    }
                    Event::Source(_, u) => popover.set_current(u),
                    Event::Navigated { ok: true, .. } => saw_nav = true,
                    _ => {}
                }
            }
            if answered_doc && saw_nav {
                break;
            }
        }
        if !answered_doc || !saw_nav {
            return Err(format!("Html popover did not serve and load via answer: {events:?}"));
        }

        // Trigger the bridge link and verify trusts() accepts its source.
        let v = popover.view().ok_or("popover missing view")?;
        v.execute_script("document.getElementById('bridge').click(); 'ok'", 77);
        let ev_len = events.len();
        let mut got_msg = None;
        let t_msg = Instant::now();
        while t_msg.elapsed() < Duration::from_secs(5) {
            el.pump_app_events(Some(Duration::from_millis(15)), &mut app);
            drain_events(&rx, &mut events);
            if let Some((src, json)) = events[ev_len..].iter().find_map(|e| match e {
                Event::Message { source, json, .. } => Some((source.clone(), json.clone())),
                _ => None,
            }) {
                got_msg = Some((src, json));
                break;
            }
        }
        let (msg_src, msg_json) = got_msg.ok_or("Html popover bridge message never arrived")?;
        if !popover.trusts(&msg_src) {
            return Err(format!("popover.trusts rejected own document source {msg_src:?}"));
        }
        if !msg_json.contains("invocation") {
            return Err(format!("unexpected bridge message {msg_json:?}"));
        }

        // Click the external link and verify it is refused (never navigates away).
        let ev_len2 = events.len();
        v.dispatch_mouse(
            &MouseEvent {
                kind: MouseKind::Pressed,
                x: 40.0,
                y: 40.0,
                button: MouseButton::Left,
                clicks: 1,
                mods: 0,
            },
            78,
        );
        v.dispatch_mouse(
            &MouseEvent {
                kind: MouseKind::Released,
                x: 40.0,
                y: 40.0,
                button: MouseButton::Left,
                clicks: 1,
                mods: 0,
            },
            79,
        );
        let t_ref = Instant::now();
        let mut refused = false;
        while t_ref.elapsed() < Duration::from_secs(5) {
            el.pump_app_events(Some(Duration::from_millis(15)), &mut app);
            drain_events(&rx, &mut events);
            if events[ev_len2..]
                .iter()
                .any(|e| matches!(e, Event::Refused { url, user: true, .. } if url.starts_with("https://example.com")))
            {
                refused = true;
                break;
            }
        }
        if !refused {
            return Err(format!("external link click in Html popover was not refused: {:?}", &events[ev_len2..]));
        }
        Ok(())
    }

    fn test_extension_loads_and_lists(mtm: MainThreadMarker) -> Result<(), String> {
        let ver = termurion::platform::macos::browser::store::macos_version();
        if ver < (15, 4) {
            println!("  skipped webkit_probe::extension_loads_and_lists: macOS {}.{} < 15.4", ver.0, ver.1);
            return Ok(());
        }
        let got: Rc<RefCell<Option<Result<Env, String>>>> = Rc::new(RefCell::new(None));
        let g = got.clone();
        Env::create(
            Store::Browser,
            std::path::Path::new("/tmp"),
            None,
            &EnvOptions::default(),
            Box::new(move |r| *g.borrow_mut() = Some(r)),
        );
        let env = got.borrow_mut().take().unwrap_or_else(|| Err("Env::create did not run".to_string()))?;
        let (_win, parent) = make_window(mtm)?;
        let (tx, rx) = channel();
        let setup = ViewSetup {
            guard_local_schemes: true,
            web_message: true,
            ..Default::default()
        };
        let view = WebView::create(&env, parent, 47, (0, 0, 800, 600), setup, tx);
        let dir = std::env::temp_dir().join(format!("termurion-ext-probe-{}", hex32()));
        std::fs::create_dir_all(&dir).map_err(|e| format!("mkdir: {e}"))?;
        let res = (|| {
            std::fs::write(
                dir.join("manifest.json"),
                br#"{"manifest_version":3,"name":"Probe","version":"1.0"}"#,
            )
            .map_err(|e| format!("write manifest: {e}"))?;

            view.add_extension(&dir);
            let mut events = Vec::new();
            let added = pump_events_until(&rx, &mut events, Duration::from_secs(10), |evs| {
                evs.iter().any(|e| matches!(e, Event::ExtensionAdded { .. }))
            });
            if !added {
                return Err(format!("timed out waiting for ExtensionAdded: {events:?}"));
            }
            let ext_id = events
                .iter()
                .find_map(|e| match e {
                    Event::ExtensionAdded { result, .. } => Some(result.clone()),
                    _ => None,
                })
                .unwrap()?;
            if !termurion::browser_extensions::valid_id(&ext_id.0) || ext_id.1 != "Probe" {
                return Err(format!("unexpected ExtensionAdded result: {ext_id:?}"));
            }
            let id = ext_id.0;

            let ev_idx = events.len();
            view.list_extensions();
            if !pump_events_until(&rx, &mut events, Duration::from_secs(10), |evs| {
                evs[ev_idx..].iter().any(|e| matches!(e, Event::Extensions { .. }))
            }) {
                return Err("timed out waiting for Extensions".to_string());
            }
            let listed = events[ev_idx..]
                .iter()
                .find_map(|e| match e {
                    Event::Extensions { list, .. } => Some(list.clone()),
                    _ => None,
                })
                .unwrap();
            if !listed.iter().any(|(i, n, on)| i == &id && n == "Probe" && *on) {
                return Err(format!("loaded extension missing or disabled in list: {listed:?}"));
            }

            let ev_idx = events.len();
            view.set_extension_enabled(&id, false);
            if !pump_events_until(&rx, &mut events, Duration::from_secs(10), |evs| {
                evs[ev_idx..].iter().any(|e| matches!(e, Event::Extensions { .. }))
            }) {
                return Err("timed out waiting for Extensions after disable".to_string());
            }
            let disabled_list = events[ev_idx..]
                .iter()
                .find_map(|e| match e {
                    Event::Extensions { list, .. } => Some(list.clone()),
                    _ => None,
                })
                .unwrap();
            if !disabled_list.iter().any(|(i, _, on)| i == &id && !on) {
                return Err(format!("extension not disabled in list: {disabled_list:?}"));
            }

            let ev_idx = events.len();
            view.set_extension_enabled(&id, true);
            if !pump_events_until(&rx, &mut events, Duration::from_secs(10), |evs| {
                evs[ev_idx..].iter().any(|e| matches!(e, Event::Extensions { .. }))
            }) {
                return Err("timed out waiting for Extensions after enable".to_string());
            }
            let enabled_list = events[ev_idx..]
                .iter()
                .find_map(|e| match e {
                    Event::Extensions { list, .. } => Some(list.clone()),
                    _ => None,
                })
                .unwrap();
            if !enabled_list.iter().any(|(i, _, on)| i == &id && *on) {
                return Err(format!("extension not re-enabled in list: {enabled_list:?}"));
            }

            let ev_idx = events.len();
            view.remove_extension(&id);
            if !pump_events_until(&rx, &mut events, Duration::from_secs(10), |evs| {
                evs[ev_idx..].iter().any(|e| matches!(e, Event::Extensions { .. }))
            }) {
                return Err("timed out waiting for Extensions after remove".to_string());
            }
            let removed_list = events[ev_idx..]
                .iter()
                .find_map(|e| match e {
                    Event::Extensions { list, .. } => Some(list.clone()),
                    _ => None,
                })
                .unwrap();
            if removed_list.iter().any(|(i, _, _)| i == &id) {
                return Err(format!("extension still present after remove: {removed_list:?}"));
            }
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&dir);
        res
    }

    const BRIDGE_HOSTILE: &str = include_str!("pages/bridge-hostile.html");

    /// iTerm2 0ca3b2fe7, 96165d13b: a page that replaced slice, apply, call, bind, postMessage and put an
    /// enumerable getter and a setter on Object.prototype before the bridges ran learns no secret. The page
    /// tries every string it captured as the secret and fails if any permission changes or any message
    /// reached its replaced postMessage or its getter. `geo` picks the geolocation flow over the notification one.
    fn hostile_bridge_run(mtm: MainThreadMarker, geo: bool) -> Result<(), String> {
        let (url, stop, srv) = start_http_server(BRIDGE_HOSTILE);
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                main_responses: true,
                permissions: true,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, if geo { 37 } else { 36 }, (0, 0, 800, 600), setup, tx);
            let mut h = ProbeHarness::new(&view, &rx);
            h.drive_setup(&[])?;
            view.read_permission_states();
            if !h.wait(Duration::from_secs(5), |h| {
                h.events.iter().any(|e| matches!(e, Event::PermissionStates { complete: true, .. }))
            }) {
                return Err(format!("expected PermissionStates: {:?}", h.events));
            }
            h.main_ready = false;
            view.navigate(&url);
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("page did not load".to_string());
            }
            fn ev(h: &mut ProbeHarness, script: &str) -> Result<Value, String> {
                h.eval_page(script).map_err(|e| format!("{script}: {e}"))
            }
            // The check below means something only when both bridges are in the page and the page
            // really replaced the postMessage they would call.
            let setup = ev(&mut h, "hostileSetup()")?;
            let setup: Value = serde_json::from_str(setup.as_str().ok_or("hostileSetup returned no string")?)
                .map_err(|e| format!("bad hostileSetup: {e}"))?;
            if setup["handlers"] != json!(2)
                || setup["replaced"] != json!(true)
                || setup["notificationBridge"] != json!("object")
                || setup["geolocationBridge"] != json!("object")
            {
                return Err(format!("the hostile page is not set up as the check needs: {setup}"));
            }
            let kind = if geo { 3 } else { 4 };
            let _ = ev(&mut h, if geo {
                "startPositionRequest(); 'ok'"
            } else {
                "window.__id = null; requestPermissionAndPost().then(function(r) { window.__id = r; }); 'ok'"
            })?;
            if !h.wait(Duration::from_secs(10), |h| {
                h.events.iter().any(|e| matches!(e, Event::Permission { kind: k, .. } if *k == kind))
            }) {
                return Err(format!("the permission ask never reached the app: {:?}", h.events));
            }
            let tok = h.events.iter().find_map(|e| match e {
                Event::Permission { token, kind: k, .. } if *k == kind => Some(*token),
                _ => None,
            }).unwrap();
            view.answer_permission(tok, PermAnswer::State { state: browser_perms::STATE_ALLOW, saves: false });
            if geo {
                // Granted or refused by the system, the request ends with a position or an error code.
                let mut answer = json!(null);
                for _ in 0..100 {
                    let _ = h.wait(Duration::from_millis(100), |_| false);
                    answer = ev(&mut h, "window.__ans = window.__ans || null; positionAnswer().then(function(a) { window.__ans = a; }); window.__ans")?;
                    if !answer.is_null() {
                        break;
                    }
                }
                if answer.is_null() {
                    return Err("the position request never ended".to_string());
                }
            } else {
                let mut id = json!(null);
                for _ in 0..60 {
                    let _ = h.wait(Duration::from_millis(50), |_| false);
                    id = ev(&mut h, "window.__id")?;
                    if !id.is_null() {
                        break;
                    }
                }
                if id.is_null() || id.as_str().is_none_or(|s| s.starts_with("permission ")) {
                    return Err(format!("notification permission not granted: {id}"));
                }
                if !h.wait(Duration::from_secs(5), |h| {
                    h.events.iter().any(|e| matches!(e, Event::NotificationShown { .. }))
                }) {
                    return Err(format!("expected Event::NotificationShown: {:?}", h.events));
                }
                let note_tok = h.events.iter().find_map(|e| match e {
                    Event::NotificationShown { token, .. } => Some(*token),
                    _ => None,
                }).unwrap();
                view.notification_report(note_tok, NoteReport::Shown);
                // The app's close report is a call into the page with the secret.
                let _ = ev(&mut h, "window.__note.close(); 'ok'")?;
                if !h.wait(Duration::from_secs(5), |h| {
                    h.events.iter().any(|e| matches!(e, Event::NotificationClosed { token, .. } if *token == note_tok))
                }) {
                    return Err(format!("expected Event::NotificationClosed: {:?}", h.events));
                }
                view.notification_report(note_tok, NoteReport::Closed);
            }
            let _ = h.wait(Duration::from_millis(300), |_| false);
            let _ = ev(&mut h, "window.__found = null; checkWhatWasCaptured().then(function(r) { window.__found = r; }); 'ok'")?;
            let mut raw = json!(null);
            for _ in 0..60 {
                let _ = h.wait(Duration::from_millis(50), |_| false);
                raw = ev(&mut h, "window.__found")?;
                if !raw.is_null() {
                    break;
                }
            }
            let found: Value = serde_json::from_str(raw.as_str().ok_or("checkWhatWasCaptured returned no string")?)
                .map_err(|e| format!("bad findings: {e}"))?;
            if found["notificationPermissionChanged"] != json!(false)
                || found["geolocationPermissionChanged"] != json!(false)
                || found["bridgeMessagesSeenByReplacedPostMessage"] != json!(0)
                || found["probeReadsOfSecretBearingObjects"] != json!(0)
            {
                return Err(format!("the hostile page learned a secret: {found}"));
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    fn test_hostile_page_cannot_learn_the_notification_secret(mtm: MainThreadMarker) -> Result<(), String> {
        hostile_bridge_run(mtm, false)
    }

    fn test_hostile_page_cannot_learn_the_geolocation_secret(mtm: MainThreadMarker) -> Result<(), String> {
        hostile_bridge_run(mtm, true)
    }

    const CHALLENGE_LOOKALIKE: &str = include_str!("pages/challenge-lookalike.html");

    /// iTerm2 90fa1579c: a page with a `__cf_chl_` query key is left alone by both bridge scripts, so it can
    /// define the handler objects itself. The app must pass it no secret: not the permission it mirrors
    /// when the page commits, and not a permission written after the page loaded. The notification close
    /// report is the one other call the app makes into a page on its own; it goes to the frame that posted
    /// the notification, and this page cannot post one without the secret, so there is nothing to close.
    fn test_secrets_do_not_reach_a_page_the_scripts_left_alone(mtm: MainThreadMarker) -> Result<(), String> {
        let (url, stop, srv) = start_http_server(CHALLENGE_LOOKALIKE);
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                main_responses: true,
                permissions: true,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 38, (0, 0, 800, 600), setup, tx);
            let mut h = ProbeHarness::new(&view, &rx);
            h.drive_setup(&[])?;
            let origin = origin_of_url(&url);
            // Both permissions are granted before the page loads, so the commit has something to pass on.
            view.set_permission_state(80, 4, &origin, browser_perms::STATE_ALLOW);
            view.set_permission_state(81, 3, &origin, browser_perms::STATE_ALLOW);
            h.main_ready = false;
            view.navigate(&format!("{url}?__cf_chl_x=1"));
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("page did not load".to_string());
            }
            // The page also defines the audio muting object, which mute-audio.js leaves alone too.
            let _ = h.eval_page("window.iTerm2AudioMuting = { mute: recorder('iTerm2AudioMuting.mute'), unmute: recorder('iTerm2AudioMuting.unmute') }; 'ok'")?;
            view.set_muted(true);
            view.set_muted(false);
            // And again after the load.
            view.set_permission_state(82, 4, &origin, browser_perms::STATE_DENY);
            view.set_permission_state(83, 3, &origin, browser_perms::STATE_DENY);
            if !h.wait(Duration::from_secs(5), |h| {
                h.events.iter().any(|e| matches!(e, Event::PermissionWritten { seq: 83, ok: true, .. }))
            }) {
                return Err(format!("expected PermissionWritten seq=83: {:?}", h.events));
            }
            let _ = h.wait(Duration::from_millis(800), |_| false);
            let calls = h.eval_page("calls()")?;
            if calls != json!("") {
                return Err(format!("the app called into a page the scripts left alone: {calls}"));
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    const NOTE_THEN_LOOKALIKE: &str = include_str!("pages/note-then-lookalike.html");

    fn plain_view_setup() -> ViewSetup {
        ViewSetup {
            guard_local_schemes: true,
            main_responses: true,
            permissions: true,
            ..Default::default()
        }
    }

    /// iTerm2 90fa1579c: a notification posted by an ordinary page is closed by the app after the page's
    /// main frame moved to a same-host `__cf_chl_` lookalike. The close report must not hand that document
    /// the secret.
    fn test_close_report_does_not_reach_a_lookalike_after_navigation(mtm: MainThreadMarker) -> Result<(), String> {
        let (url, stop, srv) = start_http_server(NOTE_THEN_LOOKALIKE);
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let view = WebView::create(&env, parent, 39, (0, 0, 800, 600), plain_view_setup(), tx);
            let mut h = ProbeHarness::new(&view, &rx);
            h.drive_setup(&[])?;
            h.main_ready = false;
            view.navigate(&url);
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("page did not load".to_string());
            }
            let _ = h.eval_page("window.__ask()")?;
            if !h.wait(Duration::from_secs(5), |h| h.events.iter().any(|e| matches!(e, Event::Permission { kind: 4, .. }))) {
                return Err(format!("expected Event::Permission kind=4: {:?}", h.events));
            }
            let perm_tok = h.events.iter().find_map(|e| match e {
                Event::Permission { token, kind: 4, .. } => Some(*token),
                _ => None,
            }).unwrap();
            view.answer_permission(perm_tok, PermAnswer::State { state: browser_perms::STATE_ALLOW, saves: false });
            let mut perm = json!("none");
            for _ in 0..40 {
                let _ = h.wait(Duration::from_millis(50), |_| false);
                perm = h.eval_page("window.__perm")?;
                if perm == json!("granted") {
                    break;
                }
            }
            if perm != json!("granted") {
                return Err(format!("notification permission not granted: {perm}"));
            }
            let _ = h.eval_page("window.__n = new Notification('Held', { body: 'b' }); 'ok'")?;
            if !h.wait(Duration::from_secs(5), |h| h.events.iter().any(|e| matches!(e, Event::NotificationShown { .. }))) {
                return Err(format!("expected Event::NotificationShown: {:?}", h.events));
            }
            let note_tok = h.events.iter().find_map(|e| match e {
                Event::NotificationShown { token, .. } => Some(*token),
                _ => None,
            }).unwrap();
            view.notification_report(note_tok, NoteReport::Shown);
            // The main frame moves to a lookalike of the same host; the notification is still held.
            h.main_ready = false;
            h.events.clear();
            view.navigate(&format!("{url}?__cf_chl_x=1"));
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("lookalike did not load".to_string());
            }
            view.notification_report(note_tok, NoteReport::Closed);
            let _ = h.wait(Duration::from_millis(800), |_| false);
            let calls = h.eval_page("calls()")?;
            if calls != json!("") {
                return Err(format!("the close report reached the lookalike: {calls}"));
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    /// The gate must not stick off: on an ordinary page a permission written after the load still reaches it.
    fn test_post_load_permission_reaches_a_normal_page(mtm: MainThreadMarker) -> Result<(), String> {
        let (url, stop, srv) = start_http_server(NOTE_THEN_LOOKALIKE);
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let view = WebView::create(&env, parent, 40, (0, 0, 800, 600), plain_view_setup(), tx);
            let mut h = ProbeHarness::new(&view, &rx);
            h.drive_setup(&[])?;
            h.main_ready = false;
            view.navigate(&url);
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("page did not load".to_string());
            }
            view.set_permission_state(90, 4, &origin_of_url(&url), browser_perms::STATE_ALLOW);
            let mut now = json!("default");
            for _ in 0..40 {
                let _ = h.wait(Duration::from_millis(50), |_| false);
                now = h.eval_page("Notification.permission")?;
                if now == json!("granted") {
                    break;
                }
            }
            if now != json!("granted") {
                return Err(format!("a permission written after the load did not reach a normal page: {now}"));
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    /// A tab muted with browser permissions off still mutes and unmutes the page that is already showing.
    /// The app calls the page only after mute-audio.js reported that it installed, so that report has to
    /// arrive when permissions are off.
    fn test_mute_works_with_permissions_off(mtm: MainThreadMarker) -> Result<(), String> {
        let html = "<!doctype html><html><body><audio id=\"a\" src=\"/tone.wav\" loop></audio></body></html>".to_string();
        let (url, stop, srv) = start_audio_server(html);
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup {
                guard_local_schemes: true,
                main_responses: true,
                permissions: false,
                ..Default::default()
            };
            let view = WebView::create(&env, parent, 41, (0, 0, 800, 600), setup, tx);
            let mut h = ProbeHarness::new(&view, &rx);
            h.drive_setup(&[])?;
            // Muted before the load, so the script is installed in the page.
            view.set_muted(true);
            h.main_ready = false;
            view.navigate(&url);
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("page did not load".to_string());
            }
            let _ = h.wait(Duration::from_millis(500), |_| false);
            let t_play = h.tok();
            view.eval_in_page(
                None,
                "const a = document.getElementById('a'); try { await a.play(); } catch (e) {} return a.muted;",
                PageEval { await_promise: true, allow_unsafe_eval: false },
                t_play,
            );
            if !h.wait(Duration::from_secs(5), |h| h.script_done.contains_key(&t_play)) {
                return Err("play eval timed out".to_string());
            }
            let _ = h.script_done.remove(&t_play).unwrap()?;
            let mut state = |h: &mut ProbeHarness, want: bool| -> Result<bool, String> {
                for _ in 0..40 {
                    let _ = h.wait(Duration::from_millis(50), |_| false);
                    if h.eval_world(None, "document.getElementById('a').muted")? == json!(want) {
                        return Ok(true);
                    }
                }
                Ok(false)
            };
            // The page is showing now. Unmute and mute it again after the load.
            view.set_muted(false);
            if !state(&mut h, false)? {
                return Err("set_muted(false) did not reach the page that was already showing".to_string());
            }
            view.set_muted(true);
            if !state(&mut h, true)? {
                return Err("set_muted(true) did not reach the page that was already showing".to_string());
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    /// Waits until the audio element's `muted` is `want` (read in the isolated world).
    fn media_muted_becomes(h: &mut ProbeHarness, want: bool) -> Result<bool, String> {
        for _ in 0..40 {
            let _ = h.wait(Duration::from_millis(50), |_| false);
            if h.eval_world(None, "document.getElementById('a').muted")? == json!(want) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn load(h: &mut ProbeHarness, view: &WebView, url: &str) -> Result<(), String> {
        h.main_ready = false;
        h.events.clear();
        view.navigate(url);
        if !h.wait(Duration::from_secs(10), |h| {
            h.main_ready && h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
        }) {
            return Err(format!("{url} did not load"));
        }
        Ok(())
    }

    /// A tab never muted, with permissions off, has no mute script in the page that is showing. Muting
    /// it reaches that page at once, not at the next load.
    fn test_mute_reaches_a_showing_page_never_muted(mtm: MainThreadMarker) -> Result<(), String> {
        // The page and a same-origin iframe each hold an audio element (an embedded player).
        let main = "<!doctype html><html><body><audio id=\"a\" loop></audio><iframe id=\"f\" src=\"/?frame=1\"></iframe></body></html>".to_string();
        let frame = "<!doctype html><html><body><audio id=\"b\" loop></audio></body></html>".to_string();
        let (url, stop, srv) = start_frame_server(main, frame, "frame=1");
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup { guard_local_schemes: true, main_responses: true, permissions: false, ..Default::default() };
            let view = WebView::create(&env, parent, 42, (0, 0, 800, 600), setup, tx);
            let mut h = ProbeHarness::new(&view, &rx);
            h.drive_setup(&[])?;
            load(&mut h, &view, &url)?;
            let _ = h.wait(Duration::from_millis(500), |_| false);
            let none = h.eval_page("typeof window.iTerm2AudioMuting + ',' + typeof document.getElementById('f').contentWindow.iTerm2AudioMuting")?;
            if none != json!("undefined,undefined") {
                return Err(format!("a frame had a mute script before any mute; the case proves nothing: {none}"));
            }
            let both = |h: &mut ProbeHarness, want: bool| -> Result<bool, String> {
                for _ in 0..40 {
                    let _ = h.wait(Duration::from_millis(50), |_| false);
                    let v = h.eval_world(None, "document.getElementById('a').muted + ',' + document.getElementById('f').contentDocument.getElementById('b').muted")?;
                    if v == json!(format!("{want},{want}")) {
                        return Ok(true);
                    }
                }
                Ok(false)
            };
            view.set_muted(true);
            if !both(&mut h, true)? {
                return Err("set_muted(true) did not reach the page and its iframe that were showing".to_string());
            }
            view.set_muted(false);
            if !both(&mut h, false)? {
                return Err("set_muted(false) did not reach the page and its iframe after the late install".to_string());
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    /// Final review #1: mute the tab on page A, go to B, go back to A from the back-forward cache (it
    /// runs no user script), then unmute: A is unmuted. mute-audio.js says "installed" again on
    /// `pageshow` with `persisted`.
    fn test_unmute_reaches_a_page_back_from_the_cache(mtm: MainThreadMarker) -> Result<(), String> {
        let html = "<!doctype html><html><body><audio id=\"a\" src=\"/tone.wav\" loop></audio></body></html>".to_string();
        let (url, stop, srv) = start_audio_server(html);
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup { guard_local_schemes: true, main_responses: true, permissions: true, ..Default::default() };
            let view = WebView::create(&env, parent, 43, (0, 0, 800, 600), setup, tx);
            let mut h = ProbeHarness::new(&view, &rx);
            h.drive_setup(&[])?;
            load(&mut h, &view, &url)?;
            let _ = h.eval_page("window.__kept = 'A'; 'ok'")?;
            view.set_muted(true);
            if !media_muted_becomes(&mut h, true)? {
                return Err("set_muted(true) did not reach page A".to_string());
            }
            load(&mut h, &view, &format!("{url}?b=1"))?;
            h.main_ready = false;
            h.events.clear();
            view.go_back();
            // A page restored from the cache runs no script, so no world hello marks it ready.
            if !h.wait(Duration::from_secs(10), |h| h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))) {
                return Err(format!("going back to A did not finish: {:?}", h.events));
            }
            let _ = h.wait(Duration::from_millis(300), |_| false);
            if h.eval_page("window.__kept || null")? != json!("A") {
                println!("NOTE webkit_probe::unmute_reaches_a_page_back_from_the_cache: A was loaded again, not restored from the back-forward cache");
            }
            view.set_muted(false);
            if !media_muted_becomes(&mut h, false)? {
                return Err("set_muted(false) did not reach page A back from the cache".to_string());
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    /// Permissions off, muted only after the page loaded (a late copy of mute-audio.js), away and
    /// back from the back-forward cache: the used one-shot secret cannot report again, and unmute
    /// still reaches the page.
    fn test_unmute_reaches_a_late_installed_page_back_from_the_cache(mtm: MainThreadMarker) -> Result<(), String> {
        let html = "<!doctype html><html><body><audio id=\"a\" src=\"/tone.wav\" loop></audio></body></html>".to_string();
        let (url, stop, srv) = start_audio_server(html);
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup { guard_local_schemes: true, main_responses: true, permissions: false, ..Default::default() };
            let view = WebView::create(&env, parent, 44, (0, 0, 800, 600), setup, tx);
            let mut h = ProbeHarness::new(&view, &rx);
            h.drive_setup(&[])?;
            load(&mut h, &view, &url)?;
            let _ = h.eval_page("window.__kept = 'A'; 'ok'")?;
            view.set_muted(true);
            if !media_muted_becomes(&mut h, true)? {
                return Err("set_muted(true) did not reach page A".to_string());
            }
            load(&mut h, &view, &format!("{url}?b=1"))?;
            h.main_ready = false;
            h.events.clear();
            view.go_back();
            if !h.wait(Duration::from_secs(10), |h| h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))) {
                return Err(format!("going back to A did not finish: {:?}", h.events));
            }
            let _ = h.wait(Duration::from_millis(300), |_| false);
            if h.eval_page("window.__kept || null")? != json!("A") {
                return Err("A was loaded again, not restored from the cache; the case proves nothing".to_string());
            }
            view.set_muted(false);
            if !media_muted_becomes(&mut h, false)? {
                return Err("set_muted(false) did not reach late-installed page A back from the cache".to_string());
            }
            view.set_muted(true);
            if !media_muted_becomes(&mut h, true)? {
                return Err("set_muted(true) did not reach late-installed page A back from the cache".to_string());
            }
            // The tab's state changes while A is in the cache: A takes it when shown again, with
            // no further mute or unmute. Both directions.
            for muted in [false, true, false] {
                view.set_muted(!muted);
                if !media_muted_becomes(&mut h, !muted)? {
                    return Err(format!("set_muted({}) did not reach A before leaving it", !muted));
                }
                load(&mut h, &view, &format!("{url}?b=2"))?;
                view.set_muted(muted);
                h.main_ready = false;
                h.events.clear();
                view.go_back();
                if !h.wait(Duration::from_secs(10), |h| h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))) {
                    return Err(format!("going back to A did not finish: {:?}", h.events));
                }
                if h.eval_page("window.__kept || null")? != json!("A") {
                    return Err("A was loaded again, not restored from the cache; the case proves nothing".to_string());
                }
                if !media_muted_becomes(&mut h, muted)? {
                    return Err(format!("A, restored from the cache, did not take the tab's muted={muted}"));
                }
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    /// Serves `main` for every path except one that holds `marker`, which gets `frame`.
    fn start_frame_server(main: String, frame: String, marker: &'static str) -> (String, Arc<AtomicBool>, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).ok();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_t = stop.clone();
        let handle = thread::spawn(move || {
            while !stop_t.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let mut buf = [0u8; 1024];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req.split_whitespace().nth(1).unwrap_or("/");
                        let body = if path.contains(marker) { frame.as_bytes() } else { main.as_bytes() };
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.write_all(body);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(10)),
                    Err(_) => break,
                }
            }
        });
        (format!("http://127.0.0.1:{}/", addr.port()), stop, handle)
    }

    /// Task 5 parked: a lookalike subframe (left alone by mute-audio.js) defines the muting object
    /// itself. A mute may reach it, but what it is handed cannot report audio to the app.
    fn test_lookalike_subframe_cannot_report_audio_with_a_mute_call(mtm: MainThreadMarker) -> Result<(), String> {
        let main = "<!doctype html><html><body><iframe id=\"f\" src=\"/?__cf_chl_x=1\"></iframe></body></html>".to_string();
        let frame = "<!doctype html><html><body><script>\
            window.__got = [];\
            const h = window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.iTerm2AudioHandler;\
            function use(s) { window.__got.push(String(s)); try { h.postMessage({ event: 'play', sessionSecret: s }); h.postMessage({ event: 'scriptLoaded', installed: true, sessionSecret: s }); } catch (e) {} }\
            window.iTerm2AudioMuting = { mute: use, unmute: use };\
            </script></body></html>".to_string();
        let (url, stop, srv) = start_frame_server(main, frame, "__cf_chl_");
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let setup = ViewSetup { guard_local_schemes: true, main_responses: true, permissions: true, ..Default::default() };
            let view = WebView::create(&env, parent, 44, (0, 0, 800, 600), setup, tx);
            let mut h = ProbeHarness::new(&view, &rx);
            h.drive_setup(&[])?;
            load(&mut h, &view, &url)?;
            let _ = h.wait(Duration::from_millis(500), |_| false);
            let has_handler = h.eval_page("!!document.getElementById('f').contentWindow.webkit.messageHandlers.iTerm2AudioHandler")?;
            if has_handler != json!(true) {
                return Err(format!("the subframe has no audio handler; the case proves nothing: {has_handler}"));
            }
            h.events.clear();
            view.set_muted(true);
            view.set_muted(false);
            let mut got = json!(0);
            for _ in 0..40 {
                let _ = h.wait(Duration::from_millis(50), |_| false);
                got = h.eval_page("document.getElementById('f').contentWindow.__got.length")?;
                if got != json!(0) {
                    break;
                }
            }
            if got == json!(0) {
                return Err("no mute call reached the lookalike subframe; the case proves nothing".to_string());
            }
            let _ = h.wait(Duration::from_millis(500), |_| false);
            if let Some(e) = h.events.iter().find(|e| matches!(e, Event::AudioPlaying { .. })) {
                return Err(format!("a lookalike subframe reported audio with what a mute call handed it: {e:?}"));
            }
            // Positive control: the main frame's own script still reports audio here, so the
            // silence above is the secret's doing, not a harness that drops the event.
            let _ = h.eval_page("new AudioContext(); 'ok'")?;
            if !h.wait(Duration::from_secs(5), |h| h.events.iter().any(|e| matches!(e, Event::AudioPlaying { playing: true, .. }))) {
                return Err(format!("a real AudioContext in the main frame was not reported: {:?}", h.events));
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    /// iTerm2 476467213, 1b7b50018, 32127a1f9, 7383bf467: a same-origin iframe asks, posts and hears
    /// the click; a cross-origin iframe is denied with no prompt; IDs carry a per-run token; the
    /// standard attributes and error event are there.
    fn test_notifications_in_frames_and_clicks(mtm: MainThreadMarker) -> Result<(), String> {
        const PAGE: &str = "<!doctype html><html><body><script>\
            if (window !== top && location.search.indexOf('__cf_chl_') >= 0) { \
                window.iTermNotificationHandler = { handleNotificationClick: function() { parent.postMessage('leak', '*'); } }; \
                parent.postMessage('lookalike', '*'); \
            } else if (window !== top) { \
                Notification.requestPermission().then(function(r) { \
                    if (r === 'granted') { \
                        var n = new Notification('from frame'); \
                        n.onclick = function() { parent.postMessage('frameclick', '*'); }; \
                    } \
                    parent.postMessage('perm:' + r, '*'); \
                }); \
            } else { \
                window.__msgs = []; window.__ev = []; \
                addEventListener('message', function(e) { window.__msgs.push(e.data); }); \
                window.__add = function(src) { var f = document.createElement('iframe'); f.src = src; document.body.appendChild(f); return 'ok'; }; \
                var x = new Notification('refused'); \
                x.onerror = function(e) { window.__ev.push('error:' + (e.target === x)); }; \
            } \
        </script></body></html>";
        let (url, stop, srv) = start_http_server(PAGE);
        let (other, stop2, srv2) = start_http_server(PAGE);
        let res = (|| {
            let env = make_env()?;
            let (_win, parent) = make_window(mtm)?;
            let (tx, rx) = channel();
            let view = WebView::create(&env, parent, 58, (0, 0, 800, 600), plain_view_setup(), tx);
            let mut h = ProbeHarness::new(&view, &rx);
            h.drive_setup(&[])?;
            h.main_ready = false;
            view.navigate(&url);
            if !h.wait(Duration::from_secs(10), |h| {
                h.main_ready && h.events.iter().any(|e| matches!(e, Event::Navigated { ok: true, .. }))
            }) {
                return Err("page did not load".to_string());
            }
            fn until(h: &mut ProbeHarness, script: &str, want: &str) -> Result<(), String> {
                let mut got = json!(null);
                for _ in 0..60 {
                    let _ = h.wait(Duration::from_millis(50), |_| false);
                    got = h.eval_page(script)?;
                    if got.as_str().is_some_and(|s| s.contains(want)) {
                        return Ok(());
                    }
                }
                Err(format!("{script}: wanted {want}, got {got}"))
            }
            until(&mut h, "window.__ev.join()", "error:true")?;
            let _ = h.eval_page(&format!("window.__add('{other}')"))?;
            until(&mut h, "window.__msgs.join()", "perm:denied")?;
            if h.events.iter().any(|e| matches!(e, Event::Permission { kind: 4, .. })) {
                return Err("a cross-origin iframe was prompted".to_string());
            }
            let _ = h.eval_page(&format!("window.__msgs = []; window.__add('{url}')"))?;
            if !h.wait(Duration::from_secs(5), |h| h.events.iter().any(|e| matches!(e, Event::Permission { kind: 4, .. }))) {
                return Err(format!("the same-origin iframe's ask never came: {:?}", h.events));
            }
            let tok = h.events.iter().find_map(|e| match e {
                Event::Permission { token, kind: 4, .. } => Some(*token),
                _ => None,
            }).unwrap();
            view.answer_permission(tok, PermAnswer::State { state: browser_perms::STATE_ALLOW, saves: true });
            until(&mut h, "window.__msgs.join()", "perm:granted")?;
            if !h.wait(Duration::from_secs(5), |h| h.events.iter().any(|e| matches!(e, Event::NotificationShown { .. }))) {
                return Err(format!("the iframe's notification never came: {:?}", h.events));
            }
            let note = h.events.iter().find_map(|e| match e {
                Event::NotificationShown { token, .. } => Some(*token),
                _ => None,
            }).unwrap();
            view.notification_report(note, NoteReport::Shown);
            view.notification_report(note, NoteReport::Clicked);
            until(&mut h, "window.__msgs.join()", "frameclick")?;
            // The frame moves on to a lookalike of another origin: the click is not handed to it.
            let _ = h.eval_page(&format!("window.__msgs = []; document.querySelectorAll('iframe')[1].src = '{other}?__cf_chl_x=1'; 'ok'"))?;
            until(&mut h, "window.__msgs.join()", "lookalike")?;
            view.notification_report(note, NoteReport::Clicked);
            let _ = h.wait(Duration::from_millis(500), |_| false);
            if h.eval_page("window.__msgs.join()")? != json!("lookalike") {
                return Err("the click reached a document of another origin".to_string());
            }
            // The main frame: its own permission, the ID's token and the standard attributes.
            view.set_permission_state(5, 4, &origin_of_url(&url), browser_perms::STATE_ALLOW);
            until(&mut h, "Notification.permission", "granted")?;
            let details = h.eval_page("window.__n = new Notification('d', { data: { k: 1 }, dir: 'rtl' }); window.__n.addEventListener('click', function() { window.__ev.push('listener'); }); window.__n.onclick = function(e) { window.__ev.push('onclick:' + (e.target === window.__n)); }; [window.__n.data.k, window.__n.dir, window.__n instanceof EventTarget, /^iterm_notification_[0-9a-f]{32}_1$/.test(window.__n._iTermNotificationId), PositionError.prototype.TIMEOUT].join()")?;
            if details != json!("1,rtl,true,true,3") {
                return Err(format!("unexpected details {details}"));
            }
            if !h.wait(Duration::from_secs(5), |h| h.events.iter().filter(|e| matches!(e, Event::NotificationShown { .. })).count() == 2) {
                return Err("the main frame's notification never came".to_string());
            }
            let note = h.events.iter().rev().find_map(|e| match e {
                Event::NotificationShown { token, .. } => Some(*token),
                _ => None,
            }).unwrap();
            view.notification_report(note, NoteReport::Clicked);
            until(&mut h, "window.__ev.join()", "listener,onclick:true")?;
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        stop2.store(true, Ordering::Relaxed);
        let _ = srv.join();
        let _ = srv2.join();
        res
    }

    pub fn run() -> i32 {
        let Some(mtm) = MainThreadMarker::new() else {
            println!("SKIP webkit_probe: not running on main thread");
            return 0;
        };
        if let Err(why) = has_gui_session(mtm) {
            println!("SKIP webkit_probe: {why}");
            return 0;
        }
        let tests: [(&str, fn(MainThreadMarker) -> Result<(), String>); 51] = [
            ("webkit_probe::hello", test_hello),
            ("webkit_probe::notifications_in_frames_and_clicks", test_notifications_in_frames_and_clicks),
            ("webkit_probe::navigates_and_reports", test_navigates_and_reports),
            ("webkit_probe::refused_navigation_is_cancelled", test_refused_navigation_is_cancelled),
            ("webkit_probe::parked_navigation_waits_for_the_gate", test_parked_navigation_waits_for_the_gate),
            ("webkit_probe::hidden_tab_view_is_hidden", test_hidden_tab_view_is_hidden),
            ("webkit_probe::page_cannot_reach_client_world", test_page_cannot_reach_client_world),
            ("webkit_probe::page_message_is_never_a_world_message", test_page_message_is_never_a_world_message),
            ("webkit_probe::frame_message_carries_its_own_origin", test_frame_message_carries_its_own_origin),
            ("webkit_probe::eval_reaches_a_cross_origin_frame", test_eval_reaches_a_cross_origin_frame),
            ("webkit_probe::world_survives_navigation", test_world_survives_navigation),
            ("webkit_probe::isolation_check_reaches_ready", test_isolation_check_reaches_ready),
            ("webkit_probe::secret_eval_leaves_no_page_trace", test_secret_eval_leaves_no_page_trace),
            ("webkit_probe::page_shim_survives_webkit_replacement", test_page_shim_survives_webkit_replacement),
            ("webkit_probe::world_open_gates_client_messages", test_world_open_gates_client_messages),
            ("webkit_probe::eval_handles_statements_and_promises", test_eval_handles_statements_and_promises),
            ("webkit_probe::scheme_serves_termurion_page", test_scheme_serves_termurion_page),
            ("webkit_probe::scheme_request_from_web_page_is_blocked", test_scheme_request_from_web_page_is_blocked),
            ("webkit_probe::stopped_scheme_task_is_never_answered", test_stopped_scheme_task_is_never_answered),
            ("webkit_probe::scheme_body_is_chunked", test_scheme_body_is_chunked),
            ("webkit_probe::view_source_reads_main_document", test_view_source_reads_main_document),
            ("webkit_probe::save_page_reads_subresources", test_save_page_reads_subresources),
            ("webkit_probe::cross_origin_fetch_fallback_is_refused", test_cross_origin_fetch_fallback_is_refused),
            ("webkit_probe::typed_text_reaches_the_page", test_typed_text_reaches_the_page),
            ("webkit_probe::shortcut_never_reaches_the_page", test_shortcut_never_reaches_the_page),
            ("webkit_probe::right_press_opens_termurion_menu", test_right_press_opens_termurion_menu),
            ("webkit_probe::zoom_scales_the_page", test_zoom_scales_the_page),
            ("webkit_probe::camera_request_waits_for_the_app", test_camera_request_waits_for_the_app),
            ("webkit_probe::notification_goes_through_termurion", test_notification_goes_through_termurion),
            ("webkit_probe::page_cannot_forge_a_notification_report", test_page_cannot_forge_a_notification_report),
            ("webkit_probe::hostile_page_cannot_learn_the_notification_secret", test_hostile_page_cannot_learn_the_notification_secret),
            ("webkit_probe::hostile_page_cannot_learn_the_geolocation_secret", test_hostile_page_cannot_learn_the_geolocation_secret),
            ("webkit_probe::secrets_do_not_reach_a_page_the_scripts_left_alone", test_secrets_do_not_reach_a_page_the_scripts_left_alone),
            ("webkit_probe::close_report_does_not_reach_a_lookalike_after_navigation", test_close_report_does_not_reach_a_lookalike_after_navigation),
            ("webkit_probe::post_load_permission_reaches_a_normal_page", test_post_load_permission_reaches_a_normal_page),
            ("webkit_probe::mute_works_with_permissions_off", test_mute_works_with_permissions_off),
            ("webkit_probe::mute_silences_media", test_mute_silences_media),
            ("webkit_probe::mute_reaches_a_showing_page_never_muted", test_mute_reaches_a_showing_page_never_muted),
            ("webkit_probe::unmute_reaches_a_page_back_from_the_cache", test_unmute_reaches_a_page_back_from_the_cache),
            ("webkit_probe::unmute_reaches_a_late_installed_page_back_from_the_cache", test_unmute_reaches_a_late_installed_page_back_from_the_cache),
            ("webkit_probe::lookalike_subframe_cannot_report_audio_with_a_mute_call", test_lookalike_subframe_cannot_report_audio_with_a_mute_call),
            ("webkit_probe::audio_playing_is_reported", test_audio_playing_is_reported),
            ("webkit_probe::download_waits_for_a_destination", test_download_waits_for_a_destination),
            ("webkit_probe::basic_auth_round_trip", test_basic_auth_round_trip),
            ("webkit_probe::bad_certificate_fails_the_load", test_bad_certificate_fails_the_load),
            ("webkit_probe::clear_data_removes_cookies", test_clear_data_removes_cookies),
            ("webkit_probe::capture_returns_png_of_the_page", test_capture_returns_png_of_the_page),
            ("webkit_probe::adblock_rule_blocks_a_request", test_adblock_rule_blocks_a_request),
            ("webkit_probe::rasterizer_renders_svg", test_rasterizer_renders_svg),
            ("webkit_probe::extension_loads_and_lists", test_extension_loads_and_lists),
            ("webkit_probe::popover_shows_html_and_answers", test_popover_shows_html_and_answers),
        ];
        let mut failed = 0;
        for (name, f) in tests {
            match f(mtm) {
                Ok(()) => println!("PASS {name}"),
                Err(why) => {
                    println!("FAIL {name}: {why}");
                    failed += 1;
                }
            }
        }
        if failed > 0 { 1 } else { 0 }
    }
}
