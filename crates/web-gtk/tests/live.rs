#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
fn main() {
    std::process::exit(linux::run());
}

#[cfg(target_os = "linux")]
mod linux {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::os::fd::{AsFd, AsRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use termurion_web_ipc::{
        AnswerWire, BytesWire, DecodeError, EventWire, FromHelper, InputWire, MAX_PACKET, MouseButtonWire,
        MouseKindWire, Op, PROTO, PayloadWire, PolicyActWire, RecvError, StoreWire, ToHelper, ViewSetupWire,
        check_hello, decode_from_helper, encode_to_helper, map_frame, map_ro, memfd_unsealed, pair, recv,
        seal_ro, send,
    };

    const HELPER_BIN: &str = env!("CARGO_BIN_EXE_termurion-web-gtk");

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
            let (parent_end, child_end) = pair().map_err(|e| format!("pair: {e}"))?;
            let child_raw = child_end.as_raw_fd();
            let mut cmd = Command::new(HELPER_BIN);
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

    pub fn run() -> i32 {
        if std::env::var_os("DISPLAY").is_none() {
            println!("FAIL web_gtk::live: DISPLAY is not set (run under xvfb-run)");
            return 1;
        }
        let tests: [(&str, fn() -> Result<(), String>); 20] = [
            ("web_gtk::live::hello_and_quit", test_hello_and_quit),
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
