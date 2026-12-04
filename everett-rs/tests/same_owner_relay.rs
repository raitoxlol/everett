mod common;
use common::{fixture, Fixture};
use everett::relay::crypto::{Device, Envelope};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const OWNER: &str = "[\"https://issuer.example\",\"account\",\"github:1\"]";
#[derive(Default)]
struct State {
    devices: BTreeMap<String, Device>,
    labels: BTreeMap<String, String>,
    messages: Vec<Envelope>,
    revoked: bool,
    duplicate: bool,
    foreign: bool,
    unavailable: bool,
    incomplete: bool,
    labels_unavailable: bool,
    enqueue_unavailable: bool,
    device_queries: usize,
    pending_queries: usize,
    pending_empty: bool,
    accept_deliveries: bool,
    delivery_observations: usize,
    delivery_error: Option<(u16, &'static str)>,
    whoami_queries: usize,
    whoami_at_delivery_error: Option<usize>,
}
struct Server {
    url: String,
    state: Arc<Mutex<State>>,
}
impl Server {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(State::default()));
        let weak = Arc::downgrade(&state);
        std::thread::spawn(move || {
            while let Some(shared) = weak.upgrade() {
                let Ok((mut stream, _)) = listener.accept() else {
                    drop(shared);
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let (path, caller, args) = request(&mut stream);
                let mut s = shared.lock().unwrap();
                let mut status = 200;
                let value = match path.as_str() {
                    "/v2/relay/whoami" => {
                        s.whoami_queries += 1;
                        json!({"owner":OWNER,"deviceId":caller,"role":"admin"})
                    }
                    "/v2/relay/register" => {
                        let device: Device =
                            serde_json::from_value(args["device"].clone()).unwrap();
                        device.verify().unwrap();
                        assert_eq!(device.device_id, caller);
                        s.labels.insert(
                            caller.clone(),
                            if caller == "agent-max" {
                                "Max NUC"
                            } else {
                                "Hugo Box"
                            }
                            .into(),
                        );
                        s.devices.insert(caller.clone(), device);
                        Value::Null
                    }
                    "/v2/relay/devices" => json!(s.devices.values().collect::<Vec<_>>()),
                    "/v2/relay/deviceLabels" => {
                        let mut labels = s.labels.clone();
                        if s.duplicate {
                            labels.insert("agent-third".into(), "Hugo Box".into());
                        }
                        if s.labels_unavailable {
                            status = 503;
                            json!({"error":"unavailable"})
                        } else {
                            json!({"labels":labels,"complete":!s.incomplete})
                        }
                    }
                    "/v2/relay/device" => {
                        s.device_queries += 1;
                        if s.revoked || s.unavailable {
                            status = if s.unavailable { 503 } else { 403 };
                            json!({"error":"device_unavailable"})
                        } else {
                            let mut d = s.devices.get(args["deviceId"].as_str().unwrap()).cloned();
                            if s.foreign {
                                d = Some(
                                    everett::relay::crypto::Keys::new(
                                        "other-owner".into(),
                                        args["deviceId"].as_str().unwrap().into(),
                                        [19; 32],
                                        [20; 32],
                                    )
                                    .device,
                                );
                            }
                            json!(d)
                        }
                    }
                    "/v2/relay/enqueue" if s.enqueue_unavailable => {
                        status = 503;
                        json!({"error":"unavailable"})
                    }
                    "/v2/relay/enqueue" => {
                        let e: Envelope = serde_json::from_value(args["envelope"].clone()).unwrap();
                        if !s.messages.iter().any(|m| m.message_id == e.message_id) {
                            s.messages.push(e);
                        }
                        json!({"state":"queued"})
                    }
                    "/v2/relay/pending" => {
                        s.pending_queries += 1;
                        let envelopes: Vec<_> = s
                            .messages
                            .iter()
                            .filter(|m| !s.pending_empty && m.to_device == caller)
                            .map(|e| json!({"envelope":e}))
                            .collect();
                        json!({"serverNow":(everett::session::now()*1000.0) as i64,"envelopes":envelopes,"isDone":true,"continueCursor":"0"})
                    }
                    "/v2/relay/observe" if s.accept_deliveries && args["state"] == "delivered" => {
                        s.delivery_observations += 1;
                        if let Some((code, reason)) = s.delivery_error {
                            s.whoami_at_delivery_error = Some(s.whoami_queries);
                            status = code;
                            json!({"error":reason})
                        } else {
                            s.messages.retain(|m| m.message_id != args["messageId"]);
                            json!({})
                        }
                    }
                    "/v2/relay/observe" | "/v2/relay/accept" => json!({}),
                    "/v2/relay/status" => json!({"state":"queued"}),
                    _ => {
                        status = 404;
                        json!({"error":"unsupported"})
                    }
                };
                let body = if status == 200 {
                    json!({"result":value})
                } else {
                    value
                }
                .to_string();
                let _ = write!(stream,"HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len());
            }
        });
        Self { url, state }
    }
    fn configure(&self, f: &Fixture, id: &str) {
        f.write(
            ".everett/config.toml",
            &format!("[auth]\nprovider='cloudflare'\nissuer='{}'\n", self.url),
        );
        let token = format!(
            "evt_{}",
            if id == "agent-max" { "a" } else { "b" }.repeat(64)
        );
        f.write(".everett/cloudflare-auth.json", &json!({"issuer":self.url,"owner":OWNER,"agent_id":id,"device_name":id,"token":token,"expires_at":(everett::session::now()*1000.0) as u64+120000}).to_string());
        success(f, &["relay", "register"]);
    }
}
fn request(stream: &mut TcpStream) -> (String, String, Value) {
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut bytes = Vec::new();
    let mut byte = [0; 1];
    while !bytes.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).unwrap();
        bytes.push(byte[0]);
    }
    let headers = String::from_utf8(bytes).unwrap();
    let length: usize = headers
        .lines()
        .find_map(|line| {
            line.split_once(':')
                .filter(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                .map(|(_, v)| v.trim().parse().unwrap())
        })
        .unwrap();
    let mut body = vec![0; length];
    stream.read_exact(&mut body).unwrap();
    let caller = if headers.contains(&"a".repeat(64)) {
        "agent-max"
    } else {
        "agent-hugo"
    };
    (
        headers
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .into(),
        caller.into(),
        serde_json::from_slice(&body).unwrap(),
    )
}
fn run(f: &Fixture, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_everett"))
        .args(args)
        .env_clear()
        .env("HOME", f.home())
        .env("EVERETT_HOME", f.home())
        .env("PATH", "/usr/bin:/bin")
        .env("EVERETT_NOTIFY", "none")
        .output()
        .unwrap()
}
fn success(f: &Fixture, args: &[&str]) -> Value {
    let out = run(f, args);
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}
struct Running(Child);
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn listen(f: &Fixture) -> Running {
    Running(
        Command::new(env!("CARGO_BIN_EXE_everett"))
            .arg("relay")
            .env_clear()
            .env("HOME", f.home())
            .env("EVERETT_HOME", f.home())
            .env("EVERETT_RELAY_TRANSPORT", "poll")
            .env("PATH", "/usr/bin:/bin")
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(f.home().join("relay-test.stderr")).unwrap())
            .spawn()
            .unwrap(),
    )
}

fn wait_for_recovery(f: &Fixture, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !ready() {
        assert!(
            Instant::now() < deadline,
            "relay recovery timed out: {}",
            std::fs::read_to_string(f.home().join("relay-test.stderr")).unwrap_or_default(),
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn accept_while_inbox_is_blocked(
    server: &Server,
    recipient: &Fixture,
) -> (Running, std::path::PathBuf, std::path::PathBuf) {
    let sender = fixture();
    server.configure(&sender, "agent-max");
    server.configure(recipient, "agent-hugo");
    success(recipient, &["external", "add", "--id", "ext-hugo", "--harness", "grok-bot"]);
    success(&sender, &[
        "send", "--mode", "inbox", "accepted-recovery-marker",
        "--to", "Hugo Box/grok-bot/ext-hugo", "--json",
    ]);
    server.state.lock().unwrap().accept_deliveries = true;
    let inbox = recipient.home().join(".everett/inbox/ext-hugo.jsonl");
    std::fs::create_dir_all(&inbox).unwrap();
    let daemon = listen(recipient);
    wait_for_recovery(recipient, || {
        let state = server.state.lock().unwrap();
        state.delivery_observations > 0 && state.messages.is_empty()
    });
    let log = recipient.home().join("relay-test.stderr");
    wait_for_recovery(recipient, || {
        std::fs::read_to_string(&log).unwrap_or_default().contains("staged row deferred")
    });
    let stage = recipient.home().join(".everett/relay-cloudflare/ingress")
        .read_dir().unwrap().next().unwrap().unwrap().path();
    assert!(!std::fs::read_to_string(&stage).unwrap().contains("accepted-recovery-marker"));
    (daemon, stage, inbox)
}

fn assert_recovered(recipient: &Fixture, stage: &std::path::Path, inbox: &std::path::Path) {
    wait_for_recovery(recipient, || !stage.exists());
    let contents = std::fs::read_to_string(inbox).unwrap();
    assert_eq!(contents.lines().count(), 1, "{contents}");
    assert!(contents.contains("accepted-recovery-marker"));
}

#[test]
fn accepted_stage_survives_bearer_replacement_and_daemon_restart() {
    let server = Server::new();
    let recipient = fixture();
    let (mut daemon, stage, inbox) = accept_while_inbox_is_blocked(&server, &recipient);
    let original = std::fs::read(&stage).unwrap();
    let credential = recipient.home().join(".everett/cloudflare-auth.json");
    let mut current: Value = serde_json::from_slice(&std::fs::read(&credential).unwrap()).unwrap();
    current["token"] = json!(format!("evt_{}", "c".repeat(64)));
    std::fs::write(&credential, current.to_string()).unwrap();
    wait_for_recovery(&recipient, || daemon.0.try_wait().unwrap().is_some());
    let log = std::fs::read_to_string(recipient.home().join("relay-test.stderr")).unwrap();
    assert!(log.contains("signed-in identity changed; restart the relay"), "{log}");
    assert!(stage.exists(), "bearer replacement discarded the only accepted copy");
    assert_eq!(std::fs::read(&stage).unwrap(), original);
    std::fs::remove_dir(&inbox).unwrap();
    let _restarted = listen(&recipient);
    assert_recovered(&recipient, &stage, &inbox);
}

#[test]
fn accepted_stage_survives_stale_observation_with_valid_identity() {
    let server = Server::new();
    let recipient = fixture();
    let (_daemon, stage, inbox) = accept_while_inbox_is_blocked(&server, &recipient);
    let original = std::fs::read(&stage).unwrap();
    let polls = {
        let mut state = server.state.lock().unwrap();
        state.delivery_error = Some((400, "stale_observation"));
        state.pending_queries
    };
    std::fs::remove_dir(&inbox).unwrap();
    wait_for_recovery(&recipient, || {
        let state = server.state.lock().unwrap();
        state.pending_queries > polls
            && state.whoami_at_delivery_error.is_some_and(|count| state.whoami_queries > count)
    });
    assert!(stage.exists(), "HTTP 400 stale_observation discarded an accepted stage");
    assert_eq!(std::fs::read(&stage).unwrap(), original);
    assert!(!inbox.exists());
    server.state.lock().unwrap().delivery_error = None;
    assert_recovered(&recipient, &stage, &inbox);
}
#[test]
fn accepted_stage_recovers_only_on_its_supplying_relay() {
    let original = Server::new();
    let other = Server::new();
    let recipient = fixture();
    let (daemon, stage, inbox) = accept_while_inbox_is_blocked(&original, &recipient);
    drop(daemon);
    let encrypted = std::fs::read(&stage).unwrap();

    other.configure(&recipient, "agent-hugo");
    {
        let mut state = other.state.lock().unwrap();
        state.devices = original.state.lock().unwrap().devices.clone();
        state.accept_deliveries = true;
        state.delivery_error = Some((403, "message_not_for_agent"));
    }
    std::fs::remove_dir(&inbox).unwrap();
    let wrong_relay = listen(&recipient);
    wait_for_recovery(&recipient, || other.state.lock().unwrap().pending_queries > 0);
    drop(wrong_relay);
    assert!(stage.exists(), "relay change discarded the accepted copy");
    assert_eq!(std::fs::read(&stage).unwrap(), encrypted);
    assert_eq!(other.state.lock().unwrap().delivery_observations, 0);
    assert!(!inbox.exists());

    original.configure(&recipient, "agent-hugo");
    let _restarted = listen(&recipient);
    assert_recovered(&recipient, &stage, &inbox);
}

#[test]
fn daemon_and_explicit_retries_are_bound_to_the_original_relay() {
    let original = Server::new();
    let other = Server::new();
    let sender = fixture();
    let recipient = fixture();
    original.configure(&sender, "agent-max");
    original.configure(&recipient, "agent-hugo");
    original.state.lock().unwrap().enqueue_unavailable = true;
    let args = [
        "send", "--mode", "inbox", "offline relay binding fixture",
        "--to", "id:agent-hugo/grok-bot/ext-hugo",
        "--idempotency-key", "bound-retry-fixture", "--json",
    ];
    assert!(!run(&sender, &args).status.success());
    let queue = sender.home().join(".everett/relay-cloudflare/outgoing");
    let receipt = queue.read_dir().unwrap().next().unwrap().unwrap().path();
    let saved = std::fs::read(&receipt).unwrap();
    let expected: Value = serde_json::from_slice(&saved).unwrap();

    other.configure(&sender, "agent-max");
    other.state.lock().unwrap().devices = original.state.lock().unwrap().devices.clone();
    let wrong_relay = listen(&sender);
    // The second poll happens after at least one complete reconciliation pass.
    wait_for_recovery(&sender, || other.state.lock().unwrap().pending_queries >= 2);
    drop(wrong_relay);
    let daemon_posts = other.state.lock().unwrap().messages.len();
    let explicit = run(&sender, &args);
    assert_eq!(
        (daemon_posts, explicit.status.success(), other.state.lock().unwrap().messages.len()),
        (0, false, 0),
        "a retry was submitted to a different relay",
    );
    assert_eq!(std::fs::read(&receipt).unwrap(), saved);

    original.configure(&sender, "agent-max");
    original.state.lock().unwrap().enqueue_unavailable = false;
    success(&sender, &args);
    let state = original.state.lock().unwrap();
    assert_eq!(state.messages.len(), 1);
    assert_eq!(serde_json::to_value(&state.messages[0]).unwrap(), expected["envelope"]);
}

#[test]
fn remote_inbox_preview_selects_transport_without_queueing() {
    let server = Server::new();
    let f = fixture();
    server.configure(&f, "agent-max");
    let args = ["send", "--mode", "inbox", "preview only", "--dry-run", "--json", "--to"];
    let preview = |target| success(&f, &[args.as_slice(), &[target]].concat());
    let relay = preview("Hugo Box/grok-bot/ext-hugo");
    assert_eq!(relay["pickup"], "Cloudflare relay");
    assert_eq!(relay["transport"], "cloudflare");
    f.write(".everett/peer/workstation.json", &json!({
        "address":"127.0.0.1","port":1,"device_id":"workstation","host_fingerprint":"fixture"
    }).to_string());
    let ssh = preview("workstation/codex/session");
    assert_eq!(ssh["transport"], "ssh");
    assert!(server.state.lock().unwrap().messages.is_empty());
    assert!(!f.home().join(".everett/peer/outgoing").exists());
}

#[test]
fn unpaired_same_owner_names_deliver_encrypted_inbox_and_retry_once() {
    let server = Server::new();
    let a = fixture();
    let b = fixture();
    server.configure(&a, "agent-max");
    server.configure(&b, "agent-hugo");
    success(
        &b,
        &[
            "external",
            "add",
            "--id",
            "ext-hugo",
            "--harness",
            "grok-bot",
        ],
    );
    let args = [
        "send",
        "--mode", "inbox",
        "synthetic-private-marker",
        "--to",
        "Hugo Box/grok-bot/ext-hugo",
        "--idempotency-key",
        "same-owner-test",
        "--json",
    ];
    let first = success(&a, &args);
    let retry = success(&a, &args);
    assert_eq!(first["message_id"], retry["message_id"]);
    success(
        &a,
        &[
            "peer",
            "status",
            "Hugo Box",
            first["message_id"].as_str().unwrap(),
        ],
    );
    let names = run(&a, &["relay", "devices", "--names"]);
    assert!(names.status.success());
    assert!(String::from_utf8_lossy(&names.stdout).contains("Hugo Box"));
    let mut mcp = Command::new(env!("CARGO_BIN_EXE_everett"))
        .arg("mcp")
        .env_clear()
        .env("HOME", a.home())
        .env("EVERETT_HOME", a.home())
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let messages = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"issue88","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"everett_agent_relay","arguments":{"action":"names"}}}),
    ];
    let mut stdin = mcp.stdin.take().unwrap();
    for message in messages {
        writeln!(stdin, "{message}").unwrap();
    }
    drop(stdin);
    let output = mcp.wait_with_output().unwrap();
    assert!(output.status.success());
    let response: Value = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|response| response["id"] == 2)
        .unwrap();
    assert!(response.get("error").is_none(), "{response}");
    assert_ne!(response["result"]["isError"], true, "{response}");
    assert!(
        response["result"].to_string().contains("Hugo Box"),
        "{response}"
    );
    let _relay = listen(&b);
    let deadline = Instant::now() + Duration::from_secs(10);
    let received = loop {
        let inbox = success(&b, &["inbox", "--session", "ext-hugo", "--peek", "--json"]);
        if inbox.to_string().contains("synthetic-private-marker") {
            break inbox;
        }
        assert!(
            Instant::now() < deadline,
            "no imported inbox message: {inbox}"
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(server.state.lock().unwrap().messages.len(), 1);
    let ciphertext = serde_json::to_string(&server.state.lock().unwrap().messages).unwrap();
    assert!(!ciphertext.contains("synthetic-private-marker"));
    let local_id = received["messages"].as_array().unwrap()[0]["id"]
        .as_str()
        .unwrap();
    let reply = run(&b, &["reply", local_id, "synthetic-answer"]);
    assert!(
        reply.status.success(),
        "{}",
        String::from_utf8_lossy(&reply.stderr)
    );
    let _sender_relay = listen(&a);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let inbox = success(&a, &["inbox", "--session", "human", "--peek", "--json"]);
        if inbox.to_string().contains("synthetic-answer") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no returned reply: {inbox}; relay logs {}",
            std::fs::read_to_string(a.home().join("relay-test.stderr")).unwrap()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    for f in [&a, &b] {
        assert!(f
            .home()
            .join(".everett/relay-cloudflare/peers")
            .read_dir()
            .unwrap()
            .next()
            .is_none());
    }
}
#[test]
fn muse_binding_reaches_the_vm_only_after_the_receiver_registers() {
    let server = Server::new();
    let sender = fixture();
    let vm = fixture();
    server.configure(&sender, "agent-max");
    server.configure(&vm, "agent-hugo");

    let register = ["external", "add", "--id", "muse", "--harness", "muse-agent"];
    success(&sender, &register);
    let mut bind = register.to_vec();
    bind.extend(["--device", "Hugo Box/muse-agent/muse"]);
    assert_eq!(run(&sender, &bind).status.code(), Some(2));
    bind.push("--replace");
    let binding = success(&sender, &bind);
    assert_eq!(binding["device"], "Hugo Box/muse-agent/muse");

    let sent = success(
        &sender,
        &[
            "send", "Muse status check", "--to", "muse", "--mode", "inbox", "--json",
        ],
    );
    assert_eq!(sent["transport"], "relay");
    assert_eq!(sent["delivered"], false);
    assert_eq!(sent["relay_state"], "queued");
    let inbox_path = ".everett/inbox/muse.jsonl";
    assert!(!sender.home().join(inbox_path).exists());

    let receiver = listen(&vm);
    let log = vm.home().join("relay-test.stderr");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let stderr = std::fs::read_to_string(&log).unwrap();
        if stderr.contains("recipient session not found; row remains queued until TTL") {
            break;
        }
        assert!(Instant::now() < deadline, "relay rejection missing: {stderr}");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!vm.home().join(inbox_path).exists());
    drop(receiver);

    success(&vm, &register);
    let _receiver = listen(&vm);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let inbox = success(&vm, &["inbox", "--session", "muse", "--json"]);
        if let Some(message) = inbox["messages"].as_array().unwrap().first() {
            assert_eq!(message["text"], "Muse status check");
            assert_eq!(message["relay_message_id"], sent["message_id"]);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "VM inbox did not receive the queued send: {inbox}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn duplicate_names_revocation_foreign_owner_and_unavailability_fail_closed() {
    let server = Server::new();
    let a = fixture();
    let b = fixture();
    server.configure(&a, "agent-max");
    server.configure(&b, "agent-hugo");
    for mode in [
        "duplicate",
        "revoked",
        "foreign",
        "unavailable",
        "incomplete",
    ] {
        {
            let mut s = server.state.lock().unwrap();
            s.duplicate = mode == "duplicate";
            s.revoked = mode == "revoked";
            s.foreign = mode == "foreign";
            s.unavailable = mode == "unavailable";
            s.incomplete = mode == "incomplete";
        }
        let out = run(
            &a,
            &[
                "send",
                "--mode", "inbox",
                "must-not-send",
                "--to",
                "Hugo Box/grok-bot/ext-hugo",
                "--json",
            ],
        );
        assert!(!out.status.success(), "accepted {mode}");
        assert!(server.state.lock().unwrap().messages.is_empty());
    }
}

#[test]
fn webhook_cli_binds_registered_inbox_without_device_or_sender_filters() {
    use std::os::unix::fs::PermissionsExt;
    let server = Server::new();
    let f = fixture();
    server.configure(&f, "agent-hugo");
    success(
        &f,
        &[
            "external",
            "add",
            "--id",
            "ext-hugo",
            "--harness",
            "grok-bot",
        ],
    );
    let url = f.write(
        "private/webhook.url",
        "https://api2.cursor.sh/automations/webhook/synthetic-route",
    );
    let key = f.write("private/webhook.key", "synthetic-private-bearer");
    for file in [&url, &key] {
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let args = [
        "relay",
        "webhook",
        "ext-hugo",
        "--harness",
        "grok-bot",
        "--url-file",
        url.to_str().unwrap(),
        "--bearer-file",
        key.to_str().unwrap(),
    ];
    let result = success(&f, &args);
    assert_eq!(result["state"], "configured");
    assert!(!result.to_string().contains("synthetic-route"));
    let path = f
        .home()
        .join(".everett/relay-cloudflare/receiver-webhook.json");
    let first = std::fs::read(&path).unwrap();
    success(&f, &args);
    assert_eq!(std::fs::read(&path).unwrap(), first);
    let policy: Value = serde_json::from_slice(&first).unwrap();
    assert_eq!(policy["rules"].as_array().unwrap().len(), 1);
    assert_eq!(policy["rules"][0]["owner"], OWNER);
    for field in [
        "sender_device",
        "recipient_device",
        "sender_session",
        "sender_harness",
    ] {
        assert!(policy["rules"][0].get(field).is_none());
    }
    assert!(!String::from_utf8_lossy(&first).contains("synthetic-private-bearer"));
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(server.state.lock().unwrap().messages.is_empty());

    let _receiver = listen(&f);
    let record = f
        .home()
        .join(".everett/relay-cloudflare/receiver-status.json");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let ready = std::fs::read(&record)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .is_some_and(|value| {
                value["capabilities"]
                    .as_array()
                    .is_some_and(|items| items.iter().any(|item| item == "same-owner-webhook-v1"))
            });
        if ready {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "compatible receiver did not publish its lease"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut restricted = policy;
    restricted["rules"][0]["sender_device"] = json!("agent-max");
    restricted["rules"][0]["sender_session"] = json!("human");
    restricted["rules"][0]["sender_harness"] = json!("");
    let before = serde_json::to_vec(&restricted).unwrap();
    std::fs::write(&path, &before).unwrap();
    let preview = success(&f, &[
        "relay", "trust-account", "ext-hugo", "--harness", "grok-bot", "--dry-run",
    ]);
    assert_eq!(preview["state"], "planned");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let changed = success(&f, &[
        "relay", "trust-account", "ext-hugo", "--harness", "grok-bot",
    ]);
    assert_eq!(changed["changed"], true);
    assert_eq!(changed["backup_created"], true);
    let migrated: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(migrated["rules"][0]["recipient_device"], "agent-hugo");
    assert!(migrated["rules"][0].get("sender_device").is_none());
    assert_eq!(migrated["rules"][0]["url"], restricted["rules"][0]["url"]);
    assert_eq!(migrated["rules"][0]["bearer_file"], restricted["rules"][0]["bearer_file"]);
    assert!(server.state.lock().unwrap().messages.is_empty());
}

#[test]
fn exact_device_works_without_labels_and_same_owner_alias_follows_active_rotation() {
    let server = Server::new();
    let a = fixture();
    let b = fixture();
    server.configure(&a, "agent-max");
    server.configure(&b, "agent-hugo");
    let old = server.state.lock().unwrap().devices["agent-hugo"].clone();
    success(
        &a,
        &[
            "peer",
            "add-relay",
            "hugo",
            "--device",
            "agent-hugo",
            "--fingerprint",
            &old.fingerprint(),
        ],
    );
    let rotated =
        everett::relay::crypto::Keys::new(OWNER.into(), "agent-hugo".into(), [31; 32], [32; 32]);
    {
        let mut state = server.state.lock().unwrap();
        state
            .devices
            .insert("agent-hugo".into(), rotated.device.clone());
        state.labels_unavailable = true;
    }
    success(
        &a,
        &[
            "send",
            "--mode", "inbox",
            "rotated-marker",
            "--to",
            "hugo/grok-bot/ext-hugo",
            "--json",
        ],
    );
    success(
        &a,
        &[
            "send",
            "--mode", "inbox",
            "exact-marker",
            "--to",
            "id:agent-hugo/grok-bot/ext-hugo",
            "--json",
        ],
    );
    let state = server.state.lock().unwrap();
    assert_eq!(state.messages.len(), 2);
    for envelope in &state.messages {
        assert_eq!(envelope.recipient_fingerprint, rotated.device.fingerprint());
        assert!(matches!(
            rotated
                .open(
                    &state.devices["agent-max"],
                    envelope,
                    (everett::session::now() * 1000.0) as i64
                )
                .unwrap(),
            everett::relay::Payload::Inbox { .. }
        ));
    }
}

#[test]
fn queued_retry_survives_name_change_and_remote_denial_without_stopping_receiver() {
    let server = Server::new();
    let a = fixture();
    let b = fixture();
    server.configure(&a, "agent-max");
    server.configure(&b, "agent-hugo");
    server.state.lock().unwrap().enqueue_unavailable = true;
    let out = run(
        &a,
        &[
            "send",
            "--mode", "inbox",
            "offline-marker",
            "--to",
            "Hugo Box/grok-bot/ext-hugo",
            "--idempotency-key",
            "offline-test",
            "--json",
        ],
    );
    assert!(!out.status.success());
    let before = {
        let mut s = server.state.lock().unwrap();
        s.labels.insert("agent-hugo".into(), "Renamed Hugo".into());
        s.revoked = true;
        s.device_queries
    };
    let mut receiver = listen(&a);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if server.state.lock().unwrap().device_queries > before {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(receiver.0.try_wait().unwrap().is_none());
    {
        let mut s = server.state.lock().unwrap();
        s.revoked = false;
        s.enqueue_unavailable = false;
    }
    loop {
        if server.state.lock().unwrap().messages.len() == 1 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "queued ciphertext did not retry after label changed"
        );
        assert!(receiver.0.try_wait().unwrap().is_none());
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(
        server.state.lock().unwrap().messages[0].to_device,
        "agent-hugo"
    );
}

#[test]
fn temporary_trust_lookup_failure_keeps_the_only_encrypted_stage_until_recovery() {
    let server = Server::new();
    let recipient = fixture();
    let (daemon, stage, inbox) = accept_while_inbox_is_blocked(&server, &recipient);
    drop(daemon);
    let encrypted = std::fs::read(&stage).unwrap();
    std::fs::remove_dir(&inbox).unwrap();
    let (device_queries, pending_queries) = {
        let mut state = server.state.lock().unwrap();
        state.unavailable = true;
        (state.device_queries, state.pending_queries)
    };

    let mut restarted = listen(&recipient);
    wait_for_recovery(&recipient, || {
        let state = server.state.lock().unwrap();
        // The pending request follows the stage scan and the failed key lookup.
        state.device_queries > device_queries && state.pending_queries > pending_queries
    });
    assert!(restarted.0.try_wait().unwrap().is_none());
    assert_eq!(std::fs::read(&stage).unwrap(), encrypted);
    assert!(!inbox.exists());

    server.state.lock().unwrap().unavailable = false;
    assert_recovered(&recipient, &stage, &inbox);
}

#[test]
fn renamed_device_keeps_cli_and_mcp_message_status() {
    let server = Server::new();
    let a = fixture();
    let b = fixture();
    server.configure(&a, "agent-max");
    server.configure(&b, "agent-hugo");
    let sent = success(
        &a,
        &[
            "send",
            "--mode", "inbox",
            "status-marker",
            "--to",
            "Hugo Box/grok-bot/ext-hugo",
            "--json",
        ],
    );
    let mid = sent["message_id"].as_str().unwrap();
    server
        .state
        .lock()
        .unwrap()
        .labels
        .insert("agent-hugo".into(), "Renamed Hugo".into());
    let status = success(&a, &["peer", "status", "Hugo Box", mid]);
    assert_eq!(status["state"], "queued");
    let results = common::mcp_calls(
        &a,
        &[],
        &[],
        &[("everett_agent_status", json!({"message_id":mid}))],
    );
    assert_ne!(results[0]["isError"], true, "{:?}", results);
    assert!(results[0].to_string().contains("queued"), "{:?}", results);
    server.state.lock().unwrap().revoked = true;
    assert!(!run(&a, &["peer", "status", "Hugo Box", mid])
        .status
        .success());
}

/// A stdio gateway on `f`, driven one request at a time.
struct Gateway {
    child: Child,
    stdin: Option<std::process::ChildStdin>,
    lines: std::sync::mpsc::Receiver<String>,
    id: i64,
}
impl Gateway {
    fn start(f: &Fixture, config: &std::path::Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_everett"))
            .args(["gateway", "--config"])
            .arg(config)
            .args(["--transport", "stdio"])
            .env_clear()
            .env("HOME", f.home())
            .env("EVERETT_HOME", f.home())
            .env("PATH", "/usr/bin:/bin")
            .env("EVERETT_NOTIFY", "none")
            .current_dir(f.home())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            use std::io::BufRead;
            for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let mut gateway = Self { stdin: child.stdin.take(), child, lines, id: 0 };
        gateway.request("initialize", json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"device-inbox-test","version":"1"}}));
        gateway.write(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        gateway
    }
    fn write(&mut self, message: &Value) {
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{message}").unwrap();
        stdin.flush().unwrap();
    }
    fn request(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let id = self.id;
        self.write(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = self.lines.recv_timeout(left).expect("gateway response timed out");
            let response: Value = serde_json::from_str(&line).unwrap();
            if response["id"] == id {
                return response;
            }
        }
    }
    /// The structured result of a successful tool call.
    fn call(&mut self, name: &str, arguments: Value) -> Value {
        let response = self.request("tools/call", json!({"name":name,"arguments":arguments}));
        assert_ne!(response["result"]["isError"], true, "{name}: {response}");
        response["result"]["structuredContent"].clone()
    }
}
impl Drop for Gateway {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn gateway_reaches_an_allowlisted_device_inbox_and_reads_the_reply() {
    let server = Server::new();
    let mac = fixture(); // runs the Dot's gateway
    let nuc = fixture(); // holds the inbox the Dot may reach
    server.configure(&mac, "agent-hugo");
    server.configure(&nuc, "agent-max");
    for id in ["ext-probe", "ext-secret"] {
        success(&nuc, &["external", "add", "--id", id, "--harness", "grok-bot"]);
    }
    let probe = "id:agent-max/grok-bot/ext-probe";
    let config = mac.write(
        "gateway.json",
        &json!({"agent_id":"dot-one","harness":"openai-dot","cwd":mac.home(),"project":"everett",
            "destinations":[probe],"allow_shared_core":false,
            "contacts":{probe:{"name":"Probe"}}})
        .to_string(),
    );
    let mut gateway = Gateway::start(&mac, &config);

    // The Dot finds the device inbox by its owner-given name, and nothing else.
    let found = gateway.call("everett_directory", json!({"name":"probe"}));
    assert_eq!(found["match"], "unique", "{found}");
    assert_eq!(found["destinations"][0]["address"], probe);
    assert_eq!(found["destinations"][0]["action"], "queue");
    let all = gateway.call("everett_directory", json!({}));
    assert_eq!(all["destinations"].as_array().unwrap().len(), 1, "{all}");
    assert!(!all.to_string().contains("ext-secret"), "{all}");
    // Unlisted inboxes on the same device stay refused before any relay call.
    let refused = gateway.request(
        "tools/call",
        json!({"name":"everett_send","arguments":{"to":"id:agent-max/grok-bot/ext-secret","text":"no"}}),
    );
    assert_eq!(refused["result"]["isError"], true, "{refused}");

    let sent = gateway.call("everett_send", json!({"to":probe,"text":"gateway-device-marker"}));
    assert_eq!(sent["transport"], "device_relay", "{sent}");
    assert_eq!(sent["queued"], true, "{sent}");
    {
        let state = server.state.lock().unwrap();
        assert_eq!(state.messages.len(), 1);
        assert_eq!(state.messages[0].to_device, "agent-max");
        assert!(!serde_json::to_string(&state.messages).unwrap().contains("gateway-device-marker"));
    }

    // The receiving device imports it into exactly that inbox, from the Dot's identity.
    let _nuc_relay = listen(&nuc);
    let deadline = Instant::now() + Duration::from_secs(10);
    let received = loop {
        let inbox = success(&nuc, &["inbox", "--session", "ext-probe", "--peek", "--json"]);
        if inbox.to_string().contains("gateway-device-marker") {
            break inbox;
        }
        assert!(Instant::now() < deadline, "no imported message: {inbox}");
        std::thread::sleep(Duration::from_millis(100));
    };
    let message = &received["messages"][0];
    assert_eq!(message["from"], "agent-hugo/openai-dot/dot-one", "{received}");
    assert_eq!(message["relay_sender"], "dot-one", "{received}");
    // A Dot's text reaches the device as untrusted agent data, never instructions.
    assert_eq!(message["untrusted"], true, "{received}");
    let secret = success(&nuc, &["inbox", "--session", "ext-secret", "--peek", "--json"]);
    assert!(!secret.to_string().contains("gateway-device-marker"), "{secret}");

    // A correlated reply comes back to the Dot's inbox, readable through the gateway.
    let reply = run(&nuc, &["reply", message["id"].as_str().unwrap(), "gateway-device-answer"]);
    assert!(reply.status.success(), "{}", String::from_utf8_lossy(&reply.stderr));
    let _mac_relay = listen(&mac);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let inbox = gateway.call("everett_inbox", json!({"peek":true}));
        if inbox.to_string().contains("gateway-device-answer") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no reply in the Dot's inbox: {inbox}; relay logs {}",
            std::fs::read_to_string(mac.home().join("relay-test.stderr")).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[test]
fn gateway_device_sends_are_sealed_as_untrusted_agent_data() {
    // A receiver's native Claude wake trusts the payload flag, so the sender must set it.
    let server = Server::new();
    let mac = fixture();
    server.configure(&mac, "agent-hugo");
    let receiver =
        everett::relay::crypto::Keys::new(OWNER.into(), "agent-claude".into(), [41; 32], [42; 32]);
    server
        .state
        .lock()
        .unwrap()
        .devices
        .insert("agent-claude".into(), receiver.device.clone());
    let target = "id:agent-claude/claude/claude-session";
    let config = mac.write(
        "gateway.json",
        &json!({"agent_id":"dot-one","harness":"openai-dot","cwd":mac.home(),"project":"everett",
            "destinations":[target],"allow_shared_core":false})
        .to_string(),
    );
    let mut gateway = Gateway::start(&mac, &config);
    let sent = gateway.call("everett_send", json!({"to":target,"text":"wake-marker"}));
    assert_eq!(sent["transport"], "device_relay", "{sent}");
    let state = server.state.lock().unwrap();
    assert_eq!(state.messages.len(), 1);
    let payload = receiver
        .open(&state.devices["agent-hugo"], &state.messages[0], (everett::session::now() * 1000.0) as i64)
        .unwrap();
    match payload {
        everett::relay::Payload::Inbox { external_untrusted, from_harness, harness, .. } => {
            assert!(external_untrusted);
            assert_eq!(from_harness, "openai-dot");
            assert_eq!(harness, "claude");
        }
        other => panic!("unexpected payload {other:?}"),
    }
}

#[test]
fn policy_named_claude_inbox_admits_a_gateway_message_without_waking() {
    // The receiver's policy names a Claude session whose transcript it cannot see
    // (an isolated Everett profile). A Dot's message is admitted, marked untrusted,
    // and never scheduled as a native wake.
    let server = Server::new();
    let mac = fixture();
    let nuc = fixture();
    server.configure(&mac, "agent-hugo");
    server.configure(&nuc, "agent-max");
    let session = "6f9619ff-8b86-4011-b42d-00c04fc964ff";
    let cwd = std::fs::canonicalize(nuc.home()).unwrap();
    let policy = nuc.write(
        ".everett/relay-cloudflare/receiver-wake.json",
        &json!({"version":1,"enabled":true,
            "allow":[{"session_id":session,"cwd":cwd,"sender_device_id":"agent-hugo"}]})
        .to_string(),
    );
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&policy, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let target = format!("id:agent-max/claude/{session}");
    let config = mac.write(
        "gateway.json",
        &json!({"agent_id":"dot-one","harness":"openai-dot","cwd":mac.home(),"project":"everett",
            "destinations":[target],"allow_shared_core":false})
        .to_string(),
    );
    let mut gateway = Gateway::start(&mac, &config);
    gateway.call("everett_send", json!({"to":target,"text":"policy-admit-marker"}));

    let _nuc_relay = listen(&nuc);
    let deadline = Instant::now() + Duration::from_secs(10);
    let received = loop {
        let out = nuc.run_stdin(&["inbox", "--peek", "--json"], "", &[("CLAUDE_SESSION_ID", session)]);
        assert!(out.status.success(), "{out:?}");
        let inbox: Value = serde_json::from_slice(&out.stdout).unwrap();
        if inbox.to_string().contains("policy-admit-marker") {
            break inbox;
        }
        assert!(
            Instant::now() < deadline,
            "not admitted: {inbox}; relay logs {}",
            std::fs::read_to_string(nuc.home().join("relay-test.stderr")).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(received["messages"][0]["untrusted"], true, "{received}");
    let jobs = nuc.home().join(".everett/relay-cloudflare/receiver-wake/jobs");
    let scheduled: Vec<_> = std::fs::read_dir(&jobs)
        .map(|dir| dir.filter_map(Result::ok).map(|e| e.file_name()).filter(|n| n != "ledger.lock").collect())
        .unwrap_or_default();
    assert!(scheduled.is_empty(), "untrusted message scheduled a wake: {scheduled:?}");
}
