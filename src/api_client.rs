//! The hook's minimal blocking Python API client (milestone 12f): tungstenite's client
//! handshake and prost, nothing else. A cookie is a secret: no header, request or error here
//! ever carries one into a message.

/// What `cc-status` reports as its library (`x-iterm2-library-version`, name and version).
pub const LIBRARY_VERSION: &str = "cc-status 1.0";

/// The request headers beyond the standard WebSocket ones. A cookie or key is sent only when
/// given; `disable-auth-ui` is always sent so a hook never raises a dialog.
pub fn request_headers(host: &str, cookie: Option<&str>, key: Option<&str>, advisory: &str) -> Vec<(String, String)> {
    let h = |k: &str, v: &str| (k.to_string(), v.to_string());
    let mut out = vec![
        h("Sec-WebSocket-Protocol", crate::api_proto::SUBPROTOCOL),
        h("Origin", &format!("http://{host}")),
        h("x-iterm2-library-version", LIBRARY_VERSION),
        h("x-iterm2-advisory-name", advisory),
        h("x-iterm2-disable-auth-ui", "true"),
    ];
    if let Some(c) = cookie {
        out.push(h("x-iterm2-cookie", c));
    }
    if let Some(k) = key {
        out.push(h("x-iterm2-key", k));
    }
    out
}

/// A connected client: one request in flight at a time, each answered within the timeout.
pub struct Client {
    ws: tungstenite::WebSocket<crate::platform::ipc::ApiStream>,
    timeout: std::time::Duration,
    next_id: i64,
}

/// Resolves the suite TCP API port from `env_port` (`TERMURION_API_PORT`) first, or reads
/// `<local_dir>/api-port` through `localfs` (refusing symlinks and reparse points). Never falls
/// back to the default port `1912`.
pub fn resolve_suite_port_in(local_dir: &std::path::Path, env_port: Option<u16>) -> Result<u16, String> {
    use std::io::Read;
    if let Some(p) = env_port.filter(|&p| p > 0) {
        return Ok(p);
    }
    let dir = crate::localfs::LocalPath::judge(local_dir).ok_or_else(|| "the suite API port folder is not local".to_string())?;
    let unfollowed = dir.unfollowed(crate::suite::API_PORT_FILE).ok_or_else(|| "the suite API port path is invalid".to_string())?;
    let file = crate::localfs::open_unfollowed(&unfollowed, |o| {
        o.read(true);
    })
    .map_err(|e| format!("could not read suite API port: {e}"))?;
    let st = crate::localfs::file_stat(&file).map_err(|e| format!("could not stat suite API port: {e}"))?;
    if !st.is_file || st.is_reparse || st.len > 64 {
        return Err("suite API port file is not a plain file".to_string());
    }
    let mut text = String::new();
    file.take(65).read_to_string(&mut text).map_err(|e| format!("could not read suite API port: {e}"))?;
    crate::suite::parse_port_str(&text).ok_or_else(|| "suite API port file is invalid".to_string())
}

/// Resolves the active suite's TCP API port from `TERMURION_API_PORT` or `<local_dir()>/api-port`.
pub fn resolve_suite_port() -> Result<u16, String> {
    resolve_suite_port_in(&crate::platform::paths::local_dir(), crate::suite::env_port())
}

enum ConnectErr {
    Refused,
    Other(String),
}

impl ConnectErr {
    fn into_message(self) -> String {
        match self {
            ConnectErr::Refused => "Termurion did not accept the connection".to_string(),
            ConnectErr::Other(e) => e,
        }
    }
}

impl Client {
    /// Connects over the platform's private Unix socket when available, falling back to 127.0.0.1
    /// then [::1] on the API port only when the Unix socket is absent or refused (`ENOENT` /
    /// `ECONNREFUSED`). A single deadline bounds the full fallback sequence, and any post-connect
    /// refusal or timeout returns immediately without falling back.
    pub fn connect(cookie: Option<&str>, key: Option<&str>, advisory: &str, timeout: std::time::Duration) -> Result<Client, String> {
        Self::connect_target(cookie, key, advisory, timeout, false).map(|(c, _)| c)
    }

    /// Like `connect`, but retries once without cookie/key if the server refuses a presented cookie.
    /// Returns `(client, refused_cookie)`.
    pub fn connect_retrying_cookie(cookie: Option<&str>, key: Option<&str>, advisory: &str, timeout: std::time::Duration) -> Result<(Client, bool), String> {
        Self::connect_target(cookie, key, advisory, timeout, true)
    }

    fn connect_target(cookie: Option<&str>, key: Option<&str>, advisory: &str, timeout: std::time::Duration, retry_refused_cookie: bool) -> Result<(Client, bool), String> {
        let unix = crate::platform::ipc::api_socket_path();
        Self::connect_target_with(unix.as_deref(), crate::suite::active().is_some(), &resolve_suite_port, cookie, key, advisory, timeout, retry_refused_cookie)
    }

    /// Tries the Unix socket first (including cookie retry when enabled) and resolves TCP only when
    /// no Unix socket exists, sharing a single deadline across initial and retry attempts.
    fn connect_target_with(
        unix: Option<&std::path::Path>,
        suite_active: bool,
        resolve_port: &dyn Fn() -> Result<u16, String>,
        cookie: Option<&str>,
        key: Option<&str>,
        advisory: &str,
        timeout: std::time::Duration,
        retry_refused_cookie: bool,
    ) -> Result<(Client, bool), String> {
        use crate::platform::ipc::UnixConnectError;
        use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};

        let deadline = std::time::Instant::now() + timeout;
        let try_once = |c: Option<&str>, k: Option<&str>| -> Result<Client, ConnectErr> {
            let mut last_err: Option<String> = None;
            if let Some(sock) = unix {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                if left.is_zero() {
                    return Err(ConnectErr::Other("timed out".to_string()));
                }
                match crate::platform::ipc::connect_api_unix(sock, left) {
                    Ok(stream) => return Self::handshake_with_deadline_inner(stream, "ws://localhost/", c, k, advisory, timeout, deadline),
                    Err(UnixConnectError::Absent(e)) => last_err = Some(e),
                    Err(UnixConnectError::Failed(e)) => return Err(ConnectErr::Other(e)),
                }
            }
            let port = if suite_active {
                resolve_port().map_err(ConnectErr::Other)?
            } else {
                crate::api_http::PORT
            };
            let addrs = [SocketAddr::from((Ipv4Addr::LOCALHOST, port)), SocketAddr::from((Ipv6Addr::LOCALHOST, port))];
            Self::connect_tcp_inner(&addrs, c, k, advisory, timeout, deadline, last_err)
        };
        match try_once(cookie, key) {
            Ok(c) => Ok((c, false)),
            Err(ConnectErr::Refused) if retry_refused_cookie && cookie.is_some() => {
                let c = try_once(None, None).map_err(ConnectErr::into_message)?;
                Ok((c, true))
            }
            Err(e) => Err(e.into_message()),
        }
    }

    pub fn connect_with(
        unix_path: Option<&std::path::Path>,
        tcp_addrs: &[std::net::SocketAddr],
        cookie: Option<&str>,
        key: Option<&str>,
        advisory: &str,
        timeout: std::time::Duration,
    ) -> Result<Client, String> {
        let deadline = std::time::Instant::now() + timeout;
        Self::connect_with_inner_deadline(unix_path, tcp_addrs, cookie, key, advisory, timeout, deadline).map_err(ConnectErr::into_message)
    }

    fn connect_with_inner_deadline(
        unix_path: Option<&std::path::Path>,
        tcp_addrs: &[std::net::SocketAddr],
        cookie: Option<&str>,
        key: Option<&str>,
        advisory: &str,
        timeout: std::time::Duration,
        deadline: std::time::Instant,
    ) -> Result<Client, ConnectErr> {
        use crate::platform::ipc::UnixConnectError;
        let mut last_err: Option<String> = None;
        if let Some(sock) = unix_path {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Err(ConnectErr::Other("timed out".to_string()));
            }
            match crate::platform::ipc::connect_api_unix(sock, left) {
                Ok(stream) => return Self::handshake_with_deadline_inner(stream, "ws://localhost/", cookie, key, advisory, timeout, deadline),
                Err(UnixConnectError::Absent(e)) => last_err = Some(e),
                Err(UnixConnectError::Failed(e)) => return Err(ConnectErr::Other(e)),
            }
        }
        Self::connect_tcp_inner(tcp_addrs, cookie, key, advisory, timeout, deadline, last_err)
    }

    fn connect_tcp_inner(
        tcp_addrs: &[std::net::SocketAddr],
        cookie: Option<&str>,
        key: Option<&str>,
        advisory: &str,
        timeout: std::time::Duration,
        deadline: std::time::Instant,
        mut last_err: Option<String>,
    ) -> Result<Client, ConnectErr> {
        for &addr in tcp_addrs {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Err(ConnectErr::Other(last_err.unwrap_or_else(|| "timed out".to_string())));
            }
            match std::net::TcpStream::connect_timeout(&addr, left) {
                Ok(stream) => {
                    return Self::handshake_with_deadline_inner(
                        crate::platform::ipc::ApiStream::from(stream),
                        &format!("ws://{addr}/"),
                        cookie,
                        key,
                        advisory,
                        timeout,
                        deadline,
                    );
                }
                Err(e) => last_err = Some(format!("could not connect: {e}")),
            }
        }
        Err(ConnectErr::Other(last_err.unwrap_or_else(|| "could not connect".to_string())))
    }

    pub fn connect_unix(path: &std::path::Path, cookie: Option<&str>, key: Option<&str>, advisory: &str, timeout: std::time::Duration) -> Result<Client, String> {
        let deadline = std::time::Instant::now() + timeout;
        let stream = crate::platform::ipc::connect_api_unix(path, timeout).map_err(crate::platform::ipc::UnixConnectError::into_message)?;
        Self::handshake_with_deadline(stream, "ws://localhost/", cookie, key, advisory, timeout, deadline)
    }

    /// Connects with `cookie`/`key`, retrying once without cookie/key if the server refuses a presented cookie.
    /// Returns `(client, drop_env_cookie)`, sharing one `timeout` deadline across both attempts.
    pub fn connect_retrying_refused_cookie(
        unix_path: Option<&std::path::Path>,
        tcp_addrs: &[std::net::SocketAddr],
        cookie: Option<&str>,
        key: Option<&str>,
        advisory: &str,
        timeout: std::time::Duration,
    ) -> Result<(Client, bool), String> {
        let deadline = std::time::Instant::now() + timeout;
        match Self::connect_with_inner_deadline(unix_path, tcp_addrs, cookie, key, advisory, timeout, deadline) {
            Ok(c) => Ok((c, false)),
            Err(ConnectErr::Refused) if cookie.is_some() => {
                let c = Self::connect_with_inner_deadline(unix_path, tcp_addrs, None, None, advisory, timeout, deadline)
                    .map_err(ConnectErr::into_message)?;
                Ok((c, true))
            }
            Err(e) => Err(e.into_message()),
        }
    }

    pub fn connect_to(addr: std::net::SocketAddr, cookie: Option<&str>, key: Option<&str>, advisory: &str, timeout: std::time::Duration) -> Result<Client, String> {
        let deadline = std::time::Instant::now() + timeout;
        let stream = std::net::TcpStream::connect_timeout(&addr, timeout).map_err(|e| format!("could not connect: {e}"))?;
        Self::handshake_with_deadline(crate::platform::ipc::ApiStream::from(stream), &format!("ws://{addr}/"), cookie, key, advisory, timeout, deadline)
    }

    fn handshake_with_deadline(
        stream: crate::platform::ipc::ApiStream,
        url: &str,
        cookie: Option<&str>,
        key: Option<&str>,
        advisory: &str,
        timeout: std::time::Duration,
        deadline: std::time::Instant,
    ) -> Result<Client, String> {
        Self::handshake_with_deadline_inner(stream, url, cookie, key, advisory, timeout, deadline).map_err(ConnectErr::into_message)
    }

    fn handshake_with_deadline_inner(
        stream: crate::platform::ipc::ApiStream,
        url: &str,
        cookie: Option<&str>,
        key: Option<&str>,
        advisory: &str,
        timeout: std::time::Duration,
        deadline: std::time::Instant,
    ) -> Result<Client, ConnectErr> {
        use tungstenite::client::IntoClientRequest;
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return Err(ConnectErr::Other("timed out".to_string()));
        }
        stream.set_read_timeout(Some(left)).map_err(|e| ConnectErr::Other(e.to_string()))?;
        stream.set_write_timeout(Some(left)).map_err(|e| ConnectErr::Other(e.to_string()))?;
        let mut req = url.into_client_request().map_err(|e| ConnectErr::Other(e.to_string()))?;
        for (k, v) in request_headers("localhost", cookie, key, advisory) {
            let name = tungstenite::http::HeaderName::from_bytes(k.as_bytes()).map_err(|e| ConnectErr::Other(e.to_string()))?;
            let mut value = tungstenite::http::HeaderValue::from_str(&v).map_err(|_| ConnectErr::Other("a header value is not valid".to_string()))?;
            if k == "x-iterm2-cookie" || k == "x-iterm2-key" {
                value.set_sensitive(true);
            }
            req.headers_mut().insert(name, value);
        }
        // The server answers the upgrade only after the app's verdict; the read timeout bounds that wait.
        match tungstenite::client::client(req, stream) {
            Ok((ws, _)) => Ok(Client { ws, timeout, next_id: 1 }),
            Err(tungstenite::HandshakeError::Failure(tungstenite::Error::Http(resp)))
                if resp.status() == tungstenite::http::StatusCode::UNAUTHORIZED =>
            {
                Err(ConnectErr::Refused)
            }
            Err(_) => Err(ConnectErr::Other("Termurion did not accept the connection".to_string())),
        }
    }
}

impl Client {
    /// Sends one request and waits for the answer that carries its id, within the timeout.
    pub(crate) fn round_trip(&mut self, request: crate::api_proto::pb::client_originated_message::Submessage) -> Result<crate::api_proto::pb::server_originated_message::Submessage, String> {
        use crate::api_proto::pb;
        let id = self.next_id;
        self.next_id += 1;
        let m = pb::ClientOriginatedMessage { id: Some(id), submessage: Some(request) };
        self.ws.send(tungstenite::Message::binary(prost::Message::encode_to_vec(&m))).map_err(|e| e.to_string())?;
        let deadline = std::time::Instant::now() + self.timeout;
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Err("timed out".to_string());
            }
            self.ws.get_ref().set_read_timeout(Some(left)).map_err(|e| e.to_string())?;
            match self.ws.read().map_err(|e| e.to_string())? {
                tungstenite::Message::Binary(b) => {
                    let Ok(r) = <pb::ServerOriginatedMessage as prost::Message>::decode(&b[..]) else { continue };
                    if r.id != Some(id) {
                        continue;
                    }
                    return match r.submessage {
                        Some(pb::server_originated_message::Submessage::Error(e)) => Err(e),
                        Some(other) => Ok(other),
                        None => Err("unexpected answer".to_string()),
                    };
                }
                tungstenite::Message::Close(_) => return Err("closed".to_string()),
                _ => {}
            }
        }
    }

    /// An invocation in a session's context, or the app's when `session` is None. The error says
    /// whether the function failed (`Ok(Err)`) or the exchange did (`Err`).
    pub(crate) fn invoke_in(&mut self, session: Option<&str>, invocation: &str) -> Result<Result<serde_json::Value, String>, String> {
        use crate::api_proto::pb;
        use pb::client_originated_message::Submessage as Req;
        use pb::server_originated_message::Submessage as Resp;
        let context = match session {
            Some(s) => pb::invoke_function_request::Context::Session(pb::invoke_function_request::Session { session_id: Some(s.to_string()) }),
            None => pb::invoke_function_request::Context::App(pb::invoke_function_request::App {}),
        };
        let request = pb::InvokeFunctionRequest { invocation: Some(invocation.to_string()), timeout: Some(self.timeout.as_secs_f64()), context: Some(context) };
        match self.round_trip(Req::InvokeFunctionRequest(request))? {
            Resp::InvokeFunctionResponse(f) => Ok(answer(f)),
            _ => Err("unexpected answer".to_string()),
        }
    }
}

impl crate::cc_status::Api for Client {
    fn invoke(&mut self, session: &str, invocation: &str) -> Result<serde_json::Value, String> {
        self.invoke_in(Some(session), invocation)?
    }
}

/// An invocation's answer: its JSON result, or the reason it failed.
fn answer(f: crate::api_proto::pb::InvokeFunctionResponse) -> Result<serde_json::Value, String> {
    use crate::api_proto::pb::invoke_function_response::{Disposition, Status};
    match f.disposition {
        Some(Disposition::Success(s)) => Ok(s.json_result.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or(serde_json::Value::Null)),
        Some(Disposition::Error(e)) => Err(e.error_reason.unwrap_or_else(|| Status::try_from(e.status.unwrap_or(0)).map_or("failed".to_string(), |s| s.as_str_name().to_lowercase()))),
        None => Err("no answer".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api_proto::pb;
    use crate::api_server::{Event, Server};
    use crate::cc_status::Api;
    use prost::Message as _;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    fn server() -> Server {
        Server::start(0, Arc::new(|_, _| Ok(1)), Arc::new(|c: &str| c == "c"), Arc::new(|| {})).unwrap()
    }

    fn next(s: &Server) -> Event {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(e) = s.try_event() {
                return e;
            }
            assert!(Instant::now() < end, "no event");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Plays the app: allows a connection that came with the known cookie.
    fn allow_known(s: &Server) {
        match next(s) {
            Event::Pending(p) => s.verdict(p.conn, p.upgrade.preauthorized),
            e => panic!("{e:?}"),
        }
    }

    fn reply(s: &Server, conn: u64, id: Option<i64>, d: pb::invoke_function_response::Disposition) {
        let m = pb::ServerOriginatedMessage { id, submessage: Some(pb::server_originated_message::Submessage::InvokeFunctionResponse(pb::InvokeFunctionResponse { disposition: Some(d) })) };
        s.respond(conn, m.encode_to_vec());
    }

    #[test]
    fn client_reaches_the_server() {
        use pb::invoke_function_response::{Disposition, Error, Status, Success};
        let s = server();
        let addr = s.addrs()[0];
        let t = Duration::from_secs(5);
        // A known cookie connects; the request names the session and the text.
        let h = std::thread::spawn(move || {
            let mut c = Client::connect_to(addr, Some("c"), None, "cc-status", t)?;
            let a = c.invoke("42", "iterm2.set_status(status: \"idle\")");
            let b = c.invoke("42", "iterm2.bad()");
            Ok::<_, String>((a, b))
        });
        allow_known(&s);
        let mut answered = 0;
        while answered < 2 {
            match next(&s) {
                Event::Message { conn, bytes } => {
                    let req = pb::ClientOriginatedMessage::decode(&bytes[..]).unwrap();
                    let Some(pb::client_originated_message::Submessage::InvokeFunctionRequest(r)) = req.submessage else { panic!("{req:?}") };
                    let Some(pb::invoke_function_request::Context::Session(c)) = &r.context else { panic!("{r:?}") };
                    assert_eq!(c.session_id.as_deref(), Some("42"));
                    answered += 1;
                    if answered == 1 {
                        assert_eq!(r.invocation.as_deref(), Some("iterm2.set_status(status: \"idle\")"));
                        reply(&s, conn, req.id, Disposition::Success(Success { json_result: Some("{}".into()) }));
                    } else {
                        reply(&s, conn, req.id, Disposition::Error(Error { status: Some(Status::Failed as i32), error_reason: Some("nope".into()) }));
                    }
                }
                Event::Closed { .. } => {}
                e => panic!("{e:?}"),
            }
        }
        let (a, b) = h.join().unwrap().unwrap();
        assert_eq!(a.unwrap(), serde_json::json!({}));
        assert_eq!(b.unwrap_err(), "nope");
        // No cookie: the app refuses (it applies disable-auth-ui), and the client fails within its timeout.
        let h = std::thread::spawn(move || Client::connect_to(addr, None, None, "cc-status", Duration::from_secs(3)).map(|_| ()));
        loop {
            match next(&s) {
                Event::Pending(p) => break s.verdict(p.conn, false),
                Event::Closed { .. } => {}
                e => panic!("{e:?}"),
            }
        }
        let started = Instant::now();
        assert!(h.join().unwrap().is_err());
        assert!(started.elapsed() < Duration::from_secs(4));
    }

    #[cfg(unix)]
    #[test]
    fn client_connects_over_unix_socket() {
        let td = crate::test_tmp::TempDir::new("client-unix");
        let sock = td.path().join("app").join("priv").join("api.sock");
        assert!(Client::connect_unix(&sock, Some("c"), None, "cc-status", Duration::from_millis(200)).is_err());

        let s = Server::start_with_unix(0, Some(sock.clone()), Arc::new(|_, _| Ok(1)), Arc::new(|c: &str| c == "c"), Arc::new(|| {})).unwrap();
        let t = Duration::from_secs(5);
        let sock_c = sock.clone();
        let h = std::thread::spawn(move || {
            let mut c = Client::connect_unix(&sock_c, Some("c"), None, "cc-status", t)?;
            c.invoke("7", "iterm2.set_status(status: \"working\")")
        });
        allow_known(&s);
        match next(&s) {
            Event::Message { conn, bytes } => {
                let req = pb::ClientOriginatedMessage::decode(&bytes[..]).unwrap();
                reply(
                    &s,
                    conn,
                    req.id,
                    pb::invoke_function_response::Disposition::Success(pb::invoke_function_response::Success { json_result: Some("{}".into()) }),
                );
            }
            e => panic!("{e:?}"),
        }
        assert_eq!(h.join().unwrap().unwrap(), serde_json::json!({}));
        s.stop();
        assert!(!sock.exists());
    }

    #[cfg(unix)]
    #[test]
    fn unix_refusal_does_not_fall_back_to_tcp() {
        let td = crate::test_tmp::TempDir::new("cnf");
        let sock = td.path().join("app").join("priv").join("api.sock");
        let missing = td.path().join("app").join("priv").join("missing.sock");

        let unix_server = Server::start_with_unix(0, Some(sock.clone()), Arc::new(|_, _| Ok(1)), Arc::new(|c: &str| c == "c"), Arc::new(|| {})).unwrap();
        let tcp_fallback = server();
        let fallback_addr = tcp_fallback.addrs()[0];

        // A live Unix socket that denies auth (401) must fail immediately and never touch the TCP fallback.
        let sock_c = sock.clone();
        let h = std::thread::spawn(move || Client::connect_with(Some(&sock_c), &[fallback_addr], None, None, "cc-status", Duration::from_secs(3)).map(|_| ()));
        match next(&unix_server) {
            Event::Pending(p) => unix_server.verdict(p.conn, false),
            e => panic!("expected Pending on unix_server, got {e:?}"),
        }
        assert!(h.join().unwrap().is_err(), "Unix 401 refusal must fail");
        std::thread::sleep(Duration::from_millis(100));
        assert!(tcp_fallback.try_event().is_none(), "TCP fallback must not be contacted after Unix socket refusal");

        // When the Unix socket is absent, fallback to TCP succeeds within the shared deadline.
        let h = std::thread::spawn(move || Client::connect_with(Some(&missing), &[fallback_addr], Some("c"), None, "cc-status", Duration::from_secs(3)).map(|_| ()));
        allow_known(&tcp_fallback);
        assert!(h.join().unwrap().is_ok());

        unix_server.stop();
        tcp_fallback.stop();
    }

    #[test]
    fn resolve_suite_port_reads_file_prefers_env_and_refuses_missing_or_links() {
        let td = crate::test_tmp::TempDir::new("suite-port");
        let port_path = td.path().join(crate::suite::API_PORT_FILE);
        // Never falls back to 1912 when missing.
        assert!(resolve_suite_port_in(td.path(), None).is_err());
        // Env port wins when valid.
        assert_eq!(resolve_suite_port_in(td.path(), Some(45678)).unwrap(), 45678);
        // Reads plain file when env is absent.
        std::fs::write(&port_path, "51234\n").unwrap();
        assert_eq!(resolve_suite_port_in(td.path(), None).unwrap(), 51234);
        // Refuses invalid port content.
        std::fs::write(&port_path, "0\n").unwrap();
        assert!(resolve_suite_port_in(td.path(), None).is_err());
        // Refuses symlinks on Unix.
        #[cfg(unix)]
        {
            let real = td.path().join("real-port");
            std::fs::write(&real, "51235\n").unwrap();
            let _ = std::fs::remove_file(&port_path);
            std::os::unix::fs::symlink(&real, &port_path).unwrap();
            assert!(resolve_suite_port_in(td.path(), None).is_err());
        }
    }

    #[test]
    fn it2_retries_without_a_refused_cookie() {
        let s = server();
        let addr = s.addrs()[0];

        // 1. Stale cookie is refused on first attempt -> retries without cookie and connects.
        let h = std::thread::spawn(move || Client::connect_retrying_refused_cookie(None, &[addr], Some("stale"), Some("k"), "it2", Duration::from_secs(3)));
        match next(&s) {
            Event::Pending(p) => {
                assert_eq!(p.upgrade.key, "k");
                s.verdict(p.conn, false);
            }
            e => panic!("expected first Pending, got {e:?}"),
        }
        match next(&s) {
            Event::Pending(p) => {
                assert_eq!(p.upgrade.cookie, None, "retry must omit the refused cookie");
                assert_ne!(p.upgrade.key, "k", "retry must omit the refused key");
                s.verdict(p.conn, true);
            }
            e => panic!("expected retry Pending, got {e:?}"),
        }
        let (_client, dropped) = h.join().unwrap().unwrap();
        assert!(dropped, "caller learns the env cookie was refused");

        // 2. Refusal when no cookie was presented must NOT retry.
        let h2 = std::thread::spawn(move || Client::connect_retrying_refused_cookie(None, &[addr], None, None, "it2", Duration::from_secs(3)).map(|_| ()));
        match next(&s) {
            Event::Pending(p) => s.verdict(p.conn, false),
            e => panic!("expected Pending, got {e:?}"),
        }
        assert!(h2.join().unwrap().is_err());
        std::thread::sleep(Duration::from_millis(80));
        assert!(s.try_event().is_none(), "must not retry when no cookie was sent");

        // 3. Initial attempt and retry share one deadline budget (never 2x timeout).
        let h3 = std::thread::spawn(move || Client::connect_retrying_refused_cookie(None, &[addr], Some("stale"), None, "it2", Duration::from_millis(250)).map(|_| ()));
        match next(&s) {
            Event::Pending(p) => {
                std::thread::sleep(Duration::from_millis(150));
                s.verdict(p.conn, false);
            }
            e => panic!("expected Pending, got {e:?}"),
        }
        if let Some(Event::Pending(p2)) = s.try_event() {
            std::thread::sleep(Duration::from_millis(200));
            s.verdict(p2.conn, true);
        }
        assert!(h3.join().unwrap().is_err(), "shared 250ms deadline must expire before 150ms+200ms finishes");
        s.stop();
    }

    #[cfg(unix)]
    #[test]
    fn unix_only_suite_connects_and_retries_refused_cookie_without_tcp_port() {
        let td = crate::test_tmp::TempDir::new("unix-only-suite");
        let sock = td.path().join("app").join("priv").join("api.sock");
        let unix_server = Server::start_with_unix(0, Some(sock.clone()), Arc::new(|_, _| Ok(1)), Arc::new(|c: &str| c == "c"), Arc::new(|| {})).unwrap();

        let no_port = || -> Result<u16, String> { panic!("TCP port resolver must not be called when Unix socket succeeds") };

        // Suite with only ITERM2_SOCKET_PATH (no api-port file) connects and retries 401 over Unix socket.
        let sock_c = sock.clone();
        let h = std::thread::spawn(move || {
            Client::connect_target_with(Some(&sock_c), true, &no_port, Some("stale"), Some("k"), "it2", Duration::from_secs(3), true)
        });
        match next(&unix_server) {
            Event::Pending(p) => {
                assert_eq!(p.upgrade.key, "k");
                unix_server.verdict(p.conn, false);
            }
            e => panic!("expected Pending, got {e:?}"),
        }
        match next(&unix_server) {
            Event::Pending(p) => {
                assert_eq!(p.upgrade.cookie, None);
                assert_ne!(p.upgrade.key, "k");
                unix_server.verdict(p.conn, true);
            }
            e => panic!("expected retry Pending on Unix socket, got {e:?}"),
        }
        let (_client, dropped) = h.join().unwrap().unwrap();
        assert!(dropped);

        // Non-retried suite connect over Unix-socket-only works without TCP port too.
        let h2 = std::thread::spawn(move || {
            Client::connect_target_with(Some(&sock), true, &no_port, Some("c"), None, "it2", Duration::from_secs(3), false)
        });
        allow_known(&unix_server);
        assert!(h2.join().unwrap().is_ok());

        // Absent Unix socket falls back to resolve_port cleanly.
        let missing = td.path().join("app").join("priv").join("missing.sock");
        let err = Client::connect_target_with(Some(&missing), true, &|| Err("no api-port".to_string()), None, None, "it2", Duration::from_secs(1), true);
        assert!(err.is_err());

        unix_server.stop();
    }
}
