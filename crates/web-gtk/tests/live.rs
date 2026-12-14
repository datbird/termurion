#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
fn main() {
    std::process::exit(linux::run());
}

#[cfg(target_os = "linux")]
mod linux {
    use std::os::fd::{AsFd, AsRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    use termurion_web_ipc::{
        DecodeError, FromHelper, InputWire, MAX_PACKET, MouseButtonWire, MouseKindWire, Op, PROTO, RecvError,
        StoreWire, ToHelper, ViewSetupWire, check_hello, decode_from_helper, encode_to_helper, map_frame, pair,
        recv, send,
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
            let (parent_end, child_end) = pair().map_err(|e| format!("pair: {e}"))?;
            let child_raw = child_end.as_raw_fd();
            let mut cmd = Command::new(HELPER_BIN);
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::inherit());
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
            let sock = self.sock.as_ref().ok_or("socket closed")?;
            let bytes = encode_to_helper(msg).map_err(|e| format!("encode: {e}"))?;
            send(sock.as_fd(), &bytes, &[]).map_err(|e| format!("send: {e}"))
        }

        fn recv_msg(&self, timeout: Duration) -> Result<(FromHelper, Vec<OwnedFd>), String> {
            let sock = self.sock.as_ref().ok_or("socket closed")?;
            let start = Instant::now();
            let mut buf = [0u8; MAX_PACKET];
            loop {
                match recv(sock.as_fd(), &mut buf) {
                    Ok(Some((len, fds))) => {
                        let msg = decode_from_helper(&buf[..len]).map_err(|e: DecodeError| format!("decode: {e}"))?;
                        return Ok((msg, fds));
                    }
                    Ok(None) => {
                        if start.elapsed() >= timeout {
                            return Err("recv timed out".to_string());
                        }
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(RecvError::Closed) => return Err("helper closed socket".to_string()),
                    Err(e) => return Err(format!("recv error: {e}")),
                }
            }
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
            if let FromHelper::Frame { view: 1, buf, w, h: fh, stride, .. } = msg {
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

    pub fn run() -> i32 {
        if std::env::var_os("DISPLAY").is_none() {
            println!("FAIL web_gtk::live: DISPLAY is not set (run under xvfb-run)");
            return 1;
        }
        let tests: [(&str, fn() -> Result<(), String>); 5] = [
            ("web_gtk::live::hello_and_quit", test_hello_and_quit),
            ("web_gtk::live::renders_a_red_page", test_renders_a_red_page),
            ("web_gtk::live::eof_quits", test_eof_quits),
            ("web_gtk::live::malformed_packet_quits_without_crash", test_malformed_packet_quits_without_crash),
            ("web_gtk::live::clicks_reach_the_page", test_clicks_reach_the_page),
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
