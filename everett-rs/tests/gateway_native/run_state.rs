use super::*;
use std::collections::VecDeque;

struct RunFixture {
    c: Ctx,
    cfg: Value,
    port: u16,
    identity: Value,
    args: Value,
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
    std::thread::spawn(move || {
        for mut stream in listener.incoming().map_while(Result::ok) {
            let server_modes = server_modes.clone();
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
                            let mode = server_modes.lock().unwrap().pop_front().unwrap_or_else(|| "running".into());
                            let status = if mode == "unknown" { "invented-status" } else { mode.as_str() };
                            let runs = if mode == "missing" {
                                json!([])
                            } else {
                                let provider = if mode == "bad-provider" { "other-provider" } else { "fixed-provider" };
                                json!([{
                                    "runId":"run-1","status":status,"providerInstanceId":provider,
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
    RunFixture { c, cfg, port, identity, args }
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

pub(super) fn failed_status_reports_failed() {
    let fixture = run_fixture(&["failed"], false);
    assert_eq!(fixture.start()["dispatch_confirmed"], true);
    let reconciliation = fixture.status();
    assert_eq!(reconciliation["status"], "failed");
    assert_eq!(reconciliation["completion_confirmed"], false);
    assert_eq!(reconciliation["state"], "failed", "{reconciliation}");
}

pub(super) fn waiting_wire_status_maps_to_accepted_not_awaiting_approval() {
    let fixture = run_fixture(&["waiting", "waiting_for_answer"], false);
    fixture.start();
    let waiting = fixture.status();
    assert_eq!(waiting["status"], "waiting", "{waiting}");
    assert_eq!(waiting["state"], "accepted", "{waiting}");
    assert_eq!(waiting["pickup_confirmed"], true, "{waiting}");
    assert_eq!(waiting["terminal_confirmed"], false, "{waiting}");
    assert_eq!(waiting["completion_confirmed"], false, "{waiting}");
    assert_eq!(waiting["reply_confirmed"], false, "{waiting}");
    let unknown = fixture.status();
    assert_eq!(unknown["diagnostic"], "t3_run_status_invalid", "{unknown}");
    assert!(unknown.get("state").is_none(), "{unknown}");
}

pub(super) fn missing_or_unknown_after_completed_omits_state_even_after_restart() {
    let fixture = run_fixture(&["completed", "missing", "bad-provider", "unknown"], false);
    fixture.start();
    let completed = fixture.status();
    assert_eq!(completed["state"], "completed", "{completed}");
    assert_eq!(completed["completion_confirmed"], true);
    let missing = fixture.status();
    assert!(missing["diagnostic"].is_string(), "{missing}");
    assert_eq!(missing["completion_confirmed"], false, "{missing}");
    assert!(missing.get("state").is_none(), "{missing}");
    let mismatched = fixture.status();
    assert_eq!(mismatched["diagnostic"], "t3_run_provider_mismatch", "{mismatched}");
    assert_eq!(mismatched["completion_confirmed"], false, "{mismatched}");
    assert!(mismatched.get("state").is_none(), "{mismatched}");
    let restarted = fixture.restart();
    let unknown = success(&status_call(restarted, &fixture))["reconciliation"].clone();
    assert!(unknown["diagnostic"].is_string(), "{unknown}");
    assert_eq!(unknown["completion_confirmed"], false, "{unknown}");
    assert!(unknown.get("state").is_none(), "{unknown}");
    assert!(!fixture.c.home.join(".everett/gateway-run-state.sqlite").exists());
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
    let status = fixture.status();
    assert_eq!(status["diagnostic"], "no_accepted_run", "{status}");
    assert!(status.get("state").is_none(), "{status}");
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
            assert!(poll.get("state").is_none(), "indefinite observation must omit state: {poll}");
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
            let expected_state = match expected {
                "preparing" | "queued" | "starting" | "waiting" => "accepted",
                "running" => "running",
                "completed" => "completed",
                "failed" | "rolled_back" => "failed",
                "cancelled" | "interrupted" => "cancelled",
                _ => unreachable!(),
            };
            assert_eq!(poll["state"], expected_state, "{poll}");
        }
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

pub(super) fn rollback_is_reported_as_the_current_poll_state() {
    let fixture = run_fixture(&["completed", "running"], false);
    fixture.start();
    assert_eq!(fixture.status()["state"], "completed");
    let rollback = fixture.status();
    assert_eq!(rollback["status"], "running", "{rollback}");
    assert_eq!(rollback["state"], "running", "{rollback}");
    assert_eq!(rollback["completion_confirmed"], false, "{rollback}");
}

pub(super) fn start_retry_returns_the_cached_receipt() {
    let fixture = run_fixture(&[], false);
    let first = fixture.start();
    let retry = fixture.start();
    assert_eq!(retry, first);
    assert_eq!(retry["state"], "dispatch_confirmed", "{retry}");
}

pub(super) fn poll_adds_no_sqlite_or_file_io() {
    fn snapshot(home: &Path) -> Vec<(String, u64, Vec<u8>, Vec<u8>)> {
        let mut rows = std::fs::read_dir(home.join(".everett"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                let name = path.file_name().unwrap().to_string_lossy();
                name.starts_with("gateway-starts.sqlite") || name.starts_with("gateway-run-state") || name.starts_with("gateway-start-status")
            })
            .filter_map(|path| {
                let metadata = std::fs::metadata(&path).ok()?;
                let modified = metadata.modified().ok()
                    .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|time| time.as_nanos().to_le_bytes().to_vec())
                    .unwrap_or_default();
                Some((
                    path.file_name().unwrap().to_string_lossy().into_owned(),
                    metadata.len(),
                    modified,
                    std::fs::read(&path).unwrap_or_default(),
                ))
            })
            .collect::<Vec<_>>();
        rows.sort();
        rows
    }

    #[cfg(target_os = "linux")]
    fn io_events_for(home: &Path, operation: impl FnOnce()) -> usize {
        use std::os::unix::ffi::OsStrExt;
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        assert!(fd >= 0, "inotify_init1 failed");
        let path = std::ffi::CString::new(home.join(".everett").as_os_str().as_bytes()).unwrap();
        let mask = libc::IN_ACCESS | libc::IN_OPEN | libc::IN_CLOSE_WRITE | libc::IN_CLOSE_NOWRITE
            | libc::IN_MODIFY | libc::IN_ATTRIB | libc::IN_CREATE | libc::IN_DELETE | libc::IN_MOVED_FROM | libc::IN_MOVED_TO;
        let watch = unsafe { libc::inotify_add_watch(fd, path.as_ptr(), mask) };
        assert!(watch >= 0, "inotify_add_watch failed");
        fn drain(fd: i32) -> usize {
            let mut events = 0;
            loop {
                let mut bytes = [0u8; 8192];
                let read = unsafe { libc::read(fd, bytes.as_mut_ptr().cast(), bytes.len()) };
                if read <= 0 { break; }
                let mut offset = 0usize;
                while offset + 16 <= read as usize {
                    let len = u32::from_ne_bytes(bytes[offset + 12..offset + 16].try_into().unwrap()) as usize;
                    events += 1;
                    offset += 16 + len;
                }
            }
            events
        }
        drain(fd);
        operation();
        let deadline = Instant::now() + Duration::from_millis(100);
        let mut events = 0;
        let mut last = Instant::now();
        while Instant::now() < deadline && last + Duration::from_millis(10) > Instant::now() {
            let new = drain(fd);
            if new != 0 {
                events += new;
                last = Instant::now();
            } else {
                std::thread::yield_now();
            }
        }
        unsafe { libc::close(fd) };
        events
    }

    #[cfg(not(target_os = "linux"))]
    fn io_events_for(_home: &Path, operation: impl FnOnce()) -> usize {
        operation();
        0
    }

    let fixture = run_fixture(&["waiting", "completed", "waiting", "completed"], false);
    fixture.start();
    assert_eq!(fixture.status()["state"], "accepted");
    assert_eq!(fixture.status()["state"], "completed");
    let before = snapshot(&fixture.c.home);
    assert_eq!(before.len(), 1, "only the ac9fd83 receipt journal may exist: {before:?}");
    let baseline = io_events_for(&fixture.c.home, || {
        assert_eq!(fixture.status()["state"], "accepted");
    });
    #[cfg(target_os = "linux")]
    assert!(baseline > 0, "baseline receipt poll must perform observable file I/O");
    let observed = io_events_for(&fixture.c.home, || {
        assert_eq!(fixture.status()["state"], "completed");
    });
    #[cfg(target_os = "linux")]
    assert_eq!(observed, baseline, "state folding must not add SQLite/file operations: baseline {baseline}, observed {observed}");
    #[cfg(not(target_os = "linux"))]
    let _ = (baseline, observed);
    assert_eq!(snapshot(&fixture.c.home), before, "status polling must not add or mutate SQLite/files");
}
