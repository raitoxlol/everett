//! An interrupted handoff can retry the same exact local queue request.
mod common;

use common::{fixture, fixture_command, Fixture};
use serde_json::{json, Value};
use std::process::{Output, Stdio};

const TARGET: &str = "local:codex/atlas-001";

fn atlas() -> Fixture {
    let fx = fixture();
    for (dir, id) in [
        ("sessions/2026/12/29", "atlas-001"),
        ("sessions/2026/12/29", "atlas-002"),
        ("archived_sessions", "atlas-003"),
    ] {
        fx.write(
            &format!(".codex/{dir}/{id}.jsonl"),
            &common::jsonl(&[
                json!({"type":"session_meta","payload":{"id":id,"cwd":"/work/atlas"}}),
                json!({"type":"response_item","payload":{"type":"message","role":"user",
                "content":[{"type":"input_text","text":"check atlas uploads"}]}}),
            ]),
        );
    }
    fx
}

fn send<'a>(target: &'a str, text: &'a str) -> [&'a str; 9] {
    [
        "send",
        "--to",
        target,
        "--mode",
        "inbox",
        "--idempotency-key",
        "task-42",
        "--json",
        text,
    ]
}

fn parse(out: Output) -> Value {
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn concurrent_retries_and_replay_after_pickup_leave_one_request() {
    let fx = atlas();
    let args = send(TARGET, "continue upload");
    let attempts: Vec<_> = (0..4)
        .map(|_| {
            fixture_command(&fx.home())
                .args(args)
                .stdout(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let receipts: Vec<_> = attempts
        .into_iter()
        .map(|p| parse(p.wait_with_output().unwrap()))
        .collect();
    let id = &receipts[0]["message_id"];
    assert!(id.is_string());
    assert!(receipts.iter().all(|r| r["message_id"] == *id && r["queued"] == true));
    assert_eq!(receipts.iter().filter(|r| r["replayed"] == false).count(), 1);
    let conflict = fx.run(&send(TARGET, "different request"));
    assert_eq!(conflict.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&conflict.stderr).contains("different"));
    let inbox = ["inbox", "--session", "atlas-001", "--json"];
    let picked = &parse(fx.run(&inbox))["messages"];
    assert_eq!(picked.as_array().unwrap().len(), 1);
    assert_eq!(picked[0]["id"], *id);
    assert!(picked[0].get("local_retry_key").is_none());
    let replay = parse(fx.run(&args));
    assert_eq!(replay["message_id"], *id);
    assert_eq!(replay["replayed"], true);
    assert_eq!(replay["delivered"], true);
    assert_eq!(replay["queued"], false);
    assert_eq!(parse(fx.run(&inbox))["messages"], json!([]));
    for neighbor in ["atlas-002", "atlas-003"] {
        assert!(!fx.home().join(format!(".everett/inbox/{neighbor}.jsonl")).exists());
    }
}

#[test]
fn keyed_local_sends_require_an_exact_inbox_target() {
    let fx = atlas();
    for key in ["", "two words", "bad/key"] {
        let mut args = send(TARGET, "check");
        args[6] = key;
        assert_eq!(fx.run(&args).status.code(), Some(2));
    }
    for target in ["atlas", "atlas-00", "local:codex/atlas-003", "local:codex/atlas-00"] {
        let out = fx.run(&send(target, "continue upload"));
        assert_eq!(out.status.code(), Some(2), "{out:?}");
    }
    // A previously unique prefix may point elsewhere when one session is archived.
    fx.write(
        ".codex/sessions/2026/12/29/more.jsonl",
        &common::jsonl(&[json!({"type":"session_meta","payload":{"id":"atlas-003-more","cwd":"/work/other"}})]),
    );
    let out = fx.run(&send("atlas-003", "continue upload"));
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let out = fx.run(&["send", "--to", TARGET, "--idempotency-key", "k", "continue upload"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    for id in ["atlas-001", "atlas-002", "atlas-003", "atlas-003-more"] {
        assert!(!fx.home().join(format!(".everett/inbox/{id}.jsonl")).exists());
    }
}

#[test]
fn a_stale_local_retry_cannot_redirect_to_a_remote_registration() {
    let fx = atlas();
    fx.write(
        ".everett/external/atlas-003-more.json",
        &json!({
            "id":"atlas-003-more","harness":"openai-dot","title":"Archive","cwd":"/work",
            "updated":1,"device":"synthetic/openai-dot/task"
        })
        .to_string(),
    );
    let preview = |target: &str| {
        let mut args = send(target, "continue upload").to_vec();
        args.push("--dry-run");
        fx.run(&args)
    };
    let stale = preview("atlas-003");
    assert_eq!(stale.status.code(), Some(2), "{stale:?}");
    assert!(String::from_utf8_lossy(&stale.stderr).contains("full session ID"));
    let exact = parse(preview("atlas-003-more"));
    assert_eq!(exact["dry_run"], true);
    assert_eq!(exact["target"], "synthetic/openai-dot/task");
}

#[test]
fn a_key_is_scoped_to_the_sender_and_recipient() {
    let fx = atlas();
    let args = send(TARGET, "check");
    let first = parse(fx.run(&args));
    let other = parse(fx.run(&send("atlas-002", "check")));
    assert_ne!(first["message_id"], other["message_id"]);
    let bound = [("EVERETT_SESSION_ID", "sender")];
    let call = (
        "everett_send",
        json!({
            "to": TARGET, "mode": "inbox", "text": "check", "idempotency_key": "task-42"
        }),
    );
    let results = common::mcp_calls(&fx, &[], &bound, &[call.clone(), call]);
    let sent = common::tool_json(&results[0]);
    let retried = common::tool_json(&results[1]);
    assert_eq!(sent["replayed"], false, "{sent}");
    assert_eq!(retried["replayed"], true);
    assert_ne!(sent["message_id"], first["message_id"]);
    assert_eq!(sent["message_id"], retried["message_id"]);
    let fresh = parse(fx.run(&["send", "--to", TARGET, "--mode", "inbox", "--json", "check"]));
    assert_ne!(fresh["message_id"], first["message_id"]);
}

#[test]
fn expired_rows_do_not_block_new_requests_before_compaction() {
    let fx = atlas();
    let first = parse(fx.run(&send(TARGET, "old")));
    let path = fx.home().join(".everett/inbox/atlas-001.jsonl");
    let mut row: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    row["ts"] = json!(1);
    std::fs::write(path, common::jsonl(&[row])).unwrap();
    let fresh = parse(fx.run(&send(TARGET, "new")));
    assert_eq!(fresh["replayed"], false);
    assert_ne!(fresh["message_id"], first["message_id"]);
}

#[test]
fn a_retry_skips_the_webhook_even_if_the_first_attempt_failed() {
    let fx = fixture();
    fx.write(
        ".everett/external/worker.json",
        &json!({
            "id":"worker","harness":"openai-dot","title":"Uploads","cwd":"/work/atlas","updated":1
        })
        .to_string(),
    );
    // An invalid policy produces a visible error without contacting any endpoint.
    fx.write(".everett/relay-cloudflare/receiver-webhook.json", "{");
    let args = send("worker", "check");
    let first = parse(fx.run(&args));
    assert_eq!(first["webhook"]["state"], "error");
    let replay = parse(fx.run(&args));
    assert_eq!(first["message_id"], replay["message_id"]);
    assert_eq!(replay["replayed"], true);
    assert!(replay.get("webhook").is_none());
}

#[test]
fn sender_transcript_visibility_does_not_change_a_retry() {
    for visible in [false, true] {
        let fx = atlas();
        let attempt = |body: &str| {
            fixture_command(&fx.home())
                .env("EVERETT_SESSION_ID", "runner-17")
                .args(send(TARGET, body))
                .output()
                .unwrap()
        };
        let transcript = || fx.write(
            ".codex/sessions/2026/12/29/runner-17.jsonl",
            &common::jsonl(&[json!({"type":"session_meta","payload":{"id":"runner-17","cwd":"/work/atlas"}})]),
        );
        let path = visible.then(transcript);
        let original = parse(attempt("continue upload"));
        if let Some(path) = path {
            std::fs::rename(path, fx.home().join("offline")).unwrap();
        } else {
            transcript();
        }
        let retry = parse(attempt("continue upload"));
        assert_eq!(retry["message_id"], original["message_id"]);
        assert_eq!(retry["replayed"], true);
        assert_eq!(attempt("changed request").status.code(), Some(2));
        let inbox = ["inbox", "--session", "atlas-001", "--json"];
        let picked = parse(fx.run(&inbox));
        let messages = picked["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0]["id"], original["message_id"]);
        assert!(messages[0].get("local_retry_inferred").is_none());
        assert_eq!(messages[0]["from_harness"], if visible { "codex" } else { "" });
        assert_eq!(parse(fx.run(&inbox))["messages"], json!([]));
    }
}

#[test]
fn failed_output_leaves_the_original_handoff_pending_after_restart() {
    use std::io::Write;
    let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"everett_inbox","arguments":{}}});
    for (args, input) in [
        (vec!["inbox", "--json"], String::new()),
        (vec!["inbox"], String::new()),
        (vec!["mcp"], request.to_string()),
        (vec!["mcp"], json!([request, request]).to_string()),
        (vec!["hook", "codex_inbox"], json!({"session_id":"atlas-001","hook_event_name":"UserPromptSubmit"}).to_string()),
    ] {
        let fx = atlas();
        let send = || parse(fx.run(&send(TARGET, "continue upload")));
        let original = send();
        // Give the consumer a pipe whose reader has already exited.
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let mut child = fixture_command(&fx.home())
            .env("EVERETT_SESSION_ID", "atlas-001")
            .env("EVERETT_HARNESS_NAME", "codex")
            .args(&args)
            .stdin(Stdio::piped()).stdout(writer).stderr(Stdio::piped())
            .spawn().unwrap();
        if !input.is_empty() {
            writeln!(child.stdin.take().unwrap(), "{input}").unwrap();
        }
        let out = child.wait_with_output().unwrap();
        let retry = send();
        assert_eq!(retry["message_id"], original["message_id"]);
        assert_eq!(retry["delivered"], false, "{args:?} {out:?}");
        assert_eq!(retry["queued"], true);
        let inbox = ["inbox", "--session", "atlas-001", "--json"];
        let picked = parse(fx.run(&inbox));
        let messages = picked["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0]["id"], original["message_id"]);
        assert_eq!(parse(fx.run(&inbox))["messages"], json!([]));
    }
}

#[test]
fn unknown_sender_does_not_choose_between_explicit_harnesses() {
    let fx = atlas();
    let attempt = |harness: &str| {
        fx.run_stdin(&send(TARGET, "check"), "", &[
            ("EVERETT_SESSION_ID", "runner-17"),
            ("EVERETT_HARNESS_NAME", harness),
        ])
    };
    let first = parse(attempt("codex"));
    let other = parse(attempt("claude"));
    assert_ne!(first["message_id"], other["message_id"]);
    let unknown = attempt("");
    assert_eq!(unknown.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("original sender"));
    assert_eq!(parse(attempt("codex"))["message_id"], first["message_id"]);
    let pending = parse(fx.run(&["inbox", "--session", "atlas-001", "--json"]));
    assert_eq!(pending["messages"].as_array().unwrap().len(), 2);
}

#[test]
fn batched_pickups_only_consume_the_rows_in_the_flushed_response() {
    let fx = atlas();
    let first = parse(fx.run(&send(TARGET, "first")));
    let second = parse(fx.run(&["send", "--to", TARGET, "--mode", "inbox", "--json", "second"]));
    let call = |id: u32, args: Value| json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
        "params":{"name":"everett_inbox","arguments":args}});
    let batch = json!([
        call(1, json!({"message_id":first["message_id"]})),
        {"jsonrpc":"2.0","id":2,"method":"ping"},
        call(3, json!({"peek":true})),
        call(4, json!({})),
        call(5, json!({})),
    ]);
    let results = parse(fx.run_stdin(&["mcp"], &batch.to_string(), &[
        ("EVERETT_SESSION_ID", "atlas-001"),
        ("EVERETT_HARNESS_NAME", "codex"),
    ]));
    let read = |i: usize| common::tool_json(&results[i]["result"])["messages"].clone();
    assert_eq!(read(0)[0]["id"], first["message_id"]);
    assert_eq!(results[1]["id"], 2);
    assert_eq!(read(2).as_array().unwrap().len(), 1);
    assert_eq!(read(2)[0]["id"], second["message_id"]);
    assert_eq!(read(3), read(2));
    assert_eq!(read(4), json!([]));
    assert_eq!(parse(fx.run(&["inbox", "--session", "atlas-001", "--json"]))["messages"], json!([]));
}

#[test]
fn a_batch_cannot_switch_inboxes_and_the_other_session_can_retry() {
    let fx = atlas();
    let first = parse(fx.run(&send(TARGET, "first")));
    let other = parse(fx.run(&send("local:codex/atlas-002", "second")));
    let call = |id: u32, thread: &str, peek: bool| json!({
        "jsonrpc":"2.0", "id":id, "method":"tools/call",
        "params":{"name":"everett_inbox", "arguments":{"peek":peek}, "_meta":{"threadId":thread}}
    });
    let batch = json!([call(1, "atlas-001", true), call(2, "atlas-002", false)]);
    let retry = call(3, "atlas-002", false);
    let original = call(4, "atlas-001", false);
    let out = fx.run_stdin(&["mcp"], &format!("{batch}\n{retry}\n{original}\n"), &[]);
    assert!(out.status.success(), "{out:?}");
    let replies: Vec<Value> = fx.stdout(&out).lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    let messages = |r: &Value| common::tool_json(&r["result"])["messages"].clone();
    assert_eq!(messages(&replies[0][0])[0]["id"], first["message_id"]);
    assert_eq!(replies[0][1]["result"]["isError"], true);
    assert_eq!(messages(&replies[1])[0]["id"], other["message_id"]);
    assert_eq!(messages(&replies[2])[0]["id"], first["message_id"]);
}
