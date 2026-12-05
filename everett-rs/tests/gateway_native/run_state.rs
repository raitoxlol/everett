use super::*;
use std::collections::VecDeque;
use std::sync::Condvar;

struct RunFixture {
    c: Ctx,
    cfg: Value,
    port: u16,
    identity: Value,
    args: Value,
    read_started: Arc<(Mutex<bool>, Condvar)>,
}

impl RunFixture {
    fn start(&self) -> Value {
        success(&native_call(self.port, 'a', "everett_start", self.args.clone()))
    }

    fn start_args(&self, args: &Value) -> Value {
        native_outcome(&native_call(self.port, 'a', "everett_start", args.clone()))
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

    fn wait_read_started(&self) {
        let (lock, wake) = &*self.read_started;
        let mut seen = lock.lock().unwrap();
        while !*seen {
            let (guard, elapsed) = wake.wait_timeout(seen, Duration::from_secs(5)).unwrap();
            assert!(!elapsed.timed_out());
            seen = guard;
        }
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
    let read_started = Arc::new((Mutex::new(false), Condvar::new()));
    let server_modes = modes.clone();
    let server_read_started = read_started.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().map_while(Result::ok) {
            let server_modes = server_modes.clone();
            let server_read_started = server_read_started.clone();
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
                    stream.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n").unwrap();
                    return;
                }
                let msg: Value = serde_json::from_slice(&body).unwrap();
                let result = match msg["method"].as_str().unwrap() {
                    "initialize" => json!({"protocolVersion":"2025-03-26","capabilities":{"tools":{}},"serverInfo":{"name":"T3 run-state fixture","version":"1"}}),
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
                            {
                                let (lock, wake) = &*server_read_started;
                                *lock.lock().unwrap() = true;
                                wake.notify_all();
                            }
                            let mode = server_modes.lock().unwrap().pop_front().unwrap_or_else(|| "running".into());
                            let mode = if let Some(status) = mode.strip_prefix("slow800:") {
                                std::thread::sleep(Duration::from_millis(800));
                                status
                            } else {
                                mode.as_str()
                            };
                            let status = if mode == "unknown" { "invented-status" } else { mode };
                            let runs = if mode == "missing" {
                                json!([])
                            } else {
                                json!([{
                                    "runId":"run-1","status":status,"providerInstanceId":"fixed-provider",
                                    "executedModel":"fixed-model","startedAt":"2026-12-05T00:00:00Z"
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
    RunFixture { c, cfg, port, identity, args, read_started }
}

fn checkpoint_db(home: &std::path::Path) -> rusqlite::Connection {
    rusqlite::Connection::open(home.join(".everett/gateway-run-state.sqlite")).unwrap()
}

fn checkpoint_schema() -> &'static str {
    "CREATE TABLE IF NOT EXISTS terminal_evidence (
        scope TEXT NOT NULL, request_key TEXT NOT NULL, run_id TEXT NOT NULL,
        state TEXT NOT NULL, observed_at TEXT NOT NULL,
        PRIMARY KEY(scope,request_key,run_id,state));"
}

fn ensure_test_checkpoint_table(home: &std::path::Path) -> rusqlite::Connection {
    let db = checkpoint_db(home);
    db.execute_batch(checkpoint_schema()).unwrap();
    db
}

fn make_checkpoint_schema_unavailable(home: &std::path::Path) {
    let db = checkpoint_db(home);
    db.execute_batch("CREATE TABLE IF NOT EXISTS checkpoint_dummy(scope TEXT); DROP TABLE IF EXISTS terminal_evidence; CREATE INDEX terminal_evidence ON checkpoint_dummy(scope)").unwrap();
}

fn legacy_status_lock(home: &Path, issuer: &str, handle: &str, request_id: &str) -> std::fs::File {
    use sha2::{Digest, Sha256};
    fn hash_json<T: serde::Serialize>(value: &T) -> String {
        hex::encode(Sha256::digest(serde_json::to_vec(value).unwrap()))
    }
    let identity_store = rusqlite::Connection::open(home.join(".everett/gateway-identities.sqlite")).unwrap();
    let agent_id: String = identity_store
        .query_row("SELECT session_id FROM identities WHERE handle=?1", [handle], |row| row.get(0))
        .unwrap();
    let scope = hash_json(&(issuer, RESOURCE, "github:alice", "https://chatgpt.com/oauth/client.json"));
    let request_key = hash_json(&(&agent_id, request_id));
    let lock_key = hash_json(&(&scope, &request_key));
    let path = home.join(".everett").join(format!("gateway-start-status-{lock_key}.lock"));
    let mut options = std::fs::OpenOptions::new();
    options.create(true).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path).unwrap();
    file.try_lock().unwrap();
    file
}

fn status_call(port: u16, fixture: &RunFixture) -> Value {
    native_call(
        port,
        'a',
        "everett_start_status",
        json!({
            "identity_handle": fixture.identity["identity_handle"],
            "request_id": fixture.args["request_id"],
        }),
    )
}

fn status_http_code_parts(port: u16, identity_handle: String, request_id: String) -> u16 {
    let auth = bearer(&access('a'));
    post(
        port,
        &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
            "name":"everett_start_status",
            "arguments":{"identity_handle":identity_handle,"request_id":request_id}
        }}),
        &[("Authorization", Some(auth.as_str()))],
    ).status
}

fn status_http_code(port: u16, fixture: &RunFixture) -> u16 {
    status_http_code_parts(
        port,
        fixture.identity["identity_handle"].as_str().unwrap().into(),
        fixture.args["request_id"].as_str().unwrap().into(),
    )
}

pub(super) fn failed_status_reports_failed() {
    let fixture = run_fixture(&["failed"], false);
    assert_eq!(fixture.start()["dispatch_confirmed"], true);
    let reconciliation = fixture.status();
    assert_eq!(reconciliation["status"], "failed");
    assert_eq!(reconciliation["completion_confirmed"], false);
    assert_eq!(reconciliation["state"], "failed", "{reconciliation}");
}

pub(super) fn completed_terminal_is_sticky_across_missing_observation_and_restart() {
    let fixture = run_fixture(&["completed", "missing", "unknown"], false);
    fixture.start();
    let completed = fixture.status();
    assert_eq!(completed["state"], "completed", "{completed}");
    assert_eq!(completed["completion_confirmed"], true);
    let missing = fixture.status();
    assert!(missing["diagnostic"].is_string(), "{missing}");
    assert_eq!(missing["completion_confirmed"], false, "{missing}");
    assert_eq!(missing["state"], "completed", "{missing}");
    assert!(persisted_states(&fixture.c.home, 1) >= 1);
    let restarted = fixture.restart();
    let unknown = success(&status_call(restarted, &fixture))["reconciliation"].clone();
    assert!(unknown["diagnostic"].is_string(), "{unknown}");
    assert_eq!(unknown["completion_confirmed"], false, "{unknown}");
    assert_eq!(unknown["state"], "completed", "{unknown}");
}

pub(super) fn active_or_rollback_after_completed_omits_state_until_it_agrees() {
    let fixture = run_fixture(&["completed", "running", "completed"], false);
    fixture.start();
    assert_eq!(fixture.status()["state"], "completed");
    let conflict = fixture.status();
    assert_eq!(conflict["status"], "running", "{conflict}");
    assert_eq!(conflict["completion_confirmed"], false, "{conflict}");
    assert!(conflict.get("state").is_none(), "{conflict}");
    let agrees = fixture.status();
    assert_eq!(agrees["state"], "completed", "{agrees}");
    assert_eq!(agrees["completion_confirmed"], true, "{agrees}");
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
    assert_eq!(status["reconciliation"]["diagnostic"], "legacy_dispatch_only");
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
    let launch_fixture = run_fixture(&[], false);
    for (index, status) in [
        "preparing", "queued", "starting", "running", "waiting", "completed", "waiting_for_answer",
    ].iter().enumerate() {
        let mut args = launch_fixture.args.clone();
        args["request_id"] = json!(format!("launch-parity-{index:02}-xxxxxxxxxxxxxxxx"));
        args["text"] = json!(format!("launch-status:{status}"));
        let receipt = launch_fixture.start_args(&args);
        assert_eq!(receipt["dispatch_confirmed"], *status != "waiting_for_answer", "{status}: {receipt}");
        if *status == "waiting_for_answer" {
            assert_eq!(receipt["diagnostic"], "destination_mismatch_or_missing_run", "{receipt}");
        }
    }
}

pub(super) fn missing_or_unavailable_journal_matches_ac9fd83_and_creates_nothing() {
    let fixture = run_fixture(&[], false);
    let path = fixture.c.home.join(".everett/gateway-starts.sqlite");
    assert!(!path.exists());
    let missing = status_call(fixture.port, &fixture);
    assert!(denial_text(&missing).contains("no native request owned by this identity"), "{missing}");
    assert!(!path.exists());
    #[cfg(unix)]
    std::os::unix::fs::symlink("/dev/null", &path).unwrap();
    #[cfg(windows)]
    std::fs::write(&path, b"not a sqlite journal").unwrap();
    let unavailable = status_call(fixture.port, &fixture);
    assert!(denial_text(&unavailable).contains("native start journal unavailable"), "{unavailable}");
}

pub(super) fn slow_identity_store_has_same_http_status_with_concurrent_polls() {
    let fixture = run_fixture(&["completed", "completed", "completed"], false);
    fixture.start();
    let mut timeout_cfg = fixture.cfg.clone();
    timeout_cfg["timeout"] = json!(1);
    let port = fixture.c.spawn_http({
        let mut command = fixture.c.oauth_command(&timeout_cfg);
        command.env("EVERETT_T3_MCP_TOKEN", "synthetic-run-state-fixture");
        command
    });
    let identity_handle = fixture.identity["identity_handle"].as_str().unwrap().to_string();
    let request_id = fixture.args["request_id"].as_str().unwrap().to_string();
    let issuer = fixture.cfg["oauth"]["issuer"].as_str().unwrap().to_string();
    let _legacy_lock = legacy_status_lock(&fixture.c.home, &issuer, &identity_handle, &request_id);
    let identity_store = rusqlite::Connection::open(fixture.c.home.join(".everett/gateway-identities.sqlite")).unwrap();
    identity_store.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let first_args = (port, identity_handle.clone(), request_id.clone());
    let second_args = (port, identity_handle, request_id);
    let first = std::thread::spawn(move || status_http_code_parts(first_args.0, first_args.1, first_args.2));
    let second = std::thread::spawn(move || status_http_code_parts(second_args.0, second_args.1, second_args.2));
    std::thread::sleep(Duration::from_millis(1650));
    identity_store.execute_batch("ROLLBACK").unwrap();
    assert_eq!(first.join().unwrap(), 200);
    assert_eq!(second.join().unwrap(), 200);
    assert_eq!(status_http_code(port, &fixture), 200);
}

pub(super) fn distinct_terminal_evidence_conflicts_for_good() {
    let fixture = run_fixture(&["failed", "completed", "missing", "missing"], false);
    fixture.start();
    assert_eq!(fixture.status()["state"], "failed");
    let completed = fixture.status();
    assert_eq!(completed["status"], "completed", "{completed}");
    assert!(completed.get("state").is_none(), "{completed}");
    for _ in 0..2 {
        let missing = fixture.status();
        assert!(missing.get("state").is_none(), "{missing}");
    }
}

pub(super) fn concurrent_stale_running_after_completed_never_reports_running_state() {
    let fixture = run_fixture(&["slow800:running", "completed"], false);
    fixture.start();
    let port = fixture.port;
    let identity = fixture.identity["identity_handle"].as_str().unwrap().to_string();
    let request = fixture.args["request_id"].as_str().unwrap().to_string();
    let first = std::thread::spawn({
        let identity = identity.clone();
        let request = request.clone();
        move || success(&native_call(port, 'a', "everett_start_status", json!({"identity_handle":identity,"request_id":request})))["reconciliation"].clone()
    });
    std::thread::sleep(Duration::from_millis(100));
    let second = std::thread::spawn(move || success(&native_call(port, 'a', "everett_start_status", json!({"identity_handle":identity,"request_id":request})))["reconciliation"].clone());
    let stale = first.join().unwrap();
    let completed = second.join().unwrap();
    assert_eq!(stale["status"], "running", "{stale}");
    assert!(stale.get("state").is_none(), "{stale}");
    assert_eq!(completed["state"], "completed", "{completed}");
}

pub(super) fn locked_checkpoint_insert_never_blocks_receipt_retry() {
    let fixture = run_fixture(&["completed"], false);
    fixture.start();
    let checkpoint = ensure_test_checkpoint_table(&fixture.c.home);
    checkpoint.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let completed = fixture.status();
    assert_eq!(completed["completion_confirmed"], true, "{completed}");
    assert!(completed.get("state").is_none(), "{completed}");
    let retry = fixture.start();
    assert_eq!(retry["state"], "dispatch_confirmed", "{retry}");
    checkpoint.execute_batch("ROLLBACK").unwrap();
}

pub(super) fn busy_checkpoint_store_degrades_within_deadline_without_state() {
    let fixture = run_fixture(&["slow800:completed"], false);
    fixture.start();
    let port = fixture.port;
    let identity_handle = fixture.identity["identity_handle"].as_str().unwrap().to_string();
    let request_id = fixture.args["request_id"].as_str().unwrap().to_string();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        tx.send(native_call(
            port,
            'a',
            "everett_start_status",
            json!({"identity_handle":identity_handle,"request_id":request_id}),
        )).unwrap();
    });
    fixture.wait_read_started();
    let checkpoint_store = rusqlite::Connection::open(fixture.c.home.join(".everett/gateway-run-state.sqlite")).unwrap();
    checkpoint_store.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let began = Instant::now();
    let response = rx.recv_timeout(Duration::from_secs(5)).expect("status poll did not finish");
    let elapsed = began.elapsed();
    checkpoint_store.execute_batch("ROLLBACK").unwrap();
    let completed = success(&response)["reconciliation"].clone();
    assert_eq!(completed["status"], "completed", "{completed}");
    assert_eq!(completed["completion_confirmed"], true, "{completed}");
    assert!(completed.get("state").is_none(), "{completed}");
    assert!(elapsed < Duration::from_secs(2), "busy checkpoint pushed status past its budget: {elapsed:?}");
}

pub(super) fn checkpoint_persistence_stays_off_poll_latency_path() {
    let modes = vec!["completed"; 70];
    let fixture = run_fixture(&modes, false);
    fixture.start();
    let stalled_checkpoint = ensure_test_checkpoint_table(&fixture.c.home);
    stalled_checkpoint.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let mut samples = vec![];
    for _ in 0..70 {
        let began = Instant::now();
        let completed = fixture.status();
        samples.push(began.elapsed());
        assert_eq!(completed["completion_confirmed"], true, "{completed}");
    }
    samples.sort();
    stalled_checkpoint.execute_batch("ROLLBACK").unwrap();
    assert_eq!(persisted_states(&fixture.c.home, 1), 1);
    println!("RUN_STATE_POLL_MEDIAN_MS={:.3}", samples[samples.len()/2].as_secs_f64()*1000.0);
    assert!(samples[samples.len()/2] < Duration::from_millis(20), "median poll latency {:?} in {samples:?}", samples[samples.len()/2]);
}

fn persisted_states(home: &std::path::Path, target: i64) -> usize {
    let db = checkpoint_db(home);
    for _ in 0..40 {
        if let Ok(count) = db.query_row("SELECT count(*) FROM terminal_evidence", [], |row| row.get::<_,i64>(0)) {
            if count >= target { return count as usize; }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    0
}

pub(super) fn background_writer_survives_simulated_restart() {
    let fixture = run_fixture(&["completed", "missing"], false);
    fixture.start();
    assert_eq!(fixture.status()["state"], "completed");
    assert!(persisted_states(&fixture.c.home, 1) >= 1);
    let restarted = fixture.restart();
    let missing = success(&status_call(restarted, &fixture))["reconciliation"].clone();
    assert_eq!(missing["completion_confirmed"], false, "{missing}");
    assert_eq!(missing["state"], "completed", "{missing}");
}

pub(super) fn terminal_conflict_survives_simulated_restart() {
    let fixture = run_fixture(&["failed", "completed", "missing"], false);
    fixture.start();
    assert_eq!(fixture.status()["state"], "failed");
    assert!(fixture.status().get("state").is_none());
    assert!(persisted_states(&fixture.c.home, 2) >= 2);
    let restarted = fixture.restart();
    let missing = success(&status_call(restarted, &fixture))["reconciliation"].clone();
    assert!(missing.get("state").is_none(), "{missing}");
}

pub(super) fn checkpoint_write_failure_degrades_without_state() {
    let fixture = run_fixture(&["completed"], false);
    fixture.start();
    let journal = ensure_test_checkpoint_table(&fixture.c.home);
    journal.execute_batch("CREATE TRIGGER reject_terminal_evidence_write BEFORE INSERT ON terminal_evidence BEGIN SELECT RAISE(ABORT,'read-only'); END;").unwrap();
    drop(journal);
    let completed = fixture.status();
    assert_eq!(completed["status"], "completed", "{completed}");
    assert_eq!(completed["completion_confirmed"], true, "{completed}");
    assert_eq!(completed["state"], "completed", "{completed}");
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
    journal.execute_batch("CREATE TRIGGER reject_terminal_evidence_insert BEFORE INSERT ON terminal_evidence BEGIN SELECT RAISE(ABORT,'read-only'); END;").unwrap();
    drop(journal);
    let mut args = fixture.args.clone();
    args["request_id"] = json!("checkpoint-insert-request-id-1234567890");
    let first = fixture.start_args(&args);
    assert_eq!(first["dispatch_confirmed"], true, "{first}");
    let retry = fixture.start_args(&args);
    assert_eq!(retry["dispatch_confirmed"], true, "{retry}");
    assert_eq!(retry["state"], "dispatch_confirmed", "{retry}");
}

pub(super) fn preupgrade_receipt_seeds_dispatch_before_first_completion() {
    let fixture = run_fixture(&["completed"], false);
    fixture.start();
    let journal = ensure_test_checkpoint_table(&fixture.c.home);
    journal.execute("DELETE FROM terminal_evidence", []).unwrap();
    drop(journal);
    let completed = fixture.status();
    assert_eq!(completed["state"], "completed", "{completed}");
}
