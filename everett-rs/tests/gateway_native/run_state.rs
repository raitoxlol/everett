use super::*;
use std::collections::VecDeque;
use std::sync::Condvar;

struct RunFixture {
    c: Ctx,
    cfg: Value,
    port: u16,
    identity: Value,
    args: Value,
    started: Arc<(Mutex<bool>, Condvar)>,
    release: Arc<(Mutex<bool>, Condvar)>,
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

    fn status(&self) -> Value {
        success(&native_call(
            self.port,
            'a',
            "everett_start_status",
            json!({
                "identity_handle": self.identity["identity_handle"],
                "request_id": self.args["request_id"],
            }),
        ))["reconciliation"]
            .clone()
    }

    fn restart(&self) -> u16 {
        self.c.spawn_http({
            let mut command = self.c.oauth_command(&self.cfg);
            command.env("EVERETT_T3_MCP_TOKEN", "synthetic-run-state-fixture");
            command
        })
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
    let server_started = started.clone();
    let server_release = release.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().map_while(Result::ok) {
            let server_modes = server_modes.clone();
            let server_started = server_started.clone();
            let server_release = server_release.clone();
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
                let result = match msg["method"].as_str().unwrap() {
                    "initialize" => {
                        json!({"protocolVersion":"2025-03-26","capabilities":{"tools":{}},"serverInfo":{"name":"T3 run-state fixture","version":"1"}})
                    }
                    "notifications/initialized" => {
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
                            let mode = server_modes
                                .lock()
                                .unwrap()
                                .pop_front()
                                .unwrap_or_else(|| "running".into());
                            if mode == "stale-running" {
                            let (lock, wake) = &*server_started;
                            *lock.lock().unwrap() = true;
                            wake.notify_all();
                            let (lock, wake) = &*server_release;
                            let mut released = lock.lock().unwrap();
                            while !*released { released = wake.wait(released).unwrap(); }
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
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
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
    RunFixture { c, cfg, port, identity, args, started, release }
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
    let journal = rusqlite::Connection::open(fixture.c.home.join(".everett/gateway-starts.sqlite")).unwrap();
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
    let first = std::thread::spawn(move || {
        success(&native_call(port, 'a', "everett_start_status", json!({"identity_handle":identity,"request_id":request})))
    });
    let (lock, wake) = &*fixture.started;
    let mut seen = lock.lock().unwrap();
    while !*seen { seen = wake.wait(seen).unwrap(); }
    drop(seen);
    // The watchdog prevents a regression from deadlocking this test. In the
    // correct implementation the completed poll returns before release is set.
    let release = fixture.release.clone();
    let watchdog = std::thread::spawn(move || {
        let (lock, wake) = &*release;
        let mut released = lock.lock().unwrap();
        if !*released {
            let (guard, _) = wake.wait_timeout(released, Duration::from_secs(2)).unwrap();
            released = guard;
            if !*released {
                *released = true;
                wake.notify_all();
            }
        }
    });
    let second = fixture.status();
    assert_eq!(second["state"], "completed", "{second}");
    let (lock, wake) = &*fixture.release;
    *lock.lock().unwrap() = true;
    wake.notify_all();
    watchdog.join().unwrap();
    let first = first.join().unwrap();
    assert_eq!(first["reconciliation"]["status"], "running", "{first}");
    let journal = rusqlite::Connection::open(fixture.c.home.join(".everett/gateway-starts.sqlite")).unwrap();
    let stored: String = journal.query_row("SELECT evidence FROM start_evidence", [], |row| row.get(0)).unwrap();
    let checkpoint: Value = serde_json::from_str(&stored).unwrap();
    assert_eq!(checkpoint["state"], "completed", "{stored}");
    assert_eq!(checkpoint["epoch"], 0, "stale running must be discarded before rollback: {stored}");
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
    let journal = rusqlite::Connection::open(fixture.c.home.join(".everett/gateway-starts.sqlite")).unwrap();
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
    let (lock, wake) = &*fixture.started;
    let mut seen = lock.lock().unwrap();
    while !*seen { seen = wake.wait(seen).unwrap(); }
    drop(seen);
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
