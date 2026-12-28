#[cfg(target_os = "linux")]
mod adblock;
#[cfg(target_os = "linux")]
mod conn;
#[cfg(target_os = "linux")]
mod downloads;
#[cfg(target_os = "linux")]
mod env;
#[cfg(target_os = "linux")]
#[allow(dead_code)]
#[path = "../ext/src/proto.rs"]
mod ext_proto;
#[cfg(target_os = "linux")]
mod frames;
#[cfg(target_os = "linux")]
mod input;
#[cfg(target_os = "linux")]
mod perms;
#[cfg(target_os = "linux")]
mod policy;
#[cfg(target_os = "linux")]
mod schemes;
#[cfg(target_os = "linux")]
mod view;

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
fn main() {
    std::process::exit(linux::run());
}

#[cfg(target_os = "linux")]
pub(crate) fn send_packet(
    conn: &std::rc::Rc<std::cell::RefCell<conn::Conn>>,
    main_loop: &glib::MainLoop,
    msg: &termurion_web_ipc::FromHelper,
    attach: Option<std::os::fd::BorrowedFd<'_>>,
) -> conn::SendOutcome {
    let outcome = conn.borrow_mut().send(msg, attach);
    if outcome == conn::SendOutcome::Closed {
        main_loop.quit();
    } else if conn.borrow().has_pending_out() {
        linux::schedule_out_flush(conn, main_loop);
    }
    outcome
}

#[cfg(target_os = "linux")]
mod linux {
    use crate::{conn, downloads, env, input, perms, policy, schemes, view};

    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::os::fd::OwnedFd;
    use std::rc::Rc;
    use std::time::Duration;

    const MAX_ENVS: usize = 64;

    use termurion_web_ipc::msg::MAX_WHY;
    use termurion_web_ipc::{
        AnswerWire, EventWire, FromHelper, MAX_VIEWS, Op, PROTO, ToHelper, check_hello,
    };

    use conn::{Conn, RecvOutcome, SendOutcome};
    use env::Env;
    use view::View;

    pub fn probe_version_ok(major: u32, minor: u32) -> bool {
        (major, minor) >= (2, 40)
    }

    fn webkit_version() -> (u32, u32, u32) {
        unsafe {
            (
                webkit2gtk::ffi::webkit_get_major_version(),
                webkit2gtk::ffi::webkit_get_minor_version(),
                webkit2gtk::ffi::webkit_get_micro_version(),
            )
        }
    }

    pub fn schedule_out_flush(conn: &Rc<RefCell<Conn>>, main_loop: &glib::MainLoop) {
        let raw_fd = {
            let mut c = conn.borrow_mut();
            if !c.has_pending_out() || c.out_watch_active {
                return;
            }
            c.out_watch_active = true;
            c.raw_fd()
        };
        let conn_out = conn.clone();
        let loop_out = main_loop.clone();
        glib::unix_fd_add_local(raw_fd, glib::IOCondition::OUT, move |_fd, _cond| {
            let mut c = conn_out.borrow_mut();
            if c.flush() == SendOutcome::Closed {
                c.out_watch_active = false;
                loop_out.quit();
                return glib::ControlFlow::Break;
            }
            if c.has_pending_out() {
                glib::ControlFlow::Continue
            } else {
                c.out_watch_active = false;
                glib::ControlFlow::Break
            }
        });
    }

    struct AppState {
        greeted: bool,
        exit_code: i32,
        envs: HashMap<u32, Env>,
        views: HashMap<u64, View>,
    }

    impl AppState {
        fn new() -> Self {
            Self {
                greeted: false,
                exit_code: 0,
                envs: HashMap::new(),
                views: HashMap::new(),
            }
        }

        fn shutdown(&mut self) {
            let views: Vec<View> = self.views.drain().map(|(_, v)| v).collect();
            for v in views {
                v.close();
            }
            self.envs.clear();
            view::cleanup_owned_print_dir();
        }
    }

    impl Drop for AppState {
        fn drop(&mut self) {
            self.shutdown();
        }
    }

    pub fn run() -> i32 {
        let mut args = std::env::args().skip(1);
        if let Some(arg) = args.next() {
            if arg == "--probe" && args.next().is_none() {
                let (major, minor, micro) = webkit_version();
                println!("webkit {major}.{minor}.{micro}");
                return if probe_version_ok(major, minor) { 0 } else { 3 };
            }
            return 2;
        }

        let parent_pid = unsafe { libc::getppid() };
        if parent_pid <= 0 || conn::verify_parent_socket(3, parent_pid as u32).is_err() {
            return 1;
        }
        if unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) } != 0 {
            return 1;
        }
        if unsafe { libc::getppid() } != parent_pid {
            return 1;
        }
        if !conn::harden_fd3(3) {
            return 1;
        }
        conn::close_fds_above_3();
        unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_IGN);
        }

        let main_loop = glib::MainLoop::new(None, false);
        let conn = Rc::new(RefCell::new(unsafe { Conn::from_raw_fd3(3) }));

        // No display: the app is told why, so it can log the cause, then the helper ends.
        if gtk::init().is_err() {
            let why = termurion_web_ipc::FATAL_NO_DISPLAY.to_string();
            let _ = crate::send_packet(&conn, &main_loop, &FromHelper::Fatal { why }, None);
            let _ = conn.borrow_mut().flush();
            return termurion_web_ipc::EXIT_NO_DISPLAY;
        }
        let state = Rc::new(RefCell::new(AppState::new()));

        let webkit = webkit_version();
        if crate::send_packet(
            &conn,
            &main_loop,
            &FromHelper::Hello {
                proto: PROTO,
                webkit,
            },
            None,
        ) == SendOutcome::Closed
        {
            return 0;
        }

        let timeout_id = {
            let state_to = Rc::downgrade(&state);
            let loop_to = main_loop.clone();
            glib::timeout_add_local_once(Duration::from_secs(5), move || {
                let Some(state_rc) = state_to.upgrade() else {
                    return;
                };
                let mut st = state_rc.borrow_mut();
                if !st.greeted {
                    st.exit_code = 4;
                    st.views.clear();
                    loop_to.quit();
                }
            })
        };

        let io_id = {
            let conn_io = conn.clone();
            let state_io = Rc::downgrade(&state);
            let loop_io = main_loop.clone();
            let raw_fd = conn.borrow().raw_fd();
            glib::unix_fd_add_local(
                raw_fd,
                glib::IOCondition::IN | glib::IOCondition::HUP | glib::IOCondition::ERR,
                move |_fd, cond| {
                    let Some(state_rc) = state_io.upgrade() else {
                        return glib::ControlFlow::Break;
                    };
                    if conn_io.borrow().has_pending_out()
                        && conn_io.borrow_mut().flush() == SendOutcome::Closed
                    {
                        state_rc.borrow_mut().views.clear();
                        loop_io.quit();
                        return glib::ControlFlow::Break;
                    }

                    let mut msgs = Vec::new();
                    let outcome = conn_io.borrow().recv_batch(&mut msgs);
                    if outcome == RecvOutcome::QuitClean {
                        state_rc.borrow_mut().views.clear();
                        loop_io.quit();
                        return glib::ControlFlow::Break;
                    }
                    if msgs.is_empty()
                        && (cond.contains(glib::IOCondition::HUP)
                            || cond.contains(glib::IOCondition::ERR))
                    {
                        state_rc.borrow_mut().views.clear();
                        loop_io.quit();
                        return glib::ControlFlow::Break;
                    }

                    for (msg, fd) in msgs {
                        if !handle_msg(msg, fd, &state_rc, &conn_io, &loop_io) {
                            loop_io.quit();
                            return glib::ControlFlow::Break;
                        }
                    }

                    glib::ControlFlow::Continue
                },
            )
        };

        main_loop.run();
        let main_ctx = glib::MainContext::default();
        if main_ctx.find_source_by_id(&timeout_id).is_some() {
            timeout_id.remove();
        }
        if main_ctx.find_source_by_id(&io_id).is_some() {
            io_id.remove();
        }
        state.borrow_mut().shutdown();
        let exit_code = state.borrow().exit_code;
        exit_code
    }

    fn handle_msg(
        msg: ToHelper,
        fd: Option<OwnedFd>,
        state: &Rc<RefCell<AppState>>,
        conn: &Rc<RefCell<Conn>>,
        main_loop: &glib::MainLoop,
    ) -> bool {
        let greeted = state.borrow().greeted;
        if !greeted {
            return match msg {
                ToHelper::Hello { proto } if check_hello(proto).is_ok() => {
                    state.borrow_mut().greeted = true;
                    true
                }
                _ => {
                    let mut st = state.borrow_mut();
                    st.exit_code = 4;
                    st.views.clear();
                    false
                }
            };
        }

        match msg {
            ToHelper::Hello { .. } => true,
            ToHelper::Quit => {
                let views: Vec<View> = state.borrow_mut().views.drain().map(|(_, v)| v).collect();
                for v in views {
                    v.close();
                }
                false
            }
            ToHelper::CreateEnv {
                env,
                store,
                data_dir,
                ephemeral,
                proxy,
                scale,
            } => {
                {
                    let st = state.borrow();
                    if st.envs.len() >= MAX_ENVS && !st.envs.contains_key(&env) {
                        return true;
                    }
                }
                let p = proxy.as_ref().map(|(h, port)| (h.as_str(), *port));
                let created = Env::new(env, store, data_dir.as_deref(), ephemeral, p, scale);
                state.borrow_mut().envs.insert(env, created);
                true
            }
            ToHelper::CreateView {
                env,
                view,
                setup,
                w,
                h,
            } => {
                let can_create = {
                    let st = state.borrow();
                    if st.views.len() >= MAX_VIEWS {
                        Err("too many views")
                    } else if st.views.contains_key(&view) {
                        Err("duplicate view id")
                    } else if !st.envs.contains_key(&env) {
                        Err("unknown env")
                    } else {
                        Ok(())
                    }
                };
                if let Err(why) = can_create {
                    crate::send_packet(
                        conn,
                        main_loop,
                        &FromHelper::Event {
                            view,
                            ev: EventWire::Failed {
                                why: view::truncate_bytes(why, MAX_WHY),
                            },
                        },
                        None,
                    );
                    return true;
                }
                // Build View without holding a mutable borrow on `state` across GTK/WebKit signals.
                let Some(env_ref) = state.borrow().envs.get(&env).cloned() else {
                    return true;
                };
                let (w, h) = view::frame_size(w, h);
                let created = View::create(
                    &env_ref,
                    view,
                    &setup,
                    w,
                    h,
                    conn.clone(),
                    main_loop.clone(),
                );
                match created {
                    Ok(v) => {
                        state.borrow_mut().views.insert(view, v);
                    }
                    Err(why) => {
                        crate::send_packet(
                            conn,
                            main_loop,
                            &FromHelper::Event {
                                view,
                                ev: EventWire::Failed {
                                    why: view::truncate_bytes(why, MAX_WHY),
                                },
                            },
                            None,
                        );
                    }
                }
                true
            }
            ToHelper::Call { view, token, op } => {
                let target = {
                    let st = state.borrow();
                    st.views.get(&view).map(|v| {
                        (
                            v.webview.clone(),
                            v.data_manager.clone(),
                            v.host.clone(),
                            v.frames.clone(),
                            v.policy.clone(),
                            v.perms.clone(),
                            v.downloads.clone(),
                            v.adblock.clone(),
                            v.prints.clone(),
                            v.world.clone(),
                        )
                    })
                };
                if let Some((wv, dm, host, frames, policy, perms, dl, ab, pr, world)) = target {
                    View::call(
                        view, &host, &wv, &dm, &frames, &policy, &perms, &dl, &ab, &pr, &world,
                        token, op, fd, conn, main_loop,
                    );
                } else if let Some(ev) = unknown_view_reply(&op, token) {
                    // The app is waiting on this one.
                    crate::send_packet(conn, main_loop, &FromHelper::Event { view, ev }, None);
                }
                true
            }
            ToHelper::Input { view, ev } => {
                let wv = state.borrow().views.get(&view).map(|v| v.webview.clone());
                if let Some(wv) = wv {
                    input::dispatch(&wv, ev);
                }
                true
            }
            ToHelper::Answer {
                view,
                token,
                answer,
            } => {
                let target = {
                    let st = state.borrow();
                    st.views.get(&view).map(|v| {
                        (
                            v.policy.clone(),
                            v.perms.clone(),
                            v.schemes.clone(),
                            v.downloads.clone(),
                        )
                    })
                };
                if let Some((pol, prms, sch, dls)) = target {
                    match answer {
                        AnswerWire::Policy { act } => {
                            policy::answer_policy(view, &pol, token, act, conn, main_loop);
                        }
                        AnswerWire::RequestContinue
                        | AnswerWire::RequestBlock
                        | AnswerWire::RequestRespond { .. } => {
                            schemes::answer_scheme(&sch, view, token, answer, fd);
                        }
                        AnswerWire::Permission { allow } => {
                            perms::answer_permission(&prms, token, allow);
                        }
                        AnswerWire::BasicAuth { credentials } => {
                            perms::answer_basic_auth(&prms, &pol, token, credentials);
                        }
                        AnswerWire::Download { id, path } => {
                            downloads::answer_download(
                                &dls,
                                view,
                                token,
                                id,
                                path.as_deref(),
                                conn,
                                main_loop,
                            );
                        }
                        _ => {}
                    }
                }
                true
            }
            ToHelper::FrameAck { view, buf } => {
                let target = {
                    let st = state.borrow();
                    st.views
                        .get(&view)
                        .map(|v| (v.host.clone(), v.frames.clone()))
                };
                if let Some((host, frames)) = target {
                    View::frame_ack(&host, &frames, buf, conn, main_loop);
                }
                true
            }
            ToHelper::CloseView { view } => {
                let removed = state.borrow_mut().views.remove(&view);
                if let Some(v) = removed {
                    v.close();
                }
                true
            }
        }
    }

    /// The failure answer of a call for a view that does not exist (a refused create), for every call
    /// the app waits on. No wildcard: a new `Op` must choose here.
    fn unknown_view_reply(op: &Op, token: u64) -> Option<EventWire> {
        const WHY: &str = "no such view";
        let done = || EventWire::ScriptDone {
            token,
            ok: false,
            text: WHY.to_string(),
        };
        match op {
            Op::ResourceTree => Some(EventWire::ResourceTree {
                token,
                ok: false,
                frames: Vec::new(),
                err: Some(WHY.to_string()),
            }),
            Op::ReadFrameResource { .. } | Op::Capture { .. } | Op::PrintPdf => {
                Some(EventWire::ResourceReadFailed {
                    token,
                    why: WHY.to_string(),
                })
            }
            Op::ClearBrowsingData => Some(EventWire::DataCleared { ok: false }),
            Op::ListExtensions | Op::SetExtensionEnabled { .. } | Op::RemoveExtension { .. } => {
                Some(EventWire::Extensions { list: Vec::new() })
            }
            Op::AddExtension { .. } => Some(EventWire::ExtensionAdded {
                token,
                ok: false,
                id: String::new(),
                name: String::new(),
                why: WHY.to_string(),
            }),
            // Always waited on.
            Op::EvalInWorld { .. } | Op::EvalInPage { .. } | Op::OpenWorld => Some(done()),
            // Waited on only under a token.
            Op::InstallWorldScript { .. }
            | Op::InsertText { .. }
            | Op::DispatchKey { .. }
            | Op::DispatchMouse { .. } => (token != 0).then(done),
            Op::Navigate { .. }
            | Op::NavigateModel { .. }
            | Op::NavigateTermurion { .. }
            | Op::Resize { .. }
            | Op::SetVisible { .. }
            | Op::Focus
            | Op::PostJson { .. }
            | Op::GoBack
            | Op::GoForward
            | Op::Reload
            | Op::Stop
            | Op::SetZoom { .. }
            | Op::DeleteAllCookies
            | Op::AllowScriptDialogs
            | Op::NotificationReport { .. }
            | Op::SetMuted { .. }
            | Op::SetPermissionState { .. }
            | Op::ReadPermissionStates
            | Op::CancelDownload { .. }
            | Op::WatchFrames
            | Op::RemoveWorldScript { .. }
            | Op::SetWorldOpen { .. }
            | Op::ResetNavigationHistory
            | Op::SetAdblockRules { .. }
            | Op::SetSuppressInterruptions { .. } => None,
        }
    }

    #[cfg(test)]
    mod tests {
        /// Every Call the app waits on gets that call's failure answer. `unknown_view_reply` matches
        /// every `Op`, so a new one cannot be added without a choice there.
        #[test]
        fn a_call_for_an_unknown_view_is_answered() {
            use termurion_web_ipc::{
                EventWire, KeyEventWire, KeyKindWire, MouseButtonWire, MouseEventWire,
                MouseKindWire, Op, PayloadWire, WorldWire,
            };
            let why = "no such view".to_string();
            let script = || PayloadWire::Inline { text: "1".into() };
            let done = EventWire::ScriptDone {
                token: 7,
                ok: false,
                text: why.clone(),
            };
            let unread = EventWire::ResourceReadFailed {
                token: 7,
                why: why.clone(),
            };
            let listed = EventWire::Extensions { list: Vec::new() };
            let key = KeyEventWire {
                kind: KeyKindWire::Down,
                key: "a".into(),
                code: "KeyA".into(),
                vk: 65,
                mods: 0,
                text: None,
            };
            let mouse = MouseEventWire {
                kind: MouseKindWire::Moved,
                x: 0.0,
                y: 0.0,
                button: MouseButtonWire::None,
                clicks: 0,
                mods: 0,
            };
            let watched = [
                (
                    Op::ResourceTree,
                    EventWire::ResourceTree {
                        token: 7,
                        ok: false,
                        frames: Vec::new(),
                        err: Some(why.clone()),
                    },
                ),
                (
                    Op::ReadFrameResource {
                        frame: None,
                        url: "u".into(),
                        cap: 1,
                    },
                    unread.clone(),
                ),
                (Op::Capture { jpeg: false }, unread.clone()),
                (Op::PrintPdf, unread.clone()),
                (Op::ClearBrowsingData, EventWire::DataCleared { ok: false }),
                (Op::ListExtensions, listed.clone()),
                (
                    Op::SetExtensionEnabled {
                        id: "i".into(),
                        on: true,
                    },
                    listed.clone(),
                ),
                (Op::RemoveExtension { id: "i".into() }, listed.clone()),
                (
                    Op::AddExtension { folder: "f".into() },
                    EventWire::ExtensionAdded {
                        token: 7,
                        ok: false,
                        id: String::new(),
                        name: String::new(),
                        why: why.clone(),
                    },
                ),
                (
                    Op::EvalInWorld {
                        frame: None,
                        script: script(),
                    },
                    done.clone(),
                ),
                (
                    Op::EvalInPage {
                        frame: None,
                        script: script(),
                        await_promise: false,
                        allow_unsafe_eval: false,
                    },
                    done.clone(),
                ),
                (Op::OpenWorld, done.clone()),
                (
                    Op::InstallWorldScript {
                        world: WorldWire::Page,
                        source: script(),
                        all_frames: false,
                    },
                    done.clone(),
                ),
                (Op::InsertText { text: "t".into() }, done.clone()),
                (Op::DispatchKey { event: key }, done.clone()),
                (Op::DispatchMouse { event: mouse }, done.clone()),
            ];
            for (op, want) in watched {
                assert_eq!(super::unknown_view_reply(&op, 7), Some(want), "{op:?}");
            }
            // Calls the app does not wait on are not answered: an unasked answer counts as abuse.
            assert_eq!(super::unknown_view_reply(&Op::Focus, 0), None);
            assert_eq!(
                super::unknown_view_reply(&Op::InsertText { text: "t".into() }, 0),
                None
            );
        }

        use std::os::fd::AsRawFd;

        use termurion_web_ipc::msg::{MAX_TITLE, MAX_URL};
        use termurion_web_ipc::{EventWire, FromHelper, decode_from_helper, encode_from_helper};

        #[test]
        fn refuses_a_peer_that_is_not_its_parent() {
            let (a, _b) = termurion_web_ipc::pair().expect("pair");
            let me = std::process::id();
            assert_eq!(
                super::conn::verify_parent_socket(a.as_raw_fd(), me + 1),
                Err(super::conn::StartError::Refused)
            );
            assert_eq!(super::conn::verify_parent_socket(a.as_raw_fd(), me), Ok(()));
            let mfd = termurion_web_ipc::memfd("not-a-sock", 16).expect("memfd");
            assert_eq!(
                super::conn::verify_parent_socket(mfd.as_raw_fd(), me),
                Err(super::conn::StartError::Refused)
            );
        }

        #[test]
        fn probe_version_gate() {
            assert!(!super::probe_version_ok(2, 38));
            assert!(!super::probe_version_ok(2, 39));
            assert!(super::probe_version_ok(2, 40));
            assert!(super::probe_version_ok(2, 52));
        }

        #[test]
        fn damage_merge_keeps_two_frames_in_flight() {
            let mut q = crate::frames::FrameQueue::new(100, 100);
            let f0 = q.push_damage([0, 0, 10, 10]).expect("first frame");
            assert_eq!(f0.buf, 0);
            assert!(f0.attach_fd);
            assert_eq!(f0.damage, [0, 0, 100, 100]);
            assert_eq!(q.in_flight(), 1);
            let f1 = q.push_damage([10, 10, 10, 10]).expect("second frame");
            assert_eq!(f1.buf, 1);
            assert!(f1.attach_fd);
            assert_eq!(f1.damage, [0, 0, 100, 100]);
            assert_eq!(q.in_flight(), 2);
            assert!(q.push_damage([20, 20, 5, 5]).is_none());
            assert!(q.push_damage([30, 30, 10, 10]).is_none());
            assert_eq!(q.in_flight(), 2);
            let f2 = q.ack(0).expect("merged frame after ack 0");
            assert_eq!(f2.buf, 0);
            assert!(!f2.attach_fd);
            assert_eq!(f2.damage, [20, 20, 20, 20]);
            assert_eq!(q.in_flight(), 2);
            q.resize(200, 100);
            let f3 = q.ack(1);
            assert!(f3.is_none());
            let f4 = q.push_damage([0, 0, 50, 50]).expect("frame after resize");
            assert_eq!(f4.buf, 1);
            assert!(f4.attach_fd);
            assert_eq!(f4.w, 200);
            assert_eq!(f4.h, 100);
            assert_eq!(f4.damage, [0, 0, 200, 100]);
            assert_eq!(q.in_flight(), 2);
        }

        #[test]
        fn failed_emit_preserves_slot_and_damage() {
            let mut q = crate::frames::FrameQueue::new(100, 100);
            q.record_damage([5, 5, 20, 20]);
            let plan = q.peek_emit().expect("plan ready");
            assert_eq!(plan.buf, 0);
            assert!(plan.attach_fd);
            // Simulate send/memfd/surface failure: do NOT call commit_emit.
            assert_eq!(q.in_flight(), 0);
            assert!(!q.slot_fd_sent(0));
            assert_eq!(q.pending_damage(), Some([5, 5, 20, 20]));

            // Subsequent damage merges with preserved damage and reuses slot 0 with attach_fd=true.
            let retry = q.push_damage([30, 30, 10, 10]).expect("retry plan");
            assert_eq!(retry.buf, 0);
            assert!(retry.attach_fd);
            assert_eq!(retry.damage, [0, 0, 100, 100]);
            assert_eq!(q.in_flight(), 1);
            assert!(q.slot_fd_sent(0));
            assert_eq!(q.pending_damage(), None);
        }

        #[test]
        fn invalidate_slot_forces_fd_reattach_after_resize_back() {
            let mut q = crate::frames::FrameQueue::new(100, 100);
            let f0 = q.push_damage([0, 0, 100, 100]).expect("slot 0 frame");
            assert_eq!(f0.buf, 0);
            assert!(f0.attach_fd);
            assert!(q.slot_fd_sent(0));
            let f1 = q.push_damage([0, 0, 100, 100]).expect("slot 1 frame");
            assert_eq!(f1.buf, 1);
            q.mark_acked(0);

            q.resize(200, 200);
            q.record_damage([0, 0, 200, 200]);
            let resize_plan = q.peek_emit().expect("resize plan on slot 0");
            assert_eq!(resize_plan.buf, 0);
            assert!(resize_plan.attach_fd);
            q.invalidate_slot(0);
            assert!(!q.slot_fd_sent(0));

            q.resize(100, 100);
            let p0 = q.peek_emit().expect("slot 0 after resize back to 100x100");
            assert_eq!(p0.buf, 0);
            assert!(p0.attach_fd);
            assert_eq!(p0.damage, [0, 0, 100, 100]);
        }

        #[test]
        fn truncation_respects_utf8_and_ipc_bounds() {
            let long_title: String = "é".repeat(MAX_TITLE + 50);
            let t = super::view::truncate_chars(&long_title, MAX_TITLE);
            assert_eq!(t.chars().count(), MAX_TITLE);
            let t_msg = FromHelper::Event {
                view: 1,
                ev: EventWire::Title { title: t },
            };
            let t_bytes = encode_from_helper(&t_msg).expect("encode title");
            assert!(decode_from_helper(&t_bytes).is_ok());

            // 4-byte UTF-8 character repeated so MAX_URL lands on a non-multiple of 4.
            let mut long_url = "https://x.test/".to_string();
            long_url.push_str(&"\u{10000}".repeat(2500));
            assert!(long_url.len() > MAX_URL);
            let u = super::view::truncate_bytes(&long_url, MAX_URL);
            assert!(u.len() <= MAX_URL);
            assert!(u.len() >= MAX_URL - 3);
            let u_msg = FromHelper::Event {
                view: 1,
                ev: EventWire::Source { url: u.clone() },
            };
            let u_bytes = encode_from_helper(&u_msg).expect("encode source");
            assert!(decode_from_helper(&u_bytes).is_ok());

            let nav_msg = FromHelper::Event {
                view: 1,
                ev: EventWire::Navigated {
                    ok: true,
                    status: 0,
                    http: 200,
                    url: u,
                    nav: 0,
                },
            };
            let nav_bytes = encode_from_helper(&nav_msg).expect("encode navigated");
            assert!(decode_from_helper(&nav_bytes).is_ok());
        }

        #[test]
        fn proxy_uri_validation() {
            use super::env::format_proxy_uri;
            assert_eq!(
                format_proxy_uri("127.0.0.1", 8080).as_deref(),
                Some("http://127.0.0.1:8080")
            );
            assert_eq!(
                format_proxy_uri("proxy.example", 3128).as_deref(),
                Some("http://proxy.example:3128")
            );
            assert_eq!(
                format_proxy_uri("::1", 1080).as_deref(),
                Some("http://[::1]:1080")
            );
            assert_eq!(
                format_proxy_uri("fe80::1", 80).as_deref(),
                Some("http://[fe80::1]:80")
            );

            assert_eq!(format_proxy_uri("127.0.0.1", 0), None);
            assert_eq!(format_proxy_uri("", 8080), None);
            assert_eq!(format_proxy_uri("socks5://127.0.0.1", 1080), None);
            assert_eq!(format_proxy_uri("user@host", 8080), None);
            assert_eq!(format_proxy_uri("host/path", 8080), None);
            assert_eq!(format_proxy_uri("host?q=1", 8080), None);
            assert_eq!(format_proxy_uri("host#frag", 8080), None);
            assert_eq!(format_proxy_uri("[::1]", 8080), None);
            assert_eq!(format_proxy_uri("bad:host", 8080), None);
            assert_eq!(format_proxy_uri("host\0evil", 8080), None);
            assert_eq!(format_proxy_uri("bad host", 8080), None);
        }

        #[test]
        fn display_backend_selects_offscreen_on_wayland() {
            assert!(super::view::use_offscreen_window_for_display_type(
                "GdkWaylandDisplay"
            ));
            assert!(!super::view::use_offscreen_window_for_display_type(
                "GdkX11Display"
            ));
        }
    }
}
