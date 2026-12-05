use super::*;
use std::collections::VecDeque;
use std::sync::Condvar;
use std::sync::atomic::{AtomicBool, Ordering};

struct RunFixture {
    c: Ctx,
    cfg: Value,
    port: u16,
    identity: Value,
    args: Value,
    started: Arc<(Mutex<bool>, Condvar)>,
    release: Arc<(Mutex<bool>, Condvar)>,
    init_delay: Arc<AtomicBool>,
    slow_exchange: Arc<AtomicBool>,
    init_started: Arc<(Mutex<bool>, Condvar)>,
    init_release: Arc<(Mutex<bool>, Condvar)>,
}

impl RunFixture {
    fn start(&self) -> Value {
        success(&native_call(
            self.port,
            'a',
            "everett_start",
            self.args.clone(),
        ))
    }

    fn status_response(&self) -> Value {
        success(&native_call(
            self.port,
            'a',
            "everett_start_status",
            json!({
                "identity_handle": self.identity["identity_handle"],
                "request_id": self.args["request_id"],
            }),
        ))
    }

    fn status(&self) -> Value {
        self.status_response()["reconciliation"].clone()
    }

    fn restart(&self) -> u16 {
        self.c.spawn_http({
            let mut command = self.c.oauth_command(&self.cfg);
            command.env("EVERETT_T3_MCP_TOKEN", "synthetic-run-state-fixture");
            command
        })
    }

    fn delay_next_initialize(&self) {
        self.init_delay.store(true, Ordering::SeqCst);
    }

    fn wait_initialize_started(&self) {
        let (lock, wake) = &*self.init_started;
        let mut seen = lock.lock().unwrap();
        while !*seen { let (guard, elapsed) = wake.wait_timeout(seen, Duration::from_secs(5)).unwrap(); assert!(!elapsed.timed_out()); seen = guard; }
    }

    fn wait_started(&self) {
        let (lock, wake) = &*self.started;
        let mut seen = lock.lock().unwrap();
        while !*seen { let (guard, elapsed) = wake.wait_timeout(seen, Duration::from_secs(5)).unwrap(); assert!(!elapsed.timed_out()); seen = guard; }
    }

    fn release_initialize(&self) {
        let (lock, wake) = &*self.init_release;
        *lock.lock().unwrap() = true;
        wake.notify_all();
    }
}

fn run_fixture(modes: &[&str], thread_only: bool) -> RunFixture {
    let c = ctx();
    let issuer = fake_issuer();
    issuer.grant(
        &access('a'),
        "run-state-test",
        json!({"everett_account":"github:alice"}),
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/mcp", listener.local_addr().unwrap());
    let modes = Arc::new(Mutex::new(
        modes.iter().map(|s| s.to_string()).collect::<VecDeque<_>>(),
    ));
    let server_modes = modes.clone();
    let started = Arc::new((Mutex::new(false), Condvar::new()));
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let init_delay = Arc::new(AtomicBool::new(false));
    let slow_exchange = Arc::new(AtomicBool::new(false));
    let init_started = Arc::new((Mutex::new(false), Condvar::new()));
    let init_release = Arc::new((Mutex::new(false), Condvar::new()));
    let server_started = started.clone();
    let server_release = release.clone();
    let server_init_delay = init_delay.clone();
    let server_slow_exchange = slow_exchange.clone();
    let server_init_started = init_started.clone();
    let server_init_release = init_release.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().map_while(Result::ok) {
            let server_modes = server_modes.clone();
            let server_started = server_started.clone();
            let server_release = server_release.clone();
            let server_init_delay = server_init_delay.clone();
            let server_slow_exchange = server_slow_exchange.clone();
            let server_init_started = server_init_started.clone();
            let server_init_release = server_init_release.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(&mut stream);
                let mut head = String::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    head.push_str(&line.to_ascii_lowercase());
                }
                assert!(head.contains("authorization: bearer synthetic-run-state-fixture"));
                let size = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .map_or(0, |value| value.trim().parse().unwrap());
                let mut body = vec![0; size];
                reader.read_exact(&mut body).unwrap();
                if size == 0 {
                    stream
                        .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                        .unwrap();
                    return;
                }
                let msg: Value = serde_json::from_slice(&body).unwrap();
                let mut response_session = None;
                let result = match msg["method"].as_str().unwrap() {
                    "initialize" => {
                        let delayed = server_init_delay.swap(false, Ordering::SeqCst);
                        if delayed {
                            let (lock, wake) = &*server_init_started;
                            *lock.lock().unwrap() = true;
                            wake.notify_all();
                            let (lock, wake) = &*server_init_release;
                            let mut released = lock.lock().unwrap();
                            while !*released { let (guard, elapsed) = wake.wait_timeout(released, Duration::from_secs(10)).unwrap(); assert!(!elapsed.timed_out()); released = guard; }
                        }
                        response_session = Some(if delayed { "delayed-session" } else { "normal-session" });
                        json!({"protocolVersion":"2025-03-26","capabilities":{"tools":{}},"serverInfo":{"name":"T3 run-state fixture","version":"1"}})
                    }
                    "notifications/initialized" => {
                        if server_slow_exchange.load(Ordering::SeqCst) { std::thread::sleep(Duration::from_millis(3500)); }
                        stream.write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                        return;
                    }
                    "tools/call" => match msg["params"]["name"].as_str().unwrap() {
                        "orchestrator_capabilities" => json!({"structuredContent":{"providers":[
                            {"providerInstanceId":"fixed-provider","models":[{"id":"fixed-model","options":[{"id":"reasoningEffort","values":["high"]}]}]}
                        ]}}),
                        "t3_thread_launch" => {
                            let args = msg["params"]["arguments"].clone();
                            json!({"structuredContent":{
                                "projectId":args["projectId"], "threadId":"run-state-thread",
                                "runId":if thread_only { Value::Null } else { json!("run-1") },
                                "status":args["message"].as_str().and_then(|message| message.strip_prefix("launch-status:")).unwrap_or("queued"),
                                "modelSelection":args["modelSelection"]
                            }})
                        }
                        "t3_thread_read" => {
                            let session = head
                                .lines()
                                .find_map(|line| line.strip_prefix("mcp-session-id:"))
                                .map(str::trim);
                            let delayed = session == Some("delayed-session");
                            let mut modes = server_modes.lock().unwrap();
                            let position = modes
                                .iter()
                                .position(|mode| mode.starts_with("delayed:") == delayed);
                            let mode = position
                                .and_then(|index| modes.remove(index))
                                .unwrap_or_else(|| "running".into());
                            let mode = mode.strip_prefix("delayed:").unwrap_or(&mode).to_string();
                            drop(modes);
                            if server_slow_exchange.load(Ordering::SeqCst) { std::thread::sleep(Duration::from_millis(3500)); }
                            if mode == "stale-running" {
                            let (lock, wake) = &*server_started;
                            *lock.lock().unwrap() = true;
                            wake.notify_all();
                            let (lock, wake) = &*server_release;
                            let mut released = lock.lock().unwrap();
                            while !*released { let (guard, elapsed) = wake.wait_timeout(released, Duration::from_secs(10)).unwrap(); assert!(!elapsed.timed_out()); released = guard; }
                        }
                            let status = if mode == "unknown" {
                                "invented-status"
                            } else if mode == "stale-running" {
                                "running"
                            } else {
                                mode.as_str()
                            };
                            let runs = if mode == "missing" {
                                json!([])
                            } else {
                                json!([{
                                    "runId":"run-1", "providerInstanceId":"fixed-provider", "status":status,
                                    "startedAt":"2026-12-05T00:00:00Z", "executedModel":"fixed-model"
                                }])
                            };
                            json!({"structuredContent":{
                                "thread":{"threadId":"run-state-thread","projectId":"fixed-project"},
                                "recentRuns":runs
                            }})
                        }
                        other => panic!("unexpected tool {other}"),
                    },
                    other => panic!("unexpected method {other}"),
                };
                let response = json!({"jsonrpc":"2.0","id":msg["id"],"result":result});
                let body = format!("event: message\ndata: {response}\n\n");
                let session_header = response_session
                    .map(|session| format!("mcp-session-id: {session}\r\n"))
                    .unwrap_or_default();
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n{}Connection: close\r\n\r\n{body}", body.len(), session_header).unwrap();
            });
        }
    });
    let mut cfg = native_config(&issuer.url);
    cfg["native_start"]["effort"] = json!("high");
    cfg["native_start"]["mcp_endpoint"] = json!(endpoint);
    let port = c.spawn_http({
        let mut command = c.oauth_command(&cfg);
        command.env("EVERETT_T3_MCP_TOKEN", "synthetic-run-state-fixture");
        command
    });
    let identity = native_identity(port, "run-state-registration-key-123456");
    let args = json!({"identity_handle":identity["identity_handle"],"request_id":"run-state-request-id-1234567890x","text":"run state"});
    RunFixture { c, cfg, port, identity, args, started, release, init_delay, slow_exchange, init_started, init_release }
}

fn checkpoint_schema() -> &'static str {
    "CREATE TABLE IF NOT EXISTS start_evidence (
        scope TEXT NOT NULL, request_key TEXT NOT NULL, evidence TEXT NOT NULL,
        PRIMARY KEY(scope,request_key));"
}

fn ensure_test_checkpoint_table(home: &std::path::Path) -> rusqlite::Connection {
    let journal = rusqlite::Connection::open(home.join(".everett/gateway-starts.sqlite")).unwrap();
    journal.execute_batch(checkpoint_schema()).unwrap();
    journal
}

fn make_checkpoint_schema_unavailable(home: &std::path::Path) {
    let journal = rusqlite::Connection::open(home.join(".everett/gateway-starts.sqlite")).unwrap();
    journal.execute_batch("DROP TABLE IF EXISTS start_evidence; CREATE INDEX start_evidence ON starts(scope)").unwrap();
}

fn status_lock_path(fixture: &RunFixture) -> PathBuf {
    use sha2::Digest;
    fn hash<T: serde::Serialize>(value: &T) -> String {
        hex::encode(sha2::Sha256::digest(serde_json::to_vec(value).unwrap()))
    }
    let scope = hash(&(
        fixture.cfg["oauth"]["issuer"].as_str().unwrap(),
        RESOURCE,
        "github:alice",
        "https://chatgpt.com/oauth/client.json",
    ));
    let request_key = hash(&(fixture.identity["session_id"].as_str().unwrap(), fixture.args["request_id"].as_str().unwrap()));
    let lock_key = hash(&(scope.as_str(), request_key.as_str()));
    fixture.c.home.join(".everett").join(format!("gateway-start-status-{lock_key}.lock"))
}

pub(super) fn failed_status_reports_failed() {
    let fixture = run_fixture(&["failed"], false);
    assert_eq!(fixture.start()["dispatch_confirmed"], true);
    let reconciliation = fixture.status();
    assert_eq!(reconciliation["status"], "failed");
    assert_eq!(reconciliation["completion_confirmed"], false);
    assert_eq!(reconciliation["state"], "failed", "{reconciliation}");
}

pub(super) fn completed_survives_missing_observation_and_restart() {
    let fixture = run_fixture(&["completed", "missing", "unknown"], false);
    fixture.start();
    let completed = fixture.status();
    assert_eq!(completed["state"], "completed", "{completed}");
    assert_eq!(completed["completion_confirmed"], true);
    let missing = fixture.status();
    assert!(missing["diagnostic"].is_string(), "{missing}");
    assert!(missing.get("state").is_none(), "{missing}");
    assert_eq!(missing["completion_confirmed"], false, "{missing}");
    let restarted = fixture.restart();
    let unknown = success(&native_call(
        restarted,
        'a',
        "everett_start_status",
        json!({
            "identity_handle": fixture.identity["identity_handle"],
            "request_id": fixture.args["request_id"],
        }),
    ))["reconciliation"]
        .clone();
    assert!(unknown["diagnostic"].is_string(), "{unknown}");
    assert!(unknown.get("state").is_none(), "{unknown}");
    assert_eq!(unknown["completion_confirmed"], false, "{unknown}");
}

pub(super) fn rollback_follows_active_evidence_and_never_disagrees() {
    let fixture = run_fixture(&["completed", "running", "completed"], false);
    fixture.start();
    let completed = fixture.status();
    assert_eq!(completed["state"], "completed", "{completed}");
    assert_eq!(completed["completion_confirmed"], true);
    let rolled_back = fixture.status();
    assert_eq!(rolled_back["status"], "running", "{rolled_back}");
    assert_eq!(rolled_back["completion_confirmed"], false, "{rolled_back}");
    assert_eq!(rolled_back["state"], "running", "{rolled_back}");
    assert_ne!(rolled_back["state"], "completed", "{rolled_back}");
    let completed_again = fixture.status();
    assert_eq!(completed_again["state"], "completed", "{completed_again}");
    assert_eq!(
        completed_again["completion_confirmed"], true,
        "{completed_again}"
    );
}

pub(super) fn legacy_receipt_omits_run_state() {
    let c = ctx();
    let issuer = fake_issuer();
    issuer.grant(
        &access('a'),
        "agent-legacy",
        json!({"everett_account":"github:alice"}),
    );
    let cfg = native_config(&issuer.url);
    let port = c.spawn_http(c.oauth_command(&cfg));
    let identity = native_identity(port, "legacy-run-state-registration-123");
    let args = json!({"identity_handle":identity["identity_handle"],"request_id":"legacy-run-state-request-12345678","text":"legacy run state"});
    assert_eq!(
        success(&native_call(port, 'a', "everett_start", args))["receipt_mode"],
        "legacy"
    );
    let status = success(&native_call(
        port,
        'a',
        "everett_start_status",
        json!({
            "identity_handle": identity["identity_handle"], "request_id": "legacy-run-state-request-12345678"
        }),
    ));
    assert_eq!(
        status["reconciliation"]["diagnostic"],
        "legacy_dispatch_only"
    );
    assert!(status["reconciliation"].get("state").is_none(), "{status}");
}

pub(super) fn thread_only_launch_omits_run_state() {
    let fixture = run_fixture(&[], true);
    let response = native_call(fixture.port, 'a', "everett_start", fixture.args.clone());
    let receipt = native_outcome(&response);
    assert_eq!(receipt["dispatch_confirmed"], false, "{receipt}");
    assert_eq!(receipt["diagnostic"], "destination_mismatch_or_missing_run", "{receipt}");
}


pub(super) fn public_booleans_match_ac9fd83() {
    let statuses = [
        "preparing", "queued", "starting", "running", "waiting", "completed", "failed",
        "cancelled", "interrupted", "rolled_back", "missing", "waiting_for_answer",
    ];
    let fixture = run_fixture(&statuses, false);
    fixture.start();
    for expected in statuses {
        let poll = fixture.status();
        if expected == "missing" || expected == "waiting_for_answer" {
            assert_eq!(
                poll["diagnostic"],
                if expected == "missing" { "t3_accepted_run_not_in_status_window" } else { "t3_run_status_invalid" },
                "{poll}"
            );
            for key in ["pickup_confirmed", "completion_confirmed", "reply_confirmed"] {
                assert_eq!(poll[key], false, "ac9fd83 poll-local {key}: {poll}");
            }
            assert!(poll.get("terminal_confirmed").is_none(), "ac9fd83 diagnostics omit terminal_confirmed: {poll}");
        } else {
            assert_eq!(poll["status"], expected, "{poll}");
            assert_eq!(poll["pickup_confirmed"], true, "{poll}");
            assert_eq!(
                poll["terminal_confirmed"],
                matches!(expected, "completed" | "failed" | "cancelled" | "interrupted" | "rolled_back"),
                "{poll}"
            );
            assert_eq!(poll["completion_confirmed"], expected == "completed", "{poll}");
            assert_eq!(poll["reply_confirmed"], false, "{poll}");
        }
    }
    let reference = run_fixture(&statuses, false);
    reference.start();
    let degraded = run_fixture(&statuses, false);
    degraded.start();
    make_checkpoint_schema_unavailable(&degraded.c.home);
    for _ in statuses {
        let mut expected_response = reference.status_response();
        let mut actual_response = degraded.status_response();
        assert!(actual_response["reconciliation"].get("state").is_none(), "{actual_response}");
        expected_response["reconciliation"].as_object_mut().unwrap().shift_remove("state");
        actual_response["reconciliation"].as_object_mut().unwrap().shift_remove("state");
        assert_eq!(actual_response, expected_response);
    }
    let thread_only = run_fixture(&[], true);
    let receipt = native_outcome(&native_call(thread_only.port, 'a', "everett_start", thread_only.args.clone()));
    assert_eq!(receipt["dispatch_confirmed"], false, "{receipt}");
    let launch_fixture = run_fixture(&[], false);
    for (index, status) in [
        "preparing", "queued", "starting", "running", "waiting", "completed", "waiting_for_answer",
    ].iter().enumerate() {
        let mut args = launch_fixture.args.clone();
        args["request_id"] = json!(format!("launch-parity-{index:02}-xxxxxxxxxxxxxxxx"));
        args["text"] = json!(format!("launch-status:{status}"));
        let receipt = native_outcome(&native_call(launch_fixture.port, 'a', "everett_start", args));
        assert_eq!(receipt["dispatch_confirmed"], *status != "waiting_for_answer", "{status}: {receipt}");
        if *status == "waiting_for_answer" {
            assert_eq!(receipt["diagnostic"], "destination_mismatch_or_missing_run", "{receipt}");
        }
    }
}

pub(super) fn checkpoint_accepts_completion_at_size_cap() {
    let fixture = run_fixture(&["completed"], false);
    fixture.start();
    let journal = ensure_test_checkpoint_table(&fixture.c.home);
    let mut evidence = vec![json!({"type":"dispatched","run_id":"run-1"})];
    for index in 0..3600 {
        evidence.push(json!({"type":"run_status","run_id":"run-1","status":if index % 2 == 0 { "running" } else { "waiting" },"reply_observed":false}));
    }
    let oversized = serde_json::to_string(&evidence).unwrap();
    assert!(oversized.len() > 256 * 1024);
    journal.execute("UPDATE start_evidence SET evidence=?1", [oversized]).unwrap();
    drop(journal);
    let completed = fixture.status();
    assert_eq!(completed["state"], "completed", "{completed}");
    assert_eq!(completed["completion_confirmed"], true, "{completed}");
}

pub(super) fn stale_running_cannot_roll_back_completed() {
    let fixture = run_fixture(&["stale-running", "completed"], false);
    fixture.start();
    let port = fixture.port;
    let identity = fixture.identity["identity_handle"].clone();
    let request = fixture.args["request_id"].clone();
    let (first_tx, first_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        first_tx.send(success(&native_call(port, 'a', "everett_start_status", json!({"identity_handle":identity,"request_id":request})))).unwrap();
    });
    fixture.wait_started();
    let port = fixture.port;
    let identity = fixture.identity["identity_handle"].clone();
    let request = fixture.args["request_id"].clone();
    let (second_tx, second_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        second_tx.send(success(&native_call(port, 'a', "everett_start_status", json!({"identity_handle":identity,"request_id":request})))).unwrap();
    });
    assert!(
        second_rx.recv_timeout(Duration::from_millis(300)).is_err(),
        "completion overtook the earlier running poll instead of waiting for its release"
    );
    let (lock, wake) = &*fixture.release;
    *lock.lock().unwrap() = true;
    wake.notify_all();
    let first = first_rx.recv_timeout(Duration::from_secs(5)).expect("running poll did not finish");
    let second = second_rx.recv_timeout(Duration::from_secs(5)).expect("completed poll did not finish");
    assert_eq!(first["reconciliation"]["status"], "running", "{first}");
    assert_eq!(second["reconciliation"]["state"], "completed", "{second}");
    let journal = rusqlite::Connection::open(fixture.c.home.join(".everett/gateway-starts.sqlite")).unwrap();
    let stored: String = journal.query_row("SELECT evidence FROM start_evidence", [], |row| row.get(0)).unwrap();
    let checkpoint: Value = serde_json::from_str(&stored).unwrap();
    assert_eq!(checkpoint["state"], "completed", "{stored}");
    assert_eq!(checkpoint["epoch"], 0, "lock-ordered running evidence must not roll back completion: {stored}");
}


fn delayed_initialization_race(modes: &[&str]) -> (Value, Value) {
    let fixture = run_fixture(modes, false);
    fixture.start();
    fixture.delay_next_initialize();
    let port = fixture.port;
    let identity = fixture.identity["identity_handle"].clone();
    let request = fixture.args["request_id"].clone();
    let first = std::thread::spawn(move || {
        success(&native_call(port, 'a', "everett_start_status", json!({"identity_handle":identity,"request_id":request})))
    });
    fixture.wait_initialize_started();
    let port = fixture.port;
    let identity = fixture.identity["identity_handle"].clone();
    let request = fixture.args["request_id"].clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let second = std::thread::spawn(move || {
        tx.send(success(&native_call(port, 'a', "everett_start_status", json!({"identity_handle":identity,"request_id":request})))).unwrap();
    });
    let early = rx.recv_timeout(Duration::from_millis(400));
    fixture.release_initialize();
    let first = first.join().unwrap()["reconciliation"].clone();
    let second_response = match early {
        Ok(response) => response,
        Err(_) => rx.recv_timeout(Duration::from_secs(5)).expect("second poll did not finish"),
    };
    second.join().unwrap();
    (first, second_response["reconciliation"].clone())
}

pub(super) fn delayed_initialization_preserves_completion_order() {
    let (completed, _) = delayed_initialization_race(&["delayed:completed", "running"]);
    assert_eq!(completed["completion_confirmed"], true, "{completed}");
    assert_eq!(completed["state"], "completed", "{completed}");
}

pub(super) fn conflicting_polls_never_mix_completion_and_state() {
    let (completed, failed) = delayed_initialization_race(&["delayed:completed", "failed"]);
    for poll in [&completed, &failed] {
        let successful_terminal = matches!(poll["state"].as_str(), Some("completed" | "replied"));
        if poll["completion_confirmed"] == true {
            assert!(poll.get("state").is_none() || successful_terminal, "{poll}");
        } else {
            assert!(!successful_terminal, "{poll}");
        }
    }
}

pub(super) fn cross_process_polls_are_serialized_in_lock_order() {
    let fixture = run_fixture(&["stale-running", "completed"], false);
    fixture.start();
    let second_port = fixture.restart();
    let port = fixture.port;
    let identity = fixture.identity["identity_handle"].clone();
    let request = fixture.args["request_id"].clone();
    let (first_tx, first_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        first_tx.send(success(&native_call(port, 'a', "everett_start_status", json!({"identity_handle":identity,"request_id":request})))).unwrap();
    });
    fixture.wait_started();
    let identity = fixture.identity["identity_handle"].clone();
    let request = fixture.args["request_id"].clone();
    let (second_tx, second_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        second_tx.send(success(&native_call(second_port, 'a', "everett_start_status", json!({"identity_handle":identity,"request_id":request})))).unwrap();
    });
    assert!(
        second_rx.recv_timeout(Duration::from_millis(300)).is_err(),
        "the second cross-process poll overtook the first while it held the status lock"
    );
    let (lock, wake) = &*fixture.release;
    *lock.lock().unwrap() = true;
    wake.notify_all();
    let first = first_rx.recv_timeout(Duration::from_secs(5)).expect("first cross-process poll did not finish");
    let second = second_rx.recv_timeout(Duration::from_secs(5)).expect("second cross-process poll did not finish");
    assert_eq!(first["reconciliation"]["status"], "running", "{first}");
    assert_eq!(first["reconciliation"]["state"], "running", "{first}");
    assert_eq!(second["reconciliation"]["status"], "completed", "{second}");
    assert_eq!(second["reconciliation"]["state"], "completed", "{second}");
}


pub(super) fn lock_timeout_polls_without_updating_checkpoint() {
    let fixture = run_fixture(&["running", "completed"], false);
    fixture.start();
    assert_eq!(fixture.status()["state"], "running");
    let lock = std::fs::OpenOptions::new().create(true).read(true).write(true).truncate(false).open(status_lock_path(&fixture)).unwrap();
    lock.try_lock().unwrap();
    let mut timeout_cfg = fixture.cfg.clone();
    timeout_cfg["timeout"] = json!(1);
    let timeout_port = fixture.c.spawn_http({
        let mut command = fixture.c.oauth_command(&timeout_cfg);
        command.env("EVERETT_T3_MCP_TOKEN", "synthetic-run-state-fixture");
        command
    });
    let stored = success(&native_call(
        timeout_port,
        'a',
        "everett_start_status",
        json!({"identity_handle":fixture.identity["identity_handle"],"request_id":fixture.args["request_id"]}),
    ))["reconciliation"].clone();
    assert_eq!(stored["status"], "completed", "{stored}");
    assert_eq!(stored["pickup_confirmed"], true, "{stored}");
    assert_eq!(stored["completion_confirmed"], true, "{stored}");
    assert!(stored.get("state").is_none(), "{stored}");
    let journal = rusqlite::Connection::open(fixture.c.home.join(".everett/gateway-starts.sqlite")).unwrap();
    let checkpoint: String = journal.query_row("SELECT evidence FROM start_evidence", [], |row| row.get(0)).unwrap();
    assert!(checkpoint.contains("\"state\":\"running\""), "{checkpoint}");
    drop(lock);
}

pub(super) fn checkpoint_write_failure_degrades_without_state() {
    let fixture = run_fixture(&["completed"], false);
    fixture.start();
    let journal = ensure_test_checkpoint_table(&fixture.c.home);
    journal.execute_batch("CREATE TRIGGER reject_start_evidence_write BEFORE INSERT ON start_evidence BEGIN SELECT RAISE(ABORT,'read-only'); END;").unwrap();
    drop(journal);
    let completed = fixture.status();
    assert_eq!(completed["status"], "completed", "{completed}");
    assert_eq!(completed["completion_confirmed"], true, "{completed}");
    assert!(completed.get("state").is_none(), "{completed}");
}

pub(super) fn checkpoint_schema_failure_preserves_ac9fd83_status() {
    let fixture = run_fixture(&["completed"], false);
    fixture.start();
    make_checkpoint_schema_unavailable(&fixture.c.home);
    let completed = fixture.status();
    assert_eq!(completed["status"], "completed", "{completed}");
    assert_eq!(completed["pickup_confirmed"], true, "{completed}");
    assert_eq!(completed["completion_confirmed"], true, "{completed}");
    assert!(completed.get("state").is_none(), "{completed}");
}

pub(super) fn checkpoint_insert_failure_never_rolls_back_launch_receipt() {
    let fixture = run_fixture(&["completed"], false);
    fixture.start();
    let journal = ensure_test_checkpoint_table(&fixture.c.home);
    journal.execute_batch("CREATE TRIGGER reject_start_evidence_insert BEFORE INSERT ON start_evidence BEGIN SELECT RAISE(ABORT,'read-only'); END;").unwrap();
    drop(journal);
    let mut args = fixture.args.clone();
    args["request_id"] = json!("checkpoint-insert-request-id-1234567890");
    let first = native_outcome(&native_call(fixture.port, 'a', "everett_start", args.clone()));
    assert_eq!(first["dispatch_confirmed"], true, "{first}");
    let retry = native_outcome(&native_call(fixture.port, 'a', "everett_start", args));
    assert_eq!(retry["dispatch_confirmed"], true, "{retry}");
    assert_eq!(retry["state"], "dispatch_confirmed", "{retry}");
}

pub(super) fn lock_contention_stays_within_twenty_second_deadline() {
    let fixture = run_fixture(&["delayed:completed"], false);
    fixture.start();
    let lock_path = status_lock_path(&fixture);
    let lock = std::fs::OpenOptions::new().create(true).read(true).write(true).truncate(false).open(&lock_path).unwrap();
    lock.try_lock().unwrap();
    fixture.slow_exchange.store(true, Ordering::SeqCst);
    fixture.delay_next_initialize();
    let began = std::time::Instant::now();
    let port = fixture.port;
    let identity = fixture.identity["identity_handle"].clone();
    let request = fixture.args["request_id"].clone();
    let (second_tx, second_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        second_tx.send(native_call(port, 'a', "everett_start_status", json!({"identity_handle":identity,"request_id":request}))).unwrap();
    });
    fixture.wait_initialize_started();
    std::thread::sleep(Duration::from_millis(3500));
    fixture.release_initialize();
    let response = second_rx.recv_timeout(Duration::from_secs(30)).expect("contending poll did not finish");
    let elapsed = began.elapsed();
    let completed = success(&response)["reconciliation"].clone();
    assert_eq!(completed["status"], "completed", "{completed}");
    assert_eq!(completed["completion_confirmed"], true, "{completed}");
    assert!(completed.get("state").is_none(), "{completed}");
    assert!(elapsed < Duration::from_secs(20), "contending poll exceeded the reserved deadline: {elapsed:?}");
    drop(lock);
}

pub(super) fn active_epoch_survives_missing_polls_without_truncation() {
    let modes = std::iter::once("completed")
        .chain(std::iter::once("running"))
        .chain((0..40).flat_map(|i| [if i % 2 == 0 { "queued" } else { "starting" }]))
        .chain(["missing", "missing"])
        .collect::<Vec<_>>();
    let fixture = run_fixture(&modes, false);
    fixture.start();
    for expected in ["completed", "running"] { assert_eq!(fixture.status()["state"], expected); }
    for _ in 0..40 { fixture.status(); }
    fixture.status();
    let missing = fixture.status();
    assert_eq!(missing["state"], "running", "{missing}");
}

pub(super) fn preupgrade_receipt_seeds_dispatch_before_first_completion() {
    let fixture = run_fixture(&["completed"], false);
    fixture.start();
    let journal = ensure_test_checkpoint_table(&fixture.c.home);
    journal.execute("DELETE FROM start_evidence", []).unwrap();
    drop(journal);
    let completed = fixture.status();
    assert_eq!(completed["state"], "completed", "{completed}");
}

pub(super) fn slow_poll_does_not_block_unrelated_receipt_write() {
    let fixture = run_fixture(&["stale-running"], false);
    fixture.start();
    let port = fixture.port;
    let identity = fixture.identity["identity_handle"].clone();
    let request = fixture.args["request_id"].clone();
    let slow_poll = std::thread::spawn(move || {
        native_call(port, 'a', "everett_start_status", json!({"identity_handle":identity,"request_id":request}))
    });
    fixture.wait_started();
    let mut args = fixture.args.clone();
    args["request_id"] = json!("run-state-unrelated-request-123456789");
    let (tx, rx) = std::sync::mpsc::channel();
    let port = fixture.port;
    std::thread::spawn(move || tx.send(native_call(port, 'a', "everett_start", args)).unwrap());
    let response = rx.recv_timeout(Duration::from_secs(2)).expect("unrelated launch blocked by slow poll");
    assert_eq!(native_outcome(&response)["dispatch_confirmed"], true);
    let (lock, wake) = &*fixture.release;
    *lock.lock().unwrap() = true;
    wake.notify_all();
    let slow_response = slow_poll.join().unwrap();
    assert_eq!(success(&slow_response)["reconciliation"]["status"], "running", "{slow_response}");
}
