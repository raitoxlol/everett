mod common;
use common::{fixture, Fixture};
use serde_json::{json, Value};
use sha2::Digest;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const TOKEN: &str = "evt_cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

#[test]
fn device_revocation_uses_cloudflare_and_doctor_leaves_ssh_authorizations_unchanged() {
    let f = fixture();
    let server = Server::new();
    server.configure(&f);
    let ssh = f.write(".ssh/authorized_keys", "# keep\nssh-ed25519 fixture # everett-peer:synthetic-agent\n");
    let before = std::fs::read(&ssh).unwrap();
    let out = f.run(&["devices", "revoke", "synthetic-agent"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(server.calls.lock().unwrap().iter().any(|p| p == "/v2/relay/revokeAgent"));
    let out = f.run(&["doctor"]);
    assert!(out.status.success());
    assert!(f.stdout(&out).contains("SSH authorizations unchanged"));
    assert_eq!(std::fs::read(ssh).unwrap(), before);
}

#[test]
fn authored_session_directory_and_exposure_use_native_authenticated_operations() {
    let f = fixture();
    let server = Server::new();
    server.configure(&f);
    common::plant(&f, "claude.jsonl", ".claude/projects/app/c-1.jsonl");
    f.write(".everett/cards/c-1.md", "Shared session card");
    let out = f.run(&["relay", "expose", "c-1", "--harness", "claude"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let out = f.run(&["relay", "authors"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let rows: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(rows["sessions"][0]["author"], "account-author");
    assert_eq!(rows["sessions"][0]["target"], "id:synthetic-agent/claude/c-1");
    assert_eq!(rows["sessions"].as_array().unwrap().len(), 1);
    assert!(f.run(&["relay", "expose", "c-1", "--remove"]).status.success());
    let calls = server.calls.lock().unwrap();
    assert_eq!(calls.iter().filter(|path| path.as_str() == "/v2/relay/sessionDirectory").count(), 2);
    assert_eq!(calls.iter().filter(|path| path.as_str() == "/v2/relay/exposeSession").count(), 2);
    assert!(!calls.iter().any(|path| path == "/v2/relay/devices"));
}

#[test]
fn mcp_directory_keeps_device_bundles_and_authors_is_separate() {
    let f = fixture();
    let server = Server::new();
    server.configure(&f);
    let calls = common::mcp_calls(&f, &[], &[], &[
        ("everett_agent_relay", json!({"action":"directory"})),
        ("everett_agent_relay", json!({"action":"authors"})),
    ]);
    assert_ne!(calls[0]["isError"], true, "{}", calls[0]);
    let devices = common::tool_json(&calls[0]);
    let bundles = devices.get("result").unwrap_or(&devices);
    assert!(bundles.is_array(), "{devices}");
    assert_eq!(bundles[0]["deviceId"], "synthetic-agent");
    assert_ne!(calls[1]["isError"], true, "{}", calls[1]);
    let authors = common::tool_json(&calls[1]);
    assert_eq!(authors["sessions"][0]["author"], "account-author");
    let paths = server.calls.lock().unwrap();
    assert_eq!(paths.iter().filter(|p| *p == "/v2/relay/devices").count(), 1);
    assert_eq!(paths.iter().filter(|p| *p == "/v2/relay/sessionDirectory").count(), 2);
    drop(paths);
    let cli = f.run(&["relay", "directory"]);
    assert!(cli.status.success());
    let bundles: Value = serde_json::from_slice(&cli.stdout).unwrap();
    assert_eq!(bundles.get("result").unwrap_or(&bundles)[0]["deviceId"], "synthetic-agent");
}

#[test]
fn cli_authors_lists_session_cards_without_fetching_device_bundles() {
    let f = fixture();
    let server = Server::new();
    server.configure(&f);
    let out = f.run(&["relay", "authors"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let authors: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(authors["sessions"][0]["author"], "account-author");
    assert!(!server.calls.lock().unwrap().iter().any(|p| p == "/v2/relay/devices"));
}

#[test]
fn inbox_admin_subcommands_hit_named_operations_and_address_dry_run_stays_local() {
    let f = fixture();
    let server = Server::new();
    server.configure(&f);

    let out = f.run(&["relay", "register-inbox", "claude@wmm.10462", "--harness", "claude", "--session", "inbox-b"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let out = f.run(&["relay", "grant-inbox", "claude@wmm.10462", "--sender-owner", "[\"issuer\",\"org\",\"org-b\"]", "--sender-device", "agent-b"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let out = f.run(&["relay", "revoke-inbox-grant", "grant-0123456789abcdef0123456789abcdef"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let out = f.run(&["relay", "resolve-inbox", "claude@wmm.10462"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let resolved: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(resolved["grantId"], "grant-0123456789abcdef0123456789abcdef");
    assert_eq!(resolved["session"], "inbox-b");
    assert_eq!(resolved["device"]["deviceId"], "other-agent");

    let bodies = server.bodies.lock().unwrap();
    for (path, args) in [
        ("/v2/relay/registerInbox", json!({"address":"claude@wmm.10462","harness":"claude","session":"inbox-b"})),
        ("/v2/relay/grantInbox", json!({"address":"claude@wmm.10462","senderOwner":"[\"issuer\",\"org\",\"org-b\"]","senderDeviceId":"agent-b"})),
        ("/v2/relay/revokeInboxGrant", json!({"grantId":"grant-0123456789abcdef0123456789abcdef"})),
        ("/v2/relay/resolveInbox", json!({"address":"claude@wmm.10462"})),
    ] {
        assert!(bodies.iter().any(|(p, a)| p == path && *a == args), "missing {path} with {args}: {bodies:?}");
    }
    drop(bodies);

    let before = server.calls.lock().unwrap().len();
    let out = f.run(&["send", "hi", "--to", "claude@wmm.10462", "--mode", "inbox", "--dry-run"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let dry: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(dry["transport"], "cloudflare");
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["mode"], "inbox");
    assert_eq!(server.calls.lock().unwrap().len(), before, "dry run must not hit the relay");
}

#[test]
fn shared_thread_cli_maps_create_show_send_and_read_and_persists_encrypted_retry() {
    const THREAD_ID: &str = "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee";
    let f = fixture();
    let server = Server::new();
    server.configure(&f);
    let key_hash = format!(
        "{:x}",
        sha2::Sha256::digest(
            json!(["synthetic-owner", "synthetic-agent"])
                .to_string()
                .as_bytes()
        )
    );
    let key_path = format!(".everett/relay-cloudflare/keys-{key_hash}.json");
    f.write(
        &key_path,
        &json!({"signing":hex::encode([1; 32]),"encryption":hex::encode([2; 32])}).to_string(),
    );

    server.thread_create_failures.store(true, Ordering::SeqCst);
    let out = f.run(&[
        "thread",
        "create",
        "--from",
        "alice@zone-a",
        "--to",
        "bob@zone-b",
    ]);
    assert!(
        !out.status.success(),
        "first synthetic create request should fail for retry coverage"
    );
    let bodies = server.bodies.lock().unwrap();
    let first_create_key = bodies
        .iter()
        .find(|(path, _)| path == "/v2/relay/threadCreate")
        .unwrap_or_else(|| {
            panic!(
                "missing synthetic threadCreate request; stderr: {}; bodies: {bodies:?}",
                String::from_utf8_lossy(&out.stderr),
            )
        })
        .1["idempotencyKey"]
        .clone();
    drop(bodies);
    let out = f.run(&[
        "thread",
        "create",
        "--from",
        "alice@zone-a",
        "--to",
        "bob@zone-b",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let second_create_key = server
        .bodies
        .lock()
        .unwrap()
        .iter()
        .filter(|(path, _)| path == "/v2/relay/threadCreate")
        .nth(1)
        .unwrap()
        .1["idempotencyKey"]
        .clone();
    assert_eq!(
        first_create_key, second_create_key,
        "implicit create retry must reuse its request key"
    );

    let out = f.run(&[
        "thread",
        "create",
        "--from",
        "alice@zone-a",
        "--to",
        "bob@zone-b",
        "--idempotency-key",
        "create-key",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = f.run(&[
        "thread",
        "show",
        "--creator-owner",
        "synthetic-owner",
        "--thread-id",
        THREAD_ID,
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = f.run(&[
        "thread",
        "send",
        "--creator-owner",
        "synthetic-owner",
        "--thread-id",
        THREAD_ID,
        "private synthetic text",
        "--idempotency-key",
        "message-key",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = f.run(&[
        "thread",
        "send",
        "--creator-owner",
        "synthetic-owner",
        "--thread-id",
        THREAD_ID,
        "private synthetic text",
        "--idempotency-key",
        "message-key",
    ]);
    assert!(
        out.status.success(),
        "same-key exact retry failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let sends: Vec<_> = server
        .bodies
        .lock()
        .unwrap()
        .iter()
        .filter(|(path, _)| path == "/v2/relay/threadSend")
        .cloned()
        .collect();
    assert_eq!(sends.len(), 2);
    assert_eq!(sends[0].1, sends[1].1);
    assert!(!sends[0].1.to_string().contains("private synthetic text"));
    let out = f.run(&[
        "thread",
        "send",
        "--creator-owner",
        "synthetic-owner",
        "--thread-id",
        THREAD_ID,
        "changed synthetic text",
        "--idempotency-key",
        "message-key",
    ]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("different text"));
    assert_eq!(
        server
            .bodies
            .lock()
            .unwrap()
            .iter()
            .filter(|(path, _)| path == "/v2/relay/threadSend")
            .count(),
        2,
        "changed local retry must not be posted",
    );

    let out = f.run(&[
        "thread",
        "read",
        "--creator-owner",
        "synthetic-owner",
        "--thread-id",
        THREAD_ID,
        "--after-seq",
        "4",
        "--limit",
        "7",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let calls = server.bodies.lock().unwrap();
    assert!(calls.iter().any(|(path, args)| path == "/v2/relay/threadCreate" && *args == json!({
        "fromAddress":"alice@zone-a","toAddress":"bob@zone-b","idempotencyKey":"create-key"
    })));
    assert!(calls
        .iter()
        .any(|(path, args)| path == "/v2/relay/threadShow"
            && args["threadRef"]
                == json!({
                    "creatorOwner":"synthetic-owner","threadId":THREAD_ID
                })));
    assert!(calls
        .iter()
        .any(|(path, args)| path == "/v2/relay/threadRead"
            && *args
                == json!({
                    "threadRef":{"creatorOwner":"synthetic-owner","threadId":THREAD_ID},
                    "afterSeq":4,"limit":7
                })));
    let outbox = f.home().join(".everett/relay-cloudflare/thread-outbox");
    assert!(outbox.exists());
    let thread_dir = std::fs::read_dir(outbox)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let stored = std::fs::read_dir(thread_dir)
        .unwrap()
        .find_map(|entry| {
            let path = entry.ok()?.path();
            (path.extension().and_then(|ext| ext.to_str()) == Some("json")).then_some(path)
        })
        .unwrap();
    assert!(!std::fs::read_to_string(stored)
        .unwrap()
        .contains("private synthetic text"));
}

#[test]
fn shared_thread_cli_respects_local_cross_org_access_policy() {
    const THREAD_ID: &str = "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee";
    let f = fixture();
    let server = Server::new();
    server.configure(&f);
    let key_hash = format!(
        "{:x}",
        sha2::Sha256::digest(
            json!(["synthetic-owner", "synthetic-agent"])
                .to_string()
                .as_bytes()
        )
    );
    f.write(
        &format!(".everett/relay-cloudflare/keys-{key_hash}.json"),
        &json!({"signing":hex::encode([1; 32]),"encryption":hex::encode([2; 32])}).to_string(),
    );
    let send = [
        "thread",
        "send",
        "--creator-owner",
        "synthetic-owner",
        "--thread-id",
        THREAD_ID,
        "blocked synthetic text",
        "--idempotency-key",
        "blocked-send",
    ];
    set_access_policy(&f, "allowlist", false, json!([]), json!([]));
    let out = f.run(&send);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr)
        .contains("cross-org sends are disabled by local access policy"));
    set_access_policy(&f, "deny", true, json!([]), json!([]));
    let out = f.run(&send);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr)
        .contains("cross-org sends are disabled by local access policy"));
    assert!(!server
        .calls
        .lock()
        .unwrap()
        .iter()
        .any(|path| { path == "/v2/relay/threadShow" || path == "/v2/relay/threadSend" }));

    let members: [everett::relay::thread::ThreadMember; 2] =
        serde_json::from_value(thread_members()).unwrap();
    let thread_ref = everett::relay::thread::ThreadRef {
        creator_owner: "synthetic-owner".into(),
        thread_id: THREAD_ID.into(),
    };
    let remote_keys = everett::relay::crypto::Keys::new(
        "other-owner".into(),
        "other-agent".into(),
        [5; 32],
        [6; 32],
    );
    *server.thread_read_messages.lock().unwrap() = vec![stored_thread_message(
        &remote_keys,
        &members,
        &thread_ref,
        "remote-policy-message",
        "remote synthetic text",
    )];
    let read = [
        "thread",
        "read",
        "--creator-owner",
        "synthetic-owner",
        "--thread-id",
        THREAD_ID,
        "--after-seq",
        "0",
        "--limit",
        "20",
    ];
    set_access_policy(&f, "deny", true, json!([]), json!([]));
    let out = f.run(&read);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("mode: deny"));

    set_access_policy(
        &f,
        "allowlist",
        true,
        json!([]),
        json!([
            {"owner":"other-owner","device":"other-agent"}
        ]),
    );
    let out = f.run(&read);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("sender is blocked by local access policy")
    );

    set_access_policy(
        &f,
        "allowlist",
        true,
        json!([
            {"owner":"other-owner","device":"other-agent","address":"not-alice@zone-a"}
        ]),
        json!([]),
    );
    let out = f.run(&read);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("sender is not in local access allowlist")
    );

    set_access_policy(
        &f,
        "allowlist",
        true,
        json!([
            {"owner":"other-owner","device":"other-agent","address":"alice@zone-a"}
        ]),
        json!([]),
    );
    let out = f.run(&read);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let history: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(history["messages"][0]["text"], "remote synthetic text");

    let local_keys = everett::relay::crypto::Keys::new(
        "synthetic-owner".into(),
        "synthetic-agent".into(),
        [1; 32],
        [2; 32],
    );
    *server.thread_read_messages.lock().unwrap() = vec![stored_thread_message(
        &local_keys,
        &members,
        &thread_ref,
        "own-policy-message",
        "own synthetic text",
    )];
    set_access_policy(&f, "deny", true, json!([]), json!([]));
    let out = f.run(&read);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let history: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(history["messages"][0]["text"], "own synthetic text");
}

#[test]
fn shared_thread_cli_reuses_implicit_send_after_uncertain_failure() {
    const THREAD_ID: &str = "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee";
    let f = fixture();
    let server = Server::new();
    server.configure(&f);
    let key_hash = format!(
        "{:x}",
        sha2::Sha256::digest(
            json!(["synthetic-owner", "synthetic-agent"])
                .to_string()
                .as_bytes()
        )
    );
    f.write(
        &format!(".everett/relay-cloudflare/keys-{key_hash}.json"),
        &json!({"signing":hex::encode([1; 32]),"encryption":hex::encode([2; 32])}).to_string(),
    );
    server.thread_send_failures.store(true, Ordering::SeqCst);
    let args = [
        "thread",
        "send",
        "--creator-owner",
        "synthetic-owner",
        "--thread-id",
        THREAD_ID,
        "implicit private synthetic text",
    ];
    let failed = f.run(&args);
    assert!(
        !failed.status.success(),
        "first synthetic send should fail for retry coverage"
    );
    let first = server
        .bodies
        .lock()
        .unwrap()
        .iter()
        .find(|(path, _)| path == "/v2/relay/threadSend")
        .unwrap()
        .1
        .clone();
    let retried = f.run(&args);
    assert!(
        retried.status.success(),
        "implicit retry failed: {}",
        String::from_utf8_lossy(&retried.stderr)
    );
    let sends: Vec<_> = server
        .bodies
        .lock()
        .unwrap()
        .iter()
        .filter(|(path, _)| path == "/v2/relay/threadSend")
        .cloned()
        .collect();
    assert_eq!(sends.len(), 2);
    assert_eq!(sends[0].1, sends[1].1);
    assert!(!first
        .to_string()
        .contains("implicit private synthetic text"));
    let outbox = f.home().join(".everett/relay-cloudflare/thread-outbox");
    let thread_dir = std::fs::read_dir(outbox)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert!(!thread_dir.join("pending-send.json").exists());
}

#[test]
fn corrupted_outgoing_record_is_retained_without_killing_or_flooding_the_receiver() {
    let f = fixture();
    let server = Server::new();
    server.configure(&f);
    server.pending.store(1, Ordering::SeqCst);
    let path = f.write(".everett/relay-cloudflare/outgoing/corrupted.json", "{private-corrupt-receipt");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let mut child = listener(&f);
    // The counter advances before each response; four means two reconciliations completed.
    until_with_timeout(Duration::from_secs(25), || {
        server.pending.load(Ordering::SeqCst) >= 4 || child.0.try_wait().unwrap().is_some()
    });
    if child.0.try_wait().unwrap().is_some() {
        let mut errors = String::new();
        child.0.stderr.take().unwrap().read_to_string(&mut errors).unwrap();
        panic!("corrupted local receipt killed receiver: {errors}");
    }
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "{private-corrupt-receipt");
    child.0.kill().unwrap();
    child.0.wait().unwrap();
    let mut errors = String::new();
    child.0.stderr.take().unwrap().read_to_string(&mut errors).unwrap();
    assert_eq!(errors.matches("local outgoing record is unreadable").count(), 1);
    assert!(!errors.contains("private-corrupt-receipt"));
}

#[test]
fn incomplete_inbox_row_is_retained_and_does_not_panic_the_receiver() {
    let f = fixture();
    let server = Server::new();
    server.configure(&f);
    server.pending.store(1, Ordering::SeqCst);
    // inbox::read yields only objects with id and text. Missing relay fields used
    // to panic Map indexing inside reconcile and kill the process.
    let body = "\
{\"id\":\"local-only\",\"text\":\"ordinary local message\"}\n\
{\"id\":\"missing-sender\",\"text\":\"kept\",\"relay_owner\":\"synthetic-owner\",\"relay_recipient_device\":\"synthetic-agent\"}\n\
not-json\n\
{\"id\":\"no-text\",\"relay_owner\":\"synthetic-owner\"}\n";
    let path = f.write(".everett/inbox/receiver-regression.jsonl", body);
    f.write(
        ".everett/inbox/receiver-regression.done",
        "local-only\nmissing-sender\nno-text\n",
    );
    let mut child = listener(&f);
    until(|| server.pending.load(Ordering::SeqCst) >= 3 || child.0.try_wait().unwrap().is_some());
    if child.0.try_wait().unwrap().is_some() {
        let mut errors = String::new();
        child.0.stderr.take().unwrap().read_to_string(&mut errors).unwrap();
        panic!("incomplete inbox row killed receiver: {errors}");
    }
    assert_eq!(std::fs::read_to_string(&path).unwrap(), body);
    assert!(!server.calls.lock().unwrap().iter().any(|call| call == "/v2/relay/observe"));
    child.0.kill().unwrap();
    child.0.wait().unwrap();
    let mut errors = String::new();
    child.0.stderr.take().unwrap().read_to_string(&mut errors).unwrap();
    assert!(!errors.contains("panicked"), "{errors}");
    assert!(!errors.contains("no entry found for key"), "{errors}");
}

struct Server {
    url: String,
    pending: Arc<AtomicUsize>,
    revoked: Arc<AtomicBool>,
    calls: Arc<Mutex<Vec<String>>>,
    labels_missing: Arc<AtomicBool>,
    device_error: Arc<Mutex<Option<String>>>,
    registration_failures: Arc<AtomicBool>,
    thread_create_failures: Arc<AtomicBool>,
    thread_send_failures: Arc<AtomicBool>,
    thread_read_messages: Arc<Mutex<Vec<Value>>>,
    pending_times: Arc<Mutex<Vec<Instant>>>,
    pending_completed: Arc<AtomicUsize>,
    bodies: Arc<Mutex<Vec<(String, Value)>>>,
}
impl Server {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let pending = Arc::new(AtomicUsize::new(0));
        let revoked = Arc::new(AtomicBool::new(false));
        let calls = Arc::new(Mutex::new(Vec::new()));
        let labels_missing = Arc::new(AtomicBool::new(false));
        let missing = labels_missing.clone();
        let device_error = Arc::new(Mutex::new(None::<String>));
        let denial = device_error.clone();
        let registration_failures = Arc::new(AtomicBool::new(false));
        let failures = registration_failures.clone();
        let thread_create_failures = Arc::new(AtomicBool::new(false));
        let thread_failures = thread_create_failures.clone();
        let thread_send_failures = Arc::new(AtomicBool::new(false));
        let send_failures = thread_send_failures.clone();
        let thread_read_messages = Arc::new(Mutex::new(Vec::new()));
        let read_messages = thread_read_messages.clone();
        let pending_times = Arc::new(Mutex::new(Vec::new()));
        let times = pending_times.clone();
        let pending_completed = Arc::new(AtomicUsize::new(0));
        let completed = pending_completed.clone();
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let b = bodies.clone();
        let (p, r, c) = (pending.clone(), revoked.clone(), calls.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let (path, args) = request(&mut stream);
                c.lock().unwrap().push(path.clone());
                b.lock().unwrap().push((path.clone(), args.clone()));
                if path == "/v2/relay/pending" {
                    times.lock().unwrap().push(Instant::now());
                }
                let (status, result) = if r.load(Ordering::SeqCst) {
                    (401, json!({"error":"invalid_token"}))
                } else {
                    match path.as_str() {
                        "/v2/relay/whoami" => (
                            200,
                            json!({"result":{"owner":"synthetic-owner","deviceId":"synthetic-agent","role":"member"}}),
                        ),
                        "/v2/relay/register" if failures.swap(false, Ordering::SeqCst) => {
                            (503, json!({"error":"service_unavailable"}))
                        }
                        "/v2/relay/register" => (200, json!({"result":null})),
                        "/v2/relay/observe" => (200, json!({"result":null})),
                        "/v2/relay/revokeAgent" => {
                            assert_eq!(args, json!({"deviceId":"synthetic-agent"}));
                            (200, json!({"result":null}))
                        }
                        "/v2/relay/exposeSession" => {
                            assert_eq!(args["session"], "c-1");
                            assert!(args.get("author").is_none());
                            if args["remove"] != true {
                                assert_eq!(args["harness"], "claude");
                                assert_eq!(args["card"], "Shared session card");
                            }
                            (200, json!({"result":null}))
                        }
                        "/v2/relay/sessionDirectory" => {
                            let first = args["cursor"].is_null();
                            let sessions = if first { json!([{"owner":"synthetic-owner","author":"account-author",
                                "agent":"synthetic-agent","session":"c-1","harness":"claude","card":"Shared session card",
                                "updated_at":1000.0,"target":"id:synthetic-agent/claude/c-1"}]) } else { json!([]) };
                            (200, json!({"result":{"sessions":sessions,"isDone":!first,"continueCursor":"next"}}))
                        }
                        "/v2/relay/devices" if denial.lock().unwrap().is_some() => {
                            (403, json!({"error":denial.lock().unwrap().clone().unwrap(),"detail":TOKEN}))
                        }
                        "/v2/relay/devices" => {
                            let device = everett::relay::crypto::Keys::new(
                                "synthetic-owner".into(),
                                "synthetic-agent".into(),
                                [1; 32],
                                [2; 32],
                            )
                            .device;
                            (200, json!({"result":[device]}))
                        }
                        "/v2/relay/deviceLabels" if missing.load(Ordering::SeqCst) => {
                            (404, json!({"error":"not_found"}))
                        }
                        "/v2/relay/renameDevice" => {
                            assert_eq!(args, json!({"name":"renamed-fixture"}));
                            (
                                200,
                                json!({"result":{"labels":{"synthetic-agent":"renamed-fixture"}}}),
                            )
                        }
                        "/v2/relay/deviceLabels" => (
                            200,
                            json!({"result":{"labels":{"synthetic-agent":"fixture-nuc"}}}),
                        ),
                        "/v2/relay/pending" if p.fetch_add(1, Ordering::SeqCst) == 0 => {
                            (503, json!({"error":"service_unavailable"}))
                        }
                        "/v2/relay/pending" => (
                            200,
                            json!({"result":{"serverNow":(everett::session::now()*1000.0) as i64,"envelopes":[],"isDone":true,"continueCursor":"0","padding":"x".repeat(100_000)}}),
                        ),
                        "/v2/relay/registerInbox" => (
                            200,
                            json!({"result":{"address":args["address"],"owner":"synthetic-owner","deviceId":"synthetic-agent","harness":args["harness"],"session":args["session"],"status":"active"}}),
                        ),
                        "/v2/relay/grantInbox" => (
                            200,
                            json!({"result":{"grantId":"grant-0123456789abcdef0123456789abcdef","address":args["address"],"owner":"synthetic-owner","deviceId":"synthetic-agent","harness":"claude","session":"inbox-b","senderOwner":args["senderOwner"],"senderDeviceId":args["senderDeviceId"],"status":"active"}}),
                        ),
                        "/v2/relay/revokeInboxGrant" => (
                            200,
                            json!({"result":{"grantId":args["grantId"],"status":"revoked"}}),
                        ),
                        "/v2/relay/resolveInbox" => {
                            let device = everett::relay::crypto::Keys::new(
                                "other-owner".into(),
                                "other-agent".into(),
                                [5; 32],
                                [6; 32],
                            )
                            .device;
                            (
                                200,
                                json!({"result":{"address":args["address"],"owner":"other-owner","device":device,"harness":"claude","session":"inbox-b","grantId":"grant-0123456789abcdef0123456789abcdef"}}),
                            )
                        }
                        "/v2/relay/threadCreate"
                            if thread_failures.swap(false, Ordering::SeqCst) =>
                        {
                            (503, json!({"error":"service_unavailable"}))
                        }
                        "/v2/relay/threadCreate" => (
                            200,
                            json!({"result":{"threadRef":{"creatorOwner":"synthetic-owner","threadId":"eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee"},"members":thread_members(),"createdAt":1000,"idempotencyKey":args["idempotencyKey"]}}),
                        ),
                        "/v2/relay/threadShow" => (
                            200,
                            json!({"result":{"threadRef":args["threadRef"],"members":thread_members(),"createdAt":1000,"lastSeq":0,"state":"active"}}),
                        ),
                        "/v2/relay/threadSend" if send_failures.swap(false, Ordering::SeqCst) => {
                            (503, json!({"error":"service_unavailable"}))
                        }
                        "/v2/relay/threadSend" => (
                            200,
                            json!({"result":{"state":"stored","threadRef":args["threadRef"],"seq":1,"messageId":args["post"]["context"]["messageId"],"idempotencyKey":args["post"]["context"]["idempotencyKey"]}}),
                        ),
                        "/v2/relay/threadRead" => {
                            let messages = read_messages.lock().unwrap().clone();
                            (
                                200,
                                json!({"result":{"threadRef":args["threadRef"],"members":thread_members(),"messages":messages,"nextAfterSeq":args["afterSeq"],"hasMore":false}}),
                            )
                        }
                        _ => (404, json!({"error":"unsupported"})),
                    }
                };
                let body = result.to_string();
                let sent = write!(stream, "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                if sent.is_ok() && path == "/v2/relay/pending" && status == 200 {
                    completed.fetch_add(1, Ordering::SeqCst);
                }
            }
        });
        Self {
            url,
            pending,
            revoked,
            calls,
            labels_missing,
            device_error,
            registration_failures,
            thread_create_failures,
            thread_send_failures,
            thread_read_messages,
            pending_times,
            pending_completed,
            bodies,
        }
    }
    fn configure(&self, f: &Fixture) {
        f.write(
            ".everett/config.toml",
            &format!("[auth]\nprovider = 'cloudflare'\nissuer = '{}'\n", self.url),
        );
        f.write(".everett/cloudflare-auth.json", &json!({"issuer":self.url,"owner":"synthetic-owner","agent_id":"synthetic-agent","device_name":"test-device","token":TOKEN,"expires_at":(everett::session::now()*1000.0) as u64+120_000}).to_string());
        f.write(".everett/auth.json", "synthetic-old-oidc");
    }
}

fn thread_members() -> Value {
    let alice = everett::relay::crypto::Keys::new(
        "synthetic-owner".into(),
        "synthetic-agent".into(),
        [1; 32],
        [2; 32],
    )
    .device;
    let bob = everett::relay::crypto::Keys::new(
        "other-owner".into(),
        "other-agent".into(),
        [5; 32],
        [6; 32],
    )
    .device;
    json!([
        {
            "address":"alice@zone-a","owner":alice.owner,"agentId":alice.device_id,
            "harness":"claude","session":"alice-session","fingerprint":alice.fingerprint(),
            "grantId":"grant-alice","device":alice
        },
        {
            "address":"bob@zone-b","owner":bob.owner,"agentId":bob.device_id,
            "harness":"codex","session":"bob-session","fingerprint":bob.fingerprint(),
            "grantId":"grant-bob","device":bob
        }
    ])
}

fn set_access_policy(f: &Fixture, mode: &str, external_send: bool, allowed: Value, blocked: Value) {
    let path = f.write(
        ".everett/access.json",
        &json!({
            "version":1,"mode":mode,"allow_external_send":external_send,"max_hops":3,
            "allowed_senders":allowed,"blocked_senders":blocked
        })
        .to_string(),
    );
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

fn stored_thread_message(
    keys: &everett::relay::crypto::Keys,
    members: &[everett::relay::thread::ThreadMember; 2],
    thread_ref: &everett::relay::thread::ThreadRef,
    key: &str,
    text: &str,
) -> Value {
    let post = everett::relay::thread::create_post(keys, thread_ref, members, key, text).unwrap();
    serde_json::to_value(everett::relay::thread::StoredThreadMessage {
        seq: 1,
        context: post.context,
        copy: post.copies[0].clone(),
        pair_signature: post.pair_signature,
        created_at: 1000,
    })
    .unwrap()
}

fn request(stream: &mut TcpStream) -> (String, Value) {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut data = Vec::new();
    let mut byte = [0u8; 1];
    while !data.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).unwrap();
        data.push(byte[0]);
        assert!(data.len() < 8192);
    }
    let headers = String::from_utf8(data).unwrap();
    assert!(headers.contains(TOKEN));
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
    (
        headers
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .to_string(),
        serde_json::from_slice(&body).unwrap(),
    )
}
struct Running(Child);
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn listener(f: &Fixture) -> Running {
    Running(
        Command::new(env!("CARGO_BIN_EXE_everett"))
            .arg("relay")
            .env_clear()
            .env("HOME", f.home())
            .env("EVERETT_HOME", f.home())
            .env("EVERETT_RELAY_TRANSPORT", "poll")
            .env("PATH", "/usr/bin:/bin")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    )
}
fn until(condition: impl FnMut() -> bool) {
    until_with_timeout(Duration::from_secs(15), condition);
}
fn until_with_timeout(timeout: Duration, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !condition() {
        assert!(
            Instant::now() < deadline,
            "native receiver did not reach expected state"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}
#[test]
fn idle_receiver_registers_once_across_polls_and_transient_failure() {
    let f = fixture();
    let server = Server::new();
    server.configure(&f);
    let mut child = listener(&f);
    until_with_timeout(Duration::from_secs(25), || {
        server.pending.load(Ordering::SeqCst) >= 3 || child.0.try_wait().unwrap().is_some()
    });
    assert!(child.0.try_wait().unwrap().is_none());
    child.0.kill().unwrap();
    child.0.wait().unwrap();
    let calls = server.calls.lock().unwrap();
    let registrations = calls.iter().filter(|p| p.as_str() == "/v2/relay/register").count();
    let polls = calls.iter().filter(|p| p.as_str() == "/v2/relay/pending").count();
    eprintln!("receiver request budget: {registrations} registrations, {polls} polls");
    assert_eq!(registrations, 1, "unchanged device registration repeated between polls");
    assert_eq!(polls, 3);
    assert_eq!(calls.iter().filter(|p| p.as_str() == "/v2/relay/whoami").count(), 2,
        "quiet maintenance added authentication requests beyond receiver startup");
}

fn webhook_retry_stops_after_authorization_change(change: &str) {
    let f = fixture();
    let server = Server::new();
    server.configure(&f);
    server.pending.store(1, Ordering::SeqCst);
    let private = |name: &str, body: &str| {
        let path = f.write(name, body);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        path
    };
    let bearer = private("webhook-test.key", "synthetic-webhook-key");
    private(".everett/relay-cloudflare/receiver-webhook.json", &json!({
        "version":1,"enabled":true,"activated_at":1,"rules":[{
            "id":"retry-rule","owner":"synthetic-owner","recipient_device":"synthetic-agent",
            "session":"ext-webhook-test","harness":"grok-bot","cooldown_seconds":3600,
            "url":"https://webhook-test.invalid/routine","bearer_file":bearer
        }]
    }).to_string());
    let last = everett::session::now() as i64;
    let ledger = private(".everett/relay-cloudflare/receiver-webhook/ledger.json", &json!({
        "version":1,"rules":{"retry-rule":last},"messages":{
            "retry-message":{"rule_id":"retry-rule","session":"ext-webhook-test","harness":"grok-bot",
                "state":"pending","attempts":1,"at":last}
        }
    }).to_string());
    let mut child = listener(&f);
    until_with_timeout(Duration::from_secs(25), || {
        server.pending_completed.load(Ordering::SeqCst) >= 3 || child.0.try_wait().unwrap().is_some()
    });
    assert!(child.0.try_wait().unwrap().is_none());
    match change {
        "logout" => std::fs::remove_file(f.home().join(".everett/cloudflare-auth.json")).unwrap(),
        "provider" => { f.write(".everett/config.toml", "[auth]\nprovider = 'oidc'\n"); }
        "credential" => {
            let path = f.home().join(".everett/cloudflare-auth.json");
            let mut credential: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            credential["token"] = json!("evt_dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd");
            std::fs::write(path, serde_json::to_vec(&credential).unwrap()).unwrap();
        }
        "backend" => server.revoked.store(true, Ordering::SeqCst),
        _ => unreachable!(),
    }
    let mut saved: Value = serde_json::from_slice(&std::fs::read(&ledger).unwrap()).unwrap();
    saved["rules"]["retry-rule"] = json!(everett::session::now() as i64 - 3600);
    let before = serde_json::to_vec(&saved).unwrap();
    let armed = ledger.with_extension("next");
    std::fs::write(&armed, &before).unwrap();
    std::fs::set_permissions(&armed, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::rename(armed, &ledger).unwrap();
    until_with_timeout(Duration::from_secs(12), || child.0.try_wait().unwrap().is_some());
    assert_eq!(child.0.try_wait().unwrap().unwrap().code(), Some(1));
    assert_eq!(std::fs::read(ledger).unwrap(), before, "webhook attempts changed after {change}");
    assert_eq!(server.pending_times.lock().unwrap().len(), 3,
        "authorization was deferred until the next inbox poll after {change}");
}

#[test]
fn pending_webhook_retry_stops_on_logout_during_idle_backoff() {
    webhook_retry_stops_after_authorization_change("logout");
}

#[test]
fn pending_webhook_retry_stops_on_provider_switch_during_idle_backoff() {
    webhook_retry_stops_after_authorization_change("provider");
}

#[test]
fn pending_webhook_retry_stops_on_credential_replacement_during_idle_backoff() {
    webhook_retry_stops_after_authorization_change("credential");
}

#[test]
fn pending_webhook_retry_stops_on_backend_revocation_during_idle_backoff() {
    webhook_retry_stops_after_authorization_change("backend");
}

#[test]
fn idle_polling_backs_off_while_local_claims_keep_five_second_maintenance() {
    let f = fixture();
    let server = Server::new();
    server.configure(&f);
    server.pending.store(1, Ordering::SeqCst);
    let mut child = listener(&f);
    until_with_timeout(Duration::from_secs(25), || {
        server.pending_times.lock().unwrap().len() >= 3 || child.0.try_wait().unwrap().is_some()
    });
    assert!(child.0.try_wait().unwrap().is_none());
    {
        let times = server.pending_times.lock().unwrap();
        let gaps: Vec<_> = times.windows(2).map(|pair| pair[1] - pair[0]).collect();
        eprintln!("idle pending gaps: {gaps:?}");
        assert!(gaps[0] >= Duration::from_secs(4), "{gaps:?}");
        assert!(gaps[1] >= Duration::from_secs(9), "idle polling did not back off: {gaps:?}");
    }
    let claimed_at = Instant::now();
    f.write(".everett/inbox/idle-claim.jsonl", &format!("{}\n", json!({
        "id":"local-claim", "text":"already consumed", "relay_owner":"synthetic-owner",
        "relay_recipient_device":"synthetic-agent", "relay_sender_owner":"synthetic-owner",
        "relay_message_id":"remote-claim","relay_origin":server.url
    })));
    f.write(".everett/inbox/idle-claim.done", "local-claim\n");
    until_with_timeout(Duration::from_secs(8), || {
        server.calls.lock().unwrap().iter().any(|path| path == "/v2/relay/observe")
    });
    assert!(claimed_at.elapsed() < Duration::from_secs(8));
    until_with_timeout(Duration::from_secs(8), || server.pending_times.lock().unwrap().len() >= 4);
    let times = server.pending_times.lock().unwrap();
    assert!(times[3] - times[2] < Duration::from_secs(14), "local work did not reset idle polling: {times:?}");
    drop(times);
    server.revoked.store(true, Ordering::SeqCst);
    until_with_timeout(Duration::from_secs(8), || child.0.try_wait().unwrap().is_some());
    assert_eq!(child.0.try_wait().unwrap().unwrap().code(), Some(1));
}

#[test]
fn receiver_retries_failed_registration_before_polling_and_registers_after_restart() {
    let f = fixture();
    let server = Server::new();
    server.configure(&f);
    server.registration_failures.store(true, Ordering::SeqCst);
    server.pending.store(1, Ordering::SeqCst);
    let mut child = listener(&f);
    until(|| server.pending.load(Ordering::SeqCst) >= 2);
    child.0.kill().unwrap();
    child.0.wait().unwrap();
    {
        let calls = server.calls.lock().unwrap();
        let operations: Vec<_> = calls.iter().filter(|p| p.as_str() != "/v2/relay/whoami").map(String::as_str).collect();
        assert_eq!(operations, ["/v2/relay/register", "/v2/relay/register", "/v2/relay/pending"]);
    }
    let previous_calls = server.calls.lock().unwrap().len();
    let mut restarted = listener(&f);
    until(|| server.pending.load(Ordering::SeqCst) >= 3);
    restarted.0.kill().unwrap();
    restarted.0.wait().unwrap();
    let calls = server.calls.lock().unwrap();
    let operations: Vec<_> = calls[previous_calls..].iter().filter(|p| p.as_str() != "/v2/relay/whoami").map(String::as_str).collect();
    assert_eq!(operations, ["/v2/relay/register", "/v2/relay/pending"]);
}

#[test]
fn transient_pending_failure_reconnects_large_page_then_revocation_stops() {
    let f = fixture();
    let server = Server::new();
    server.configure(&f);
    let original = std::fs::read(f.home().join(".everett/cloudflare-auth.json")).unwrap();
    let mut child = listener(&f);
    until(|| server.pending.load(Ordering::SeqCst) >= 2);
    assert!(child.0.try_wait().unwrap().is_none());
    server.revoked.store(true, Ordering::SeqCst);
    until(|| child.0.try_wait().unwrap().is_some());
    assert_eq!(child.0.try_wait().unwrap().unwrap().code(), Some(1));
    let mut errors = String::new();
    child
        .0
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut errors)
        .unwrap();
    assert!(errors.contains("retrying in 5s"), "{errors}");
    assert!(
        !errors.contains("invalid response"),
        "large pending response was rejected: {errors}"
    );
    assert!(!errors.contains(TOKEN));
    assert_eq!(
        std::fs::read(f.home().join(".everett/cloudflare-auth.json")).unwrap(),
        original
    );
    assert_eq!(
        std::fs::read_to_string(f.home().join(".everett/auth.json")).unwrap(),
        "synthetic-old-oidc"
    );
    assert!(!f.home().join(".everett/relay").exists());
}
#[test]
fn provider_switch_stops_native_listener_without_using_oidc() {
    let f = fixture();
    let server = Server::new();
    server.configure(&f);
    let mut child = listener(&f);
    until(|| server.pending.load(Ordering::SeqCst) >= 1);
    f.write(".everett/config.toml", "[auth]\nprovider = 'oidc'\n");
    let count = server.calls.lock().unwrap().len();
    until(|| child.0.try_wait().unwrap().is_some());
    assert_eq!(child.0.try_wait().unwrap().unwrap().code(), Some(1));
    assert_eq!(server.calls.lock().unwrap().len(), count);
    assert!(!f.home().join(".everett/relay").exists());
}
#[test]
fn same_owner_credential_replacement_stops_before_another_request() {
    let f = fixture();
    let server = Server::new();
    server.configure(&f);
    let mut child = listener(&f);
    until(|| server.pending.load(Ordering::SeqCst) >= 1);
    let path = f.home().join(".everett/cloudflare-auth.json");
    let mut replacement: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    replacement["agent_id"] = json!("synthetic-replacement-agent");
    replacement["token"] =
        json!("evt_dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd");
    let bytes = serde_json::to_vec(&replacement).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    let count = server.calls.lock().unwrap().len();
    until(|| child.0.try_wait().unwrap().is_some());
    assert_eq!(child.0.try_wait().unwrap().unwrap().code(), Some(1));
    assert_eq!(server.calls.lock().unwrap().len(), count);
    let mut errors = String::new();
    child
        .0
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut errors)
        .unwrap();
    assert!(errors.contains("signed-in identity changed"), "{errors}");
    assert!(!errors.contains(TOKEN));
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(
        std::fs::read_to_string(f.home().join(".everett/auth.json")).unwrap(),
        "synthetic-old-oidc"
    );
    assert!(!f.home().join(".everett/relay").exists());
}
#[test]
fn relay_device_listing_shows_advisory_names_and_preserves_json_bundles() {
    let f = fixture();
    let server = Server::new();
    server.configure(&f);
    let out = f.run(&["relay", "devices", "--names"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = f.stdout(&out);
    assert!(text.contains("fixture-nuc"), "{text}");
    assert!(text.contains("synthetic-agent"));
    assert!(text.contains("not signed"));
    let raw = f.run(&["relay", "devices", "--json"]);
    assert!(raw.status.success());
    let bundles: Value = serde_json::from_slice(&raw.stdout).unwrap();
    assert_eq!(bundles[0].as_object().unwrap().len(), 5);
    assert!(bundles[0].get("name").is_none());
    let legacy = f.run(&["relay", "devices"]);
    assert_eq!(raw.stdout, legacy.stdout);
    server.labels_missing.store(true, Ordering::SeqCst);
    let fallback = f.run(&["relay", "devices", "--names"]);
    assert!(fallback.status.success());
    assert!(f.stdout(&fallback).contains("Names unavailable"));
    assert!(f.stdout(&fallback).contains("(unnamed)"));
    let renamed = f.run(&["relay", "rename", "renamed-fixture"]);
    assert!(renamed.status.success());
    assert!(f.stdout(&renamed).contains("renamed-fixture"));
    let count = server.calls.lock().unwrap().len();
    let invalid = f.run(&["relay", "rename", "\x1b[31m"]);
    assert!(!invalid.status.success());
    assert_eq!(server.calls.lock().unwrap().len(), count);
}

#[test]
fn device_listing_uses_cloudflare_without_a_registry_fallback() {
    let f = fixture();
    let server = Server::new();
    server.configure(&f);
    let out = f.run(&["devices", "--json"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(server.calls.lock().unwrap().iter().any(|path| path == "/v2/relay/devices"));
}

#[test]
fn missing_device_bundle_has_an_actionable_error_without_echoing_server_secrets() {
    let f = fixture();
    let server = Server::new();
    server.configure(&f);
    *server.device_error.lock().unwrap() = Some("device_unavailable".into());
    let out = f.run(&["relay", "devices"]);
    assert!(!out.status.success());
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(text.contains("device_unavailable"), "{text}");
    assert!(text.contains("registered key bundle"), "{text}");
    assert!(!text.contains(TOKEN));
    *server.device_error.lock().unwrap() = Some(TOKEN.into());
    let unknown = f.run(&["relay", "devices"]);
    assert!(!unknown.status.success());
    assert!(!String::from_utf8_lossy(&unknown.stderr).contains(TOKEN));
    assert!(!String::from_utf8_lossy(&unknown.stdout).contains(TOKEN));
}

#[test]
fn access_cli_manages_local_policy_and_syncs_relay_grants() {
    let f = fixture();
    let server = Server::new();
    server.configure(&f);

    let show = f.run(&["access", "--json"]);
    assert!(show.status.success(), "{}", String::from_utf8_lossy(&show.stderr));
    let initial: Value = serde_json::from_slice(&show.stdout).unwrap();
    assert_eq!(initial["policy"]["mode"], "allowlist");
    assert_eq!(initial["policy"]["allow_external_send"], true);
    assert_eq!(initial["policy"]["max_hops"], 3);

    let set = f.run(&[
        "permissions",
        "set",
        "--mode",
        "same-account",
        "--external-send",
        "off",
        "--max-hops",
        "2",
        "--json",
    ]);
    assert!(set.status.success(), "{}", String::from_utf8_lossy(&set.stderr));
    let updated: Value = serde_json::from_slice(&set.stdout).unwrap();
    assert_eq!(updated["policy"]["mode"], "same-account");
    assert_eq!(updated["policy"]["allow_external_send"], false);
    assert_eq!(updated["policy"]["max_hops"], 2);

    let allow = f.run(&[
        "access",
        "allow",
        "--owner",
        "other-owner",
        "--device",
        "other-agent",
        "--address",
        "claude@wmm.10462",
        "--label",
        "Alice",
        "--sync",
        "--json",
    ]);
    assert!(allow.status.success(), "{}", String::from_utf8_lossy(&allow.stderr));
    let allowed: Value = serde_json::from_slice(&allow.stdout).unwrap();
    assert_eq!(allowed["policy"]["allowed_senders"].as_array().unwrap().len(), 1);
    assert_eq!(allowed["grant"]["grantId"], "grant-0123456789abcdef0123456789abcdef");
    assert!(server.calls.lock().unwrap().iter().any(|p| p == "/v2/relay/grantInbox"));

    let deny = f.run(&["access", "deny", "--owner", "other-owner", "--reason", "paused", "--json"]);
    assert!(deny.status.success(), "{}", String::from_utf8_lossy(&deny.stderr));
    let denied: Value = serde_json::from_slice(&deny.stdout).unwrap();
    assert!(denied["policy"]["allowed_senders"].as_array().unwrap().is_empty());
    assert_eq!(denied["policy"]["blocked_senders"].as_array().unwrap().len(), 1);

    let reset = f.run(&["access", "reset", "--json"]);
    assert!(reset.status.success(), "{}", String::from_utf8_lossy(&reset.stderr));
    let clean: Value = serde_json::from_slice(&reset.stdout).unwrap();
    assert_eq!(clean["policy"]["mode"], "allowlist");
    assert_eq!(clean["policy"]["allow_external_send"], true);
    assert!(clean["policy"]["blocked_senders"].as_array().unwrap().is_empty());
}
