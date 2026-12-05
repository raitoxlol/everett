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
    std::thread::spawn(move || {
        for mut stream in listener.incoming().map_while(Result::ok) {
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
                continue;
            }
            let msg: Value = serde_json::from_slice(&body).unwrap();
            let result = match msg["method"].as_str().unwrap() {
                "initialize" => {
                    json!({"protocolVersion":"2025-03-26","capabilities":{"tools":{}},"serverInfo":{"name":"T3 run-state fixture","version":"1"}})
                }
                "notifications/initialized" => {
                    stream.write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                    continue;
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
                            "status":"queued", "modelSelection":args["modelSelection"]
                        }})
                    }
                    "t3_thread_read" => {
                        let mode = server_modes
                            .lock()
                            .unwrap()
                            .pop_front()
                            .unwrap_or_else(|| "running".into());
                        let status = if mode == "unknown" {
                            "invented-status"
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
    RunFixture {
        c,
        cfg,
        port,
        identity,
        args,
    }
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
    assert_eq!(missing["state"], "completed", "{missing}");
    assert_eq!(missing["completion_confirmed"], true, "{missing}");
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
    assert_eq!(unknown["state"], "completed", "{unknown}");
    assert_eq!(unknown["completion_confirmed"], true, "{unknown}");
}

pub(super) fn rollback_follows_active_evidence_and_never_disagrees() {
    let fixture = run_fixture(&["completed", "waiting_for_answer", "completed"], false);
    fixture.start();
    let completed = fixture.status();
    assert_eq!(completed["state"], "completed", "{completed}");
    assert_eq!(completed["completion_confirmed"], true);
    let rolled_back = fixture.status();
    assert_eq!(rolled_back["status"], "waiting_for_answer", "{rolled_back}");
    assert_eq!(rolled_back["completion_confirmed"], false, "{rolled_back}");
    assert_eq!(rolled_back["state"], "awaiting_approval", "{rolled_back}");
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
    let receipt = fixture.start();
    assert_eq!(receipt["dispatch_confirmed"], true, "{receipt}");
    assert!(receipt["run_id"].is_null(), "{receipt}");
    let status = fixture.status();
    assert!(status.get("state").is_none(), "{status}");
}
