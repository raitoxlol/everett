mod common;

use common::{fixture, plant, Fixture};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

struct Server {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
}

impl Server {
    fn new(fx: &Fixture, env: &[(&str, &str)]) -> Self {
        common::native_mcp_account(&fx.home());
        Self::spawn(fx, env)
    }

    fn new_signed_out(fx: &Fixture, env: &[(&str, &str)]) -> Self {
        Self::spawn(fx, env)
    }

    fn spawn(fx: &Fixture, env: &[(&str, &str)]) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_everett"));
        cmd.arg("mcp")
            .env_clear()
            .env("HOME", fx.home())
            .env("EVERETT_HOME", fx.home())
            .env("EVERETT_NOTIFY", "none").env("EVERETT_HOP_LIMIT", "on")
            .env("PATH", "/nonexistent")
            .current_dir(fx.home())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (k, v) in env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().unwrap();
        let stdin = child.stdin.take();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Server {
            child,
            stdin,
            stdout,
            next_id: 0,
        }
    }

    fn start(fx: &Fixture, env: &[(&str, &str)]) -> Self {
        let mut s = Server::new(fx, env);
        let init = s.request(
            "initialize",
            Some(json!({"protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "test", "version": "0"}})),
        );
        assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
        s.send_line(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string());
        s
    }

    fn start_signed_out(fx: &Fixture, env: &[(&str, &str)]) -> Self {
        let mut s = Self::new_signed_out(fx, env);
        let init = s.request(
            "initialize",
            Some(json!({"protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "signed-out-test", "version": "0"}})),
        );
        assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
        s.send_line(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string());
        s
    }

    fn send_line(&mut self, line: &str) {
        let stdin = self.stdin.as_mut().unwrap();
        stdin.write_all(format!("{}\n", line).as_bytes()).unwrap();
        stdin.flush().unwrap();
    }

    fn raw(&mut self, line: &str) -> Value {
        self.send_line(line);
        let mut buf = String::new();
        self.stdout.read_line(&mut buf).unwrap();
        serde_json::from_str(&buf).unwrap()
    }

    fn request(&mut self, method: &str, params: Option<Value>) -> Value {
        self.next_id += 1;
        let mut msg = json!({"jsonrpc": "2.0", "id": self.next_id, "method": method});
        if let Some(p) = params {
            msg["params"] = p;
        }
        let response = self.raw(&msg.to_string());
        assert_eq!(response["id"], self.next_id, "{response}");
        response
    }

    fn call(&mut self, name: &str, arguments: Value) -> Value {
        self.request(
            "tools/call",
            Some(json!({"name": name, "arguments": arguments})),
        )["result"]
            .clone()
    }

    fn close(mut self) {
        drop(self.stdin.take());
        self.child.wait().unwrap();
    }
}

#[test]
fn native_hermes_inbox_queues_without_consulting_local_webhook_policy() {
    use std::os::unix::fs::PermissionsExt;

    let fx = fixture();
    let hermes = fx.home().join(".hermes");
    std::fs::create_dir_all(&hermes).unwrap();
    let db = rusqlite::Connection::open(hermes.join("state.db")).unwrap();
    db.execute_batch("CREATE TABLE sessions (id TEXT PRIMARY KEY); INSERT INTO sessions VALUES ('hermes-source');").unwrap();
    db.execute_batch("CREATE TABLE state_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)").unwrap();
    db.execute("INSERT INTO state_meta VALUES ('db_file_generation', ?)", [uuid::Uuid::new_v4().simple().to_string()]).unwrap();
    let binding = fx.run_stdin(&["inbox", "--recipient-installation"], "", &[
        ("EVERETT_SESSION_ID", "hermes-source"), ("EVERETT_HARNESS_NAME", "hermes"),
    ]);
    assert!(binding.status.success(), "{binding:?}");
    let binding: Value = serde_json::from_slice(&binding.stdout).unwrap();
    let now = everett::session::now();
    fx.write(
        ".everett/external/local-agent.json",
        &json!({
            "id":"local-agent", "harness":"grok-bot", "title":"Local fixture",
            "cwd":fx.home(), "updated":now
        }).to_string(),
    );
    // A private, invalid policy detects entry into the webhook path without allowing a POST.
    let policy = fx.write(".everett/relay-cloudflare/receiver-webhook.json", "{}");
    std::fs::set_permissions(policy, std::fs::Permissions::from_mode(0o600)).unwrap();

    let calls = [
        ("everett_send", json!({"mode":"inbox", "to":"local-agent", "text":"queued send"})),
        ("everett_broadcast", json!({"mode":"inbox", "targets":["local-agent"], "text":"queued broadcast"})),
    ];
    let native = common::mcp_calls(
        &fx, &["--harness", "hermes"],
        &[("EVERETT_SESSION_ID", "hermes-source"), ("EVERETT_HERMES_QUEUE_ONLY_INBOX", "1"),
          ("EVERETT_HERMES_INSTALLATION", binding["installation"].as_str().unwrap())],
        &calls,
    );
    assert_eq!(native[0]["isError"], false, "{}", native[0]);
    assert_eq!(native[1]["isError"], false, "{}", native[1]);
    let sent = &native[0]["structuredContent"];
    let broadcast = &native[1]["structuredContent"]["results"][0]["result"];
    for receipt in [sent, broadcast] {
        assert_eq!(receipt["queued"], true, "{receipt}");
        assert_eq!(receipt["reply_inbox"], "hermes-source");
        assert_eq!(receipt["wake"], false);
        assert!(receipt.get("webhook").is_none(), "{receipt}");
    }

    let control = common::mcp_calls(
        &fx,
        &["--harness", "pi"],
        &[("EVERETT_SESSION_ID", "ordinary-source"), ("EVERETT_HERMES_QUEUE_ONLY_INBOX", "1")],
        &calls[..1],
    );
    assert_eq!(control[0]["structuredContent"]["webhook"]["state"], "error");

    let cli = fx.run_stdin(
        &["send", "fixture CLI", "--to", "local-agent", "--mode", "inbox", "--json"],
        "",
        &[("EVERETT_HERMES_QUEUE_ONLY_INBOX", "1")],
    );
    assert!(cli.status.success(), "{}", String::from_utf8_lossy(&cli.stderr));
    let cli: Value = serde_json::from_slice(&cli.stdout).unwrap();
    assert_eq!(cli["webhook"]["state"], "error");

    let records = std::fs::read_to_string(fx.home().join(".everett/inbox/local-agent.jsonl")).unwrap();
    let messages: Vec<Value> = records.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    assert_eq!(messages.len(), 4);
    assert_eq!(messages[0]["id"], sent["message_id"]);
    assert_eq!(messages[0]["text"], "queued send");
    assert_eq!(messages[1]["id"], broadcast["message_id"]);
    assert_eq!(messages[1]["text"], "queued broadcast");
}

fn text(result: &Value) -> String {
    result["content"][0]["text"]
        .as_str()
        .unwrap_or("")
        .to_string()
}

fn home_with_claude_session() -> Fixture {
    let fx = fixture();
    plant(&fx, "claude.jsonl", ".claude/projects/-work-app/c-1.jsonl");
    fx
}

#[test]
fn concurrent_card_updates_are_atomic_and_do_not_share_temporary_files() {
    let fx = home_with_claude_session();
    let barrier = std::sync::Barrier::new(8);
    std::thread::scope(|scope| {
        let mut workers = Vec::new();
        for worker in 0..8 {
            let fx = &fx;
            let barrier = &barrier;
            workers.push(scope.spawn(move || {
                let mut server = Server::start(
                    fx,
                    &[("EVERETT_SESSION_ID", "c-1"), ("EVERETT_HARNESS_NAME", "claude")],
                );
                let mut results = Vec::new();
                for round in 0..16 {
                    barrier.wait();
                    results.push(server.call(
                        "everett_card",
                        json!({"what":format!("worker-{worker}-round-{round}"),
                            "state":"working", "next":"finish"}),
                    ));
                }
                server.close();
                results
            }));
        }
        for worker in workers {
            for result in worker.join().unwrap() {
                assert_eq!(result["isError"], false, "{result}");
            }
        }
    });
    let card = std::fs::read_to_string(fx.home().join(".everett/cards/c-1.md")).unwrap();
    assert!(
        (0..8).any(|worker| card == format!("What: worker-{worker}-round-15\nState: working\nNext: finish\n")),
        "{card}"
    );
    assert_eq!(
        std::fs::read_dir(fx.home().join(".everett/cards")).unwrap().count(),
        1
    );
}

#[test]
fn listing_can_include_automation_sessions() {
    let fx = home_with_claude_session();
    fx.write(".claude/projects/-work-app/worker.jsonl", &json!({
        "type": "user", "sessionId": "worker", "cwd": "/work/app",
        "message": {"role": "user", "content": "Automation: summarize changes"}
    }).to_string());
    let mut server = Server::start(&fx, &[]);
    for (args, include_worker) in [
        (json!({}), false),
        (json!({"all": false}), false),
        (json!({"all": true, "harness": "claude"}), true),
    ] {
        let listing = server.call("everett_ls", args);
        let sessions = listing["structuredContent"]["sessions"].as_array().expect("session list");
        assert!(sessions.iter().any(|s| s["id"] == "c-1"));
        assert_eq!(sessions.iter().any(|s| s["id"] == "worker"), include_worker);
    }
    server.close();
}

#[test]
fn send_tool_schema_bounds_wait_and_timeout() {
    let fx = home_with_claude_session();
    let mut s = Server::start(&fx, &[]);
    let tools = s.request("tools/list", None)["result"]["tools"].clone();
    let send = tools
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "everett_send")
        .expect("everett_send advertised");
    let props = &send["inputSchema"]["properties"];
    assert_eq!(props["timeout"]["maximum"], json!(1800));
    assert_eq!(props["wait"]["maximum"], json!(1800));
}

#[test]
fn round_trip_over_pipes() {
    let fx = home_with_claude_session();
    let mut s = Server::start(&fx, &[]);
    assert_eq!(s.request("ping", None)["result"], json!({}));
    let tools = s.request("tools/list", None)["result"]["tools"].clone();
    let full = common::mcp_exchange(&fx, &["--all-tools"], &[], &[("tools/list".into(), json!({}))]);
    let mut names: Vec<String> = full[0]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().into())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "everett_agent_relay",
            "everett_agent_send",
            "everett_agent_status",
            "everett_broadcast",
            "everett_card",
            "everett_control",
            "everett_core",
            "everett_directory",
            "everett_event",
            "everett_inbox",
            "everett_learn",
            "everett_ls",
            "everett_peers",
            "everett_recall",
            "everett_retry",
            "everett_route",
            "everett_search",
            "everett_send",
            "everett_sent",
            "everett_skill",
            "everett_status",
            "everett_subscribe",
            "everett_tasks",
            "everett_whoami"
        ]
    );
    for tool in tools.as_array().unwrap() {
        assert!(!tool["description"].as_str().unwrap().trim().is_empty());
        let schema = &tool["inputSchema"];
        assert_eq!(
            (
                schema["type"].clone(),
                schema["additionalProperties"].clone()
            ),
            (json!("object"), json!(false))
        );
        for key in schema["required"].as_array().into_iter().flatten() {
            assert!(
                schema["properties"].get(key.as_str().unwrap()).is_some(),
                "{tool}"
            );
        }
    }
    let listing = s.call("everett_ls", json!({}));
    assert_eq!(listing["isError"], false);
    let ids: Vec<_> = listing["structuredContent"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["id"].clone())
        .collect();
    assert_eq!(ids, vec![json!("c-1")]);
    assert_eq!(
        serde_json::from_str::<Value>(&text(&listing)).unwrap(),
        listing["structuredContent"]
    );
    s.close();
}

#[test]
fn onboard_printed_tool_is_advertised_and_works_signed_out() {
    let fx = home_with_claude_session();
    let mut command = Command::new(env!("CARGO_BIN_EXE_everett"));
    command
        .args(["onboard", "--yes", "--no-backfill"])
        .env_clear()
        .env("HOME", fx.home())
        .env("EVERETT_HOME", fx.home())
        .env("EVERETT_NOTIFY", "none")
        .env("PATH", "/usr/bin:/bin");
    let summary = command.output().unwrap();
    assert!(summary.status.success(), "{}", String::from_utf8_lossy(&summary.stdout));
    let summary = String::from_utf8_lossy(&summary.stdout);
    let tool_name = summary
        .lines()
        .find_map(|line| {
            line.split_once("Call `")
                .and_then(|(_, rest)| rest.split('`').next())
                .map(str::to_owned)
        })
        .expect("onboard summary names the MCP tool");
    assert_eq!(tool_name, "everett_ls");
    assert!(!fx.home().join(".everett/cloudflare-auth.json").exists());

    let mut server = Server::start_signed_out(&fx, &[]);
    let tools = server.request("tools/list", None)["result"]["tools"].clone();
    assert!(tools
        .as_array()
        .unwrap()
        .iter()
        .any(|tool| tool["name"].as_str() == Some(&tool_name)));
    let allowed = server.call(&tool_name, json!({}));
    assert_eq!(allowed["isError"], false, "{allowed}");
    assert!(allowed["structuredContent"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|session| session["id"] == "c-1"));
    assert!(!fx.home().join(".everett/cloudflare-auth.json").exists());
    server.close();
}

#[test]
fn version_negotiation() {
    let fx = home_with_claude_session();
    let mut s = Server::new(&fx, &[]);
    let old = s.request(
        "initialize",
        Some(json!({"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {}})),
    );
    assert_eq!(old["result"]["protocolVersion"], "2024-11-05");
    assert_eq!(old["result"]["serverInfo"]["name"], "everett");
    let future = s.request(
        "initialize",
        Some(json!({"protocolVersion": "2099-01-01", "capabilities": {}, "clientInfo": {}})),
    );
    assert_eq!(
        future["result"]["protocolVersion"],
        everett::mcp::PROTOCOL_VERSIONS[0]
    );
    s.close();
}

#[test]
fn error_codes() {
    let fx = home_with_claude_session();
    let mut s = Server::start(&fx, &[]);
    assert_eq!(s.raw("{not json")["error"]["code"], -32700);
    assert_eq!(
        s.raw(r#"{"jsonrpc": "1.0", "id": 9, "method": "ping"}"#)["error"]["code"],
        -32600
    );
    assert_eq!(s.request("resources/list", None)["error"]["code"], -32601);
    assert_eq!(
        s.request("tools/call", Some(json!({"name": "nope"})))["error"]["code"],
        -32602
    );
    assert_eq!(
        s.request(
            "tools/call",
            Some(json!({"name": "everett_route", "arguments": {}}))
        )["error"]["code"],
        -32602
    );
    assert_eq!(
        s.request(
            "tools/call",
            Some(json!({"name": "everett_ls", "arguments": {"hours": "x"}}))
        )["error"]["code"],
        -32602
    );
    let batch = s.raw(r#"[{"jsonrpc":"2.0","id":"a","method":"ping"},{"jsonrpc":"2.0","method":"notifications/x"}]"#);
    assert_eq!(batch, json!([{"jsonrpc": "2.0", "id": "a", "result": {}}]));
    // An empty batch is an invalid request: one error object, not an array.
    let empty = s.raw("[]");
    assert!(empty.is_object(), "{empty}");
    assert_eq!(empty["error"]["code"], json!(-32600), "{empty}");
    s.close();
}

#[test]
fn hop_guard_refuses_past_three() {
    let fx = home_with_claude_session();
    let mut s = Server::start(&fx, &[("EVERETT_HOPS", "3")]);
    let result = s.call("everett_send", json!({"text": "keep going", "to": "c-1"}));
    assert_eq!(result["isError"], true);
    assert!(text(&result).contains("Hop limit"), "{result}");
    s.close();
}

#[test]
fn self_send_refused() {
    let fx = home_with_claude_session();
    let mut s = Server::start(&fx, &[("CLAUDE_CODE_SESSION_ID", "c-1")]);
    let who = s.call("everett_whoami", json!({}))["structuredContent"].clone();
    assert_eq!(
        (
            who["session_id"].clone(),
            who["harness"].clone(),
            who["source"].clone()
        ),
        (
            json!("c-1"),
            json!("claude"),
            json!("env CLAUDE_CODE_SESSION_ID")
        )
    );
    assert_eq!(
        s.call("everett_ls", json!({}))["structuredContent"]["sessions"][0]["you"],
        true
    );
    let result = s.call("everett_send", json!({"text": "hello me", "to": "c-1"}));
    assert_eq!(result["isError"], true);
    assert!(text(&result).contains("calling session itself"), "{result}");
    s.close();
    let mut explicit = Server::start(&fx, &[]);
    let result = explicit.request("tools/call", Some(json!({"name":"everett_send", "arguments":
        {"text": "hello me", "to": "c-1", "session_id": "c-1"}
    })));
    assert_eq!(result["result"]["isError"], true, "{result}");
    assert!(text(&result["result"]).contains("cannot establish identity"), "{result}");
    explicit.close();
}

#[test]
fn codex_call_metadata_binds_identity_without_process_environment() {
    let fx = fixture();
    fx.write(
        ".codex/sessions/2026/10/01/c-1.jsonl",
        &include_str!("fixtures/codex.jsonl").replace("x-1", "c-1"),
    );
    plant(
        &fx,
        "codex.jsonl",
        ".codex/sessions/2026/10/01/x-1.jsonl",
    );
    fx.write(
        ".everett/inbox/c-1.jsonl",
        &json!({
            "id":"codex-message", "from":"owner", "to":"c-1", "to_harness":"codex",
            "text":"bound by call metadata", "ts":everett::session::now()
        })
        .to_string(),
    );
    let mut server = Server::start(&fx, &[]);
    let call = |name: &str, arguments: Value| {
        json!({
            "name":name,
            "arguments":arguments,
            "_meta":{"threadId":"c-1"}
        })
    };
    let who = server.request(
        "tools/call",
        Some(call("everett_whoami", json!({}))),
    )["result"]["structuredContent"]
        .clone();
    assert_eq!(
        (
            who["session_id"].clone(),
            who["harness"].clone(),
            who["source"].clone()
        ),
        (
            json!("c-1"),
            json!("codex"),
            json!("request _meta.threadId")
        )
    );
    let inbox = server.request(
        "tools/call",
        Some(call("everett_inbox", json!({"peek":true}))),
    )["result"]["structuredContent"]
        .clone();
    assert_eq!(inbox["session"], "c-1");
    assert_eq!(inbox["messages"][0]["id"], "codex-message");
    let card = server.request(
        "tools/call",
        Some(call(
            "everett_card",
            json!({"what":"Codex metadata","state":"working","next":"finish"}),
        )),
    )["result"]
        .clone();
    assert_eq!(card["isError"], false, "{card}");
    assert!(fx.home().join(".everett/cards/c-1.md").exists());
    let sent = server.request(
        "tools/call",
        Some(call(
            "everett_send",
            json!({"to":"x-1","text":"host-bound sender","mode":"inbox"}),
        )),
    )["result"]
        .clone();
    assert_eq!(sent["isError"], false, "{sent}");
    let queued: Value = serde_json::from_str(
        std::fs::read_to_string(fx.home().join(".everett/inbox/x-1.jsonl"))
            .unwrap()
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(queued["from"], "c-1");
    assert_eq!(queued["from_harness"], "codex");
    let self_send = server.request(
        "tools/call",
        Some(call(
            "everett_send",
            json!({"to":"c-1","text":"must identify the caller"}),
        )),
    )["result"]
        .clone();
    assert!(text(&self_send).contains("calling session itself"), "{self_send}");
    let conflict = server.request(
        "tools/call",
        Some(call(
            "everett_card",
            json!({
                "session_id":"victim", "what":"spoofed",
                "state":"working", "next":"finish"
            }),
        )),
    );
    assert_eq!(conflict["result"]["isError"], true, "{conflict}");
    assert!(text(&conflict["result"]).contains("conflicts with the host-detected caller"));
    assert!(!fx.home().join(".everett/cards/victim.md").exists());
    server.close();
}

#[test]
fn new_without_spawn_sends_nothing() {
    let fx = home_with_claude_session();
    let mut s = Server::start(&fx, &[]);
    let result = s.call(
        "everett_send",
        json!({"text": "compose a sonnet about penguins"}),
    )["structuredContent"]
        .clone();
    assert_eq!(
        (result["decision"].clone(), result["delivered"].clone()),
        (json!("NEW"), json!(false))
    );
    assert!(result["note"].as_str().unwrap().contains("spawn=true"));
    s.close();
}

#[test]
fn learn_secret_filter_core_and_card() {
    let fx = home_with_claude_session();
    let mut s = Server::start(&fx, &[("CODEX_THREAD_ID", "x-9")]);
    let bad = s.call(
        "everett_learn",
        json!({"fact": "the api_key = abcdef123456"}),
    );
    assert_eq!(bad["isError"], true);
    assert!(
        text(&bad).contains("Secrets never go into the shared core"),
        "{bad}"
    );
    assert_eq!(
        s.call(
            "everett_learn",
            json!({"fact": "Deploys go out from main only"})
        )["isError"],
        false
    );
    assert!(s.call("everett_core", json!({}))["structuredContent"]
        .get("pending_learnings")
        .is_some());
    let card = s.call("everett_card", json!({"what": "Deploy tooling", "state": "writing the rollback script", "next": "test it"}));
    assert_eq!(card["isError"], false, "{card}");
    s.close();
    let body = std::fs::read_to_string(fx.home().join(".everett/cards/x-9.md")).unwrap();
    assert_eq!(
        body,
        "What: Deploy tooling\nState: writing the rollback script\nNext: test it\n"
    );
    let inbox = std::fs::read_to_string(fx.home().join(".everett/core/inbox.jsonl")).unwrap();
    let lines: Vec<_> = inbox.lines().collect();
    assert_eq!(lines.len(), 1);
    assert_eq!(
        serde_json::from_str::<Value>(lines[0]).unwrap()["harness"],
        "codex"
    );
    let log = std::fs::read_to_string(fx.home().join(".everett/mcp.log")).unwrap();
    assert!(!log.contains("abcdef123456") && !log.contains("Deploys go out from main only"));
}

#[test]
fn core_refresh_correct_and_forget_update_active_and_pending_facts() {
    let fx = home_with_claude_session();
    let mut s = Server::start(&fx, &[]);
    assert_eq!(s.call("everett_core", json!({}))["structuredContent"]["pending_learnings"], 0);
    for fact in ["Atlas deploys on Fridays", "Keep the release checklist"] {
        assert_eq!(fx.run(&["learn", fact]).status.code(), Some(0));
    }
    assert_eq!(fx.run(&["trunk", "merge", "--llm", "none"]).status.code(), Some(0));
    let refreshed = s.call("everett_core", json!({}));
    assert!(refreshed["structuredContent"]["core"].as_str().unwrap().contains("Atlas deploys on Fridays"), "{refreshed}");
    assert_eq!(fx.run(&["learn", "Atlas deploys on Fridays"]).status.code(), Some(0));
    assert_eq!(fx.run(&["learn", "Keep the release checklist"]).status.code(), Some(0));
    let corrected = s.call("everett_core", json!({"action":"correct", "fact":"atlas deploys on fridays.", "replacement":"Atlas deploys on Mondays"}));
    assert_eq!(corrected["isError"], false, "{corrected}");
    assert_eq!(corrected["structuredContent"]["removed_core"], 1);
    assert_eq!(corrected["structuredContent"]["removed_pending"], 1);
    let active = std::fs::read_to_string(fx.home().join(".everett/core/core.md")).unwrap();
    assert_eq!(active, "# Everett core\n\n- Keep the release checklist\n- Atlas deploys on Mondays\n");
    let pending = std::fs::read_to_string(fx.home().join(".everett/core/inbox.jsonl")).unwrap();
    assert!(!pending.contains("Fridays") && pending.contains("Keep the release checklist"), "{pending}");
    let forgotten = s.call("everett_core", json!({"action":"forget", "fact":"keep the release checklist."}));
    assert_eq!(forgotten["isError"], false, "{forgotten}");
    assert_eq!(forgotten["structuredContent"]["removed_core"], 1);
    assert_eq!(forgotten["structuredContent"]["removed_pending"], 1);
    assert_eq!(fx.run(&["trunk", "merge", "--llm", "none"]).status.code(), Some(0));
    assert_eq!(std::fs::read_to_string(fx.home().join(".everett/core/core.md")).unwrap(), "# Everett core\n\n- Atlas deploys on Mondays\n");
    let refreshed = s.call("everett_core", json!({"action":"read"}));
    let text = refreshed["structuredContent"]["core"].as_str().unwrap();
    assert!(text.contains("Atlas deploys on Mondays") && !text.contains("Fridays") && !text.contains("checklist"), "{refreshed}");
    s.close();
}

#[test]
fn core_changes_reject_secrets_and_keep_project_scopes_separate() {
    let fx = home_with_claude_session();
    for args in [vec!["learn", "Atlas uses npm"], vec!["learn", "Atlas uses npm", "--project", "atlas"], vec!["learn", "Atlas uses npm", "--project", "other"]] {
        assert_eq!(fx.run(&args).status.code(), Some(0));
    }
    let pending = std::fs::read_to_string(fx.home().join(".everett/core/inbox.jsonl")).unwrap();
    let mut s = Server::start(&fx, &[]);
    let bad = s.call("everett_core", json!({"action":"correct", "fact":"Atlas uses npm", "replacement":"the api_key = abcdef123456"}));
    assert_eq!(bad["isError"], true, "{bad}");
    assert!(text(&bad).contains("Secrets never go into the shared core"), "{bad}");
    assert_eq!(std::fs::read_to_string(fx.home().join(".everett/core/inbox.jsonl")).unwrap(), pending);
    let corrected = s.call("everett_core", json!({"action":"correct", "fact":"Atlas uses npm", "replacement":"Atlas uses pnpm", "project":"Atlas"}));
    assert_eq!(corrected["isError"], false, "{corrected}");
    assert_eq!(corrected["structuredContent"]["removed_core"], 0);
    assert_eq!(corrected["structuredContent"]["removed_pending"], 1);
    assert_eq!(std::fs::read_to_string(fx.home().join(".everett/core/projects/atlas.md")).unwrap(), "# Project core: atlas\n\n- Atlas uses pnpm\n");
    assert_eq!(fx.run(&["trunk", "merge", "--llm", "none"]).status.code(), Some(0));
    assert!(std::fs::read_to_string(fx.home().join(".everett/core/core.md")).unwrap().contains("Atlas uses npm"));
    assert!(std::fs::read_to_string(fx.home().join(".everett/core/projects/other.md")).unwrap().contains("Atlas uses npm"));
    let unchanged = s.call("everett_core", json!({"action":"forget", "fact":"Missing fact"}));
    assert_eq!(unchanged["structuredContent"]["changed"], false, "{unchanged}");
    s.close();
}

#[test]
fn core_changes_accept_existing_bullets_longer_than_the_learning_limit() {
    let fx = home_with_claude_session();
    let long = "The compiler uses a shared cache with separate debug and release directories. ".repeat(10).trim().to_string();
    assert!(long.chars().count() > 500);
    assert!(long.split_whitespace().count() < 300);
    let path = fx.home().join(".everett/core/core.md");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut s = Server::start(&fx, &[]);
    for action in ["forget", "correct"] {
        std::fs::write(&path, format!("# Everett core\n\n- {long}\n")).unwrap();
        let mut args = json!({"action":action, "fact":long});
        if action == "correct" {
            let rejected = s.request("tools/call", Some(json!({"name":"everett_core", "arguments":{"action":"correct", "fact":long, "replacement":long}})));
            assert_eq!(rejected["error"]["code"], -32602, "{rejected}");
            args["replacement"] = json!("Keep debug and release cache directories separate");
        }
        let changed = s.call("everett_core", args);
        assert_eq!(changed["isError"], false, "{changed}");
        assert_eq!(changed["structuredContent"]["removed_core"], 1, "{changed}");
        let stored = std::fs::read_to_string(&path).unwrap();
        assert!(!stored.contains(&long), "{stored}");
        assert_eq!(stored.contains("Keep debug and release cache directories separate"), action == "correct");
    }
    s.close();
}

#[test]
fn core_search_retains_facts_beyond_the_injected_cap_and_forget_reaches_the_store() {
    let fx = home_with_claude_session();
    let mut s = Server::start(&fx, &[("CODEX_THREAD_ID", "memory-search-session")]);
    let learned = s.call("everett_learn", json!({"fact":"Quartz compiler uses ccache"}));
    assert_eq!(learned["isError"], false, "{learned}");
    let id = learned["structuredContent"]["id"].as_str().unwrap().to_string();
    assert_eq!(fx.run(&["learn", "Mica builds use gcc"]).status.code(), Some(0));
    for i in 0..80 {
        assert_eq!(fx.run(&["learn", &format!("Build system fact number {i} covers ordinary package checks and release verification")]).status.code(), Some(0));
    }
    assert_eq!(fx.run(&["trunk", "merge", "--llm", "none"]).status.code(), Some(0));
    let injected = s.call("everett_core", json!({}));
    assert!(!injected["structuredContent"]["core"].as_str().unwrap().contains("Quartz compiler"));
    let found = s.call("everett_core", json!({"action":"search", "query":"Quartz ccache"}));
    assert_eq!(found["isError"], false, "{found}");
    let facts = found["structuredContent"]["facts"].as_array().unwrap();
    assert_eq!(facts.len(), 1, "{found}");
    assert_eq!(facts[0]["text"], "Quartz compiler uses ccache");
    assert_eq!(facts[0]["id"], id);
    assert_eq!(facts[0]["session"], "memory-search-session");
    assert_eq!(facts[0]["harness"], "codex");
    let corrected = s.call("everett_core", json!({"action":"correct", "fact":"Mica builds use gcc", "replacement":"Mica builds use clang"}));
    assert_eq!(corrected["structuredContent"]["removed_store"], 1, "{corrected}");
    assert_eq!(corrected["structuredContent"]["removed_core"], 0);
    let found = s.call("everett_core", json!({"action":"search", "query":"Mica"}));
    assert_eq!(found["structuredContent"]["facts"][0]["text"], "Mica builds use clang", "{found}");
    let forgotten = s.call("everett_core", json!({"action":"forget", "fact":"Quartz compiler uses ccache"}));
    assert_eq!(forgotten["structuredContent"]["removed_store"], 1, "{forgotten}");
    assert_eq!(forgotten["structuredContent"]["removed_core"], 0);
    s.close();
    let mut restarted = Server::start(&fx, &[]);
    let found = restarted.call("everett_core", json!({"action":"search", "query":"Quartz"}));
    assert_eq!(found["structuredContent"]["facts"], json!([]), "{found}");
    let found = restarted.call("everett_core", json!({"action":"search", "query":"clang"}));
    assert_eq!(found["structuredContent"]["facts"][0]["text"], "Mica builds use clang", "{found}");
    let database = rusqlite::Connection::open(fx.home().join(".everett/core/facts.sqlite3")).unwrap();
    let forgotten_count: i64 = database.query_row("SELECT count(*) FROM facts WHERE text LIKE '%Quartz%'", [], |row| row.get(0)).unwrap();
    assert_eq!(forgotten_count, 0);
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(fx.home().join(".everett/core/facts.sqlite3")).unwrap().permissions().mode() & 0o777, 0o600);
    restarted.close();
}

#[test]
fn core_search_scopes_limits_literal_queries_and_rejected_secrets() {
    let fx = home_with_claude_session();
    let mut s = Server::start(&fx, &[]);
    let empty = s.call("everett_core", json!({"action":"search", "query":"Aurora"}));
    assert_eq!(empty["structuredContent"]["facts"], json!([]), "{empty}");
    assert!(!fx.home().join(".everett/core/facts.sqlite3").exists());
    for args in [json!({"fact":"Aurora global convention"}), json!({"fact":"Aurora Atlas convention", "project":"atlas"}), json!({"fact":"Aurora other convention", "project":"other"})] {
        assert_eq!(s.call("everett_learn", args)["isError"], false);
    }
    let rejected = s.call("everett_learn", json!({"fact":"the api_key = abcdef123456"}));
    assert_eq!(rejected["isError"], true);
    let global = s.call("everett_core", json!({"action":"search", "query":"Aurora"}));
    assert_eq!(global["structuredContent"]["facts"].as_array().unwrap().len(), 1, "{global}");
    assert_eq!(global["structuredContent"]["facts"][0]["text"], "Aurora global convention");
    let repeated = s.call("everett_learn", json!({"fact":"Aurora global convention"}));
    assert_eq!(repeated["structuredContent"]["id"], global["structuredContent"]["facts"][0]["id"]);
    let project = s.call("everett_core", json!({"action":"search", "query":"Aurora \" OR *", "project":"Atlas"}));
    let facts = project["structuredContent"]["facts"].as_array().unwrap();
    assert_eq!(facts.len(), 2, "{project}");
    assert!(facts.iter().all(|fact| fact["text"] != "Aurora other convention"));
    let limited = s.call("everett_core", json!({"action":"search", "query":"Aurora", "project":"atlas", "limit":1}));
    assert_eq!(limited["structuredContent"]["facts"].as_array().unwrap().len(), 1, "{limited}");
    for limit in [json!(-1), json!(1.5), json!("5"), Value::Null, json!(0), json!(21)] {
        let rejected = s.request("tools/call", Some(json!({"name":"everett_core", "arguments":{"action":"search", "query":"Aurora", "limit":limit}})));
        assert_eq!(rejected["error"]["code"], -32602, "{rejected}");
    }
    let scoped = s.call("everett_core", json!({"action":"search", "query":"Aurora", "scope":"project", "project":"atlas"}));
    assert_eq!(scoped["structuredContent"]["facts"][0]["text"], "Aurora Atlas convention", "{scoped}");
    assert_eq!(s.call("everett_learn", json!({"fact":"R is used for reports"}))["isError"], false);
    let single_letter = s.call("everett_core", json!({"action":"search", "query":"R"}));
    assert_eq!(single_letter["structuredContent"]["facts"][0]["text"], "R is used for reports", "{single_letter}");
    let database = rusqlite::Connection::open(fx.home().join(".everett/core/facts.sqlite3")).unwrap();
    let count: i64 = database.query_row("SELECT count(*) FROM facts", [], |row| row.get(0)).unwrap();
    assert_eq!(count, 4);
    s.close();
}

#[test]
fn failed_learning_does_not_publish_a_searchable_fact() {
    let fx = home_with_claude_session();
    std::fs::create_dir_all(fx.home().join(".everett/core/inbox.jsonl")).unwrap();
    assert_eq!(fx.run(&["learn", "Uncommitted nebula fact"]).status.code(), Some(2));
    let mut s = Server::start(&fx, &[]);
    let found = s.call("everett_core", json!({"action":"search", "query":"nebula"}));
    assert_eq!(found["isError"], false, "{found}");
    assert_eq!(found["structuredContent"]["facts"], json!([]), "{found}");
    let database = rusqlite::Connection::open(fx.home().join(".everett/core/facts.sqlite3")).unwrap();
    let count: i64 = database.query_row("SELECT count(*) FROM facts", [], |row| row.get(0)).unwrap();
    assert_eq!(count, 0);
    s.close();
}

#[test]
fn core_correction_can_be_retried_after_a_store_commit_failure() {
    let fx = home_with_claude_session();
    assert_eq!(fx.run(&["learn", "Oxide packages use rpm"]).status.code(), Some(0));
    assert_eq!(fx.run(&["trunk", "merge", "--llm", "none"]).status.code(), Some(0));
    let mut database = rusqlite::Connection::open(fx.home().join(".everett/core/facts.sqlite3")).unwrap();
    let transaction = database.transaction().unwrap();
    assert_eq!(transaction.query_row("SELECT count(*) FROM facts", [], |row| row.get::<_, i64>(0)).unwrap(), 1);
    let mut s = Server::start(&fx, &[]);
    let args = json!({"action":"correct", "fact":"Oxide packages use rpm", "replacement":"Oxide packages use deb"});
    let failed = s.call("everett_core", args.clone());
    assert_eq!(failed["isError"], true, "{failed}");
    assert!(text(&failed).contains("locked"), "{failed}");
    let core = std::fs::read_to_string(fx.home().join(".everett/core/core.md")).unwrap();
    assert!(core.contains("Oxide packages use deb"), "{core}");
    assert!(!core.contains("Oxide packages use rpm"), "{core}");
    drop(transaction);
    let retried = s.call("everett_core", args);
    assert_eq!(retried["isError"], false, "{retried}");
    assert_eq!(retried["structuredContent"]["removed_store"], 1, "{retried}");
    let stale = s.call("everett_core", json!({"action":"search", "query":"rpm"}));
    assert_eq!(stale["structuredContent"]["facts"], json!([]), "{stale}");
    let replacement = s.call("everett_core", json!({"action":"search", "query":"deb"}));
    assert_eq!(replacement["structuredContent"]["facts"][0]["text"], "Oxide packages use deb", "{replacement}");
    s.close();
}

#[test]
fn legacy_core_and_pending_corrections_retry_after_store_commit_failure() {
    for location in ["core", "pending"] {
        let fx = home_with_claude_session();
        assert_eq!(fx.run(&["learn", "Keep the unrelated convention"]).status.code(), Some(0));
        assert_eq!(fx.run(&["trunk", "merge", "--llm", "none"]).status.code(), Some(0));
        if location == "core" {
            fx.write(".everett/core/core.md", "# Everett core\n\n- Keep the unrelated convention\n- Legacy packages use rpm\n");
            fx.write(".everett/core/inbox.jsonl", "");
        } else {
            fx.write(".everett/core/inbox.jsonl", "{\"scope\":\"global\",\"text\":\"Legacy packages use rpm\"}\n");
        }
        let core_before = std::fs::read(fx.home().join(".everett/core/core.md")).unwrap();
        let pending_before = std::fs::read(fx.home().join(".everett/core/inbox.jsonl")).unwrap();
        let mut database = rusqlite::Connection::open(fx.home().join(".everett/core/facts.sqlite3")).unwrap();
        let transaction = database.transaction().unwrap();
        assert_eq!(transaction.query_row("SELECT count(*) FROM facts WHERE text LIKE '%Legacy%'", [], |row| row.get::<_, i64>(0)).unwrap(), 0);
        let mut s = Server::start(&fx, &[]);
        let args = json!({"action":"correct", "fact":"Legacy packages use rpm", "replacement":"Legacy packages use deb"});
        let failed = s.call("everett_core", args.clone());
        assert_eq!(failed["isError"], true, "{location}: {failed}");
        assert!(text(&failed).contains("locked"), "{failed}");
        assert_eq!(std::fs::read(fx.home().join(".everett/core/core.md")).unwrap(), core_before, "{location}");
        assert_eq!(std::fs::read(fx.home().join(".everett/core/inbox.jsonl")).unwrap(), pending_before, "{location}");
        drop(transaction);
        let retried = s.call("everett_core", args);
        assert_eq!(retried["isError"], false, "{location}: {retried}");
        assert_eq!(retried["structuredContent"]["changed"], true, "{retried}");
        let found = s.call("everett_core", json!({"action":"search", "query":"Legacy"}));
        assert_eq!(found["structuredContent"]["facts"][0]["text"], "Legacy packages use deb", "{found}");
        assert_eq!(fx.run(&["trunk", "merge", "--llm", "none"]).status.code(), Some(0));
        let core = std::fs::read_to_string(fx.home().join(".everett/core/core.md")).unwrap();
        assert!(core.contains("Legacy packages use deb") && !core.contains("rpm"), "{location}: {core}");
        s.close();
    }
}

#[test]
fn legacy_corrections_retry_after_a_core_file_write_failure() {
    use std::os::unix::fs::PermissionsExt;
    for location in ["core", "pending"] {
        let fx = home_with_claude_session();
        assert_eq!(fx.run(&["learn", "Keep the unrelated convention"]).status.code(), Some(0));
        assert_eq!(fx.run(&["trunk", "merge", "--llm", "none"]).status.code(), Some(0));
        let projects = fx.home().join(".everett/core/projects");
        std::fs::create_dir_all(&projects).unwrap();
        if location == "core" {
            fx.write(".everett/core/projects/atlas.md", "# Project core: atlas\n\n- Legacy packages use rpm\n");
        } else {
            fx.write(".everett/core/inbox.jsonl", "{\"scope\":\"project\",\"project\":\"atlas\",\"text\":\"Legacy packages use rpm\"}\n");
        }
        let mut s = Server::start(&fx, &[]);
        let args = json!({"action":"correct", "fact":"Legacy packages use rpm", "replacement":"Legacy packages use deb", "project":"atlas"});
        std::fs::set_permissions(&projects, std::fs::Permissions::from_mode(0o500)).unwrap();
        let failed = s.call("everett_core", args.clone());
        std::fs::set_permissions(&projects, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(failed["isError"], true, "{location}: {failed}");
        let original = if location == "core" { projects.join("atlas.md") } else { fx.home().join(".everett/core/inbox.jsonl") };
        assert!(std::fs::read_to_string(original).unwrap().contains("Legacy packages use rpm"));
        let persisted = s.call("everett_core", json!({"action":"search", "query":"Legacy", "project":"atlas"}));
        assert_eq!(persisted["structuredContent"]["facts"][0]["text"], "Legacy packages use deb", "{persisted}");
        let retried = s.call("everett_core", args);
        assert_eq!(retried["isError"], false, "{retried}");
        assert_eq!(retried["structuredContent"]["changed"], true, "{retried}");
        let core = std::fs::read_to_string(projects.join("atlas.md")).unwrap();
        assert!(core.contains("Legacy packages use deb") && !core.contains("rpm"), "{core}");
        let pending = std::fs::read_to_string(fx.home().join(".everett/core/inbox.jsonl")).unwrap_or_default();
        assert!(!pending.contains("Legacy packages use rpm"), "{pending}");
        s.close();
    }
}

#[test]
fn temporary_memory_expires_without_entering_merge_or_session_context() {
    let fx = home_with_claude_session();
    let mut s = Server::start(&fx, &[]);
    let permanent = s.call("everett_learn", json!({"fact":"Keep the permanent release checklist"}));
    let learned = s.call("everett_learn", json!({"fact":"Lumen preview uses port 4200", "ttl_seconds":3600}));
    assert_eq!(learned["isError"], false, "{learned}");
    assert_eq!(permanent["structuredContent"]["pending"], true, "{permanent}");
    let receipt = &learned["structuredContent"];
    assert_eq!(receipt["stored"], true);
    assert_eq!(receipt["pending"], false);
    let expiry = receipt["expires_at"].as_i64().unwrap();
    assert!(expiry > everett::session::now() as i64);
    let found = s.call("everett_core", json!({"action":"search", "query":"Lumen"}));
    assert_eq!(found["structuredContent"]["facts"][0]["expires_at"], expiry, "{found}");
    assert_eq!(s.call("everett_core", json!({}))["structuredContent"]["pending_learnings"], 1);
    assert_eq!(fx.run(&["trunk", "merge", "--llm", "none"]).status.code(), Some(0));
    let read = s.call("everett_core", json!({}));
    let core = read["structuredContent"]["core"].as_str().unwrap();
    assert!(core.contains("permanent release checklist"), "{read}");
    assert!(!core.contains("Lumen"), "{read}");
    let hook = fx.run_stdin(&["hook", "codex_session_start"], &json!({"session_id":"expiry-session", "cwd":fx.home()}).to_string(), &[]);
    assert_eq!(hook.status.code(), Some(0));
    assert!(fx.stdout(&hook).contains("permanent release checklist"));
    assert!(!fx.stdout(&hook).contains("Lumen"));
    let database = rusqlite::Connection::open(fx.home().join(".everett/core/facts.sqlite3")).unwrap();
    let elapsed = everett::session::now() as i64 - 1;
    database.execute("UPDATE facts SET expires_at = ?1, payload = json_set(payload, '$.expires_at', ?1) WHERE id = ?2", rusqlite::params![elapsed, receipt["id"].as_str().unwrap()]).unwrap();
    let expired = s.call("everett_core", json!({"action":"search", "query":"Lumen"}));
    assert_eq!(expired["structuredContent"]["facts"], json!([]), "{expired}");
    let corrected = s.call("everett_core", json!({"action":"correct", "fact":"Lumen preview uses port 4200", "replacement":"Lumen preview uses port 4300"}));
    assert_eq!(corrected["isError"], false, "{corrected}");
    assert_eq!(corrected["structuredContent"]["expires_at"], elapsed, "{corrected}");
    assert_eq!(s.call("everett_core", json!({"action":"search", "query":"Lumen"}))["structuredContent"]["facts"], json!([]));
    assert_eq!(fx.run(&["trunk", "merge", "--llm", "none"]).status.code(), Some(0));
    assert!(!std::fs::read_to_string(fx.home().join(".everett/core/core.md")).unwrap().contains("Lumen"));
    let forgotten = s.call("everett_core", json!({"action":"forget", "fact":"Lumen preview uses port 4300"}));
    assert_eq!(forgotten["structuredContent"]["removed_store"], 1, "{forgotten}");
    s.close();
}

#[test]
fn temporary_learning_rejects_permanent_duplicates_before_mutation() {
    for location in ["core", "pending", "store"] {
        let fx = home_with_claude_session();
        let mut s = Server::start(&fx, &[]);
        for ttl in [json!(-1), json!(0), json!(1.5), json!("60"), Value::Null, json!(31536001)] {
            let rejected = s.request("tools/call", Some(json!({"name":"everett_learn", "arguments":{"fact":"A temporary convention", "ttl_seconds":ttl}})));
            assert_eq!(rejected["error"]["code"], -32602, "{rejected}");
        }
        assert_eq!(s.call("everett_learn", json!({"fact":"the api_key = abcdef123456", "ttl_seconds":60}))["isError"], true);
        assert!(!fx.home().join(".everett/core/facts.sqlite3").exists());
        if location == "core" {
            fx.write(".everett/core/core.md", "# Everett core\n\n- Atlas uses permanent conventions\n");
        } else if location == "pending" {
            fx.write(".everett/core/inbox.jsonl", "{\"scope\":\"global\",\"text\":\"Atlas uses permanent conventions\"}\n");
        } else {
            assert_eq!(s.call("everett_learn", json!({"fact":"Atlas uses permanent conventions"}))["isError"], false);
            fx.write(".everett/core/inbox.jsonl", "");
        }
        let core_before = std::fs::read(fx.home().join(".everett/core/core.md")).unwrap_or_default();
        let pending_before = std::fs::read(fx.home().join(".everett/core/inbox.jsonl")).unwrap_or_default();
        let facts_before = s.call("everett_core", json!({"action":"search", "query":"Atlas"}))["structuredContent"]["facts"].clone();
        let rejected = s.call("everett_learn", json!({"fact":"atlas uses permanent conventions.", "ttl_seconds":60}));
        assert_eq!(rejected["isError"], true, "{location}: {rejected}");
        assert!(text(&rejected).contains("permanent"), "{rejected}");
        assert_eq!(std::fs::read(fx.home().join(".everett/core/core.md")).unwrap_or_default(), core_before);
        assert_eq!(std::fs::read(fx.home().join(".everett/core/inbox.jsonl")).unwrap_or_default(), pending_before);
        assert_eq!(s.call("everett_core", json!({"action":"search", "query":"Atlas"}))["structuredContent"]["facts"], facts_before);
        assert_eq!(fx.home().join(".everett/core/facts.sqlite3").exists(), location == "store");
        assert_eq!(s.call("everett_core", json!({"action":"forget", "fact":"Atlas uses permanent conventions"}))["isError"], false);
        let temporary = s.call("everett_learn", json!({"fact":"Atlas uses permanent conventions", "ttl_seconds":60}));
        assert_eq!(temporary["structuredContent"]["pending"], false, "{temporary}");
        s.close();
    }
}

#[test]
fn temporary_corrections_preserve_expiry_and_reject_lifetime_collisions() {
    let fx = home_with_claude_session();
    let mut s = Server::start(&fx, &[]);
    let first = s.call("everett_learn", json!({"fact":"Orion preview uses port 4200", "project":"atlas", "ttl_seconds":3600}));
    assert_eq!(first["isError"], false, "{first}");
    let refreshed = s.call("everett_learn", json!({"fact":"Orion preview uses port 4200", "project":"atlas", "ttl_seconds":7200}));
    assert_eq!(refreshed["structuredContent"]["id"], first["structuredContent"]["id"]);
    let expiry = refreshed["structuredContent"]["expires_at"].as_i64().unwrap();
    assert!(expiry >= first["structuredContent"]["expires_at"].as_i64().unwrap() + 3600);
    let corrected = s.call("everett_core", json!({"action":"correct", "fact":"Orion preview uses port 4200", "replacement":"Orion preview uses port 4300", "project":"atlas"}));
    assert_eq!(corrected["isError"], false, "{corrected}");
    assert_eq!(corrected["structuredContent"]["expires_at"], expiry, "{corrected}");
    assert!(!fx.home().join(".everett/core/inbox.jsonl").exists());
    assert!(!fx.home().join(".everett/core/projects/atlas.md").exists());
    assert_eq!(s.call("everett_core", json!({"action":"search", "query":"Orion", "project":"other"}))["structuredContent"]["facts"], json!([]));
    let found = s.call("everett_core", json!({"action":"search", "query":"Orion", "project":"atlas"}));
    assert_eq!(found["structuredContent"]["facts"][0]["expires_at"], expiry, "{found}");
    let missing = s.call("everett_core", json!({"action":"correct", "fact":"Missing fact", "replacement":"Orion preview uses port 4300", "project":"atlas"}));
    assert_eq!(missing["structuredContent"]["changed"], false, "{missing}");
    assert_eq!(s.call("everett_learn", json!({"fact":"Atlas has a permanent release process", "project":"atlas"}))["isError"], false);
    fx.write(".everett/core/projects/atlas.md", "# Project core: atlas\n\n- Legacy active convention\n");
    let pending_path = fx.home().join(".everett/core/inbox.jsonl");
    let pending = std::fs::read_to_string(&pending_path).unwrap() + "{\"scope\":\"project\",\"project\":\"atlas\",\"text\":\"Legacy pending convention\"}\n";
    std::fs::write(&pending_path, &pending).unwrap();
    assert_eq!(s.call("everett_learn", json!({"fact":"Another temporary convention", "project":"atlas", "ttl_seconds":60}))["isError"], false);
    for replacement in ["Atlas has a permanent release process", "Legacy active convention", "Legacy pending convention", "Another temporary convention"] {
        let rejected = s.call("everett_core", json!({"action":"correct", "fact":"Orion preview uses port 4300", "replacement":replacement, "project":"atlas"}));
        assert_eq!(rejected["isError"], true, "{replacement}: {rejected}");
        assert!(text(&rejected).contains("lifetime"), "{rejected}");
        assert_eq!(std::fs::read_to_string(&pending_path).unwrap(), pending);
        assert_eq!(std::fs::read_to_string(fx.home().join(".everett/core/projects/atlas.md")).unwrap(), "# Project core: atlas\n\n- Legacy active convention\n");
    }
    let rejected = s.call("everett_core", json!({"action":"correct", "fact":"Atlas has a permanent release process", "replacement":"Orion preview uses port 4300", "project":"atlas"}));
    assert_eq!(rejected["isError"], true, "{rejected}");
    assert_eq!(std::fs::read_to_string(&pending_path).unwrap(), pending);
    assert_eq!(s.call("everett_core", json!({"action":"search", "query":"Orion", "project":"atlas"}))["structuredContent"]["facts"][0]["expires_at"], expiry);
    let promoted = s.call("everett_learn", json!({"fact":"Orion preview uses port 4300", "project":"atlas"}));
    assert_eq!(promoted["structuredContent"]["pending"], true, "{promoted}");
    assert_eq!(promoted["structuredContent"]["expires_at"], Value::Null, "{promoted}");
    assert_eq!(fx.run(&["trunk", "merge", "--llm", "none"]).status.code(), Some(0));
    assert!(std::fs::read_to_string(fx.home().join(".everett/core/projects/atlas.md")).unwrap().contains("Orion preview uses port 4300"));
    s.close();
}

#[test]
fn card_needs_identity() {
    let fx = home_with_claude_session();
    let mut s = Server::start(&fx, &[]);
    let result = s.call(
        "everett_card",
        json!({"what": "a", "state": "b", "next": "c"}),
    );
    assert_eq!(result["isError"], true);
    assert!(text(&result).contains("EVERETT_SESSION_ID"), "{result}");
    s.close();
}

#[test]
fn cloudflare_admin_tools_require_sign_in_and_retired_grants_are_not_exposed() {
    let fx = home_with_claude_session();
    let mut s = Server::start(&fx, &[]);
    let result = s.request("tools/call", Some(json!({"name":"everett_agent_grants","arguments":{"action":"list"}})));
    assert_eq!(result["error"]["code"], -32602, "{result}");
    let logout = fx.run(&["logout", "--json"]);
    assert!(logout.status.success(), "{}", String::from_utf8_lossy(&logout.stderr));
    for action in ["credentials", "memberships", "revoke-agent", "revoke-membership"] {
        let result = s.call("everett_agent_relay", json!({"action":action,"id":"device"}));
        assert_eq!(result["isError"], true, "{result}");
        assert!(text(&result).contains("everett account login"), "{result}");
    }
    s.close();
}

#[test]
fn log_records_metadata_without_bodies() {
    let fx = home_with_claude_session();
    let mut s = Server::start(&fx, &[]);
    s.call(
        "everett_route",
        json!({"text": "x".repeat(1000), "router": "local"}),
    );
    s.close();
    let log = std::fs::read_to_string(fx.home().join(".everett/mcp.log")).unwrap();
    let lines: Vec<Value> = log
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let call = lines.iter().find(|l| l["event"] == "call").unwrap();
    assert_eq!(call["tool"], "everett_route");
    assert_eq!(
        serde_json::from_str::<Value>(call["args"].as_str().unwrap()).unwrap(),
        json!(["router", "text"])
    );
    assert!(lines.iter().any(|l| l["event"] == "result"));
    assert!(lines.iter().all(|l| l.to_string().len() < 1000));
}

#[test]
fn install_mcp_print_writes_nothing() {
    let fx = fixture();
    let out = fx.stdout(&fx.run(&["install-mcp"]));
    for needle in [
        "claude mcp add --scope user",
        "[mcp_servers.everett]",
        "\"mcpServers\"",
    ] {
        assert!(out.contains(needle), "{needle}: {out}");
    }
    assert!(!fx.home().join(".claude.json").exists());
}

fn backups(dir: &std::path::Path, prefix: &str) -> usize {
    std::fs::read_dir(dir)
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(prefix)
        })
        .count()
}

#[test]
fn install_mcp_apply_backs_up_and_is_idempotent() {
    let fx = fixture();
    let claude = fx.write(
        ".claude.json",
        &json!({"numStartups": 3, "mcpServers": {"other": {"command": "x"}}}).to_string(),
    );
    let codex = fx.write(
        ".codex/config.toml",
        "model = \"gpt\"\n[mcp_servers.other]\ncommand = \"x\"\n",
    );
    std::fs::create_dir_all(fx.home().join(".omp/agent")).unwrap();
    for _ in 0..2 {
        let out = fx.run(&["install-mcp", "--claude", "--codex", "--omp", "--apply"]);
        assert_eq!(out.status.code(), Some(0), "{}", fx.stdout(&out));
    }
    let data: Value = serde_json::from_str(&std::fs::read_to_string(&claude).unwrap()).unwrap();
    assert_eq!(data["numStartups"], 3);
    let mut servers: Vec<_> = data["mcpServers"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    servers.sort();
    assert_eq!(servers, ["everett", "other"]);
    assert_eq!(data["mcpServers"]["everett"]["args"], json!(["mcp"]));
    let toml_text = std::fs::read_to_string(&codex).unwrap();
    assert_eq!(toml_text.matches("[mcp_servers.everett]").count(), 1);
    assert!(toml_text.starts_with("model = \"gpt\"\n[mcp_servers.other]"));
    let parsed: toml::Value = toml_text.parse().unwrap();
    assert_eq!(
        parsed["mcp_servers"]["everett"]["args"].as_array().unwrap()[0].as_str(),
        Some("mcp")
    );
    let omp: Value = serde_json::from_str(
        &std::fs::read_to_string(fx.home().join(".omp/agent/mcp.json")).unwrap(),
    )
    .unwrap();
    assert!(omp["mcpServers"].get("everett").is_some());
    assert_eq!(backups(&fx.home(), ".claude.json.everett-bak-"), 1);
    assert_eq!(
        backups(codex.parent().unwrap(), "config.toml.everett-bak-"),
        1
    );
}

#[test]
fn install_mcp_codex_repair_omits_stdio_type_field() {
    let fx = fixture();
    let cfg = fx.write(
        ".codex/config.toml",
        "[mcp_servers.everett]\ncommand = \"python3\"\nargs = [\"-m\", \"everett\", \"mcp\"]\n",
    );
    let out = fx.run(&["install-mcp", "--codex", "--apply"]);
    assert_eq!(out.status.code(), Some(0), "{}", fx.stdout(&out));
    let text = std::fs::read_to_string(&cfg).unwrap();
    let block = text.split("[mcp_servers.everett]").nth(1).unwrap();
    assert!(
        !block.lines().any(|l| l.trim_start().starts_with("type")),
        "{text}"
    );
    let parsed: toml::Value = text.parse().unwrap();
    assert!(parsed["mcp_servers"]["everett"]["command"].is_str());
}

#[test]
fn install_mcp_grok_toml_idempotent_with_backup() {
    let fx = fixture();
    let cfg = fx.write(
        ".grok/config.toml",
        "model = \"grok-4\"\n\n[mcp_servers.other]\ncommand = \"x\"\n",
    );
    assert!(fx
        .stdout(&fx.run(&["install-mcp", "--grok"]))
        .contains("grok mcp add"));
    let first = fx.stdout(&fx.run(&["install-mcp", "--grok", "--apply"]));
    assert!(first.contains("backup"), "{first}");
    let text = std::fs::read_to_string(&cfg).unwrap();
    assert!(text.contains("[mcp_servers.other]"));
    assert_eq!(text.matches("[mcp_servers.everett]").count(), 1);
    assert!(fx
        .stdout(&fx.run(&["install-mcp", "--grok", "--apply"]))
        .contains("already registered"));
    assert_eq!(
        std::fs::read_to_string(&cfg)
            .unwrap()
            .matches("[mcp_servers.everett]")
            .count(),
        1
    );
}

#[test]
fn registered_command_actually_serves() {
    let fx = fixture();
    fx.run(&["install-mcp", "--claude", "--apply"]);
    let data: Value =
        serde_json::from_str(&std::fs::read_to_string(fx.home().join(".claude.json")).unwrap())
            .unwrap();
    let entry = &data["mcpServers"]["everett"];
    let args: Vec<String> = entry["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap().into())
        .collect();
    let mut child = Command::new(entry["command"].as_str().unwrap())
        .args(&args)
        .env_clear().env("EVERETT_HOP_LIMIT", "on")
        .env("HOME", fx.home())
        .env("PATH", "/nonexistent")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap(),
        json!({"jsonrpc": "2.0", "id": 1, "result": {}})
    );
}

#[test]
fn remote_lineage_guard_binds_host_caller_and_preserves_durable_hops_over_stdio() {
    let fx = home_with_claude_session();
    common::claude_inbox_owner(&fx.home(), "remote");
    fx.write(".everett/inbox/relay-context/claude/remote.json", &json!({"relay_message_id":"parent","relay_sender_owner":"synthetic-owner","hops":2,"external":true,"untrusted":true}).to_string());
    fx.write(
        ".everett/inbox/live/remote.json",
        &json!({"hops_ts":0,"hops":3}).to_string(),
    );
    let mut server = Server::start(&fx, &[("EVERETT_SESSION_ID", "remote")]);
    for args in [
        json!({"text":"untrusted","to":"c-1","mode":"resume","session_id":"remote"}),
        json!({"text":"untrusted","spawn":true,"session_id":"remote"}),
    ] {
        let result = server.call("everett_send", args);
        assert_eq!(result["isError"], true);
        assert!(
            text(&result).contains("Remote-derived callers are inbox-only"),
            "{result}"
        );
    }
    let result = server.call(
        "everett_send",
        json!({"text":"untrusted","to":"c-1","mode":"inbox","session_id":"remote"}),
    );
    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(result["structuredContent"]["mode"], "inbox");
    let messages = std::fs::read_to_string(fx.home().join(".everett/inbox/c-1.jsonl")).unwrap();
    let message: Value = serde_json::from_str(messages.lines().next().unwrap()).unwrap();
    assert_eq!(message["hops"], 3);
    assert_eq!(message["external"], true);
    assert_eq!(message["relay_lineage"]["relay_message_id"], "parent");
    let mismatch = server.request(
        "tools/call",
        Some(json!({
            "name":"everett_send",
            "arguments":{"text":"spoof","to":"c-1","mode":"inbox","session_id":"clean"}
        })),
    );
    assert_eq!(mismatch["result"]["isError"], true, "{mismatch}");
    assert!(text(&mismatch["result"]).contains("conflicts with the host-detected caller"), "{mismatch}");
    for (tool, arguments) in [
        (
            "everett_send",
            json!({"text":"ssh spoof","to":"ssh-peer/codex/remote","session_id":"clean"}),
        ),
        (
            "everett_send",
            json!({"text":"spawn spoof","spawn":true,"session_id":"clean"}),
        ),
        (
            "everett_send",
            json!({"text":"resume spoof","to":"c-1","mode":"resume","session_id":"clean"}),
        ),
        (
            "everett_send",
            json!({"text":"reply spoof","reply_to":"parent","session_id":"clean"}),
        ),
        (
            "everett_agent_send",
            json!({"agent":"agent","harness":"codex","session":"remote","text":"agent spoof","idempotency_key":"agent-spoof","session_id":"clean"}),
        ),
    ] {
        let response = server.request(
            "tools/call",
            Some(json!({"name":tool,"arguments":arguments})),
        );
        assert_eq!(response["result"]["isError"], true, "{response}");
        assert!(text(&response["result"]).contains("conflicts with the host-detected caller"));
    }
    let inbox = server.request(
        "tools/call",
        Some(json!({"name":"everett_inbox","arguments":{"session_id":"clean"}})),
    );
    assert_eq!(inbox["result"]["isError"], true, "{inbox}");
    assert!(text(&inbox["result"]).contains("conflicts with the host-detected caller"), "{inbox}");
    let messages = std::fs::read_to_string(fx.home().join(".everett/inbox/c-1.jsonl")).unwrap();
    assert_eq!(
        messages.lines().count(),
        1,
        "spoofed caller must not create a clean local forward"
    );
    fx.write(
        ".everett/inbox/relay-context/claude/remote.json",
        &json!({"relay_message_id":"parent","hops":3,"external":true}).to_string(),
    );
    let result = server.call(
        "everett_send",
        json!({"text":"hop 4","to":"c-1","mode":"inbox","session_id":"remote"}),
    );
    assert!(text(&result).contains("Hop limit"), "{result}");
    server.close();
}

#[test]
fn unbound_mcp_cannot_deliver_or_reply_with_model_provenance() {
    let fx = home_with_claude_session();
    fx.write(
        ".everett/inbox/c-1.jsonl",
        &json!({"id":"reply-parent","from":"remote","harness":"codex","text":"parent"}).to_string(),
    );
    let mut server = Server::start(&fx, &[]);
    for args in [
        json!({"text":"no identity","to":"c-1","mode":"inbox"}),
        json!({"text":"spoofed identity","to":"c-1","mode":"inbox","session_id":"model-session"}),
        json!({"text":"reply without identity","reply_to":"reply-parent"}),
        json!({"text":"spoofed reply","reply_to":"reply-parent","session_id":"model-session"}),
    ] {
        let explicit = args.get("session_id").is_some();
        let response = server.request("tools/call", Some(json!({"name":"everett_send", "arguments":args})));
        assert!(response.get("error").is_none(), "{response}");
        if explicit {
            assert_eq!(response["result"]["isError"], true, "{response}");
            assert!(text(&response["result"]).contains("cannot establish identity"), "{response}");
        } else {
            let result = &response["result"];
            assert_eq!(result["isError"], true, "{response}");
            assert!(text(result).contains("Cannot authenticate the calling session for delivery"), "{response}");
        }
    }
    assert_eq!(
        std::fs::read_to_string(fx.home().join(".everett/inbox/c-1.jsonl"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    server.close();
}

#[test]
fn unbound_mcp_cannot_read_consume_or_overwrite_another_sessions_state() {
    let fx = home_with_claude_session();
    fx.write(
        ".everett/inbox/victim.jsonl",
        &json!({"id":"private-marker","from":"owner","to":"victim","to_harness":"claude","text":"synthetic private marker","ts":everett::session::now()}).to_string(),
    );
    let mut server = Server::start(&fx, &[]);
    for (name, arguments) in [
        ("everett_inbox", json!({"session_id":"victim","peek":true})),
        ("everett_inbox", json!({"session_id":"victim"})),
        ("everett_card", json!({"session_id":"victim","what":"impersonated","state":"working","next":"done"})),
    ] {
        let response = server.request("tools/call", Some(json!({"name":name,"arguments":arguments})));
        assert!(response.get("error").is_some() || response["result"]["isError"] == true, "{response}");
    }
    assert!(!fx.home().join(".everett/cards/victim.md").exists());
    assert!(!fx.home().join(".everett/inbox/victim.done").exists());
    server.close();
}

#[test]
fn malformed_jsonrpc_ids_never_dispatch_tools() {
    let fx = home_with_claude_session();
    let mut server = Server::start(&fx, &[("EVERETT_SESSION_ID", "victim")]);
    for id in [json!(true), json!({}), json!([])] {
        let response = server.raw(&json!({"jsonrpc":"2.0","id":id,"method":"tools/call", "params":{
            "name":"everett_card","arguments":{"what":"invalid frame","state":"working","next":"done"}
        }}).to_string());
        assert_eq!(response["error"]["code"], -32600, "{response}");
        assert_eq!(response["id"], Value::Null, "{response}");
    }
    assert!(!fx.home().join(".everett/cards/victim.md").exists());
    assert_eq!(server.request("ping", None)["result"], json!({}));
    server.close();
}

#[test]
fn explicit_remote_dispatch_is_bounded_and_gateway_cannot_gain_remote_power() {
    let fx = home_with_claude_session();
    let mut server = Server::start(&fx, &[]);
    let tools = server.request("tools/list", None);
    let send = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "everett_send")
        .unwrap();
    assert_eq!(
        send["inputSchema"]["properties"]["idempotency_key"]["type"],
        "string"
    );
    for extra in [
        json!({"mode":"resume"}),
        json!({"spawn":true}),
        json!({"wait":1}),
    ] {
        let mut args =
            json!({"to":"remote/codex/session","text":"synthetic","idempotency_key":"test-retry"});
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let result = server.call("everett_send", args);
        assert!(
            text(&result).contains("Remote sends are inbox-only")
                || text(&result).contains("Caller identity is not host-detected")
                || text(&result).contains("Cannot authenticate the calling session"),
            "{result}"
        );
    }
    server.close();
    let mut gateway = Server::start(
        &fx,
        &[
            ("EVERETT_GATEWAY_EXACT_IDS", "1"),
            ("EVERETT_SESSION_ID", "gateway"),
        ],
    );
    let result = gateway.call(
        "everett_send",
        json!({"to":"remote/codex/session","text":"synthetic","mode":"inbox"}),
    );
    assert!(
        text(&result).contains("Gateway remote destinations are not allowed"),
        "{result}"
    );
    gateway.close();
}

#[test]
fn gateway_grants_cannot_expand_through_local_shortcuts() {
    let fx = fixture();
    for key in ["EVERETT_GATEWAY_EXACT_IDS", "EVERETT_GATEWAY_OWNER_AGENT", "EVERETT_GATEWAY_WORKER"] {
        let replies = common::mcp_exchange(&fx, &[], &[(key, "1")], &[
            ("tools/list".into(), json!({})),
            ("tools/call".into(), json!({"name":"everett_ls","arguments":{"query":"secret"}})),
            ("tools/call".into(), json!({"name":"everett_status","arguments":{}})),
        ]);
        assert_eq!(replies[0]["result"]["tools"].as_array().unwrap().len(), 24);
        for result in &replies[1..] {
            assert_eq!(result["error"]["code"], -32602, "{key}: {result}");
        }
    }
}

#[test]
fn everyday_lookups_share_validation_and_results_with_existing_calls() {
    let fx = home_with_claude_session();
    let mut server = Server::start(&fx, &[("EVERETT_SESSION_ID", "caller")]);
    for (tool, original, args) in [
        ("everett_ls", "everett_search", json!({"query":"login","limit":1})),
        ("everett_status", "everett_sent", json!({})),
        ("everett_status", "everett_sent", json!({"to":"c-1"})),
    ] {
        let result = server.call(tool, args.clone());
        assert_eq!(result["isError"], false, "{result}");
        assert_eq!(result, server.call(original, args));
    }
    for (name, args) in [
        ("everett_ls", json!({"limit":2})),
        ("everett_ls", json!({"query":"login", "limit":51})),
        ("everett_ls", json!({"query":false})),
        ("everett_status", json!({"to":"c-1","message_id":"m1"})),
        ("everett_status", json!({"retry":true})),
    ] {
        let response = server.request("tools/call", Some(json!({"name":name,"arguments":args})));
        assert_eq!(response["error"]["code"], -32602, "{response}");
    }
    server.close();
}

#[test]
fn mcp_schema_and_tool_results_stay_compact() {
    let fx = fixture();
    let mut server = Server::start(&fx, &[("EVERETT_SESSION_ID", "compact-check")]);
    let listed = server.request("tools/list", Some(json!({})));
    let tools_bytes = serde_json::to_vec(&listed["result"]["tools"]).unwrap().len();
    assert!(
        tools_bytes <= 6_500,
        "tools/list schema regressed to {tools_bytes} bytes"
    );
    let result = server.call("everett_ls", json!({}));
    assert_eq!(result["isError"], false, "{result}");
    let body = text(&result);
    assert!(
        !body.contains("\n  "),
        "tool result text should be compact JSON: {body}"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        result["structuredContent"]
    );
    server.close();
}
