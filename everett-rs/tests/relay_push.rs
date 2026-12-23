mod common;
use common::{fixture, Fixture};
use everett::relay::{crypto::Keys, Payload};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use tokio_tungstenite::tungstenite::{
    accept,
    protocol::{frame::coding::CloseCode, CloseFrame},
    Error, Message,
};

const TOKEN: &str = "evt_cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
#[derive(Clone)]
enum Control {
    Hint,
    Disconnect,
    Invalid,
}
#[derive(Default)]
struct Shared {
    paths: Mutex<Vec<String>>,
    watchers: Mutex<Vec<mpsc::Sender<Control>>>,
    connections: AtomicUsize,
    pings: AtomicUsize,
    revoked: AtomicBool,
    stop: AtomicBool,
    during_scan: AtomicBool,
    pending: Mutex<Option<Value>>,
    sender: Mutex<Option<Value>>,
}
impl Shared {
    fn signal(&self, signal: Control) {
        for sender in self.watchers.lock().unwrap().iter() {
            let _ = sender.send(signal.clone());
        }
    }
    fn count(&self, path: &str) -> usize {
        self.paths
            .lock()
            .unwrap()
            .iter()
            .filter(|p| p.as_str() == path)
            .count()
    }
}
struct Server {
    url: String,
    shared: Arc<Shared>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Server {
    fn new(push: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let shared = Arc::new(Shared::default());
        let state = shared.clone();
        let worker = thread::spawn(move || {
            let mut workers = Vec::new();
            while !state.stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        // BSD sockets inherit the listener's O_NONBLOCK; a late body
                        // would otherwise fail read_exact with WouldBlock on macOS.
                        stream.set_nonblocking(false).unwrap();
                        let state = state.clone();
                        workers.push(thread::spawn(move || serve(stream, state, push)));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5))
                    }
                    Err(error) => panic!("fixture listener: {error}"),
                }
            }
            for worker in workers {
                worker.join().unwrap();
            }
        });
        Self {
            url,
            shared,
            worker: Some(worker),
        }
    }
    fn configure(&self, f: &Fixture) {
        f.write(
            ".everett/config.toml",
            &format!("[auth]\nprovider='cloudflare'\nissuer='{}'\n", self.url),
        );
        f.write(".everett/cloudflare-auth.json",&json!({"issuer":self.url,"owner":"synthetic-owner","agent_id":"synthetic-agent","device_name":"fixture","token":TOKEN,"expires_at":(everett::session::now()*1000.0) as u64+3_600_000}).to_string());
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.worker.take().unwrap().join().unwrap();
    }
}
fn response(stream: &mut TcpStream, status: u16, body: Value) {
    let body = body.to_string();
    let _=write!(stream,"HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len());
}
fn serve(mut stream: TcpStream, state: Arc<Shared>, push: bool) {
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut peek = [0; 8192];
    let deadline = Instant::now() + Duration::from_secs(3);
    let headers = loop {
        match stream.peek(&mut peek) {
            Ok(0) => return,
            Ok(n) if peek[..n].windows(4).any(|w| w == b"\r\n\r\n") => {
                break String::from_utf8(peek[..n].to_vec()).unwrap()
            }
            _ if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            _ => return,
        }
    };
    let path = headers
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .to_string();
    assert_eq!(
        headers.lines().find_map(|line| line
            .split_once(':')
            .filter(|(key, _)| key.eq_ignore_ascii_case("authorization"))
            .map(|(_, value)| value.trim())),
        Some(format!("Bearer {TOKEN}").as_str())
    );
    if path == "/v2/relay/watch" {
        state.paths.lock().unwrap().push(path.clone());
        if !push {
            let mut consumed = Vec::new();
            let mut byte = [0];
            while !consumed.ends_with(b"\r\n\r\n") {
                if stream.read_exact(&mut byte).is_err() {
                    return;
                }
                consumed.push(byte[0]);
            }
            response(&mut stream, 404, json!({"error":"not_found"}));
            return;
        }
        if state.revoked.load(Ordering::SeqCst) {
            response(&mut stream, 401, json!({"error":"invalid_token"}));
            return;
        }
        let mut socket = accept(stream).unwrap();
        socket
            .get_mut()
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        state.connections.fetch_add(1, Ordering::SeqCst);
        let (send, receive) = mpsc::channel();
        state.watchers.lock().unwrap().push(send);
        socket
            .send(Message::Text("{\"type\":\"inbox_changed\"}".into()))
            .unwrap();
        while !state.stop.load(Ordering::SeqCst) {
            if state.revoked.load(Ordering::SeqCst) {
                let _ = socket.close(Some(CloseFrame {
                    code: CloseCode::Policy,
                    reason: "revoked".into(),
                }));
                return;
            }
            for control in receive.try_iter() {
                match control {
                    Control::Hint => {
                        if socket
                            .send(Message::Text("{\"type\":\"inbox_changed\"}".into()))
                            .is_err()
                        {
                            return;
                        }
                    }
                    Control::Disconnect => {
                        let _ = socket.close(Some(CloseFrame {
                            code: CloseCode::Away,
                            reason: "reconnect".into(),
                        }));
                        return;
                    }
                    Control::Invalid => {
                        let _ = socket.send(Message::Text(
                            "{\"type\":\"run_command\",\"text\":\"untrusted\"}".into(),
                        ));
                    }
                }
            }
            match socket.read() {
                Ok(Message::Ping(_)) => {
                    state.pings.fetch_add(1, Ordering::SeqCst);
                    let _ = socket.flush();
                }
                Ok(Message::Close(_)) => {
                    let _ = socket.flush();
                    return;
                }
                Ok(_) => panic!("receiver sent an application frame"),
                Err(Error::Io(error))
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(_) => return,
            }
        }
        return;
    }
    let mut bytes = Vec::new();
    let mut byte = [0u8];
    while !bytes.ends_with(b"\r\n\r\n") {
        if stream.read_exact(&mut byte).is_err() {
            return;
        }
        bytes.push(byte[0]);
    }
    let length = headers
        .lines()
        .find_map(|line| {
            line.split_once(':')
                .filter(|(key, _)| key.eq_ignore_ascii_case("content-length"))
                .map(|(_, value)| value.trim().parse::<usize>().unwrap())
        })
        .unwrap_or(0);
    let mut body = vec![0; length];
    match stream.read_exact(&mut body) {
        Ok(()) => {}
        Err(error) if matches!(
            error.kind(),
            std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
        ) => return,
        Err(error) => panic!("fixture request body: {error}"),
    }
    state.paths.lock().unwrap().push(path.clone());
    if state.revoked.load(Ordering::SeqCst) {
        response(&mut stream, 401, json!({"error":"invalid_token"}));
        return;
    }
    let value = match path.as_str() {
        "/v2/relay/whoami" => {
            json!({"owner":"synthetic-owner","deviceId":"synthetic-agent","role":"member"})
        }
        "/v2/relay/register" => Value::Null,
        "/v2/relay/observe" => {
            state.pending.lock().unwrap().take();
            Value::Null
        }
        "/v2/relay/device" => state.sender.lock().unwrap().clone().unwrap(),
        "/v2/relay/pending" => {
            if state.during_scan.swap(false, Ordering::SeqCst) {
                state.signal(Control::Hint);
                thread::sleep(Duration::from_millis(250));
            }
            let envelopes: Vec<Value> = state.pending.lock().unwrap().iter().cloned().collect();
            json!({"serverNow":(everett::session::now()*1000.0) as i64,"envelopes":envelopes,"isDone":true,"continueCursor":"0"})
        }
        _ => panic!("unexpected fixture request {path}"),
    };
    response(&mut stream, 200, json!({"result":value}));
}
struct Running(Child);
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn receiver(f: &Fixture) -> Running {
    Running(
        Command::new(
            std::env::var_os("EVERETT_VERIFY_BINARY")
                .unwrap_or_else(|| env!("CARGO_BIN_EXE_everett").into()),
        )
        .arg("relay")
        .env_clear()
        .env("HOME", f.home())
        .env("EVERETT_HOME", f.home())
        .env("PATH", common::HERMETIC_PATH)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap(),
    )
}
fn until(seconds: u64, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while !ready() {
        assert!(Instant::now() < deadline, "push fixture deadline");
        thread::sleep(Duration::from_millis(25));
    }
}
fn started(server: &Server, child: &mut Running) {
    until(10, || {
        server.shared.count("/v2/relay/pending") >= 1 || child.0.try_wait().unwrap().is_some()
    });
    if let Some(status) = child.0.try_wait().unwrap() {
        let mut error = String::new();
        child
            .0
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut error)
            .unwrap();
        panic!("receiver exited during startup ({status}): {error}");
    }
}

#[test]
fn idle_push_has_no_recurring_http_requests_and_protocol_pings_do_not_poll() {
    let f = fixture();
    let server = Server::new(true);
    server.configure(&f);
    let mut child = receiver(&f);
    started(&server, &mut child);
    let initial = server.shared.paths.lock().unwrap().len();
    let idle_started = Instant::now();
    thread::sleep(Duration::from_secs(36));
    eprintln!(
        "PUSH_COST_PROOF {}",
        json!({
            "startup_http_requests": initial,
            "idle_seconds": idle_started.elapsed().as_secs_f64(),
            "additional_idle_http_requests": server.shared.paths.lock().unwrap().len() - initial,
            "connections": server.shared.connections.load(Ordering::SeqCst),
            "protocol_pings": server.shared.pings.load(Ordering::SeqCst),
            "pending_calls":server.shared.count("/v2/relay/pending"),
        })
    );
    assert!(server.shared.pings.load(Ordering::SeqCst) >= 1);
    assert_eq!(
        server.shared.paths.lock().unwrap().len(),
        initial,
        "idle protocol heartbeat made HTTP requests"
    );
    assert_eq!(server.shared.count("/v2/relay/pending"), 1);
    assert_eq!(server.shared.connections.load(Ordering::SeqCst), 1);
    assert!(child.0.try_wait().unwrap().is_none());
    f.write(".everett/inbox/claim.jsonl",&format!("{}\n",json!({"id":"local-claim","text":"consumed","relay_owner":"synthetic-owner","relay_recipient_device":"synthetic-agent","relay_sender_owner":"synthetic-owner","relay_message_id":"remote-claim","relay_origin":server.url})));
    f.write(".everett/inbox/claim.done", "local-claim\n");
    until(8, || server.shared.count("/v2/relay/observe") == 1);
    assert_eq!(
        server.shared.count("/v2/relay/pending"),
        1,
        "local claim caused idle inbox polling"
    );
    eprintln!("push idle proof: 1 connection, 1 initial inbox scan, 0 additional HTTP requests through protocol heartbeat; local claim observed separately");
}

#[test]
fn notifications_during_a_scan_are_not_lost_and_reconnect_rescans() {
    let f = fixture();
    let server = Server::new(true);
    server.configure(&f);
    let mut child = receiver(&f);
    started(&server, &mut child);
    server.shared.during_scan.store(true, Ordering::SeqCst);
    server.shared.signal(Control::Hint);
    until(8, || server.shared.count("/v2/relay/pending") >= 3);
    server.shared.signal(Control::Disconnect);
    until(15, || {
        server.shared.connections.load(Ordering::SeqCst) >= 2
            && server.shared.count("/v2/relay/pending") >= 4
    });
    assert!(child.0.try_wait().unwrap().is_none());
}

#[test]
fn push_retries_first_receipt_after_local_inbox_collision_without_another_hint() {
    let f = fixture();
    let server = Server::new(true);
    server.configure(&f);
    let owner = "synthetic-owner";
    let agent = "synthetic-agent";
    let receiver_keys = Keys::new(owner.into(), agent.into(), [1; 32], [2; 32]);
    let sender = Keys::new(owner.into(), "synthetic-sender".into(), [3; 32], [4; 32]);
    let key_id = Sha256::digest(json!([owner, agent]).to_string());
    f.write(&format!(".everett/relay-cloudflare/keys-{key_id:x}.json"),
        &json!({"signing":hex::encode([1; 32]),"encryption":hex::encode([2; 32])}).to_string());
    *server.shared.sender.lock().unwrap() = Some(json!(sender.device));
    common::plant(&f, "codex.jsonl", ".codex/sessions/2026/09/20/rollout-x.jsonl");
    let collision = f.write(".claude/projects/app/x-1.jsonl",
        r#"{"sessionId":"x-1","type":"ai-title","aiTitle":"Other owner"}"#);
    let envelope = sender.seal(&receiver_keys.device, "inbox-collision", &Payload::Inbox {
        session: "x-1".into(), harness: "codex".into(), text: "retry after repair".into(),
        from: "source".into(), from_harness: "claude".into(), from_card: String::new(),
        reply_to: String::new(), hops: 1, external_untrusted: false, recipient_generation: None,
    }, (everett::session::now()*1000.0) as i64, 60_000, None, None).unwrap();
    *server.shared.pending.lock().unwrap() = Some(json!({"envelope": envelope}));

    let mut child = receiver(&f);
    started(&server, &mut child);
    use std::io::BufRead;
    let (send, log) = mpsc::channel();
    let stderr = child.0.stderr.take().unwrap();
    thread::spawn(move || {
        for line in std::io::BufReader::new(stderr).lines().map_while(Result::ok) {
            if send.send(line).is_err() { break; }
        }
    });
    loop {
        let line = log.recv_timeout(Duration::from_secs(5)).expect("first receipt must report collision");
        eprintln!("{line}");
        if line.contains("share a local inbox") { break; }
    }
    assert_eq!(server.shared.count("/v2/relay/pending"), 1);
    assert_eq!(server.shared.count("/v2/relay/observe"), 0);
    let inbox = f.home().join(".everett/inbox/x-1.jsonl");
    assert!(!inbox.exists());

    fs::remove_file(collision).unwrap();
    until(13, || fs::read_to_string(&inbox).is_ok_and(|rows| rows.contains("retry after repair")));
    let rows = fs::read_to_string(inbox).unwrap();
    assert_eq!(rows.lines().count(), 1);
    assert!(rows.contains("retry after repair"), "{rows}");
    assert_eq!(server.shared.count("/v2/relay/observe"), 1);
    assert_eq!(server.shared.connections.load(Ordering::SeqCst), 1);
}

fn local_binding_stops(change: &str) {
    let f = fixture();
    let server = Server::new(true);
    server.configure(&f);
    if change == "expiry" {
        let path = f.home().join(".everett/cloudflare-auth.json");
        let mut value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        value["expires_at"] = json!((everett::session::now() * 1000.0) as u64 + 6000);
        fs::write(path, value.to_string()).unwrap();
    }
    let mut child = receiver(&f);
    started(&server, &mut child);
    let before = server.shared.paths.lock().unwrap().len();
    match change {
        "logout" => fs::remove_file(f.home().join(".everett/cloudflare-auth.json")).unwrap(),
        "provider" => {
            f.write(".everett/config.toml", "[auth]\nprovider='retired'\n");
        }
        "credential" => {
            let path = f.home().join(".everett/cloudflare-auth.json");
            let mut value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            value["token"] = json!("evt_replaced");
            fs::write(path, value.to_string()).unwrap();
        }
        "expiry" => {}
        _ => unreachable!(),
    }
    until(12, || child.0.try_wait().unwrap().is_some());
    assert_eq!(child.0.try_wait().unwrap().unwrap().code(), Some(1));
    assert_eq!(
        server.shared.paths.lock().unwrap().len(),
        before,
        "local binding check added remote requests"
    );
}
#[test]
fn push_stops_locally_on_logout_without_remote_heartbeat() {
    local_binding_stops("logout");
}
#[test]
fn push_stops_locally_on_provider_change_without_remote_heartbeat() {
    local_binding_stops("provider");
}
#[test]
fn push_stops_locally_on_credential_change_without_remote_heartbeat() {
    local_binding_stops("credential");
}
#[test]
fn push_stops_locally_on_expired_credential_without_remote_heartbeat() {
    local_binding_stops("expiry");
}
#[test]
fn revoked_and_malformed_notification_streams_stop_without_polling_fallback() {
    for revoked in [true, false] {
        let f = fixture();
        let server = Server::new(true);
        server.configure(&f);
        let mut child = receiver(&f);
        started(&server, &mut child);
        if revoked {
            server.shared.revoked.store(true, Ordering::SeqCst);
        } else {
            server.shared.signal(Control::Invalid);
        }
        until(8, || child.0.try_wait().unwrap().is_some());
        assert_eq!(
            child.0.try_wait().unwrap().unwrap().code(),
            Some(if revoked { 1 } else { 2 })
        );
        assert_eq!(server.shared.count("/v2/relay/pending"), 1);
    }
}
#[test]
fn unsupported_worker_requires_explicit_poll_mode_instead_of_silent_idle_cost() {
    let f = fixture();
    let server = Server::new(false);
    server.configure(&f);
    let mut child = receiver(&f);
    until(10, || child.0.try_wait().unwrap().is_some());
    assert_eq!(child.0.try_wait().unwrap().unwrap().code(), Some(2));
    assert_eq!(server.shared.count("/v2/relay/pending"), 0);
    let mut error = String::new();
    child
        .0
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut error)
        .unwrap();
    assert!(error.contains("deploy the matching Worker"));
    assert!(error.contains("EVERETT_RELAY_TRANSPORT=poll"));
}

#[test]
fn receiver_continues_as_the_updated_binary() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let f = fixture();
    let server = Server::new(true);
    server.configure(&f);
    let program = f.home().join("bin/everett");
    fs::create_dir_all(program.parent().unwrap()).unwrap();
    symlink(env!("CARGO_BIN_EXE_everett"), &program).unwrap();
    let mut child = Running(Command::new(&program).args(["connect", "relay"]).env_clear()
        .env("HOME", f.home()).env("EVERETT_HOME", f.home()).env("PATH", common::HERMETIC_PATH)
        .stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    started(&server, &mut child);
    let new = f.write("new-everett", "#!/bin/sh\necho \"$$ $*\" > \"$HOME/restarted\"\nexec sleep 30\n");
    fs::set_permissions(&new, fs::Permissions::from_mode(0o755)).unwrap();
    fs::rename(&new, &program).unwrap();
    let restarted = f.home().join("restarted");
    until(15, || fs::read_to_string(&restarted).is_ok_and(|text| text.ends_with('\n')));
    // Same process, same arguments: a service manager sees no exit.
    assert_eq!(fs::read_to_string(&restarted).unwrap().trim(), format!("{} connect relay", child.0.id()));
    assert!(child.0.try_wait().unwrap().is_none());
}
