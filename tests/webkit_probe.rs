#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    std::process::exit(macos::run());
}

#[cfg(target_os = "macos")]
mod macos {
    use std::cell::RefCell;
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
        NSDate, NSDefaultRunLoopMode, NSError, NSPoint, NSRect, NSRunLoop, NSSize, NSString, NSURL,
        NSURLRequest,
    };
    use objc2_web_kit::{WKContentWorld, WKWebView, WKWebViewConfiguration};
    use termurion::platform::browser::{Env, ViewSetup, WebEngine, WebView};
    use termurion::webhost::{EnvOptions, Event, Posted, Store};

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
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).ok();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_t = stop.clone();
        let handle = thread::spawn(move || {
            let body = html.as_bytes();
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

    pub fn run() -> i32 {
        let Some(mtm) = MainThreadMarker::new() else {
            println!("SKIP webkit_probe: not running on main thread");
            return 0;
        };
        if let Err(why) = has_gui_session(mtm) {
            println!("SKIP webkit_probe: {why}");
            return 0;
        }
        let tests: [(&str, fn(MainThreadMarker) -> Result<(), String>); 5] = [
            ("webkit_probe::hello", test_hello),
            ("webkit_probe::navigates_and_reports", test_navigates_and_reports),
            ("webkit_probe::refused_navigation_is_cancelled", test_refused_navigation_is_cancelled),
            ("webkit_probe::parked_navigation_waits_for_the_gate", test_parked_navigation_waits_for_the_gate),
            ("webkit_probe::hidden_tab_view_is_hidden", test_hidden_tab_view_is_hidden),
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
