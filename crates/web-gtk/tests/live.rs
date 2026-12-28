#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
fn main() {
    std::process::exit(linux::run());
}

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::HashMap;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::os::fd::{AsFd, AsRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::{Child, Command, Stdio};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use termurion_web_ipc::{
        AnswerWire, BytesWire, DecodeError, EventWire, FromHelper, InputWire, MAX_PACKET, MouseButtonWire,
        MouseKindWire, NoteReportWire, Op, PROTO, PayloadWire, PolicyActWire, RecvError, StoreWire, ToHelper, ViewSetupWire,
        WorldWire, check_hello, decode_from_helper, encode_to_helper, map_frame, map_ro, memfd_unsealed, pair, recv,
        seal_ro, send,
    };

    const HELPER_BIN: &str = env!("CARGO_BIN_EXE_termurion-web-gtk");
    const HOSTILE_HTML: &str = include_str!("../../../tests/pages/hostile.html");
    const CANARY_JS: &str = "globalThis.__termurionCanary = 1;";
    const CHECK_EXPR: &str = "typeof __termurionClient + '|' + typeof __termurionCanary";
    const PAGE_LEAK_WEBKITGTK: &str = "typeof __termurionClient + '|' + typeof __termurionCanary + '|' + typeof (window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.termurionClient)";

    fn stage_extension_so() -> Result<(), String> {
        let helper_path = Path::new(HELPER_BIN);
        let dir = helper_path.parent().ok_or("helper bin has no parent")?;
        let built_so = dir.join("libtermurion_web_gtk_ext.so");
        if !built_so.is_file() {
            return Err(format!(
                "extension .so missing at {} (build termurion-web-gtk-ext first)",
                built_so.display()
            ));
        }
        let ext_dir = dir.join("ext");
        std::fs::create_dir_all(&ext_dir).map_err(|e| format!("create ext dir: {e}"))?;
        if let Ok(rd) = std::fs::read_dir(&ext_dir) {
            for ent in rd.flatten() {
                let p = ent.path();
                if p.file_name().and_then(|n| n.to_str()) != Some("libtermurion-web-gtk-ext.so") {
                    let _ = std::fs::remove_file(p);
                }
            }
        }
        let dst = ext_dir.join("libtermurion-web-gtk-ext.so");
        std::fs::copy(&built_so, &dst).map_err(|e| format!("copy extension .so: {e}"))?;
        Ok(())
    }

    struct HelperProc {
        child: Child,
        sock: Option<OwnedFd>,
    }

    impl Drop for HelperProc {
        fn drop(&mut self) {
            self.sock.take();
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    impl HelperProc {
        fn spawn() -> Result<Self, String> {
            Self::spawn_inner(false, false)
        }

        fn spawn_piped_stderr() -> Result<Self, String> {
            Self::spawn_inner(true, false)
        }

        fn spawn_with_mock_capture() -> Result<Self, String> {
            Self::spawn_inner(false, true)
        }

        fn spawn_inner(pipe_stderr: bool, mock_capture: bool) -> Result<Self, String> {
            Self::spawn_cmd(Command::new(HELPER_BIN), pipe_stderr, mock_capture)
        }

        /// The helper with only `vars` in its environment, as the app starts it.
        fn spawn_with_env(vars: &[(std::ffi::OsString, std::ffi::OsString)]) -> Result<Self, String> {
            let mut cmd = Command::new(HELPER_BIN);
            cmd.env_clear();
            cmd.envs(vars.iter().map(|(k, v)| (k, v)));
            Self::spawn_cmd(cmd, true, false)
        }

        fn spawn_cmd(mut cmd: Command, pipe_stderr: bool, mock_capture: bool) -> Result<Self, String> {
            let (parent_end, child_end) = pair().map_err(|e| format!("pair: {e}"))?;
            let child_raw = child_end.as_raw_fd();
            if mock_capture {
                cmd.env("TERMURION_WEB_GTK_MOCK_CAPTURE", "1");
            }
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(if pipe_stderr { Stdio::piped() } else { Stdio::inherit() });
            unsafe {
                cmd.pre_exec(move || {
                    if child_raw != 3 {
                        if libc::dup2(child_raw, 3) < 0 {
                            return Err(std::io::Error::last_os_error());
                        }
                    } else {
                        let flags = libc::fcntl(3, libc::F_GETFD);
                        if flags < 0 {
                            return Err(std::io::Error::last_os_error());
                        }
                        if libc::fcntl(3, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                            return Err(std::io::Error::last_os_error());
                        }
                    }
                    Ok(())
                });
            }
            let child = cmd.spawn().map_err(|e| format!("spawn {HELPER_BIN}: {e}"))?;
            drop(child_end);
            Ok(Self { child, sock: Some(parent_end) })
        }

        fn send_msg(&self, msg: &ToHelper) -> Result<(), String> {
            self.send_msg_fd(msg, None)
        }

        fn send_msg_fd(&self, msg: &ToHelper, fd: Option<std::os::fd::BorrowedFd<'_>>) -> Result<(), String> {
            let sock = self.sock.as_ref().ok_or("socket closed")?;
            let bytes = encode_to_helper(msg).map_err(|e| format!("encode: {e}"))?;
            let fds = match &fd {
                Some(f) => std::slice::from_ref(f),
                None => &[],
            };
            send(sock.as_fd(), &bytes, fds).map_err(|e| format!("send: {e}"))
        }

        fn try_recv_msg(&self) -> Result<Option<(FromHelper, Vec<OwnedFd>)>, String> {
            let sock = self.sock.as_ref().ok_or("socket closed")?;
            let mut buf = [0u8; MAX_PACKET];
            match recv(sock.as_fd(), &mut buf) {
                Ok(Some((len, fds))) => {
                    let msg = decode_from_helper(&buf[..len]).map_err(|e: DecodeError| format!("decode: {e}"))?;
                    Ok(Some((msg, fds)))
                }
                Ok(None) => Ok(None),
                Err(RecvError::Closed) => Err("helper closed socket".to_string()),
                Err(e) => Err(format!("recv error: {e}")),
            }
        }

        fn recv_msg(&self, timeout: Duration) -> Result<(FromHelper, Vec<OwnedFd>), String> {
            let start = Instant::now();
            loop {
                if let Some(got) = self.try_recv_msg()? {
                    return Ok(got);
                }
                if start.elapsed() >= timeout {
                    return Err("recv timed out".to_string());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        fn ack_frame_if_needed(&self, msg: &FromHelper) -> Result<(), String> {
            if let FromHelper::Frame { view, buf, .. } = msg {
                self.send_msg(&ToHelper::FrameAck { view: *view, buf: *buf })?;
            }
            Ok(())
        }

        fn handshake(&self) -> Result<(u32, u32, u32), String> {
            let (msg, fds) = self.recv_msg(Duration::from_secs(3))?;
            if !fds.is_empty() {
                return Err("Hello carried unexpected fd".to_string());
            }
            match msg {
                FromHelper::Hello { proto, webkit } => {
                    check_hello(proto).map_err(|e| format!("bad hello proto: {e}"))?;
                    if (webkit.0, webkit.1) < (2, 40) {
                        return Err(format!("webkit version too old: {webkit:?}"));
                    }
                    self.send_msg(&ToHelper::Hello { proto: PROTO })?;
                    Ok(webkit)
                }
                other => Err(format!("expected Hello, got {other:?}")),
            }
        }

        fn wait_exit(&mut self, timeout: Duration) -> Result<i32, String> {
            let start = Instant::now();
            loop {
                match self.child.try_wait() {
                    Ok(Some(st)) => {
                        return st
                            .code()
                            .ok_or_else(|| format!("child terminated by signal: {st}"));
                    }
                    Ok(None) => {
                        if start.elapsed() >= timeout {
                            return Err("timed out waiting for child exit".to_string());
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(e) => return Err(format!("try_wait: {e}")),
                }
            }
        }
    }

    fn test_hello_and_quit() -> Result<(), String> {
        let mut h = HelperProc::spawn()?;
        let _wk = h.handshake()?;
        h.send_msg(&ToHelper::Quit)?;
        let code = h.wait_exit(Duration::from_secs(3))?;
        if code != 0 {
            return Err(format!("expected exit 0, got {code}"));
        }
        Ok(())
    }

    /// The app's environment for the helper (`helper_keeps_env`), with a fresh home and runtime
    /// folder, so the X cookie can come only from `XAUTHORITY` and no Wayland socket is found.
    fn app_env_for_helper(keep_xauthority: bool) -> Result<(Vec<(std::ffi::OsString, std::ffi::OsString)>, tempfile_dir::Dir), String> {
        let dir = tempfile_dir::Dir::new()?;
        let run = dir.path().join("run");
        std::fs::create_dir(&run).map_err(|e| format!("runtime dir: {e}"))?;
        std::fs::set_permissions(&run, std::os::unix::fs::PermissionsExt::from_mode(0o700)).map_err(|e| format!("chmod: {e}"))?;
        let mut vars: Vec<(std::ffi::OsString, std::ffi::OsString)> = std::env::vars_os()
            .filter(|(k, _)| k.to_str().is_some_and(termurion_web_ipc::helper_keeps_env))
            .filter(|(k, _)| k != "HOME" && k != "XDG_RUNTIME_DIR" && k != "WAYLAND_DISPLAY" && !k.to_str().is_some_and(|k| k.starts_with("XDG_")))
            .filter(|(k, _)| keep_xauthority || k != "XAUTHORITY")
            .collect();
        vars.push(("HOME".into(), dir.path().into()));
        vars.push(("XDG_RUNTIME_DIR".into(), run.into()));
        // The app on this X server is an X11 app, and its helper is given the same window system.
        vars.push(("GDK_BACKEND".into(), "x11".into()));
        Ok((vars, dir))
    }

    mod tempfile_dir {
        pub struct Dir(std::path::PathBuf);
        impl Dir {
            pub fn new() -> Result<Self, String> {
                let p = std::env::temp_dir().join(format!("web-gtk-live-{}-{}", std::process::id(), super::next_dir_id()));
                std::fs::create_dir(&p).map_err(|e| format!("temp dir: {e}"))?;
                Ok(Self(p))
            }
            pub fn path(&self) -> &std::path::Path {
                &self.0
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    fn next_dir_id() -> usize {
        static N: AtomicUsize = AtomicUsize::new(0);
        N.fetch_add(1, Ordering::Relaxed)
    }

    /// An X server that asks for a cookie kept outside `~/.Xauthority` (GDM, GNOME's Xwayland; xvfb-run
    /// does the same): the helper started the app's way opens it, and one started without the cookie
    /// says why and exits with its own code.
    fn test_helper_reaches_a_display_that_needs_a_cookie() -> Result<(), String> {
        if std::env::var_os("XAUTHORITY").is_none_or(|v| v.is_empty()) {
            return Err("XAUTHORITY is not set (run under xvfb-run, which serves a display that needs a cookie)".to_string());
        }
        let (vars, _dir) = app_env_for_helper(true)?;
        let mut h = HelperProc::spawn_with_env(&vars)?;
        h.handshake().map_err(|e| format!("with the cookie: {e}"))?;
        h.send_msg(&ToHelper::Quit)?;
        let code = h.wait_exit(Duration::from_secs(3))?;
        if code != 0 {
            return Err(format!("with the cookie: expected exit 0, got {code}"));
        }

        let (vars, _dir) = app_env_for_helper(false)?;
        let mut h = HelperProc::spawn_with_env(&vars)?;
        match h.recv_msg(Duration::from_secs(5)) {
            Ok((FromHelper::Fatal { why }, _)) if why == termurion_web_ipc::FATAL_NO_DISPLAY => {}
            Ok((other, _)) => return Err(format!("without the cookie: expected Fatal no display, got {other:?}")),
            Err(e) => return Err(format!("without the cookie: no Fatal ({e})")),
        }
        let code = h.wait_exit(Duration::from_secs(3))?;
        if code != termurion_web_ipc::EXIT_NO_DISPLAY {
            return Err(format!("without the cookie: expected exit {}, got {code}", termurion_web_ipc::EXIT_NO_DISPLAY));
        }
        Ok(())
    }

    /// A key goes down and comes up at the page: keydown, then keyup (pages that track held keys,
    /// games and editors, need both).
    fn test_keys_reach_the_page_down_and_up() -> Result<(), String> {
        let mut h = HelperProc::spawn()?;
        h.handshake()?;
        h.send_msg(&ToHelper::CreateEnv { env: 1, store: StoreWire::BrowserDevNull, data_dir: None, ephemeral: true, proxy: None, scale: 1 })?;
        h.send_msg(&ToHelper::CreateView { env: 1, view: 1, setup: ViewSetupWire::default(), w: 300, h: 200 })?;
        let html = "data:text/html,<body><script>var l=[];function n(t,e){l.push(t+e.key);document.title=l.join(' ')}addEventListener('keydown',e=>n('d:',e));addEventListener('keyup',e=>n('u:',e))</script></body>";
        h.send_msg(&ToHelper::Call { view: 1, token: 1, op: Op::Navigate { url: html.to_string() } })?;
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut loaded = false;
        while Instant::now() < deadline && !loaded {
            let (msg, _fds) = h.recv_msg(deadline.saturating_duration_since(Instant::now()))?;
            h.ack_frame_if_needed(&msg)?;
            match msg {
                FromHelper::Event { view: 1, ev: EventWire::Policy { token, .. } } => {
                    h.send_msg(&ToHelper::Answer { view: 1, token, answer: AnswerWire::Policy { act: PolicyActWire::Use } })?;
                }
                FromHelper::Event { view: 1, ev: EventWire::Navigated { ok: true, .. } } => loaded = true,
                _ => {}
            }
        }
        if !loaded {
            return Err("key page did not finish loading".to_string());
        }
        h.send_msg(&ToHelper::Input { view: 1, ev: InputWire::Focus { gained: true } })?;
        for kind in [termurion_web_ipc::KeyKindWire::Down, termurion_web_ipc::KeyKindWire::Up] {
            let text = matches!(kind, termurion_web_ipc::KeyKindWire::Down).then(|| "m".to_string());
            h.send_msg(&ToHelper::Input {
                view: 1,
                ev: InputWire::Key { kind, keyval: 0x6d, keycode: 0, key: "m".into(), code: "KeyM".into(), vk: 0x4d, text, mods: 0 },
            })?;
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut last = String::new();
        while Instant::now() < deadline {
            let (msg, _fds) = h.recv_msg(deadline.saturating_duration_since(Instant::now()))?;
            h.ack_frame_if_needed(&msg)?;
            if let FromHelper::Event { view: 1, ev: EventWire::Title { title } } = msg {
                last = title;
                if last == "d:m u:m" {
                    h.send_msg(&ToHelper::Quit)?;
                    let _ = h.wait_exit(Duration::from_secs(3));
                    return Ok(());
                }
            }
        }
        Err(format!("the page saw {last:?}, not a keydown then a keyup"))
    }

    fn test_renders_a_red_page() -> Result<(), String> {
        let mut h = HelperProc::spawn()?;
        h.handshake()?;
        h.send_msg(&ToHelper::CreateEnv {
            env: 1,
            store: StoreWire::BrowserDevNull,
            data_dir: None,
            ephemeral: true,
            proxy: None,
            scale: 1,
        })?;
        h.send_msg(&ToHelper::CreateView {
            env: 1,
            view: 1,
            setup: ViewSetupWire::default(),
            w: 200,
            h: 200,
        })?;
        h.send_msg(&ToHelper::Call {
            view: 1,
            token: 1,
            op: Op::Navigate { url: "data:text/html,<body style=\"background:red\">".to_string() },
        })?;

        let mut bufs: [Option<termurion_web_ipc::FrameMapping>; 2] = [None, None];
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut got_red = false;
        while Instant::now() < deadline {
            let rem = deadline.saturating_duration_since(Instant::now());
            let (msg, mut fds) = h.recv_msg(rem)?;
            match msg {
                FromHelper::Event { view: 1, ev: EventWire::Policy { token, .. } } => {
                    h.send_msg(&ToHelper::Answer {
                        view: 1,
                        token,
                        answer: AnswerWire::Policy { act: PolicyActWire::Use },
                    })?;
                }
                FromHelper::Frame { view: 1, buf, w, h: fh, stride, .. } => {
                    let expect = (stride as usize) * (fh as usize);
                    if let Some(fd) = fds.pop() {
                        let mapped = map_frame(fd.as_fd(), expect).map_err(|e| format!("map_frame: {e}"))?;
                        bufs[buf as usize] = Some(mapped);
                    }
                    let mapping = bufs[buf as usize]
                        .as_ref()
                        .ok_or_else(|| format!("frame on buf {buf} missing fd"))?;
                    let cx = (w / 2) as usize;
                    let cy = (fh / 2) as usize;
                    let off = cy * (stride as usize) + cx * 4;
                    let mut px = [0u8; 4];
                    if !mapping.copy_range(off, &mut px) {
                        return Err("center pixel out of bounds".to_string());
                    }
                    h.send_msg(&ToHelper::FrameAck { view: 1, buf })?;
                    if px[0] >= 200 && px[1] <= 40 && px[2] <= 40 && px[3] >= 200 {
                        got_red = true;
                        break;
                    }
                }
                _ => {}
            }
        }
        if !got_red {
            return Err("did not receive a red center pixel within 3s".to_string());
        }
        h.send_msg(&ToHelper::Quit)?;
        let code = h.wait_exit(Duration::from_secs(3))?;
        if code != 0 {
            return Err(format!("expected exit 0, got {code}"));
        }
        Ok(())
    }

    fn test_eof_quits() -> Result<(), String> {
        let mut h = HelperProc::spawn()?;
        h.handshake()?;
        h.sock.take();
        let code = h.wait_exit(Duration::from_secs(3))?;
        if code != 0 {
            return Err(format!("expected exit 0 on EOF, got {code}"));
        }
        Ok(())
    }

    fn test_malformed_packet_quits_without_crash() -> Result<(), String> {
        let mut h = HelperProc::spawn()?;
        h.handshake()?;
        let sock = h.sock.as_ref().ok_or("no sock")?;
        send(sock.as_fd(), b"{not json", &[]).map_err(|e| format!("send malformed: {e}"))?;
        let code = h.wait_exit(Duration::from_secs(3))?;
        if code != 0 {
            return Err(format!("expected exit 0 on malformed packet, got {code}"));
        }
        Ok(())
    }

    fn test_clicks_reach_the_page() -> Result<(), String> {
        let mut h = HelperProc::spawn()?;
        h.handshake()?;
        h.send_msg(&ToHelper::CreateEnv {
            env: 1,
            store: StoreWire::BrowserDevNull,
            data_dir: None,
            ephemeral: true,
            proxy: None,
            scale: 1,
        })?;
        h.send_msg(&ToHelper::CreateView {
            env: 1,
            view: 1,
            setup: ViewSetupWire::default(),
            w: 300,
            h: 200,
        })?;
        let html = "data:text/html,<style>html,body{margin:0;padding:0}button{width:300px;height:200px;border:0;background:red}</style><button onclick=\"this.style.background='lime';document.title='clicked'\">go</button>";
        h.send_msg(&ToHelper::Call {
            view: 1,
            token: 1,
            op: Op::Navigate { url: html.to_string() },
        })?;

        let mut bufs: [Option<termurion_web_ipc::FrameMapping>; 2] = [None, None];
        let load_deadline = Instant::now() + Duration::from_secs(5);
        let mut loaded = false;
        while Instant::now() < load_deadline {
            let rem = load_deadline.saturating_duration_since(Instant::now());
            let (msg, mut fds) = h.recv_msg(rem)?;
            match msg {
                FromHelper::Event { view: 1, ev: EventWire::Policy { token, .. } } => {
                    h.send_msg(&ToHelper::Answer {
                        view: 1,
                        token,
                        answer: AnswerWire::Policy { act: PolicyActWire::Use },
                    })?;
                }
                FromHelper::Frame { view: 1, buf, h: fh, stride, .. } => {
                    if let Some(fd) = fds.pop() {
                        let mapped = map_frame(fd.as_fd(), (stride as usize) * (fh as usize))
                            .map_err(|e| format!("map_frame: {e}"))?;
                        bufs[buf as usize] = Some(mapped);
                    }
                    h.send_msg(&ToHelper::FrameAck { view: 1, buf })?;
                }
                FromHelper::Event { view: 1, ev: termurion_web_ipc::EventWire::Navigated { ok: true, .. } } => {
                    loaded = true;
                    break;
                }
                _ => {}
            }
        }
        if !loaded {
            return Err("button page did not finish loading".to_string());
        }

        h.send_msg(&ToHelper::Input {
            view: 1,
            ev: InputWire::Mouse {
                kind: MouseKindWire::Pressed,
                x: 150.0,
                y: 100.0,
                button: MouseButtonWire::Left,
                clicks: 1,
                mods: 0,
            },
        })?;
        h.send_msg(&ToHelper::Input {
            view: 1,
            ev: InputWire::Mouse {
                kind: MouseKindWire::Released,
                x: 150.0,
                y: 100.0,
                button: MouseButtonWire::Left,
                clicks: 1,
                mods: 0,
            },
        })?;

        let click_deadline = Instant::now() + Duration::from_secs(5);
        let mut title_ok = false;
        let mut green_ok = false;
        while Instant::now() < click_deadline {
            let rem = click_deadline.saturating_duration_since(Instant::now());
            let (msg, mut fds) = h.recv_msg(rem)?;
            match msg {
                FromHelper::Frame { view: 1, buf, w, h: fh, stride, .. } => {
                    if let Some(fd) = fds.pop() {
                        let mapped = map_frame(fd.as_fd(), (stride as usize) * (fh as usize))
                            .map_err(|e| format!("map_frame: {e}"))?;
                        bufs[buf as usize] = Some(mapped);
                    }
                    if let Some(m) = bufs[buf as usize].as_ref() {
                        let off = ((fh / 2) as usize) * (stride as usize) + ((w / 2) as usize) * 4;
                        let mut px = [0u8; 4];
                        if m.copy_range(off, &mut px) && px[1] >= 200 && px[0] <= 40 && px[2] <= 40 {
                            green_ok = true;
                        }
                    }
                    h.send_msg(&ToHelper::FrameAck { view: 1, buf })?;
                }
                FromHelper::Event { view: 1, ev: termurion_web_ipc::EventWire::Title { title } } if title == "clicked" => {
                    title_ok = true;
                }
                _ => {}
            }
            if title_ok && green_ok {
                break;
            }
        }
        if !(title_ok && green_ok) {
            return Err(format!("click did not reach the page button (title_ok={title_ok}, green_ok={green_ok})"));
        }
        h.send_msg(&ToHelper::Quit)?;
        let code = h.wait_exit(Duration::from_secs(3))?;
        if code != 0 {
            return Err(format!("expected exit 0, got {code}"));
        }
        Ok(())
    }

    fn setup_env_and_view(h: &HelperProc, view: u64, setup: ViewSetupWire) -> Result<(), String> {
        h.send_msg(&ToHelper::CreateEnv {
            env: 1,
            store: StoreWire::BrowserDevNull,
            data_dir: None,
            ephemeral: true,
            proxy: None,
            scale: 1,
        })?;
        h.send_msg(&ToHelper::CreateView { env: 1, view, setup, w: 320, h: 240 })
    }

    fn test_navigation_waits_for_the_app_verdict() -> Result<(), String> {
        let mut h = HelperProc::spawn()?;
        h.handshake()?;
        setup_env_and_view(&h, 1, ViewSetupWire::default())?;

        h.send_msg(&ToHelper::Call {
            view: 1,
            token: 1,
            op: Op::Navigate { url: "data:text/html,<title>blocked</title>".to_string() },
        })?;

        let deadline = Instant::now() + Duration::from_secs(3);
        let policy_tok = loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            let (msg, _) = h.recv_msg(rem)?;
            h.ack_frame_if_needed(&msg)?;
            match msg {
                FromHelper::Event { view: 1, ev: EventWire::Policy { token, info } } => {
                    if !info.target.contains("blocked") {
                        return Err(format!("unexpected policy target: {}", info.target));
                    }
                    break token;
                }
                FromHelper::Event { view: 1, ev: EventWire::Navigated { .. } | EventWire::Committed { .. } } => {
                    return Err("navigation proceeded before Policy verdict".to_string());
                }
                _ => {}
            }
        };

        let quiet_until = Instant::now() + Duration::from_millis(150);
        while Instant::now() < quiet_until {
            if let Some((msg, _)) = h.try_recv_msg()? {
                h.ack_frame_if_needed(&msg)?;
                if let FromHelper::Event {
                    view: 1,
                    ev: EventWire::Navigated { .. } | EventWire::Committed { .. } | EventWire::Title { .. },
                } = msg
                {
                    return Err(format!("navigation proceeded while Policy was held: {msg:?}"));
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        h.send_msg(&ToHelper::Answer {
            view: 1,
            token: policy_tok,
            answer: AnswerWire::Policy { act: PolicyActWire::Ignore },
        })?;

        let ignore_until = Instant::now() + Duration::from_millis(150);
        while Instant::now() < ignore_until {
            if let Some((msg, _)) = h.try_recv_msg()? {
                h.ack_frame_if_needed(&msg)?;
                if let FromHelper::Event { view: 1, ev: EventWire::Title { title } } = msg
                    && title == "blocked"
                {
                    return Err("ignored navigation loaded blocked title".to_string());
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        h.send_msg(&ToHelper::Call {
            view: 1,
            token: 2,
            op: Op::Navigate { url: "data:text/html,<title>allowed</title>".to_string() },
        })?;

        let allow_deadline = Instant::now() + Duration::from_secs(5);
        let mut got_title = false;
        let mut got_nav = false;
        while Instant::now() < allow_deadline {
            let rem = allow_deadline.saturating_duration_since(Instant::now());
            let (msg, _) = h.recv_msg(rem)?;
            h.ack_frame_if_needed(&msg)?;
            match msg {
                FromHelper::Event { view: 1, ev: EventWire::Policy { token, .. } } => {
                    h.send_msg(&ToHelper::Answer {
                        view: 1,
                        token,
                        answer: AnswerWire::Policy { act: PolicyActWire::Use },
                    })?;
                }
                FromHelper::Event { view: 1, ev: EventWire::Title { title } } if title == "allowed" => {
                    got_title = true;
                }
                FromHelper::Event { view: 1, ev: EventWire::Navigated { ok: true, .. } } => {
                    got_nav = true;
                }
                _ => {}
            }
            if got_title && got_nav {
                break;
            }
        }
        if !(got_title && got_nav) {
            return Err(format!("allowed navigation did not complete (title={got_title}, nav={got_nav})"));
        }

        h.send_msg(&ToHelper::Quit)?;
        let code = h.wait_exit(Duration::from_secs(3))?;
        if code != 0 {
            return Err(format!("expected exit 0, got {code}"));
        }
        Ok(())
    }

    fn test_policy_decisions_are_answered_on_view_close() -> Result<(), String> {
        let mut h = HelperProc::spawn_piped_stderr()?;
        let mut stderr_pipe = h.child.stderr.take().ok_or("missing stderr pipe")?;
        let stderr_thread = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = stderr_pipe.read_to_string(&mut s);
            s
        });

        h.handshake()?;
        setup_env_and_view(&h, 1, ViewSetupWire::default())?;
        h.send_msg(&ToHelper::Call {
            view: 1,
            token: 1,
            op: Op::Navigate { url: "data:text/html,<title>held</title>".to_string() },
        })?;

        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            let (msg, _) = h.recv_msg(rem)?;
            h.ack_frame_if_needed(&msg)?;
            if let FromHelper::Event { view: 1, ev: EventWire::Policy { .. } } = msg {
                break;
            }
        }

        h.send_msg(&ToHelper::CloseView { view: 1 })?;

        h.send_msg(&ToHelper::CreateView {
            env: 1,
            view: 2,
            setup: ViewSetupWire::default(),
            w: 200,
            h: 200,
        })?;
        h.send_msg(&ToHelper::Call {
            view: 2,
            token: 2,
            op: Op::Navigate { url: "data:text/html,<title>view2-ok</title>".to_string() },
        })?;

        let v2_deadline = Instant::now() + Duration::from_secs(5);
        let mut got_v2 = false;
        while Instant::now() < v2_deadline {
            let rem = v2_deadline.saturating_duration_since(Instant::now());
            let (msg, _) = h.recv_msg(rem)?;
            h.ack_frame_if_needed(&msg)?;
            match msg {
                FromHelper::Event { view: 2, ev: EventWire::Policy { token, .. } } => {
                    h.send_msg(&ToHelper::Answer {
                        view: 2,
                        token,
                        answer: AnswerWire::Policy { act: PolicyActWire::Use },
                    })?;
                }
                FromHelper::Event { view: 2, ev: EventWire::Title { title } } if title == "view2-ok" => {
                    got_v2 = true;
                    break;
                }
                _ => {}
            }
        }
        if !got_v2 {
            return Err("view 2 did not load after closing view 1 with held decision".to_string());
        }

        h.send_msg(&ToHelper::Quit)?;
        let code = h.wait_exit(Duration::from_secs(3))?;
        if code != 0 {
            return Err(format!("expected exit 0, got {code}"));
        }
        let stderr_text = stderr_thread.join().map_err(|_| "stderr thread panicked")?;
        for bad in ["CRITICAL", "g_object_", "webkit_policy_decision", "Assertion"] {
            if stderr_text.contains(bad) {
                return Err(format!("helper stderr had critical/assertion `{bad}`:\n{stderr_text}"));
            }
        }
        Ok(())
    }

    fn test_scheme_request_from_web_page_is_blocked() -> Result<(), String> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind: {e}"))?;
        let port = listener.local_addr().map_err(|e| format!("addr: {e}"))?.port();
        let body = "<html><head><title>web</title></head><body><img src=\"iterm2-about:settings\"><iframe src=\"iterm2-file:///etc/hosts\"></iframe></body></html>";
        let srv = std::thread::spawn(move || {
            for stream in listener.incoming().take(2) {
                if let Ok(mut s) = stream {
                    let mut req = [0u8; 2048];
                    let _ = s.read(&mut req);
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = s.write_all(resp.as_bytes());
                    let _ = s.flush();
                }
            }
        });

        let mut h = HelperProc::spawn()?;
        h.handshake()?;
        let setup = ViewSetupWire {
            register_schemes: true,
            resource_filters: vec![
                "iterm2-about:*".to_string(),
                "iterm2-file:*".to_string(),
                "iterm2-ssh:*".to_string(),
            ],
            ..Default::default()
        };
        setup_env_and_view(&h, 1, setup)?;
        let page_url = format!("http://127.0.0.1:{port}/");
        h.send_msg(&ToHelper::Call {
            view: 1,
            token: 1,
            op: Op::Navigate { url: page_url.clone() },
        })?;

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut saw_scheme_request = false;
        let mut got_nav = false;
        while Instant::now() < deadline {
            let rem = deadline.saturating_duration_since(Instant::now());
            let (msg, _) = h.recv_msg(rem)?;
            h.ack_frame_if_needed(&msg)?;
            match msg {
                FromHelper::Event { view: 1, ev: EventWire::Policy { token, info } } => {
                    let act = if info.target.starts_with(&page_url) {
                        PolicyActWire::Use
                    } else {
                        PolicyActWire::Ignore
                    };
                    h.send_msg(&ToHelper::Answer {
                        view: 1,
                        token,
                        answer: AnswerWire::Policy { act },
                    })?;
                }
                FromHelper::Event { view: 1, ev: EventWire::Request { token, url, context, top_url } } => {
                    if !top_url.starts_with(&page_url) {
                        return Err(format!("expected top_url `{page_url}`, got `{top_url}` for `{url}`"));
                    }
                    if context == 1 {
                        return Err(format!("subresource scheme request `{url}` had document context"));
                    }
                    if url.starts_with("iterm2-about:") {
                        saw_scheme_request = true;
                    }
                    h.send_msg(&ToHelper::Answer {
                        view: 1,
                        token,
                        answer: AnswerWire::RequestBlock,
                    })?;
                }
                FromHelper::Event { view: 1, ev: EventWire::Navigated { ok: true, .. } } => {
                    got_nav = true;
                }
                _ => {}
            }
            if saw_scheme_request && got_nav {
                break;
            }
        }
        drop(srv);
        if !saw_scheme_request || !got_nav {
            return Err(format!("scheme block check incomplete (saw_req={saw_scheme_request}, nav={got_nav})"));
        }

        h.send_msg(&ToHelper::Quit)?;
        let code = h.wait_exit(Duration::from_secs(3))?;
        if code != 0 {
            return Err(format!("expected exit 0, got {code}"));
        }
        Ok(())
    }

    fn test_scheme_body_over_48k_comes_by_memfd() -> Result<(), String> {
        let mut h = HelperProc::spawn()?;
        h.handshake()?;
        let setup = ViewSetupWire {
            register_schemes: true,
            resource_filters: vec!["iterm2-about:*".to_string()],
            ..Default::default()
        };
        setup_env_and_view(&h, 1, setup)?;
        h.send_msg(&ToHelper::Call {
            view: 1,
            token: 1,
            op: Op::Navigate { url: "iterm2-about:bigpage".to_string() },
        })?;

        let mut body = b"<!doctype html><title>memfd-ok</title><!-- ".to_vec();
        body.extend(std::iter::repeat_n(b'x', 64 * 1024));
        body.extend_from_slice(b" -->");
        assert!(body.len() > 48 * 1024);

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut got_title = false;
        let mut got_nav = false;
        while Instant::now() < deadline {
            let rem = deadline.saturating_duration_since(Instant::now());
            let (msg, _) = h.recv_msg(rem)?;
            h.ack_frame_if_needed(&msg)?;
            match msg {
                FromHelper::Event { view: 1, ev: EventWire::Policy { token, .. } } => {
                    h.send_msg(&ToHelper::Answer {
                        view: 1,
                        token,
                        answer: AnswerWire::Policy { act: PolicyActWire::Use },
                    })?;
                }
                FromHelper::Event { view: 1, ev: EventWire::Request { token, url, .. } } => {
                    if url != "iterm2-about:bigpage" {
                        return Err(format!("unexpected scheme url: {url}"));
                    }
                    let mfd = memfd_unsealed("test-scheme", body.len()).map_err(|e| format!("memfd: {e}"))?;
                    let mut written = 0usize;
                    while written < body.len() {
                        let n = unsafe {
                            libc::write(
                                mfd.as_raw_fd(),
                                body[written..].as_ptr().cast(),
                                body.len() - written,
                            )
                        };
                        if n <= 0 {
                            return Err("memfd write failed".to_string());
                        }
                        written += n as usize;
                    }
                    seal_ro(mfd.as_fd()).map_err(|e| format!("seal_ro: {e}"))?;
                    h.send_msg_fd(
                        &ToHelper::Answer {
                            view: 1,
                            token,
                            answer: AnswerWire::RequestRespond {
                                status: 200,
                                mime: "text/html; charset=utf-8".to_string(),
                                body: BytesWire::Blob { len: body.len() },
                                headers: vec![("X-Test-Header".to_string(), "ok".to_string())],
                            },
                        },
                        Some(mfd.as_fd()),
                    )?;
                }
                FromHelper::Event { view: 1, ev: EventWire::Title { title } } if title == "memfd-ok" => {
                    got_title = true;
                }
                FromHelper::Event { view: 1, ev: EventWire::Navigated { ok: true, .. } } => {
                    got_nav = true;
                }
                _ => {}
            }
            if got_title && got_nav {
                break;
            }
        }
        if !(got_title && got_nav) {
            return Err(format!("memfd scheme response did not render (title={got_title}, nav={got_nav})"));
        }

        h.send_msg(&ToHelper::Quit)?;
        let code = h.wait_exit(Duration::from_secs(3))?;
        if code != 0 {
            return Err(format!("expected exit 0, got {code}"));
        }
        Ok(())
    }

    fn test_basic_auth_round_trip() -> Result<(), String> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind: {e}"))?;
        let port = listener.local_addr().map_err(|e| format!("addr: {e}"))?.port();
        let srv = std::thread::spawn(move || {
            for stream in listener.incoming().take(4) {
                if let Ok(mut s) = stream {
                    let mut buf = [0u8; 4096];
                    let n = s.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    if req.contains("Authorization: Basic YWxpY2U6c2VjcmV0MTIz") {
                        let body = "<title>authed-ok</title>ok";
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = s.write_all(resp.as_bytes());
                        let _ = s.flush();
                        break;
                    } else {
                        let body = "unauthorized";
                        let resp = format!(
                            "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"TermurionTest\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = s.write_all(resp.as_bytes());
                        let _ = s.flush();
                    }
                }
            }
        });

        let mut h = HelperProc::spawn()?;
        h.handshake()?;
        setup_env_and_view(&h, 1, ViewSetupWire { basic_auth: true, ..Default::default() })?;
        h.send_msg(&ToHelper::Call {
            view: 1,
            token: 1,
            op: Op::Navigate { url: format!("http://127.0.0.1:{port}/") },
        })?;

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut saw_auth = false;
        let mut got_title = false;
        let mut got_nav = false;
        while Instant::now() < deadline {
            let rem = deadline.saturating_duration_since(Instant::now());
            let (msg, _) = h.recv_msg(rem)?;
            h.ack_frame_if_needed(&msg)?;
            match msg {
                FromHelper::Event { view: 1, ev: EventWire::Policy { token, .. } } => {
                    h.send_msg(&ToHelper::Answer {
                        view: 1,
                        token,
                        answer: AnswerWire::Policy { act: PolicyActWire::Use },
                    })?;
                }
                FromHelper::Event { view: 1, ev: EventWire::BasicAuth { token, uri, challenge } } => {
                    if !uri.contains("127.0.0.1") || !challenge.contains("Basic") {
                        return Err(format!("unexpected auth uri=`{uri}` challenge=`{challenge}`"));
                    }
                    saw_auth = true;
                    h.send_msg(&ToHelper::Answer {
                        view: 1,
                        token,
                        answer: AnswerWire::BasicAuth {
                            credentials: Some(("alice".to_string(), "secret123".to_string())),
                        },
                    })?;
                }
                FromHelper::Event { view: 1, ev: EventWire::Title { title } } if title == "authed-ok" => {
                    got_title = true;
                }
                FromHelper::Event { view: 1, ev: EventWire::Navigated { ok: true, .. } } => {
                    got_nav = true;
                }
                _ => {}
            }
            if saw_auth && got_title && got_nav {
                break;
            }
        }
        drop(srv);
        if !(saw_auth && got_title && got_nav) {
            return Err(format!("basic auth failed (auth={saw_auth}, title={got_title}, nav={got_nav})"));
        }

        h.send_msg(&ToHelper::Quit)?;
        let code = h.wait_exit(Duration::from_secs(3))?;
        if code != 0 {
            return Err(format!("expected exit 0, got {code}"));
        }
        Ok(())
    }

    fn test_camera_request_waits_for_the_app() -> Result<(), String> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind: {e}"))?;
        let port = listener.local_addr().map_err(|e| format!("addr: {e}"))?.port();
        let body = "<style>html,body{margin:0;padding:0}button{width:320px;height:240px;border:0}</style><button onclick=\"document.title='cam-clk';navigator.mediaDevices.getUserMedia({video:true}).then(()=>{document.title='cam-ok'}).catch(e=>{document.title='cam-err:'+e.name+':'+e.message})\">cam</button>";
        let srv = std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let mut buf = [0u8; 2048];
                let _ = s.read(&mut buf);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = s.write_all(resp.as_bytes());
                let _ = s.flush();
            }
        });

        let mut h = HelperProc::spawn_with_mock_capture()?;
        h.handshake()?;
        setup_env_and_view(&h, 1, ViewSetupWire { permissions: true, ..Default::default() })?;
        h.send_msg(&ToHelper::Call {
            view: 1,
            token: 1,
            op: Op::Navigate { url: format!("http://127.0.0.1:{port}/") },
        })?;

        let load_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < load_deadline {
            let rem = load_deadline.saturating_duration_since(Instant::now());
            let (msg, _) = h.recv_msg(rem)?;
            h.ack_frame_if_needed(&msg)?;
            match msg {
                FromHelper::Event { view: 1, ev: EventWire::Policy { token, .. } } => {
                    h.send_msg(&ToHelper::Answer {
                        view: 1,
                        token,
                        answer: AnswerWire::Policy { act: PolicyActWire::Use },
                    })?;
                }
                FromHelper::Event { view: 1, ev: EventWire::Navigated { ok: true, .. } } => {
                    break;
                }
                _ => {}
            }
        }

        h.send_msg(&ToHelper::Input {
            view: 1,
            ev: InputWire::Mouse {
                kind: MouseKindWire::Pressed,
                x: 160.0,
                y: 120.0,
                button: MouseButtonWire::Left,
                clicks: 1,
                mods: 0,
            },
        })?;
        h.send_msg(&ToHelper::Input {
            view: 1,
            ev: InputWire::Mouse {
                kind: MouseKindWire::Released,
                x: 160.0,
                y: 120.0,
                button: MouseButtonWire::Left,
                clicks: 1,
                mods: 0,
            },
        })?;

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut seen = Vec::new();
        let perm_tok = loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            let (msg, _) = match h.recv_msg(rem) {
                Ok(v) => v,
                Err(e) => return Err(format!("{e}; seen={seen:?}")),
            };
            h.ack_frame_if_needed(&msg)?;
            match &msg {
                FromHelper::Event { view: 1, ev: EventWire::Permission { token, kind, uri } } => {
                    if *kind != 2 || !uri.contains("127.0.0.1") {
                        return Err(format!("unexpected permission kind={kind} uri=`{uri}`"));
                    }
                    break *token;
                }
                FromHelper::Event { view: 1, ev: EventWire::Title { title } }
                    if title == "cam-ok" || title.starts_with("cam-err:") =>
                {
                    return Err(format!("camera resolved before permission answer: `{title}`; seen={seen:?}"));
                }
                FromHelper::Event { view: 1, ev } => {
                    seen.push(format!("{ev:?}"));
                }
                _ => {}
            }
        };

        let quiet_until = Instant::now() + Duration::from_millis(150);
        while Instant::now() < quiet_until {
            if let Some((msg, _)) = h.try_recv_msg()? {
                h.ack_frame_if_needed(&msg)?;
                if let FromHelper::Event { view: 1, ev: EventWire::Title { title } } = msg
                    && title.starts_with("cam-")
                {
                    return Err(format!("camera resolved while held: `{title}`"));
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        h.send_msg(&ToHelper::Answer {
            view: 1,
            token: perm_tok,
            answer: AnswerWire::Permission { allow: false },
        })?;

        let after_deadline = Instant::now() + Duration::from_secs(3);
        let mut resolved = false;
        while Instant::now() < after_deadline {
            let rem = after_deadline.saturating_duration_since(Instant::now());
            let (msg, _) = h.recv_msg(rem)?;
            h.ack_frame_if_needed(&msg)?;
            if let FromHelper::Event { view: 1, ev: EventWire::Title { title } } = msg
                && title.starts_with("cam-err:")
            {
                resolved = true;
                break;
            }
        }
        drop(srv);
        if !resolved {
            return Err("camera request did not resolve after Permission answer".to_string());
        }

        h.send_msg(&ToHelper::Quit)?;
        let code = h.wait_exit(Duration::from_secs(3))?;
        if code != 0 {
            return Err(format!("expected exit 0, got {code}"));
        }
        Ok(())
    }

    fn measure_pipewire_sink_peak(dur: Duration) -> Result<i32, String> {
        let child = Command::new("pw-record")
            .args([
                "-P",
                "{ stream.capture.sink = true }",
                "--rate=48000",
                "--channels=1",
                "--format=s16",
                "-",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("spawn pw-record: {e}"))?;
        std::thread::sleep(dur);
        unsafe {
            libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
        }
        let out = child
            .wait_with_output()
            .map_err(|e| format!("wait pw-record: {e}"))?;
        let pcm = if out.stdout.starts_with(b"RIFF") && out.stdout.len() >= 44 {
            &out.stdout[44..]
        } else {
            &out.stdout[..]
        };
        if pcm.len() < 400 {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(format!("pw-record captured too few bytes ({}): {err}", pcm.len()));
        }
        let mut peak = 0i32;
        for chunk in pcm.chunks_exact(2) {
            let s = i16::from_le_bytes([chunk[0], chunk[1]]) as i32;
            peak = peak.max(s.abs());
        }
        Ok(peak)
    }

    fn test_mute_silences_media() -> Result<(), String> {
        let html = "data:text/html,<style>html,body{margin:0;padding:0}button{width:320px;height:240px;border:0}</style><button onclick=\"var c=new (window.AudioContext||window.webkitAudioContext)();var o=c.createOscillator();o.frequency.value=440;o.connect(c.destination);o.start();c.resume().then(()=>{document.title='playing';}).catch(e=>{document.title='play-err:'+e.name;})\">play</button>";

        let mut h = HelperProc::spawn()?;
        h.handshake()?;
        setup_env_and_view(&h, 1, ViewSetupWire { permissions: true, ..Default::default() })?;
        h.send_msg(&ToHelper::Call {
            view: 1,
            token: 1,
            op: Op::Navigate { url: html.to_string() },
        })?;

        let load_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < load_deadline {
            let rem = load_deadline.saturating_duration_since(Instant::now());
            let (msg, _) = h.recv_msg(rem)?;
            h.ack_frame_if_needed(&msg)?;
            match msg {
                FromHelper::Event { view: 1, ev: EventWire::Policy { token, .. } } => {
                    h.send_msg(&ToHelper::Answer {
                        view: 1,
                        token,
                        answer: AnswerWire::Policy { act: PolicyActWire::Use },
                    })?;
                }
                FromHelper::Event { view: 1, ev: EventWire::Navigated { ok: true, .. } } => {
                    break;
                }
                _ => {}
            }
        }

        h.send_msg(&ToHelper::Input {
            view: 1,
            ev: InputWire::Mouse {
                kind: MouseKindWire::Pressed,
                x: 160.0,
                y: 120.0,
                button: MouseButtonWire::Left,
                clicks: 1,
                mods: 0,
            },
        })?;
        h.send_msg(&ToHelper::Input {
            view: 1,
            ev: InputWire::Mouse {
                kind: MouseKindWire::Released,
                x: 160.0,
                y: 120.0,
                button: MouseButtonWire::Left,
                clicks: 1,
                mods: 0,
            },
        })?;

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut saw_playing = false;
        let mut seen = Vec::new();
        while Instant::now() < deadline {
            let rem = deadline.saturating_duration_since(Instant::now());
            match h.recv_msg(rem) {
                Ok((msg, _)) => {
                    h.ack_frame_if_needed(&msg)?;
                    match &msg {
                        FromHelper::Event { view: 1, ev: EventWire::AudioPlaying { playing: true } } => {
                            saw_playing = true;
                            break;
                        }
                        FromHelper::Event { view: 1, ev } => {
                            seen.push(format!("{ev:?}"));
                        }
                        _ => {}
                    }
                }
                Err(e) => {
                    return Err(format!("waiting for AudioPlaying(true): {e}; seen={seen:?}"));
                }
            }
        }
        if !saw_playing {
            return Err(format!("expected AudioPlaying(true) before muting; seen={seen:?}"));
        }

        let peak_before = measure_pipewire_sink_peak(Duration::from_millis(300))?;
        if peak_before < 100 {
            return Err(format!("expected audible audio before mute, got peak={peak_before}"));
        }

        h.send_msg(&ToHelper::Call {
            view: 1,
            token: 2,
            op: Op::SetMuted { on: true },
        })?;

        let settle_until = Instant::now() + Duration::from_millis(250);
        while Instant::now() < settle_until {
            if let Some((msg, _)) = h.try_recv_msg()? {
                h.ack_frame_if_needed(&msg)?;
                if let FromHelper::Event { view: 1, ev: EventWire::AudioPlaying { playing: false } } = msg {
                    return Err("AudioPlaying became false when muted; expected true while playing".to_string());
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        let mut peak_after = measure_pipewire_sink_peak(Duration::from_millis(300))?;
        if peak_after != 0 {
            peak_after = measure_pipewire_sink_peak(Duration::from_millis(300))?;
        }
        if peak_after != 0 {
            return Err(format!("expected PipeWire sink peak=0 after SetMuted(true), got {peak_after}"));
        }

        h.send_msg(&ToHelper::Quit)?;
        let code = h.wait_exit(Duration::from_secs(3))?;
        if code != 0 {
            return Err(format!("expected exit 0, got {code}"));
        }
        Ok(())
    }

    fn find_web_process_pid(helper_pid: u32) -> Option<i32> {
        let task_dir = format!("/proc/{helper_pid}/task");
        let Ok(entries) = std::fs::read_dir(&task_dir) else {
            return None;
        };
        for entry in entries.flatten() {
            let children_path = entry.path().join("children");
            if let Ok(text) = std::fs::read_to_string(&children_path) {
                for tok in text.split_whitespace() {
                    if let Ok(cpid) = tok.parse::<i32>()
                        && let Ok(cmd) = std::fs::read(format!("/proc/{cpid}/cmdline"))
                        && cmd.windows(b"WebKitWebProcess".len()).any(|w| w == b"WebKitWebProcess")
                    {
                        return Some(cpid);
                    }
                }
            }
        }
        None
    }

    fn test_web_process_crash_is_reported() -> Result<(), String> {
        let mut h = HelperProc::spawn()?;
        h.handshake()?;
        setup_env_and_view(&h, 1, ViewSetupWire::default())?;
        h.send_msg(&ToHelper::Call {
            view: 1,
            token: 1,
            op: Op::Navigate { url: "data:text/html,<title>alive</title>".to_string() },
        })?;

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let rem = deadline.saturating_duration_since(Instant::now());
            let (msg, _) = h.recv_msg(rem)?;
            h.ack_frame_if_needed(&msg)?;
            match msg {
                FromHelper::Event { view: 1, ev: EventWire::Policy { token, .. } } => {
                    h.send_msg(&ToHelper::Answer {
                        view: 1,
                        token,
                        answer: AnswerWire::Policy { act: PolicyActWire::Use },
                    })?;
                }
                FromHelper::Event { view: 1, ev: EventWire::Navigated { ok: true, .. } } => {
                    break;
                }
                _ => {}
            }
        }

        let web_pid = find_web_process_pid(h.child.id())
            .ok_or("could not find WebKitWebProcess child pid")?;
        unsafe {
            libc::kill(web_pid, libc::SIGKILL);
        }

        let crash_deadline = Instant::now() + Duration::from_secs(5);
        let mut saw_failed = false;
        while Instant::now() < crash_deadline {
            let rem = crash_deadline.saturating_duration_since(Instant::now());
            let (msg, _) = h.recv_msg(rem)?;
            h.ack_frame_if_needed(&msg)?;
            if let FromHelper::Event { view: 1, ev: EventWire::ProcessFailed { kind: 1 } } = msg {
                saw_failed = true;
                break;
            }
        }
        if !saw_failed {
            return Err("expected ProcessFailed { kind: 1 } after WebKitWebProcess crash".to_string());
        }

        h.send_msg(&ToHelper::Quit)?;
        let code = h.wait_exit(Duration::from_secs(3))?;
        if code != 0 {
            return Err(format!("expected exit 0, got {code}"));
        }
        Ok(())
    }

    fn test_iframe_navigation_does_not_stick_loading() -> Result<(), String> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind: {e}"))?;
        let port = listener.local_addr().map_err(|e| format!("addr: {e}"))?.port();
        let (sub2_tx, sub2_rx) = std::sync::mpsc::channel::<()>();
        let srv = std::thread::spawn(move || {
            for stream in listener.incoming().take(3) {
                if let Ok(mut s) = stream {
                    let mut req = [0u8; 2048];
                    let n = s.read(&mut req).unwrap_or(0);
                    let line = String::from_utf8_lossy(&req[..n]);
                    let body = if line.starts_with("GET /sub1 ") {
                        "<!doctype html><script>setTimeout(()=>location='/sub2',50)</script>"
                    } else if line.starts_with("GET /sub2 ") {
                        let _ = sub2_tx.send(());
                        "<!doctype html><p>sub2</p>"
                    } else {
                        "<!doctype html><title>main</title><iframe src=\"/sub1\"></iframe>"
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = s.write_all(resp.as_bytes());
                    let _ = s.flush();
                }
            }
        });

        let mut h = HelperProc::spawn()?;
        h.handshake()?;
        setup_env_and_view(&h, 1, ViewSetupWire::default())?;
        let main_url = format!("http://127.0.0.1:{port}/");
        h.send_msg(&ToHelper::Call {
            view: 1,
            token: 1,
            op: Op::Navigate { url: main_url.clone() },
        })?;

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut starting_urls = Vec::new();
        let mut last_loading: Option<bool> = None;
        let mut got_nav = false;
        let mut saw_sub2_policy = false;
        while Instant::now() < deadline {
            let rem = deadline.saturating_duration_since(Instant::now());
            let (msg, _) = h.recv_msg(rem)?;
            h.ack_frame_if_needed(&msg)?;
            match msg {
                FromHelper::Event { view: 1, ev: EventWire::Policy { token, info } } => {
                    if info.target.ends_with("/sub2") {
                        saw_sub2_policy = true;
                    }
                    h.send_msg(&ToHelper::Answer {
                        view: 1,
                        token,
                        answer: AnswerWire::Policy { act: PolicyActWire::Use },
                    })?;
                }
                FromHelper::Event { view: 1, ev: EventWire::Starting { url, .. } } => {
                    starting_urls.push(url);
                }
                FromHelper::Event { view: 1, ev: EventWire::Loading { loading } } => {
                    last_loading = Some(loading);
                }
                FromHelper::Event { view: 1, ev: EventWire::Navigated { ok: true, .. } } => {
                    got_nav = true;
                }
                _ => {}
            }
            if got_nav && saw_sub2_policy && sub2_rx.try_recv().is_ok() {
                break;
            }
        }
        let settle_until = Instant::now() + Duration::from_millis(200);
        while Instant::now() < settle_until {
            if let Some((msg, _)) = h.try_recv_msg()? {
                h.ack_frame_if_needed(&msg)?;
                match msg {
                    FromHelper::Event { view: 1, ev: EventWire::Policy { token, .. } } => {
                        h.send_msg(&ToHelper::Answer {
                            view: 1,
                            token,
                            answer: AnswerWire::Policy { act: PolicyActWire::Use },
                        })?;
                    }
                    FromHelper::Event { view: 1, ev: EventWire::Starting { url, .. } } => {
                        starting_urls.push(url);
                    }
                    FromHelper::Event { view: 1, ev: EventWire::Loading { loading } } => {
                        last_loading = Some(loading);
                    }
                    _ => {}
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(srv);

        if !got_nav || !saw_sub2_policy {
            return Err(format!("incomplete iframe test (got_nav={got_nav}, sub2={saw_sub2_policy})"));
        }
        if starting_urls != vec![main_url] {
            return Err(format!("expected Starting only for main page, got {starting_urls:?}"));
        }
        if last_loading != Some(false) {
            return Err(format!("expected Loading to end at Some(false), got {last_loading:?}"));
        }

        h.send_msg(&ToHelper::Quit)?;
        let code = h.wait_exit(Duration::from_secs(3))?;
        if code != 0 {
            return Err(format!("expected exit 0, got {code}"));
        }
        Ok(())
    }

    fn test_download_waits_for_a_destination() -> Result<(), String> {
        let payload: Vec<u8> = b"TERMURION-DL-TEST".iter().copied().cycle().take(8192).collect();
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind: {e}"))?;
        let port = listener.local_addr().map_err(|e| format!("addr: {e}"))?.port();
        let payload_srv = payload.clone();
        let srv = std::thread::spawn(move || {
            for stream in listener.incoming().take(3) {
                if let Ok(mut s) = stream {
                    let mut buf = [0u8; 2048];
                    let n = s.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    if req.starts_with("GET /file.bin ") {
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"hello.bin\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            payload_srv.len()
                        );
                        let _ = s.write_all(head.as_bytes());
                        let _ = s.write_all(&payload_srv);
                        let _ = s.flush();
                    } else {
                        let body = "<!doctype html><style>html,body{margin:0;padding:0}a{display:block;width:320px;height:240px}</style><a href=\"/file.bin\" download=\"hello.bin\">dl</a>";
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = s.write_all(resp.as_bytes());
                        let _ = s.flush();
                    }
                }
            }
        });

        let dest = std::env::temp_dir().join(format!("termurion-web-gtk-dl-{}.bin", std::process::id()));
        let _ = std::fs::remove_file(&dest);

        let run_res = (|| -> Result<(), String> {
            let mut h = HelperProc::spawn()?;
            h.handshake()?;
            setup_env_and_view(&h, 1, ViewSetupWire { downloads: true, ..Default::default() })?;
            h.send_msg(&ToHelper::Call {
                view: 1,
                token: 1,
                op: Op::Navigate { url: format!("http://127.0.0.1:{port}/") },
            })?;

            let load_deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < load_deadline {
                let rem = load_deadline.saturating_duration_since(Instant::now());
                let (msg, _) = h.recv_msg(rem)?;
                h.ack_frame_if_needed(&msg)?;
                match msg {
                    FromHelper::Event { view: 1, ev: EventWire::Policy { token, .. } } => {
                        h.send_msg(&ToHelper::Answer {
                            view: 1,
                            token,
                            answer: AnswerWire::Policy { act: PolicyActWire::Use },
                        })?;
                    }
                    FromHelper::Event { view: 1, ev: EventWire::Navigated { ok: true, .. } } => break,
                    _ => {}
                }
            }

            h.send_msg(&ToHelper::Input {
                view: 1,
                ev: InputWire::Mouse {
                    kind: MouseKindWire::Pressed,
                    x: 160.0,
                    y: 120.0,
                    button: MouseButtonWire::Left,
                    clicks: 1,
                    mods: 0,
                },
            })?;
            h.send_msg(&ToHelper::Input {
                view: 1,
                ev: InputWire::Mouse {
                    kind: MouseKindWire::Released,
                    x: 160.0,
                    y: 120.0,
                    button: MouseButtonWire::Left,
                    clicks: 1,
                    mods: 0,
                },
            })?;

            let start_deadline = Instant::now() + Duration::from_secs(5);
            let dl_token = loop {
                let rem = start_deadline.saturating_duration_since(Instant::now());
                let (msg, _) = h.recv_msg(rem)?;
                h.ack_frame_if_needed(&msg)?;
                match msg {
                    FromHelper::Event { view: 1, ev: EventWire::Policy { token, .. } } => {
                        h.send_msg(&ToHelper::Answer {
                            view: 1,
                            token,
                            answer: AnswerWire::Policy { act: PolicyActWire::Use },
                        })?;
                    }
                    FromHelper::Event { view: 1, ev: EventWire::DownloadStarting { token, url, .. } } => {
                        if !url.contains("/file.bin") {
                            return Err(format!("unexpected download url: {url}"));
                        }
                        break token;
                    }
                    FromHelper::Event { view: 1, ev: EventWire::DownloadDone { .. } } => {
                        return Err("DownloadDone arrived before destination was answered".to_string());
                    }
                    _ => {}
                }
            };

            let quiet_until = Instant::now() + Duration::from_millis(150);
            while Instant::now() < quiet_until {
                if let Some((msg, _)) = h.try_recv_msg()? {
                    h.ack_frame_if_needed(&msg)?;
                    if let FromHelper::Event { view: 1, ev: EventWire::DownloadDone { .. } } = msg {
                        return Err("download finished while held waiting for destination".to_string());
                    }
                }
                if dest.exists() {
                    return Err("destination file created before answer".to_string());
                }
                std::thread::sleep(Duration::from_millis(10));
            }

            let dest_str = dest.to_str().ok_or("non-utf8 temp path")?.to_string();
            h.send_msg(&ToHelper::Answer {
                view: 1,
                token: dl_token,
                answer: AnswerWire::Download { id: 7, path: Some(dest_str) },
            })?;

            let done_deadline = Instant::now() + Duration::from_secs(5);
            let mut got_done = false;
            while Instant::now() < done_deadline {
                let rem = done_deadline.saturating_duration_since(Instant::now());
                let (msg, _) = h.recv_msg(rem)?;
                h.ack_frame_if_needed(&msg)?;
                match msg {
                    FromHelper::Event { view: 1, ev: EventWire::DownloadProgress { id, .. } } if id != 7 => {
                        return Err(format!("unexpected download progress id {id}"));
                    }
                    FromHelper::Event { view: 1, ev: EventWire::DownloadDone { id: 7, ok, why } } => {
                        if !ok {
                            return Err(format!("download failed: {why:?}"));
                        }
                        got_done = true;
                        break;
                    }
                    _ => {}
                }
            }
            if !got_done {
                return Err("did not receive DownloadDone".to_string());
            }

            let saved = std::fs::read(&dest).map_err(|e| format!("read dest: {e}"))?;
            if saved != payload {
                return Err(format!("downloaded bytes mismatch: got {} bytes, expected {}", saved.len(), payload.len()));
            }

            h.send_msg(&ToHelper::Quit)?;
            let code = h.wait_exit(Duration::from_secs(3))?;
            if code != 0 {
                return Err(format!("expected exit 0, got {code}"));
            }
            Ok(())
        })();

        drop(srv);
        let _ = std::fs::remove_file(&dest);
        run_res
    }

    fn test_capture_returns_png_of_the_page() -> Result<(), String> {
        let mut h = HelperProc::spawn()?;
        h.handshake()?;
        setup_env_and_view(&h, 1, ViewSetupWire::default())?;
        h.send_msg(&ToHelper::Call {
            view: 1,
            token: 1,
            op: Op::Navigate { url: "data:text/html,<body style=\"margin:0;background:rgb(10,180,90)\"></body>".to_string() },
        })?;

        let load_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < load_deadline {
            let rem = load_deadline.saturating_duration_since(Instant::now());
            let (msg, _) = h.recv_msg(rem)?;
            h.ack_frame_if_needed(&msg)?;
            match msg {
                FromHelper::Event { view: 1, ev: EventWire::Policy { token, .. } } => {
                    h.send_msg(&ToHelper::Answer {
                        view: 1,
                        token,
                        answer: AnswerWire::Policy { act: PolicyActWire::Use },
                    })?;
                }
                FromHelper::Event { view: 1, ev: EventWire::Navigated { ok: true, .. } } => break,
                _ => {}
            }
        }

        h.send_msg(&ToHelper::Call {
            view: 1,
            token: 42,
            op: Op::Capture { jpeg: false },
        })?;

        let cap_deadline = Instant::now() + Duration::from_secs(5);
        let mut got_png = false;
        while Instant::now() < cap_deadline {
            let rem = cap_deadline.saturating_duration_since(Instant::now());
            let (msg, fds) = h.recv_msg(rem)?;
            h.ack_frame_if_needed(&msg)?;
            match msg {
                FromHelper::Blob { view: 1, token: 42, len } => {
                    let fd = fds.first().ok_or("capture Blob missing memfd")?;
                    let mapping = map_ro(fd.as_fd(), len).map_err(|e| format!("map_ro: {e}"))?;
                    let bytes = mapping.as_slice();
                    if len <= 8 || !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                        return Err(format!("capture Blob is not PNG (len={len}, head={:?})", &bytes[..len.min(8)]));
                    }
                    got_png = true;
                    break;
                }
                FromHelper::Event { view: 1, ev: EventWire::ScriptDone { token: 42, ok: false, text } } => {
                    return Err(format!("capture failed: {text}"));
                }
                FromHelper::Event { view: 1, ev: EventWire::ResourceReadFailed { token: 42, why } } => {
                    return Err(format!("capture failed: {why}"));
                }
                _ => {}
            }
        }
        if !got_png {
            return Err("did not receive capture PNG blob".to_string());
        }

        h.send_msg(&ToHelper::Quit)?;
        let code = h.wait_exit(Duration::from_secs(3))?;
        if code != 0 {
            return Err(format!("expected exit 0, got {code}"));
        }
        Ok(())
    }

    fn test_print_produces_a_pdf_blob() -> Result<(), String> {
        let mut h = HelperProc::spawn()?;
        h.handshake()?;
        setup_env_and_view(&h, 1, ViewSetupWire::default())?;
        h.send_msg(&ToHelper::Call {
            view: 1,
            token: 1,
            op: Op::Navigate { url: "data:text/html,<h1>PrintTest</h1>".to_string() },
        })?;

        let load_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < load_deadline {
            let rem = load_deadline.saturating_duration_since(Instant::now());
            let (msg, _) = h.recv_msg(rem)?;
            h.ack_frame_if_needed(&msg)?;
            match msg {
                FromHelper::Event { view: 1, ev: EventWire::Policy { token, .. } } => {
                    h.send_msg(&ToHelper::Answer {
                        view: 1,
                        token,
                        answer: AnswerWire::Policy { act: PolicyActWire::Use },
                    })?;
                }
                FromHelper::Event { view: 1, ev: EventWire::Navigated { ok: true, .. } } => break,
                _ => {}
            }
        }

        h.send_msg(&ToHelper::Call {
            view: 1,
            token: 77,
            op: Op::PrintPdf,
        })?;

        let print_deadline = Instant::now() + Duration::from_secs(5);
        let mut got_pdf = false;
        while Instant::now() < print_deadline {
            let rem = print_deadline.saturating_duration_since(Instant::now());
            let (msg, fds) = h.recv_msg(rem)?;
            h.ack_frame_if_needed(&msg)?;
            match msg {
                FromHelper::Blob { view: 1, token: 77, len } => {
                    let fd = fds.first().ok_or("print Blob missing memfd")?;
                    let mapping = map_ro(fd.as_fd(), len).map_err(|e| format!("map_ro: {e}"))?;
                    let bytes = mapping.as_slice();
                    if len <= 8 || !bytes.starts_with(b"%PDF-") {
                        return Err(format!("print Blob is not PDF (len={len}, head={:?})", &bytes[..len.min(8)]));
                    }
                    got_pdf = true;
                    break;
                }
                FromHelper::Event { view: 1, ev: EventWire::ScriptDone { token: 77, ok: false, text } } => {
                    return Err(format!("print failed: {text}"));
                }
                FromHelper::Event { view: 1, ev: EventWire::ResourceReadFailed { token: 77, why } } => {
                    return Err(format!("print failed: {why}"));
                }
                _ => {}
            }
        }
        if !got_pdf {
            return Err("did not receive print PDF blob".to_string());
        }

        let child_pid = h.child.id();
        h.send_msg(&ToHelper::Quit)?;
        let code = h.wait_exit(Duration::from_secs(3))?;
        if code != 0 {
            return Err(format!("expected exit 0, got {code}"));
        }
        let runtime_base = std::env::var_os("XDG_RUNTIME_DIR")
            .and_then(|d| {
                let s = d.to_str()?;
                (!s.is_empty() && !s.contains('\0') && std::path::Path::new(s).is_absolute())
                    .then(|| std::path::PathBuf::from(s))
            })
            .unwrap_or_else(|| std::path::PathBuf::from("/tmp"));
        let print_dir = runtime_base.join(format!("termurion-print-{child_pid}"));
        if print_dir.exists() {
            return Err(format!(
                "print dir {} still exists after sub-5s helper exit",
                print_dir.display()
            ));
        }
        Ok(())
    }

    fn test_adblock_rule_blocks_a_request() -> Result<(), String> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind: {e}"))?;
        let port = listener.local_addr().map_err(|e| format!("addr: {e}"))?.port();
        let blocked_hits = Arc::new(AtomicUsize::new(0));
        let allowed_hits = Arc::new(AtomicUsize::new(0));
        let blocked_srv = Arc::clone(&blocked_hits);
        let allowed_srv = Arc::clone(&allowed_hits);
        let srv = std::thread::spawn(move || {
            for stream in listener.incoming().take(4) {
                if let Ok(mut s) = stream {
                    let mut buf = [0u8; 2048];
                    let n = s.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let (ctype, body) = if req.starts_with("GET /blocked.js ") {
                        blocked_srv.fetch_add(1, Ordering::SeqCst);
                        ("application/javascript", "document.title='saw-blocked';")
                    } else if req.starts_with("GET /allowed.js ") {
                        allowed_srv.fetch_add(1, Ordering::SeqCst);
                        ("application/javascript", "document.title=(document.title==='saw-blocked'?'both':'only-allowed');")
                    } else {
                        ("text/html; charset=utf-8", "<!doctype html><title>adtest</title><script src=\"/blocked.js\"></script><script src=\"/allowed.js\"></script>")
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = s.write_all(resp.as_bytes());
                    let _ = s.flush();
                }
            }
        });

        let mut h = HelperProc::spawn()?;
        h.handshake()?;
        setup_env_and_view(&h, 1, ViewSetupWire { adblock: true, ..Default::default() })?;
        let rules = r#"[{"trigger":{"url-filter":".*/blocked\\.js$"},"action":{"type":"block"}}]"#;
        h.send_msg(&ToHelper::Call {
            view: 1,
            token: 1,
            op: Op::SetAdblockRules { json: Some(PayloadWire::Inline { text: rules.to_string() }) },
        })?;

        let settle = Instant::now() + Duration::from_millis(500);
        while Instant::now() < settle {
            if let Some((msg, _)) = h.try_recv_msg()? {
                h.ack_frame_if_needed(&msg)?;
                if let FromHelper::Event { view: 1, ev: EventWire::ScriptDone { token: 1, ok: false, text } } = msg {
                    return Err(format!("SetAdblockRules failed: {text}"));
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        h.send_msg(&ToHelper::Call {
            view: 1,
            token: 2,
            op: Op::Navigate { url: format!("http://127.0.0.1:{port}/") },
        })?;

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut title_ok = false;
        let mut got_nav = false;
        while Instant::now() < deadline {
            let rem = deadline.saturating_duration_since(Instant::now());
            let (msg, _) = h.recv_msg(rem)?;
            h.ack_frame_if_needed(&msg)?;
            match msg {
                FromHelper::Event { view: 1, ev: EventWire::Policy { token, .. } } => {
                    h.send_msg(&ToHelper::Answer {
                        view: 1,
                        token,
                        answer: AnswerWire::Policy { act: PolicyActWire::Use },
                    })?;
                }
                FromHelper::Event { view: 1, ev: EventWire::Title { title } } => {
                    if title == "saw-blocked" || title == "both" {
                        return Err(format!("blocked.js executed! title={title}"));
                    }
                    if title == "only-allowed" {
                        title_ok = true;
                    }
                }
                FromHelper::Event { view: 1, ev: EventWire::Navigated { ok: true, .. } } => {
                    got_nav = true;
                }
                _ => {}
            }
            if title_ok && got_nav {
                break;
            }
        }
        drop(srv);
        if !(title_ok && got_nav) {
            return Err(format!("adblock navigation incomplete (title_ok={title_ok}, got_nav={got_nav})"));
        }
        let bh = blocked_hits.load(Ordering::SeqCst);
        let ah = allowed_hits.load(Ordering::SeqCst);
        if bh != 0 || ah != 1 {
            return Err(format!("unexpected hits: blocked={bh}, allowed={ah}"));
        }

        h.send_msg(&ToHelper::Quit)?;
        let code = h.wait_exit(Duration::from_secs(3))?;
        if code != 0 {
            return Err(format!("expected exit 0, got {code}"));
        }
        Ok(())
    }

    fn test_clear_data_removes_cookies() -> Result<(), String> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind: {e}"))?;
        let port = listener.local_addr().map_err(|e| format!("addr: {e}"))?.port();
        let srv = std::thread::spawn(move || {
            for stream in listener.incoming().take(5) {
                if let Ok(mut s) = stream {
                    let mut buf = [0u8; 4096];
                    let n = s.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let (extra_hdr, body) = if req.starts_with("GET /set ") {
                        ("Set-Cookie: sid=abc123; Path=/\r\n", "<title>set</title>")
                    } else if req.starts_with("GET /check ") {
                        let has_cookie = req
                            .lines()
                            .any(|l| l.to_ascii_lowercase().starts_with("cookie:") && l.contains("sid=abc123"));
                        ("", if has_cookie { "<title>cookie-yes</title>" } else { "<title>cookie-no</title>" })
                    } else {
                        ("", "<title>other</title>")
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n{extra_hdr}Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = s.write_all(resp.as_bytes());
                    let _ = s.flush();
                }
            }
        });

        let mut h = HelperProc::spawn()?;
        h.handshake()?;
        setup_env_and_view(&h, 1, ViewSetupWire::default())?;

        let nav_wait = |h: &HelperProc, url: &str, tok: u64, want_title: &str| -> Result<(), String> {
            h.send_msg(&ToHelper::Call {
                view: 1,
                token: tok,
                op: Op::Navigate { url: url.to_string() },
            })?;
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut got_title = false;
            let mut got_nav = false;
            while Instant::now() < deadline {
                let rem = deadline.saturating_duration_since(Instant::now());
                let (msg, _) = h.recv_msg(rem)?;
                h.ack_frame_if_needed(&msg)?;
                match msg {
                    FromHelper::Event { view: 1, ev: EventWire::Policy { token, .. } } => {
                        h.send_msg(&ToHelper::Answer {
                            view: 1,
                            token,
                            answer: AnswerWire::Policy { act: PolicyActWire::Use },
                        })?;
                    }
                    FromHelper::Event { view: 1, ev: EventWire::Title { title } } if title == want_title => {
                        got_title = true;
                    }
                    FromHelper::Event { view: 1, ev: EventWire::Navigated { ok: true, .. } } => {
                        got_nav = true;
                    }
                    _ => {}
                }
                if got_title && got_nav {
                    return Ok(());
                }
            }
            Err(format!("nav to {url} waiting for `{want_title}` timed out (title={got_title}, nav={got_nav})"))
        };

        nav_wait(&h, &format!("http://127.0.0.1:{port}/set"), 1, "set")?;
        nav_wait(&h, &format!("http://127.0.0.1:{port}/check"), 2, "cookie-yes")?;

        h.send_msg(&ToHelper::Call {
            view: 1,
            token: 3,
            op: Op::ClearBrowsingData,
        })?;
        let clear_deadline = Instant::now() + Duration::from_secs(5);
        let mut cleared = false;
        while Instant::now() < clear_deadline {
            let rem = clear_deadline.saturating_duration_since(Instant::now());
            let (msg, _) = h.recv_msg(rem)?;
            h.ack_frame_if_needed(&msg)?;
            match msg {
                FromHelper::Event { view: 1, ev: EventWire::DataCleared { ok } } => {
                    if !ok {
                        return Err("DataCleared reported ok=false".to_string());
                    }
                    cleared = true;
                    break;
                }
                FromHelper::Event { view: 1, ev: EventWire::ScriptDone { token: 3, ok: false, text } } => {
                    return Err(format!("ClearBrowsingData failed: {text}"));
                }
                _ => {}
            }
        }
        if !cleared {
            return Err("did not receive DataCleared".to_string());
        }

        nav_wait(&h, &format!("http://127.0.0.1:{port}/check"), 4, "cookie-no")?;
        drop(srv);

        h.send_msg(&ToHelper::Quit)?;
        let code = h.wait_exit(Duration::from_secs(3))?;
        if code != 0 {
            return Err(format!("expected exit 0, got {code}"));
        }
        Ok(())
    }

    fn test_extensions_report_the_linux_notice() -> Result<(), String> {
        const NOTICE: &str = "Browser extensions are not available on Linux yet";
        let mut h = HelperProc::spawn()?;
        h.handshake()?;
        setup_env_and_view(&h, 1, ViewSetupWire::default())?;

        h.send_msg(&ToHelper::Call {
            view: 1,
            token: 10,
            op: Op::AddExtension { folder: "/tmp/ext".to_string() },
        })?;
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            let (msg, _) = h.recv_msg(rem)?;
            h.ack_frame_if_needed(&msg)?;
            match msg {
                FromHelper::Event { view: 1, ev: EventWire::ExtensionAdded { token: 10, ok, why, .. } } => {
                    if ok || why != NOTICE {
                        return Err(format!("unexpected ExtensionAdded: ok={ok} why=`{why}`"));
                    }
                    break;
                }
                FromHelper::Event { view: 1, ev: EventWire::ScriptDone { token: 10, ok, text } } => {
                    return Err(format!("expected ExtensionAdded, got ScriptDone(ok={ok}, text=`{text}`)"));
                }
                _ => {}
            }
        }

        for (tok, op) in [
            (11u64, Op::ListExtensions),
            (12u64, Op::SetExtensionEnabled { id: "a".repeat(32), on: true }),
            (13u64, Op::RemoveExtension { id: "a".repeat(32) }),
        ] {
            h.send_msg(&ToHelper::Call { view: 1, token: tok, op })?;
            let dl = Instant::now() + Duration::from_secs(3);
            loop {
                let rem = dl.saturating_duration_since(Instant::now());
                let (msg, _) = h.recv_msg(rem)?;
                h.ack_frame_if_needed(&msg)?;
                match msg {
                    FromHelper::Event { view: 1, ev: EventWire::Extensions { list } } => {
                        if !list.is_empty() {
                            return Err(format!("expected empty Extensions list, got {list:?}"));
                        }
                        break;
                    }
                    FromHelper::Event { view: 1, ev: EventWire::ScriptDone { token, text, .. } } if token == tok => {
                        return Err(format!("expected Extensions, got ScriptDone(`{text}`)"));
                    }
                    _ => {}
                }
            }
        }

        h.send_msg(&ToHelper::Quit)?;
        let code = h.wait_exit(Duration::from_secs(3))?;
        if code != 0 {
            return Err(format!("expected exit 0, got {code}"));
        }
        Ok(())
    }

    struct LiveWorldHarness {
        h: HelperProc,
        view: u64,
        next_tok: u64,
        main_ready: bool,
        world_frames: Vec<u64>,
        navigated_ok: bool,
        script_done: HashMap<u64, Result<String, String>>,
        world_messages: Vec<(Option<u64>, String, String)>,
        page_messages: Vec<(String, String)>,
        resource_trees: HashMap<u64, Result<Vec<termurion_web_ipc::FrameResourcesWire>, String>>,
        blobs: HashMap<u64, Result<Vec<u8>, String>>,
        world_resets: usize,
    }

    impl LiveWorldHarness {
        fn new(h: HelperProc, view: u64) -> Self {
            Self {
                h,
                view,
                next_tok: 100,
                main_ready: false,
                world_frames: Vec::new(),
                navigated_ok: false,
                script_done: HashMap::new(),
                world_messages: Vec::new(),
                page_messages: Vec::new(),
                resource_trees: HashMap::new(),
                blobs: HashMap::new(),
                world_resets: 0,
            }
        }

        fn tok(&mut self) -> u64 {
            self.next_tok += 1;
            self.next_tok
        }

        fn pump_until(&mut self, timeout: Duration, mut pred: impl FnMut(&Self) -> bool) -> Result<(), String> {
            let deadline = Instant::now() + timeout;
            while !pred(self) {
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    return Err("timed out waiting for expected helper event".to_string());
                }
                let wait = rem.min(Duration::from_millis(50));
                let mut got_any = false;
                while let Some((msg, mut fds)) = self.h.try_recv_msg()? {
                    got_any = true;
                    self.h.ack_frame_if_needed(&msg)?;
                    match msg {
                        FromHelper::Event { view, ev } if view == self.view => match ev {
                            EventWire::Policy { token, .. } => {
                                self.h.send_msg(&ToHelper::Answer {
                                    view: self.view,
                                    token,
                                    answer: AnswerWire::Policy { act: PolicyActWire::Use },
                                })?;
                            }
                            EventWire::WorldFrame { frame: None, alive } => {
                                self.main_ready = alive;
                            }
                            EventWire::WorldFrame { frame: Some(fid), alive: true } => {
                                if !self.world_frames.contains(&fid) {
                                    self.world_frames.push(fid);
                                }
                            }
                            EventWire::WorldFrame { frame: Some(fid), alive: false } => {
                                self.world_frames.retain(|x| *x != fid);
                            }
                            EventWire::WorldReset => {
                                self.main_ready = false;
                                self.world_frames.clear();
                                self.world_resets += 1;
                            }
                            EventWire::Navigated { ok, .. } => {
                                if ok {
                                    self.navigated_ok = true;
                                }
                            }
                            EventWire::ScriptDone { token, ok, text } => {
                                self.script_done.insert(token, if ok { Ok(text) } else { Err(text) });
                            }
                            EventWire::WorldMessage { frame, origin, payload } => {
                                self.world_messages.push((frame, origin, payload));
                            }
                            EventWire::Message { json, source } => {
                                self.page_messages.push((source, json));
                            }
                            EventWire::ResourceTree { token, ok, frames, err } => {
                                self.resource_trees.insert(
                                    token,
                                    if ok { Ok(frames) } else { Err(err.unwrap_or_else(|| "resource tree failed".into())) },
                                );
                            }
                            EventWire::ResourceReadFailed { token, why } => {
                                self.blobs.insert(token, Err(why));
                            }
                            _ => {}
                        },
                        FromHelper::Blob { view, token, len } if view == self.view => {
                            let res = if let Some(fd) = fds.pop() {
                                map_ro(fd.as_fd(), len)
                                    .map(|m| m.as_slice()[..len].to_vec())
                                    .map_err(|e| format!("map_ro: {e}"))
                            } else {
                                Err("missing blob fd".to_string())
                            };
                            self.blobs.insert(token, res);
                        }
                        _ => {}
                    }
                }
                if !got_any {
                    std::thread::sleep(wait.min(Duration::from_millis(10)));
                }
            }
            Ok(())
        }

        fn call_script(&mut self, op: Op) -> Result<String, String> {
            let t = self.tok();
            self.h.send_msg(&ToHelper::Call { view: self.view, token: t, op })?;
            self.pump_until(Duration::from_secs(5), |s| s.script_done.contains_key(&t))?;
            self.script_done.remove(&t).unwrap()
        }

        fn eval_page(&mut self, script: &str) -> Result<String, String> {
            self.call_script(Op::EvalInPage {
                frame: None,
                script: PayloadWire::Inline { text: script.to_string() },
                await_promise: false,
                allow_unsafe_eval: false,
            })
        }

        fn eval_world(&mut self, frame: Option<u64>, script: &str) -> Result<String, String> {
            self.call_script(Op::EvalInWorld {
                frame,
                script: PayloadWire::Inline { text: script.to_string() },
            })
        }

        fn drive_setup(&mut self, client_scripts: &[&str]) -> Result<(), String> {
            let open_res = self.call_script(Op::OpenWorld)?;
            if open_res != "{}" {
                return Err(format!("OpenWorld returned `{open_res}`"));
            }
            self.call_script(Op::InstallWorldScript {
                world: WorldWire::Client,
                source: PayloadWire::Inline { text: CANARY_JS.to_string() },
                all_frames: true,
            })?;
            for src in client_scripts {
                self.call_script(Op::InstallWorldScript {
                    world: WorldWire::Client,
                    source: PayloadWire::Inline { text: (*src).to_string() },
                    all_frames: true,
                })?;
            }
            let page_leak = self.eval_page(PAGE_LEAK_WEBKITGTK)?;
            if page_leak != "\"undefined|undefined|undefined\"" {
                return Err(format!("page leak check returned {page_leak}"));
            }
            self.pump_until(Duration::from_secs(5), |s| s.main_ready)?;
            let world_chk = self.eval_world(None, CHECK_EXPR)?;
            if world_chk != "\"function|number\"" {
                return Err(format!("world check returned {world_chk}"));
            }
            self.h.send_msg(&ToHelper::Call {
                view: self.view,
                token: 0,
                op: Op::SetWorldOpen { open: true },
            })?;
            Ok(())
        }
    }

    fn start_test_http(html: String) -> Result<(String, Arc<AtomicBool>, std::thread::JoinHandle<()>), String> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind: {e}"))?;
        listener.set_nonblocking(true).ok();
        let port = listener.local_addr().map_err(|e| format!("addr: {e}"))?.port();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_t = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            let body = html.into_bytes();
            while !stop_t.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut s, _)) => {
                        let mut buf = [0u8; 2048];
                        let _ = s.read(&mut buf);
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = s.write_all(hdr.as_bytes());
                        let _ = s.write_all(&body);
                        let _ = s.flush();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        Ok((format!("http://127.0.0.1:{port}/"), stop, handle))
    }

    fn hostile_html_doc(body: &str) -> String {
        format!(
            "<!doctype html><html><head><title>hostile</title>{}</head><body>{body}</body></html>",
            HOSTILE_HTML.replace("{{GUESS}}", "00112233445566778899aabbccddeeff")
        )
    }

    fn test_page_cannot_reach_client_world() -> Result<(), String> {
        let (url, stop, srv) = start_test_http(hostile_html_doc("<p>hostile</p>"))?;
        let res = (|| {
            let h = HelperProc::spawn()?;
            h.handshake()?;
            setup_env_and_view(&h, 1, ViewSetupWire { web_message: true, ..Default::default() })?;
            let mut lh = LiveWorldHarness::new(h, 1);
            lh.drive_setup(&["globalThis.__probeInstalled = 1;"])?;
            lh.main_ready = false;
            lh.navigated_ok = false;
            lh.h.send_msg(&ToHelper::Call {
                view: 1,
                token: 0,
                op: Op::Navigate { url },
            })?;
            lh.pump_until(Duration::from_secs(5), |s| s.main_ready && s.navigated_ok)?;

            if lh.eval_page("typeof __termurionClient")? != "\"undefined\"" {
                return Err("page sees __termurionClient".to_string());
            }
            if lh.eval_page("typeof __termurionCanary")? != "\"undefined\"" {
                return Err("page sees __termurionCanary".to_string());
            }
            if lh.eval_page(PAGE_LEAK_WEBKITGTK)? != "\"undefined|undefined|undefined\"" {
                return Err("page_leak_expression failed".to_string());
            }

            let c0 = lh.eval_page("window.__counts()")?;
            let c0_inner: String = serde_json::from_str(&c0).map_err(|e| format!("c0: {e}"))?;
            let c0_map: HashMap<String, u64> = serde_json::from_str(&c0_inner).map_err(|e| format!("c0 map: {e}"))?;

            let client_json = lh.eval_world(None, "JSON.stringify({a: 1, sessionSecret: 'ok'})")?;
            let inner_str: String = serde_json::from_str(&client_json).map_err(|e| format!("client_json: {e}"))?;
            if inner_str != "{\"a\":1,\"sessionSecret\":\"ok\"}" {
                return Err(format!("page prototype polluted client JSON.stringify: {inner_str}"));
            }

            for _ in 0..5 {
                let r = lh.eval_world(None, "(async () => { const a = 21; return await Promise.resolve(a * 2); })()")?;
                if r != "42" {
                    return Err(format!("client async eval returned {r}"));
                }
            }

            let c1 = lh.eval_page("window.__counts()")?;
            let c1_inner: String = serde_json::from_str(&c1).map_err(|e| format!("c1: {e}"))?;
            let c1_map: HashMap<String, u64> = serde_json::from_str(&c1_inner).map_err(|e| format!("c1 map: {e}"))?;
            if c1_map.get("then") != c0_map.get("then") {
                return Err(format!("client .then() leaked to page recorder: c0={c0_map:?}, c1={c1_map:?}"));
            }
            for k in ["slice", "join", "stringify", "toString", "indexOf", "toJSON", "getter", "setter"] {
                if c1_map.get(k).copied().unwrap_or(0) != 0 {
                    return Err(format!("client eval triggered page recorder {k}: c1={c1_map:?}"));
                }
            }

            if lh.eval_world(None, "globalThis.__probeInstalled")? != "1" {
                return Err("client script did not install".to_string());
            }

            lh.h.send_msg(&ToHelper::Quit)?;
            let code = lh.h.wait_exit(Duration::from_secs(3))?;
            if code != 0 {
                return Err(format!("expected exit 0, got {code}"));
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    fn test_page_message_is_never_a_world_message() -> Result<(), String> {
        let (url, stop, srv) = start_test_http(hostile_html_doc("<p>forge</p>"))?;
        let res = (|| {
            let h = HelperProc::spawn()?;
            h.handshake()?;
            setup_env_and_view(&h, 1, ViewSetupWire { web_message: true, ..Default::default() })?;
            let mut lh = LiveWorldHarness::new(h, 1);
            lh.drive_setup(&[])?;
            lh.main_ready = false;
            lh.navigated_ok = false;
            lh.h.send_msg(&ToHelper::Call {
                view: 1,
                token: 0,
                op: Op::Navigate { url: url.clone() },
            })?;
            lh.pump_until(Duration::from_secs(5), |s| s.main_ready && s.navigated_ok)?;

            let wm_before = lh.world_messages.len();
            let pm_before = lh.page_messages.len();
            let got = lh.eval_page("(function(){ window.__forge(); window.chrome.webview.postMessage({ world: 'Client', h: 'probeEcho', b: { forged: true } }); return 'ok'; })()")?;
            if got != "\"ok\"" {
                return Err(format!("forge eval returned {got}"));
            }
            lh.pump_until(Duration::from_secs(3), |s| {
                s.page_messages[pm_before..].iter().any(|(_, j)| j.contains("forged"))
            })?;
            let _ = lh.pump_until(Duration::from_millis(200), |_| false);
            if lh.world_messages.len() != wm_before {
                return Err(format!("page postMessage became WorldMessage: {:?}", &lh.world_messages[wm_before..]));
            }
            if !lh.page_messages[pm_before..].iter().all(|(src, _)| src.starts_with(&url)) {
                return Err(format!("unexpected page message source: {:?}", &lh.page_messages[pm_before..]));
            }

            // View 2 with web_message: false must NOT expose termurionPage.
            lh.h.send_msg(&ToHelper::CreateView {
                env: 1,
                view: 2,
                setup: ViewSetupWire { web_message: false, ..Default::default() },
                w: 320,
                h: 240,
            })?;
            let mut lh2 = LiveWorldHarness::new(lh.h, 2);
            lh2.drive_setup(&[])?;
            lh2.navigated_ok = false;
            lh2.h.send_msg(&ToHelper::Call {
                view: 2,
                token: 0,
                op: Op::Navigate { url },
            })?;
            lh2.pump_until(Duration::from_secs(5), |s| s.navigated_ok)?;
            let tp = lh2.eval_page("typeof (window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.termurionPage)")?;
            if tp != "\"undefined\"" {
                return Err(format!("termurionPage registered when web_message=false: {tp}"));
            }
            let _ = lh2.eval_page("(function(){ window.__forge(); return 'ok'; })()")?;
            let _ = lh2.pump_until(Duration::from_millis(200), |_| false);
            if !lh2.page_messages.is_empty() || !lh2.world_messages.is_empty() {
                return Err("messages arrived when web_message=false".to_string());
            }

            lh2.h.send_msg(&ToHelper::Quit)?;
            let code = lh2.h.wait_exit(Duration::from_secs(3))?;
            if code != 0 {
                return Err(format!("expected exit 0, got {code}"));
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    fn test_frame_message_carries_its_own_origin() -> Result<(), String> {
        let (cross_url, stop_c, srv_c) = start_test_http("<!doctype html><html><head><title>cross</title></head><body><p>cross</p></body></html>".to_string())?;
        let main_html = hostile_html_doc(&format!("<iframe id=\"cf\" src=\"{cross_url}\"></iframe>"));
        let (main_url, stop_m, srv_m) = start_test_http(main_html)?;
        let res = (|| {
            let h = HelperProc::spawn()?;
            h.handshake()?;
            setup_env_and_view(&h, 1, ViewSetupWire { web_message: true, ..Default::default() })?;
            let mut lh = LiveWorldHarness::new(h, 1);
            let script = "if (window.top !== window && typeof globalThis.__termurionClient === 'function') { globalThis.__termurionClient(JSON.stringify({ h: 'probeEcho', b: { where: location.origin, origin: 'https://spoofed.invalid' } })); }";
            lh.drive_setup(&[script])?;
            lh.main_ready = false;
            lh.world_frames.clear();
            lh.h.send_msg(&ToHelper::Call {
                view: 1,
                token: 0,
                op: Op::Navigate { url: main_url },
            })?;
            let want_origin = cross_url.trim_end_matches('/').to_string();
            lh.pump_until(Duration::from_secs(5), |s| {
                s.world_messages.iter().any(|(f, _, body)| f.is_some() && body.contains("probeEcho"))
            })?;
            let (frame, origin, _) = lh
                .world_messages
                .iter()
                .find(|(f, _, b)| f.is_some() && b.contains("probeEcho"))
                .unwrap();
            if *origin != want_origin {
                return Err(format!("expected subframe origin {want_origin:?}, got {origin:?}"));
            }
            let fid = frame.unwrap();
            if !lh.world_frames.contains(&fid) {
                return Err(format!("world_frames {:?} missing {fid}", lh.world_frames));
            }
            lh.h.send_msg(&ToHelper::Quit)?;
            let code = lh.h.wait_exit(Duration::from_secs(3))?;
            if code != 0 {
                return Err(format!("expected exit 0, got {code}"));
            }
            Ok(())
        })();
        stop_m.store(true, Ordering::Relaxed);
        stop_c.store(true, Ordering::Relaxed);
        let _ = srv_m.join();
        let _ = srv_c.join();
        res
    }

    fn test_eval_reaches_a_cross_origin_frame() -> Result<(), String> {
        let (cross_url, stop_c, srv_c) = start_test_http("<!doctype html><html><head><title>cross-title</title></head><body><p>cross</p></body></html>".to_string())?;
        let main_html = hostile_html_doc(&format!("<iframe id=\"cf\" src=\"{cross_url}\"></iframe>"));
        let (main_url, stop_m, srv_m) = start_test_http(main_html)?;
        let res = (|| {
            let h = HelperProc::spawn()?;
            h.handshake()?;
            setup_env_and_view(&h, 1, ViewSetupWire { web_message: true, ..Default::default() })?;
            let mut lh = LiveWorldHarness::new(h, 1);
            lh.drive_setup(&["globalThis.__frameTag = 'world';"])?;
            lh.main_ready = false;
            lh.world_frames.clear();
            lh.h.send_msg(&ToHelper::Call {
                view: 1,
                token: 0,
                op: Op::Navigate { url: main_url },
            })?;
            lh.pump_until(Duration::from_secs(5), |s| s.main_ready && !s.world_frames.is_empty())?;
            let cross_frame = lh.world_frames[0];
            let got = lh.eval_world(Some(cross_frame), "location.origin + '|' + document.title + '|' + globalThis.__frameTag")?;
            let want = serde_json::Value::String(format!("{}|cross-title|world", cross_url.trim_end_matches('/'))).to_string();
            if got != want {
                return Err(format!("cross-origin frame eval expected {want:?}, got {got:?}"));
            }
            if lh.eval_world(Some(999_999), "1").is_ok() {
                return Err("unknown frame id should fail".to_string());
            }
            lh.h.send_msg(&ToHelper::Quit)?;
            let code = lh.h.wait_exit(Duration::from_secs(3))?;
            if code != 0 {
                return Err(format!("expected exit 0, got {code}"));
            }
            Ok(())
        })();
        stop_m.store(true, Ordering::Relaxed);
        stop_c.store(true, Ordering::Relaxed);
        let _ = srv_m.join();
        let _ = srv_c.join();
        res
    }

    fn test_isolation_check_reaches_ready() -> Result<(), String> {
        let (url, stop, srv) = start_test_http(hostile_html_doc("<p>ready</p>"))?;
        let res = (|| {
            let h = HelperProc::spawn()?;
            h.handshake()?;
            setup_env_and_view(&h, 1, ViewSetupWire { web_message: true, ..Default::default() })?;
            let mut lh = LiveWorldHarness::new(h, 1);
            lh.drive_setup(&["globalThis.__setupRan = 1;"])?;
            lh.main_ready = false;
            lh.navigated_ok = false;
            lh.h.send_msg(&ToHelper::Call {
                view: 1,
                token: 0,
                op: Op::Navigate { url },
            })?;
            lh.pump_until(Duration::from_secs(5), |s| s.main_ready && s.navigated_ok)?;
            if lh.eval_world(None, "globalThis.__setupRan")? != "1" {
                return Err("script installed during Setup did not run after navigate".to_string());
            }
            lh.h.send_msg(&ToHelper::Quit)?;
            let code = lh.h.wait_exit(Duration::from_secs(3))?;
            if code != 0 {
                return Err(format!("expected exit 0, got {code}"));
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    fn test_view_source_reads_main_document() -> Result<(), String> {
        let raw_html = "<!DOCTYPE html><html><head><title>ViewSource</title></head><body><p>original-body</p></body></html>";
        let (url, stop, srv) = start_test_http(raw_html.to_string())?;
        let res = (|| {
            let h = HelperProc::spawn()?;
            h.handshake()?;
            setup_env_and_view(&h, 1, ViewSetupWire::default())?;
            let mut lh = LiveWorldHarness::new(h, 1);
            lh.drive_setup(&[])?;
            lh.main_ready = false;
            lh.navigated_ok = false;
            lh.h.send_msg(&ToHelper::Call {
                view: 1,
                token: 0,
                op: Op::Navigate { url },
            })?;
            lh.pump_until(Duration::from_secs(5), |s| s.main_ready && s.navigated_ok)?;

            let rt_tok = lh.tok();
            lh.h.send_msg(&ToHelper::Call {
                view: 1,
                token: rt_tok,
                op: Op::ResourceTree,
            })?;
            lh.pump_until(Duration::from_secs(5), |s| s.resource_trees.contains_key(&rt_tok))?;
            let tree = lh.resource_trees.remove(&rt_tok).unwrap()?;
            let main = tree
                .iter()
                .find(|f| f.frame.is_none())
                .ok_or("missing main frame in ResourceTree")?;

            let rr_tok = lh.tok();
            lh.h.send_msg(&ToHelper::Call {
                view: 1,
                token: rr_tok,
                op: Op::ReadFrameResource {
                    frame: None,
                    url: main.url.clone(),
                    cap: 4 * 1024 * 1024,
                },
            })?;
            lh.pump_until(Duration::from_secs(5), |s| s.blobs.contains_key(&rr_tok))?;
            let bytes = lh.blobs.remove(&rr_tok).unwrap()?;
            if bytes != raw_html.as_bytes() {
                return Err(format!(
                    "read_frame_resource mismatch: got {:?}, want {:?}",
                    String::from_utf8_lossy(&bytes),
                    raw_html
                ));
            }
            lh.h.send_msg(&ToHelper::Quit)?;
            let code = lh.h.wait_exit(Duration::from_secs(3))?;
            if code != 0 {
                return Err(format!("expected exit 0, got {code}"));
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    fn start_multi_http(
        handler: impl Fn(&str) -> (u16, String, Vec<(String, String)>, Vec<u8>) + Send + Sync + 'static,
    ) -> Result<(String, Arc<AtomicBool>, std::thread::JoinHandle<()>), String> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind: {e}"))?;
        listener.set_nonblocking(true).ok();
        let port = listener.local_addr().map_err(|e| format!("addr: {e}"))?.port();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_t = Arc::clone(&stop);
        let handler = Arc::new(handler);
        let handle = std::thread::spawn(move || {
            while !stop_t.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut s, _)) => {
                        let mut buf = [0u8; 4096];
                        let n = s.read(&mut buf).unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .unwrap_or("/");
                        let (status, mime, headers, body) = handler(path);
                        let reason = match status {
                            200 => "OK",
                            302 => "Found",
                            404 => "Not Found",
                            _ => "Status",
                        };
                        let mut hdr = format!(
                            "HTTP/1.1 {status} {reason}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n",
                            body.len()
                        );
                        for (k, v) in headers {
                            hdr.push_str(&format!("{k}: {v}\r\n"));
                        }
                        hdr.push_str("\r\n");
                        let _ = s.write_all(hdr.as_bytes());
                        let _ = s.write_all(&body);
                        let _ = s.flush();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        Ok((format!("http://127.0.0.1:{port}/"), stop, handle))
    }

    fn test_dynamic_iframe_removal_triggers_frame_gone() -> Result<(), String> {
        let (base_url, stop, srv) = start_multi_http(|path| match path {
            "/" => (
                200,
                "text/html; charset=utf-8".into(),
                Vec::new(),
                b"<!doctype html><html><head><title>dyn</title></head><body><p>main</p></body></html>".to_vec(),
            ),
            "/sub1" => (
                200,
                "text/html; charset=utf-8".into(),
                Vec::new(),
                b"<!doctype html><html><body>sub1</body></html>".to_vec(),
            ),
            "/sub2" => (
                200,
                "text/html; charset=utf-8".into(),
                Vec::new(),
                b"<!doctype html><html><body>sub2</body></html>".to_vec(),
            ),
            _ => (404, "text/plain".into(), Vec::new(), b"not found".to_vec()),
        })?;
        let res = (|| {
            let h = HelperProc::spawn()?;
            h.handshake()?;
            setup_env_and_view(&h, 1, ViewSetupWire { web_message: true, ..Default::default() })?;
            let mut lh = LiveWorldHarness::new(h, 1);
            lh.drive_setup(&["globalThis.__dynTag = location.pathname;"])?;
            lh.main_ready = false;
            lh.navigated_ok = false;
            lh.world_frames.clear();
            lh.h.send_msg(&ToHelper::Call {
                view: 1,
                token: 0,
                op: Op::Navigate { url: base_url.clone() },
            })?;
            lh.pump_until(Duration::from_secs(5), |s| s.main_ready && s.navigated_ok)?;

            // Add dynamic iframe /sub1.
            let sub1 = format!("{base_url}sub1");
            let sub2 = format!("{base_url}sub2");
            let add_js = format!(
                "(() => {{ const f = document.createElement('iframe'); f.id = 'dyn'; f.src = {sub1_lit}; document.body.appendChild(f); return 'added'; }})()",
                sub1_lit = serde_json::to_string(&sub1).unwrap()
            );
            lh.eval_page(&add_js)?;
            lh.pump_until(Duration::from_secs(5), |s| !s.world_frames.is_empty())?;
            let fid1 = lh.world_frames[0];
            if lh.eval_world(Some(fid1), "globalThis.__dynTag")? != "\"/sub1\"" {
                return Err("sub1 tag mismatch".to_string());
            }

            // Navigate same iframe element to /sub2: old fid1 must become dead and new fid2 must appear.
            let nav_js = format!(
                "document.getElementById('dyn').src = {sub2_lit};",
                sub2_lit = serde_json::to_string(&sub2).unwrap()
            );
            lh.eval_page(&nav_js)?;
            lh.pump_until(Duration::from_secs(5), |s| {
                !s.world_frames.contains(&fid1) && !s.world_frames.is_empty()
            })?;
            let fid2 = lh.world_frames[0];
            if fid2 == fid1 {
                return Err("expected fresh frame id after subframe navigation".to_string());
            }
            if lh.eval_world(Some(fid2), "globalThis.__dynTag")? != "\"/sub2\"" {
                return Err("sub2 tag mismatch".to_string());
            }

            // Remove the iframe and pressure JS objects / navigate main frame to ensure clean finalization without double-free.
            lh.eval_page("document.getElementById('dyn').remove();")?;
            lh.main_ready = false;
            lh.navigated_ok = false;
            lh.h.send_msg(&ToHelper::Call {
                view: 1,
                token: 0,
                op: Op::Navigate { url: base_url },
            })?;
            lh.pump_until(Duration::from_secs(5), |s| s.main_ready && s.navigated_ok && !s.world_frames.contains(&fid2))?;
            if lh.eval_world(Some(fid1), "1").is_ok() || lh.eval_world(Some(fid2), "1").is_ok() {
                return Err("removed iframe ids remained valid".to_string());
            }

            lh.h.send_msg(&ToHelper::Quit)?;
            let code = lh.h.wait_exit(Duration::from_secs(3))?;
            if code != 0 {
                return Err(format!("expected exit 0, got {code}"));
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    fn test_world_open_false_blocks_non_canary_install_and_messages() -> Result<(), String> {
        let (url, stop, srv) = start_test_http(hostile_html_doc("<p>b11</p>"))?;
        let res = (|| {
            let h = HelperProc::spawn()?;
            h.handshake()?;
            setup_env_and_view(&h, 1, ViewSetupWire { web_message: true, ..Default::default() })?;
            let mut lh = LiveWorldHarness::new(h, 1);

            if lh.call_script(Op::OpenWorld)? != "{}" {
                return Err("OpenWorld failed".to_string());
            }
            lh.call_script(Op::InstallWorldScript {
                world: WorldWire::Client,
                source: PayloadWire::Inline { text: CANARY_JS.to_string() },
                all_frames: true,
            })?;
            lh.pump_until(Duration::from_secs(5), |s| s.main_ready)?;

            // Install non-canary secret/client script while world_open is still false.
            let pre = lh.call_script(Op::InstallWorldScript {
                world: WorldWire::Client,
                source: PayloadWire::Inline {
                    text: "globalThis.__earlySecret = 'leaked'; globalThis.__termurionClient('pre-open');".to_string(),
                },
                all_frames: true,
            })?;
            let parsed: serde_json::Value = serde_json::from_str(&pre).map_err(|e| format!("pre json: {e}"))?;
            if parsed.get("id").and_then(|v| v.as_str()).is_none() {
                return Err(format!("expected script id in {pre}"));
            }

            // Must NOT have evaluated on current document while world_open == false.
            if lh.eval_world(None, "typeof globalThis.__earlySecret")? != "\"undefined\"" {
                return Err("non-canary script evaluated while world_open=false".to_string());
            }

            // Client-world messages while world_open == false must be dropped.
            lh.eval_world(None, "globalThis.__termurionClient('blocked-while-closed')")?;
            let _ = lh.pump_until(Duration::from_millis(200), |_| false);
            if !lh.world_messages.is_empty() {
                return Err(format!("client message leaked while world_open=false: {:?}", lh.world_messages));
            }

            // Open world, then navigate: UserScript runs on document start and message arrives.
            lh.h.send_msg(&ToHelper::Call {
                view: 1,
                token: 0,
                op: Op::SetWorldOpen { open: true },
            })?;
            lh.main_ready = false;
            lh.navigated_ok = false;
            lh.h.send_msg(&ToHelper::Call {
                view: 1,
                token: 0,
                op: Op::Navigate { url },
            })?;
            lh.pump_until(Duration::from_secs(5), |s| s.main_ready && s.navigated_ok)?;
            lh.pump_until(Duration::from_secs(3), |s| {
                s.world_messages.iter().any(|(_, _, p)| p == "pre-open")
            })?;
            if lh.eval_world(None, "globalThis.__earlySecret")? != "\"leaked\"" {
                return Err("installed client script did not run after SetWorldOpen + Navigate".to_string());
            }

            lh.h.send_msg(&ToHelper::Quit)?;
            let code = lh.h.wait_exit(Duration::from_secs(3))?;
            if code != 0 {
                return Err(format!("expected exit 0, got {code}"));
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
        res
    }

    fn test_fetch_subresource_enforces_same_origin_and_cap() -> Result<(), String> {
        let (other_url, stop_o, srv_o) = start_multi_http(|path| match path {
            "/secret" => (200, "text/plain".into(), Vec::new(), b"cross-origin-secret".to_vec()),
            _ => (404, "text/plain".into(), Vec::new(), b"nope".to_vec()),
        })?;
        let secret_url = format!("{other_url}secret");
        let secret_target = secret_url.clone();
        let big_body = vec![b'B'; 32 * 1024];
        let big_clone = big_body.clone();
        let css_body = b"body { color: rgb(1, 2, 3); }\n";
        let (main_url, stop_m, srv_m) = start_multi_http(move |path| match path {
            "/" => (
                200,
                "text/html; charset=utf-8".into(),
                Vec::new(),
                b"<!doctype html><html><head><link rel=\"stylesheet\" href=\"/style.css\"></head><body><p>ok</p></body></html>".to_vec(),
            ),
            "/style.css" => (200, "text/css".into(), Vec::new(), css_body.to_vec()),
            "/big.bin" => (200, "application/octet-stream".into(), Vec::new(), big_clone.clone()),
            "/redir" => (
                302,
                "text/plain".into(),
                vec![("Location".into(), secret_target.clone())],
                Vec::new(),
            ),
            _ => (404, "text/plain".into(), Vec::new(), b"missing".to_vec()),
        })?;

        let res = (|| {
            let h = HelperProc::spawn()?;
            h.handshake()?;
            setup_env_and_view(&h, 1, ViewSetupWire::default())?;
            let mut lh = LiveWorldHarness::new(h, 1);
            lh.drive_setup(&[])?;
            lh.main_ready = false;
            lh.navigated_ok = false;
            lh.h.send_msg(&ToHelper::Call {
                view: 1,
                token: 0,
                op: Op::Navigate { url: main_url.clone() },
            })?;
            lh.pump_until(Duration::from_secs(5), |s| s.main_ready && s.navigated_ok)?;

            // Check trailing semicolon & top-level await expression wrapping in live JSC too.
            if lh.eval_world(None, "1 + 1;")? != "2" {
                return Err("trailing semicolon eval failed".to_string());
            }
            if lh.eval_world(None, "await Promise.resolve(42)")? != "42" {
                return Err("top-level await eval failed".to_string());
            }
            if lh.eval_world(None, "__termurionGate = Object.freeze({keys: []}); typeof __termurionGate")? != "\"object\"" {
                return Err("frozen assignment eval failed".to_string());
            }

            // 1. Same-origin subresource fetch succeeds via HelperToExt::Fetch -> sealed memfd Blob.
            let t_css = lh.tok();
            lh.h.send_msg(&ToHelper::Call {
                view: 1,
                token: t_css,
                op: Op::ReadFrameResource {
                    frame: None,
                    url: format!("{main_url}style.css"),
                    cap: 64 * 1024,
                },
            })?;
            lh.pump_until(Duration::from_secs(5), |s| s.blobs.contains_key(&t_css))?;
            let got_css = lh.blobs.remove(&t_css).unwrap()?;
            if got_css != css_body {
                return Err(format!("subresource mismatch: {got_css:?}"));
            }

            // 2. Oversized subresource is rejected at streaming cap without OOM.
            let t_big = lh.tok();
            lh.h.send_msg(&ToHelper::Call {
                view: 1,
                token: t_big,
                op: Op::ReadFrameResource {
                    frame: None,
                    url: format!("{main_url}big.bin"),
                    cap: 1024,
                },
            })?;
            lh.pump_until(Duration::from_secs(5), |s| s.blobs.contains_key(&t_big))?;
            if lh.blobs.remove(&t_big).unwrap().is_ok() {
                return Err("oversized subresource fetch should fail".to_string());
            }

            // 3. Cross-origin fetch is refused.
            let t_xorig = lh.tok();
            lh.h.send_msg(&ToHelper::Call {
                view: 1,
                token: t_xorig,
                op: Op::ReadFrameResource {
                    frame: None,
                    url: secret_url,
                    cap: 64 * 1024,
                },
            })?;
            lh.pump_until(Duration::from_secs(5), |s| s.blobs.contains_key(&t_xorig))?;
            if lh.blobs.remove(&t_xorig).unwrap().is_ok() {
                return Err("cross-origin fetch should fail".to_string());
            }

            // 4. Cross-origin redirect is refused.
            let t_redir = lh.tok();
            lh.h.send_msg(&ToHelper::Call {
                view: 1,
                token: t_redir,
                op: Op::ReadFrameResource {
                    frame: None,
                    url: format!("{main_url}redir"),
                    cap: 64 * 1024,
                },
            })?;
            lh.pump_until(Duration::from_secs(5), |s| s.blobs.contains_key(&t_redir))?;
            if lh.blobs.remove(&t_redir).unwrap().is_ok() {
                return Err("cross-origin redirect fetch should fail".to_string());
            }

            lh.h.send_msg(&ToHelper::Quit)?;
            let code = lh.h.wait_exit(Duration::from_secs(3))?;
            if code != 0 {
                return Err(format!("expected exit 0, got {code}"));
            }
            Ok(())
        })();
        stop_m.store(true, Ordering::Relaxed);
        stop_o.store(true, Ordering::Relaxed);
        let _ = srv_m.join();
        let _ = srv_o.join();
        res
    }

    fn test_iframe_scheme_and_history_policy() -> Result<(), String> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind: {e}"))?;
        let port = listener.local_addr().map_err(|e| format!("addr: {e}"))?.port();
        let body = "<!doctype html><html><head><title>main</title></head><body><iframe src=\"iterm2-about:history\"></iframe></body></html>";
        let next_body = "<!doctype html><html><head><title>next</title></head><body>next</body></html>";
        let srv = std::thread::spawn(move || {
            for stream in listener.incoming().take(6) {
                if let Ok(mut s) = stream {
                    let mut req = [0u8; 2048];
                    let n = s.read(&mut req).unwrap_or(0);
                    let req_line = String::from_utf8_lossy(&req[..n]);
                    let page = if req_line.starts_with("GET /next ") { next_body } else { body };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        page.len(),
                        page
                    );
                    let _ = s.write_all(resp.as_bytes());
                    let _ = s.flush();
                }
            }
        });

        let mut h = HelperProc::spawn()?;
        h.handshake()?;
        let setup = ViewSetupWire {
            register_schemes: true,
            resource_filters: vec!["iterm2-about:*".to_string()],
            ..Default::default()
        };
        setup_env_and_view(&h, 1, setup)?;
        let main_url = format!("http://127.0.0.1:{port}/");
        h.send_msg(&ToHelper::Call {
            view: 1,
            token: 1,
            op: Op::Navigate { url: main_url.clone() },
        })?;

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut saw_iframe_policy = false;
        let mut iframe_was_subframe = false;
        let mut saw_iframe_scheme_req = false;
        let mut got_nav = false;
        while Instant::now() < deadline {
            let rem = deadline.saturating_duration_since(Instant::now());
            let (msg, _) = h.recv_msg(rem)?;
            h.ack_frame_if_needed(&msg)?;
            match msg {
                FromHelper::Event { view: 1, ev: EventWire::Policy { token, info } } => {
                    let act = if info.target.starts_with(&main_url) {
                        if !info.is_main_frame {
                            return Err("main page policy had is_main_frame=false".to_string());
                        }
                        PolicyActWire::Use
                    } else if info.target.starts_with("iterm2-about:history") {
                        saw_iframe_policy = true;
                        iframe_was_subframe = !info.is_main_frame;
                        PolicyActWire::Ignore
                    } else {
                        PolicyActWire::Ignore
                    };
                    h.send_msg(&ToHelper::Answer {
                        view: 1,
                        token,
                        answer: AnswerWire::Policy { act },
                    })?;
                }
                FromHelper::Event { view: 1, ev: EventWire::Request { token, url, .. } } => {
                    if url.starts_with("iterm2-about:history") {
                        saw_iframe_scheme_req = true;
                    }
                    h.send_msg(&ToHelper::Answer {
                        view: 1,
                        token,
                        answer: AnswerWire::RequestBlock,
                    })?;
                }
                FromHelper::Event { view: 1, ev: EventWire::Navigated { ok: true, .. } } => {
                    got_nav = true;
                }
                _ => {}
            }
            if got_nav && saw_iframe_policy {
                break;
            }
        }
        let settle_until = Instant::now() + Duration::from_millis(200);
        while Instant::now() < settle_until {
            if let Some((msg, _)) = h.try_recv_msg()? {
                h.ack_frame_if_needed(&msg)?;
                if let FromHelper::Event { view: 1, ev: EventWire::Request { token, url, .. } } = msg {
                    if url.starts_with("iterm2-about:history") {
                        saw_iframe_scheme_req = true;
                    }
                    h.send_msg(&ToHelper::Answer {
                        view: 1,
                        token,
                        answer: AnswerWire::RequestBlock,
                    })?;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if !got_nav || !saw_iframe_policy {
            return Err(format!("incomplete test (got_nav={got_nav}, saw_iframe_policy={saw_iframe_policy})"));
        }
        if !iframe_was_subframe {
            return Err("iframe iterm2-about:history policy had is_main_frame=true".to_string());
        }
        if saw_iframe_scheme_req {
            return Err("blocked iframe iterm2-about:history still reached scheme handler".to_string());
        }

        // Verify window.name = "x" + <a target="x"> is NOT misclassified as is_main_frame = false.
        let named_url = format!("http://127.0.0.1:{port}/named");
        h.send_msg(&ToHelper::Call {
            view: 1,
            token: 10,
            op: Op::EvalInPage {
                frame: None,
                script: PayloadWire::Inline {
                    text: format!(
                        "window.name='x';var a=document.createElement('a');a.href='{named_url}';a.target='x';document.body.appendChild(a);a.click();"
                    ),
                },
                await_promise: false,
                allow_unsafe_eval: false,
            },
        })?;
        let deadline_named = Instant::now() + Duration::from_secs(5);
        let mut saw_named_main = false;
        while Instant::now() < deadline_named {
            let rem = deadline_named.saturating_duration_since(Instant::now());
            let (msg, _) = h.recv_msg(rem)?;
            h.ack_frame_if_needed(&msg)?;
            match msg {
                FromHelper::Event { view: 1, ev: EventWire::Policy { token, info } } => {
                    if info.target == named_url {
                        if !info.is_main_frame {
                            return Err("window.name + target='x' navigation had is_main_frame=false".to_string());
                        }
                        saw_named_main = true;
                    }
                    h.send_msg(&ToHelper::Answer {
                        view: 1,
                        token,
                        answer: AnswerWire::Policy { act: PolicyActWire::Ignore },
                    })?;
                    if saw_named_main {
                        break;
                    }
                }
                _ => {}
            }
        }
        if !saw_named_main {
            return Err("window.name + target='x' did not reach Policy".to_string());
        }

        // Now navigate to /next, then GoBack and verify is_history=true and Starting { kind: 1 }.
        let next_url = format!("http://127.0.0.1:{port}/next");
        h.send_msg(&ToHelper::Call {
            view: 1,
            token: 2,
            op: Op::Navigate { url: next_url.clone() },
        })?;
        let deadline_next = Instant::now() + Duration::from_secs(5);
        let mut got_next = false;
        while Instant::now() < deadline_next {
            let rem = deadline_next.saturating_duration_since(Instant::now());
            let (msg, _) = h.recv_msg(rem)?;
            h.ack_frame_if_needed(&msg)?;
            match msg {
                FromHelper::Event { view: 1, ev: EventWire::Policy { token, .. } } => {
                    h.send_msg(&ToHelper::Answer {
                        view: 1,
                        token,
                        answer: AnswerWire::Policy { act: PolicyActWire::Use },
                    })?;
                }
                FromHelper::Event { view: 1, ev: EventWire::Navigated { ok: true, .. } } => {
                    got_next = true;
                    break;
                }
                _ => {}
            }
        }
        if !got_next {
            return Err("navigation to /next did not finish".to_string());
        }

        h.send_msg(&ToHelper::Call { view: 1, token: 3, op: Op::GoBack })?;
        let deadline_back = Instant::now() + Duration::from_secs(5);
        let mut saw_history_policy = false;
        let mut saw_history_starting = false;
        while Instant::now() < deadline_back {
            let rem = deadline_back.saturating_duration_since(Instant::now());
            let (msg, _) = h.recv_msg(rem)?;
            h.ack_frame_if_needed(&msg)?;
            match msg {
                FromHelper::Event { view: 1, ev: EventWire::Policy { token, info } } => {
                    if info.target.starts_with(&main_url) {
                        if !info.is_main_frame {
                            return Err("GoBack policy had is_main_frame=false".to_string());
                        }
                        if info.is_history {
                            saw_history_policy = true;
                        }
                    }
                    h.send_msg(&ToHelper::Answer {
                        view: 1,
                        token,
                        answer: AnswerWire::Policy { act: PolicyActWire::Use },
                    })?;
                }
                FromHelper::Event { view: 1, ev: EventWire::Starting { kind, .. } } => {
                    if kind == 1 {
                        saw_history_starting = true;
                    }
                }
                FromHelper::Event { view: 1, ev: EventWire::Navigated { ok: true, .. } } => {
                    if saw_history_starting {
                        break;
                    }
                }
                _ => {}
            }
        }
        drop(srv);
        if !saw_history_policy || !saw_history_starting {
            return Err(format!(
                "missing history markers on GoBack (policy={saw_history_policy}, starting={saw_history_starting})"
            ));
        }

        h.send_msg(&ToHelper::Quit)?;
        let code = h.wait_exit(Duration::from_secs(3))?;
        if code != 0 {
            return Err(format!("expected exit 0, got {code}"));
        }
        Ok(())
    }

    fn test_private_view_rejected_on_non_ephemeral_env() -> Result<(), String> {
        let mut h = HelperProc::spawn()?;
        h.handshake()?;
        let data_dir = std::env::temp_dir().join(format!("termurion-live-noneph-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data_dir);
        h.send_msg(&ToHelper::CreateEnv {
            env: 1,
            store: StoreWire::Browser,
            data_dir: data_dir.to_str().map(str::to_string),
            ephemeral: false,
            proxy: None,
            scale: 1,
        })?;
        let mut setup = ViewSetupWire::default();
        setup.in_private = true;
        h.send_msg(&ToHelper::CreateView {
            env: 1,
            view: 77,
            setup,
            w: 320,
            h: 240,
        })?;
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut saw_failed = false;
        while Instant::now() < deadline {
            let rem = deadline.saturating_duration_since(Instant::now());
            let (msg, _) = h.recv_msg(rem)?;
            match msg {
                FromHelper::Event { view: 77, ev: EventWire::Failed { .. } } => {
                    saw_failed = true;
                    break;
                }
                FromHelper::Event { view: 77, ev: EventWire::Created } => {
                    let _ = std::fs::remove_dir_all(&data_dir);
                    return Err("private view succeeded on non-ephemeral env".to_string());
                }
                _ => {}
            }
        }
        h.send_msg(&ToHelper::Quit)?;
        let _ = h.wait_exit(Duration::from_secs(3));
        let _ = std::fs::remove_dir_all(&data_dir);
        if !saw_failed {
            return Err("did not receive EventWire::Failed for private view on non-ephemeral env".to_string());
        }
        Ok(())
    }

    /// A cross-origin iframe gets no notification or location and nothing is asked of the app; the
    /// page's own notification runs its click handler once the app reports the click.
    fn test_cross_origin_frame_is_refused_and_click_runs() -> Result<(), String> {
        let frame = "<!doctype html><script>Notification.requestPermission().then(function(r){parent.postMessage('n:'+r+':'+Notification.permission,'*')});navigator.geolocation.getCurrentPosition(function(){parent.postMessage('g:position','*')},function(e){parent.postMessage('g:error'+e.code,'*')});</script>";
        let (cross, stop_c, srv_c) = start_test_http(frame.to_string())?;
        let main = format!("<!doctype html><script>var got=[];addEventListener('message',function(e){{got.push(e.data);got.sort();document.title=got.join(',')}});function ask(){{Notification.requestPermission().then(function(){{var n=new Notification('t');n.onclick=function(){{document.title='clicked'}}}})}}</script><button style=\"display:block;width:320px;height:120px\" onclick=\"ask()\">ask</button><iframe allow=\"geolocation\" src=\"{cross}\"></iframe>");
        let (url, stop_m, srv_m) = start_test_http(main)?;
        let res = (|| {
            let h = HelperProc::spawn()?;
            h.handshake()?;
            // A profile with a folder: an ephemeral WebKit profile refuses requestPermission itself.
            let data_dir = std::env::temp_dir().join(format!("termurion-live-frames-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&data_dir);
            h.send_msg(&ToHelper::CreateEnv { env: 1, store: StoreWire::Browser, data_dir: data_dir.to_str().map(str::to_string), ephemeral: false, proxy: None, scale: 1 })?;
            h.send_msg(&ToHelper::CreateView { env: 1, view: 1, setup: ViewSetupWire { permissions: true, ..Default::default() }, w: 320, h: 240 })?;
            h.send_msg(&ToHelper::Call { view: 1, token: 1, op: Op::Navigate { url } })?;
            let seen = std::cell::RefCell::new(Vec::new());
            // Answers policy questions and returns the first event `want` accepts.
            let next = |h: &HelperProc, stage: &str, want: &mut dyn FnMut(&EventWire) -> Result<bool, String>| -> Result<EventWire, String> {
                let deadline = Instant::now() + Duration::from_secs(10);
                loop {
                    let (msg, _) = h.recv_msg(deadline.saturating_duration_since(Instant::now())).map_err(|e| format!("{stage}: {e}; titles={:?}", seen.borrow()))?;
                    h.ack_frame_if_needed(&msg)?;
                    let FromHelper::Event { view: 1, ev } = msg else { continue };
                    if let EventWire::Title { title } = &ev {
                        seen.borrow_mut().push(title.clone());
                    }
                    if let EventWire::Policy { token, .. } = ev {
                        h.send_msg(&ToHelper::Answer { view: 1, token, answer: AnswerWire::Policy { act: PolicyActWire::Use } })?;
                    } else if want(&ev)? {
                        return Ok(ev);
                    }
                }
            };
            next(&h, "the frame", &mut |ev| match ev {
                EventWire::Permission { kind, uri, .. } => Err(format!("the app was asked: kind={kind} uri={uri}")),
                EventWire::Title { title } if title.contains("g:") => {
                    if title == "g:error1,n:denied:denied" { Ok(true) } else { Err(format!("the frame got {title}")) }
                }
                _ => Ok(false),
            })?;
            // A person's click: WebKit asks for permission only from one.
            for kind in [MouseKindWire::Pressed, MouseKindWire::Released] {
                h.send_msg(&ToHelper::Input { view: 1, ev: InputWire::Mouse { kind, x: 160.0, y: 60.0, button: MouseButtonWire::Left, clicks: 1, mods: 0 } })?;
            }
            // The page's own request still reaches the app.
            let EventWire::Permission { token, .. } = next(&h, "the page asks", &mut |ev| Ok(matches!(ev, EventWire::Permission { kind: 4, .. })))? else { unreachable!() };
            h.send_msg(&ToHelper::Answer { view: 1, token, answer: AnswerWire::Permission { allow: true } })?;
            let EventWire::NotificationShown { token, .. } = next(&h, "the page posts", &mut |ev| Ok(matches!(ev, EventWire::NotificationShown { .. })))? else { unreachable!() };
            h.send_msg(&ToHelper::Call { view: 1, token: 3, op: Op::NotificationReport { report_token: token, report: NoteReportWire::Clicked } })?;
            next(&h, "the click", &mut |ev| Ok(matches!(ev, EventWire::Title { title } if title == "clicked")))?;
            h.send_msg(&ToHelper::Quit)?;
            let _ = std::fs::remove_dir_all(&data_dir);
            Ok(())
        })();
        stop_m.store(true, Ordering::Relaxed);
        stop_c.store(true, Ordering::Relaxed);
        let _ = srv_m.join();
        let _ = srv_c.join();
        res
    }

    /// An about:blank child (and a srcdoc one) made by a cross-origin frame is refused like the
    /// frame itself, and a same-origin frame still asks the app.
    fn test_cross_origin_frame_children_are_refused() -> Result<(), String> {
        let cross = r#"<!doctype html><body style="margin:0"><button style="width:320px;height:120px" onclick="go()">go</button><script>
var out=[];
function report(s){out.push(s);if(out.length===6){out.sort();top.postMessage(out.join(';'),'*')}}
function probe(w,tag){
  report(tag+' perm='+w.Notification.permission);
  w.Notification.requestPermission().then(function(r){report(tag+' asked='+r)});
  new w.Notification('from '+tag);
  w.navigator.geolocation.getCurrentPosition(function(){report(tag+' geo=position')},function(e){report(tag+' geo='+e.code)});
}
function go(){
  var f=document.body.appendChild(document.createElement('iframe'));
  probe(f.contentWindow,'blank');
  var s=document.createElement('iframe');
  s.srcdoc='<script>parent.probe(window,"srcdoc")<\/script>';
  document.body.appendChild(s);
}
</script>"#;
        let (cross_url, stop_c, srv_c) = start_test_http(cross.to_string())?;
        let main = format!(r#"<!doctype html><body style="margin:0"><script>
if(location.search){{
  navigator.geolocation.getCurrentPosition(function(){{}},function(e){{top.postMessage('same geo='+e.code+' perm='+Notification.permission,'*')}});
}}else{{
  addEventListener('message',function(e){{
    document.title=e.data;
    if(e.data.indexOf('same')!==0){{var f=document.createElement('iframe');f.src='?same';document.body.appendChild(f)}}
  }});
  var f=document.createElement('iframe');f.setAttribute('allow','geolocation');f.style.cssText='width:320px;height:200px;border:0';f.src='{cross_url}';
  f.onload=function(){{document.title='loaded'}};document.body.appendChild(f);
}}
</script>"#);
        let (url, stop_m, srv_m) = start_test_http(main)?;
        let res = (|| {
            let h = HelperProc::spawn()?;
            h.handshake()?;
            let data_dir = std::env::temp_dir().join(format!("termurion-live-children-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&data_dir);
            h.send_msg(&ToHelper::CreateEnv { env: 1, store: StoreWire::Browser, data_dir: data_dir.to_str().map(str::to_string), ephemeral: false, proxy: None, scale: 1 })?;
            h.send_msg(&ToHelper::CreateView { env: 1, view: 1, setup: ViewSetupWire { permissions: true, ..Default::default() }, w: 320, h: 240 })?;
            h.send_msg(&ToHelper::Call { view: 1, token: 1, op: Op::Navigate { url: url.clone() } })?;
            let seen = std::cell::RefCell::new(Vec::new());
            let next = |stage: &str, want: &mut dyn FnMut(&EventWire) -> Result<bool, String>| -> Result<EventWire, String> {
                let deadline = Instant::now() + Duration::from_secs(10);
                loop {
                    let (msg, _) = h.recv_msg(deadline.saturating_duration_since(Instant::now())).map_err(|e| format!("{stage}: {e}; titles={:?}", seen.borrow()))?;
                    h.ack_frame_if_needed(&msg)?;
                    let FromHelper::Event { view: 1, ev } = msg else { continue };
                    if let EventWire::Title { title } = &ev {
                        seen.borrow_mut().push(title.clone());
                    }
                    if let EventWire::Policy { token, .. } = ev {
                        h.send_msg(&ToHelper::Answer { view: 1, token, answer: AnswerWire::Policy { act: PolicyActWire::Use } })?;
                    } else if want(&ev)? {
                        return Ok(ev);
                    }
                }
            };
            next("load", &mut |ev| Ok(matches!(ev, EventWire::Title { title } if title == "loaded")))?;
            // A person's click inside the cross-origin frame.
            for kind in [MouseKindWire::Pressed, MouseKindWire::Released] {
                h.send_msg(&ToHelper::Input { view: 1, ev: InputWire::Mouse { kind, x: 160.0, y: 50.0, button: MouseButtonWire::Left, clicks: 1, mods: 0 } })?;
            }
            let want = "blank asked=denied;blank geo=1;blank perm=denied;srcdoc asked=denied;srcdoc geo=1;srcdoc perm=denied";
            next("the children", &mut |ev| match ev {
                EventWire::Permission { kind, uri, .. } => Err(format!("the app was asked: kind={kind} uri={uri}")),
                EventWire::NotificationShown { title, .. } => Err(format!("a notification was shown: {title}")),
                EventWire::Title { title } if title.contains(';') => {
                    if title == want { Ok(true) } else { Err(format!("the children got {title}")) }
                }
                _ => Ok(false),
            })?;
            let EventWire::Permission { token, .. } = next("the same-origin frame", &mut |ev| Ok(matches!(ev, EventWire::Permission { kind: 3, .. })))? else { unreachable!() };
            h.send_msg(&ToHelper::Answer { view: 1, token, answer: AnswerWire::Permission { allow: false } })?;
            next("its answer", &mut |ev| Ok(matches!(ev, EventWire::Title { title } if title == "same geo=1 perm=default")))?;
            h.send_msg(&ToHelper::Quit)?;
            let _ = std::fs::remove_dir_all(&data_dir);
            Ok(())
        })();
        stop_m.store(true, Ordering::Relaxed);
        stop_c.store(true, Ordering::Relaxed);
        let _ = srv_m.join();
        let _ = srv_c.join();
        res
    }

    pub fn run() -> i32 {
        if std::env::var_os("DISPLAY").is_none() {
            println!("FAIL web_gtk::live: DISPLAY is not set (run under xvfb-run)");
            return 1;
        }
        if let Err(why) = stage_extension_so() {
            println!("FAIL web_gtk::live: {why}");
            return 1;
        }
        let tests: [(&str, fn() -> Result<(), String>); 35] = [
            ("web_gtk::live::hello_and_quit", test_hello_and_quit),
            ("web_gtk::live::helper_reaches_a_display_that_needs_a_cookie", test_helper_reaches_a_display_that_needs_a_cookie),
            ("web_gtk::live::keys_reach_the_page_down_and_up", test_keys_reach_the_page_down_and_up),
            ("web_gtk::live::cross_origin_frame_children_are_refused", test_cross_origin_frame_children_are_refused),
            ("web_gtk::live::cross_origin_frame_is_refused_and_click_runs", test_cross_origin_frame_is_refused_and_click_runs),
            ("web_gtk::live::renders_a_red_page", test_renders_a_red_page),
            ("web_gtk::live::eof_quits", test_eof_quits),
            ("web_gtk::live::malformed_packet_quits_without_crash", test_malformed_packet_quits_without_crash),
            ("web_gtk::live::clicks_reach_the_page", test_clicks_reach_the_page),
            ("web_gtk::live::navigation_waits_for_the_app_verdict", test_navigation_waits_for_the_app_verdict),
            ("web_gtk::live::policy_decisions_are_answered_on_view_close", test_policy_decisions_are_answered_on_view_close),
            ("web_gtk::live::scheme_request_from_web_page_is_blocked", test_scheme_request_from_web_page_is_blocked),
            ("web_gtk::live::scheme_body_over_48k_comes_by_memfd", test_scheme_body_over_48k_comes_by_memfd),
            ("web_gtk::live::basic_auth_round_trip", test_basic_auth_round_trip),
            ("web_gtk::live::camera_request_waits_for_the_app", test_camera_request_waits_for_the_app),
            ("web_gtk::live::mute_silences_media", test_mute_silences_media),
            ("web_gtk::live::web_process_crash_is_reported", test_web_process_crash_is_reported),
            ("web_gtk::live::iframe_navigation_does_not_stick_loading", test_iframe_navigation_does_not_stick_loading),
            ("web_gtk::live::download_waits_for_a_destination", test_download_waits_for_a_destination),
            ("web_gtk::live::capture_returns_png_of_the_page", test_capture_returns_png_of_the_page),
            ("web_gtk::live::print_produces_a_pdf_blob", test_print_produces_a_pdf_blob),
            ("web_gtk::live::adblock_rule_blocks_a_request", test_adblock_rule_blocks_a_request),
            ("web_gtk::live::clear_data_removes_cookies", test_clear_data_removes_cookies),
            ("web_gtk::live::extensions_report_the_linux_notice", test_extensions_report_the_linux_notice),
            ("web_gtk::live::page_cannot_reach_client_world", test_page_cannot_reach_client_world),
            ("web_gtk::live::page_message_is_never_a_world_message", test_page_message_is_never_a_world_message),
            ("web_gtk::live::frame_message_carries_its_own_origin", test_frame_message_carries_its_own_origin),
            ("web_gtk::live::eval_reaches_a_cross_origin_frame", test_eval_reaches_a_cross_origin_frame),
            ("web_gtk::live::isolation_check_reaches_ready", test_isolation_check_reaches_ready),
            ("web_gtk::live::view_source_reads_main_document", test_view_source_reads_main_document),
            ("web_gtk::live::dynamic_iframe_removal_triggers_frame_gone", test_dynamic_iframe_removal_triggers_frame_gone),
            ("web_gtk::live::world_open_false_blocks_non_canary_install_and_messages", test_world_open_false_blocks_non_canary_install_and_messages),
            ("web_gtk::live::fetch_subresource_enforces_same_origin_and_cap", test_fetch_subresource_enforces_same_origin_and_cap),
            ("web_gtk::live::iframe_scheme_and_history_policy", test_iframe_scheme_and_history_policy),
            ("web_gtk::live::private_view_rejected_on_non_ephemeral_env", test_private_view_rejected_on_non_ephemeral_env),
        ];
        let mut failed = 0;
        for (name, f) in tests {
            match f() {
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
