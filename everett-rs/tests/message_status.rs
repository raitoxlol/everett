mod common;

use common::{fixture, jsonl, mcp_calls, tool_json, Fixture};
use serde_json::{json, Value};

fn run(fx: &Fixture, caller: &str, args: &[&str]) -> String {
    let out = fx.run_stdin(args, "", &[("CLAUDE_SESSION_ID", caller)]);
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    fx.stdout(&out)
}

fn run_json(fx: &Fixture, caller: &str, args: &[&str]) -> Value {
    serde_json::from_str(&run(fx, caller, args)).unwrap()
}

#[test]
fn sent_recipient_filter_recovers_requests_behind_the_global_limit() {
    let fx = fixture();
    let now = everett::session::now();
    let item = |id: &str, sender, target, ts| json!({
        "id": id, "kind": "message", "from": sender, "to": target, "text": "request", "ts": ts
    });
    let busy: Vec<_> = (0..50)
        .map(|index| item(&format!("busy-{index}"), "sender", "busy", now - index as f64))
        .collect();
    fx.write(".everett/inbox/busy.jsonl", &jsonl(&busy));
    fx.write(".everett/inbox/worker.jsonl", &jsonl(&[
        item("recover", "sender", "worker", now - 60.0),
        item("foreign", "other", "worker", now),
    ]));
    let all = run_json(&fx, "sender", &["status", "--json"]);
    assert_eq!(all["requests"].as_array().unwrap().len(), 50);
    assert!(!all.to_string().contains("recover"));
    let filtered = run_json(&fx, "sender", &["status", "--to", "worker", "--json"]);
    let requests = filtered["requests"].as_array().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["message_id"], "recover");
    let mcp = mcp_calls(&fx, &[], &[("EVERETT_SESSION_ID", "sender")], &[
        ("everett_sent", json!({"to":"worker"})),
    ]);
    assert_eq!(tool_json(&mcp[0])["requests"], filtered["requests"]);
    let status = run_json(&fx, "sender", &["status", "recover", "--json"]);
    assert_eq!(status["state"], "queued");
}

#[test]
fn sender_can_recover_lost_request_ids_without_reading_the_target_inbox() {
    let fx = fixture();
    let now = everett::session::now();
    let item = |id, sender, target, ts| json!({
        "id": id, "kind": "message", "from": sender, "to": target,
        "text": format!("private body {id}"), "ts": ts
    });
    let mut remote = item("remote", "sender", "worker", now);
    remote["relay_device"] = json!("peer-device");
    let mut forwarded = item("forwarded", "sender", "worker", now - 120.0);
    forwarded["relay_lineage"] = json!({"relay_message_id": "upstream", "external": true});
    forwarded["external"] = json!(true);
    let mut reply = item("reply", "sender", "worker", now);
    reply["kind"] = json!("reply");
    fx.write(".everett/inbox/worker.jsonl", &jsonl(&[
        item("older", "sender", "worker", now - 60.0),
        item("newest", "sender", "worker", now),
        item("foreign", "other", "worker", now),
        item("expired", "sender", "worker", now - 8.0 * 86400.0),
        item("mismatched", "sender", "other", now),
        remote, reply, forwarded,
    ]));
    let sent = run_json(&fx, "sender", &["status", "--json"]);
    assert_eq!(sent, run_json(&fx, "sender", &["sent", "--json"]));
    let requests = sent["requests"].as_array().unwrap();
    let ids: Vec<_> = requests.iter().map(|request| request["message_id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["newest", "older", "forwarded"]);
    assert_eq!(requests[0]["to"], "worker");
    assert!(requests[0].get("state").is_none(), "keep the JSON receipt format stable");
    assert!(!sent.to_string().contains("private body"));
    let mut wrong_author = item("unrelated", "other", "sender", now);
    wrong_author["kind"] = json!("reply");
    wrong_author["reply_to"] = json!(ids[0]);
    let mut relayed = wrong_author.clone();
    relayed["id"] = json!("relayed");
    relayed["from"] = json!("worker");
    relayed["relay_device"] = json!("remote");
    fx.write(".everett/inbox/sender.jsonl", &jsonl(&[wrong_author, relayed]));
    let summary = run(&fx, "sender", &["status"]);
    assert_eq!(summary.matches("QUEUED").count(), 3, "{summary}");
    assert!(!summary.contains("private body"));
    let status = run_json(&fx, "sender", &["status", ids[0], "--json"]);
    assert_eq!(status["state"], "queued");
    let forwarded = run_json(&fx, "sender", &["status", ids[2], "--json"]);
    assert_eq!(forwarded["state"], "queued");
    assert_eq!(run_json(&fx, "worker", &["status", "--json"])["requests"], json!([]));
}

#[test]
fn unreadable_pickup_or_reply_evidence_is_a_status_error_for_cli_and_mcp() {
    for path in ["worker.done", "sender.jsonl"] {
        let fx = fixture();
        fx.write(".everett/inbox/worker.jsonl", &jsonl(&[json!({
            "id":"ask", "kind":"message", "from":"sender", "to":"worker", "text":"question", "ts":everett::session::now()
        })]));
        assert_eq!(run_json(&fx, "sender", &["status", "ask", "--json"])["state"], "queued");
        std::fs::create_dir(fx.home().join(".everett/inbox").join(path)).unwrap();
        let env = [("CLAUDE_SESSION_ID", "sender")];
        let listing = run(&fx, "sender", &["status"]);
        assert!(listing.contains("UNKNOWN") && !listing.contains("QUEUED"), "{listing}");
        let cli = fx.run_stdin(&["status", "ask", "--json"], "", &env);
        assert!(!cli.status.success() && cli.stdout.is_empty(), "{path}: {cli:?}");
        assert!(String::from_utf8_lossy(&cli.stderr).contains("cannot read inbox"));
        let mcp = mcp_calls(&fx, &[], &env, &[("everett_status", json!({"message_id":"ask"}))]);
        assert_eq!(mcp[0]["isError"], true, "{path}: {mcp:?}");
        assert!(mcp[0].to_string().contains("cannot read inbox"), "{mcp:?}");
        assert!(mcp[0]["structuredContent"]["state"].is_null());
    }
}

#[test]
fn sender_can_follow_a_local_request_and_recover_its_read_reply() {
    let fx = fixture();
    fx.write(
        ".claude/projects/p/worker.jsonl",
        &jsonl(&[json!({
            "type": "user", "sessionId": "worker", "cwd": fx.home(),
            "timestamp": chrono::Utc::now().to_rfc3339(),
            "message": {"role": "user", "content": "Review upload retries"}
        })]),
    );
    let sessions = fx.ls_json();
    let worker = sessions[0]["id"].as_str().unwrap();
    assert_eq!(worker, "worker");

    let sent = run_json(&fx, "sender", &["send", "Check the retry cap", "--to", worker, "--mode", "inbox", "--json"]);
    let id = sent["message_id"].as_str().unwrap();
    let status = || run_json(&fx, "sender", &["status", id, "--json"]);
    let summary = || run(&fx, "sender", &["status"]);
    let queued = status();
    assert!(summary().contains("QUEUED"));
    assert!(!summary().contains("Check the retry cap"));
    assert_eq!(queued["message_id"], id);
    assert_eq!(queued["to"], worker);
    assert_eq!(queued["state"], "queued");
    assert_eq!(queued["picked_up"], false);
    assert!(queued["reply"].is_null());

    let denied = fx.run_stdin(&["status", id, "--json"], "", &[("EVERETT_SESSION_ID", worker)]);
    let unknown = fx.run_stdin(&["status", "m0000000000", "--json"], "", &[("EVERETT_SESSION_ID", worker)]);
    assert_eq!(denied.status.code(), Some(2));
    assert_eq!(denied.stderr, unknown.stderr);
    assert!(denied.stdout.is_empty());

    let read = run_json(&fx, worker, &["inbox", "--message", id, "--json"]);
    assert_eq!(read["messages"][0]["id"], id);
    let picked_up = status();
    assert!(summary().contains("PICKED UP"));
    assert_eq!(picked_up["state"], "picked_up");
    assert_eq!(picked_up["picked_up"], true);
    assert!(picked_up["reply"].is_null());

    let answer = "The retry cap is five.";
    run(&fx, worker, &["inbox", "reply", id, answer]);
    let report = summary();
    assert!(report.contains("REPLIED") && !report.contains(answer), "{report}");
    let replied = status();
    assert_eq!(replied["state"], "replied");
    assert_eq!(replied["picked_up"], true);
    assert_eq!(replied["reply"]["reply_to"], id);
    assert_eq!(replied["reply"]["text"], answer);
    let reply_id = replied["reply"]["id"].as_str().unwrap();

    let read_reply = run_json(&fx, "sender", &["inbox", "--message", reply_id, "--json"]);
    assert_eq!(read_reply["messages"][0]["id"], reply_id);
    let empty = run_json(&fx, "sender", &["inbox", "--message", reply_id, "--json"]);
    assert_eq!(empty["messages"], json!([]));
    assert_eq!(status(), replied);
    let text = run(&fx, "sender", &["status", id]);
    assert!(text.contains("REPLIED") && text.contains(id) && text.contains(answer), "{text}");

    let sent = run_json(&fx, "sender", &["send", "Confirm the backoff", "--to", worker, "--mode", "inbox", "--json"]);
    let id = sent["message_id"].as_str().unwrap();
    let terminal_reply = "The backoff is exponential.";
    let replied = fx.run(&["inbox", "reply", id, terminal_reply]);
    assert!(replied.status.success(), "{replied:?}");
    let inbox = run_json(&fx, "sender", &["inbox", "--json"]);
    assert_eq!(inbox["messages"][0]["reply_to"], id);
    assert_eq!(inbox["messages"][0]["from"], "human");
    let status = || run_json(&fx, "sender", &["status", id, "--json"]);
    let replied = status();
    assert_eq!(replied["state"], "replied");
    assert_eq!(replied["picked_up"], false);
    assert_eq!(replied["reply"]["from"], "human");
    assert_eq!(replied["reply"]["text"], terminal_reply);

    let before = run(&fx, "sender", &["status", id]);
    assert!(before.contains("Inbox pickup unconfirmed") && before.contains("Reply from human"), "{before}");
    run(&fx, worker, &["inbox", "--message", id, "--json"]);
    let after = run(&fx, "sender", &["status", id]);
    assert!(after.contains("Inbox pickup observed") && after.contains("Reply from human"), "{after}");

    run(&fx, worker, &["inbox", "reply", id, "Confirmed in the code."]);
    let replied = status();
    assert_eq!(replied["reply"]["from"], worker);
    assert_eq!(replied["picked_up"], true);
}
