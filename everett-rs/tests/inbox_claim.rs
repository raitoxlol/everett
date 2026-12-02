mod common;

use common::{fixture, jsonl, mcp_calls, tool_json};
use serde_json::{json, Value};

#[test]
fn failed_inbox_claim_returns_no_work_and_can_be_retried() {
    let fx = fixture();
    fx.write(".everett/inbox/worker.jsonl", &jsonl(&[json!({
        "id": "request", "kind": "message", "from": "caller", "to": "worker",
        "text": "Check the build", "ts": everett::session::now()
    })]));
    let done = fx.home().join(".everett/inbox/worker.done");
    std::fs::create_dir(&done).unwrap();
    let worker = [("EVERETT_SESSION_ID", "worker")];
    let cli = |args: &[&str]| fx.run_stdin(args, "", &worker);
    let mcp = |args| mcp_calls(&fx, &[], &worker, &[("everett_inbox", args)]).remove(0);

    for args in [
        vec!["inbox", "--session", "bad/session", "--json"],
        vec!["inbox", "--session", "bad/session", "--json", "--peek"],
    ] {
        let invalid = cli(&args);
        assert_eq!(invalid.status.code(), Some(2), "{invalid:?}");
        assert!(invalid.stdout.is_empty(), "{invalid:?}");
    }

    let rejected = cli(&["inbox", "--json"]);
    assert!(!rejected.status.success(), "{rejected:?}");
    assert!(rejected.stdout.is_empty(), "{rejected:?}");
    let rejected = mcp(json!({}));
    assert_eq!(rejected["isError"], true, "{rejected}");
    assert!(!rejected.to_string().contains("Check the build"), "{rejected}");

    let peek = cli(&["inbox", "--peek", "--json"]);
    assert!(peek.status.success(), "{peek:?}");
    let peek: Value = serde_json::from_slice(&peek.stdout).unwrap();
    assert_eq!(peek["messages"][0]["id"], "request");
    std::fs::remove_dir(&done).unwrap();

    let claimed = mcp(json!({}));
    assert_eq!(claimed["isError"], false, "{claimed}");
    assert_eq!(tool_json(&claimed)["messages"][0]["id"], "request");
    let empty = cli(&["inbox", "--json"]);
    let empty: Value = serde_json::from_slice(&empty.stdout).unwrap();
    assert_eq!(empty["messages"], json!([]));
    assert_eq!(std::fs::read_to_string(&done).unwrap(), "request\n");
}

#[test]
fn overlapping_claims_partition_the_inbox_between_readers() {
    use std::sync::Barrier;

    for count in [1, 3, 8] {
        let fx = fixture();
        let ids: Vec<_> = (0..count).map(|i| format!("request-{i}")).collect();
        let rows: Vec<_> = ids.iter().map(|id| json!({
            "id": id, "kind": "message", "from": "caller", "to": "worker",
            "text": "Check the build", "ts": everett::session::now()
        })).collect();
        fx.write(".everett/inbox/worker.jsonl", &jsonl(&rows));
        let gate = Barrier::new(4);
        let mut received = std::thread::scope(|threads| {
            let readers: Vec<_> = [Some(&ids[0]), None, Some(&ids[0]), None].into_iter().map(|only| {
                let (fx, gate) = (&fx, &gate);
                threads.spawn(move || {
                    let mut args = vec!["inbox", "--session", "worker", "--json"];
                    if let Some(id) = only {
                        args.extend(["--message", id.as_str()]);
                    }
                    gate.wait();
                    let out = fx.run(&args);
                    assert!(out.status.success(), "{out:?}");
                    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
                    value["messages"].as_array().unwrap().iter()
                        .map(|message| message["id"].as_str().unwrap().to_owned())
                        .collect::<Vec<_>>()
                })
            }).collect();
            readers.into_iter().flat_map(|reader| reader.join().unwrap()).collect::<Vec<_>>()
        });
        received.sort_unstable();
        assert_eq!(received, ids);
        let final_read = fx.run(&["inbox", "--session", "worker", "--json"]);
        assert!(final_read.status.success(), "{final_read:?}");
        assert_eq!(serde_json::from_slice::<Value>(&final_read.stdout).unwrap()["messages"], json!([]));
    }
}

#[test]
fn duplicate_inbox_rows_use_the_first_pending_copy_everywhere() {
    let fx = fixture();
    let ts = everett::session::now();
    let row = |id, text, reply_to| json!({
        "id": id, "kind": "reply", "from": "caller", "to": "worker",
        "text": text, "ts": ts, "reply_to": reply_to
    });
    let mut expired = row("duplicate", "expired", "other-parent");
    expired["ts"] = json!(ts - 2.0 * everett::inbox::TTL);
    fx.write(".everett/inbox/worker.jsonl", &jsonl(&[
        expired,
        row("bad/id", "cannot be acknowledged", "other-parent"),
        row("duplicate", "original", "original-parent"),
        row("duplicate", "shadow", "other-parent"),
        row("unique", "unrelated", "other-parent"),
    ]));
    let cli = |args: &[&str]| serde_json::from_slice::<Value>(&fx.run(args).stdout).unwrap();
    let mcp = |args| tool_json(&mcp_calls(
        &fx, &[], &[("EVERETT_SESSION_ID", "worker")], &[("everett_inbox", args)]
    ).remove(0));
    let first = cli(&["inbox", "--session", "worker", "--peek", "--json"]);
    assert_eq!(first["messages"].as_array().unwrap().len(), 2);
    assert_eq!(first["messages"][0]["text"], "original");
    let filtered = mcp(json!({"reply_to":"other-parent","peek":true}));
    assert_eq!(filtered["messages"].as_array().unwrap().len(), 1);
    assert_eq!(filtered["messages"][0]["id"], "unique");
    let claimed = mcp(json!({"message_id":"duplicate"}));
    assert_eq!(claimed["messages"].as_array().unwrap().len(), 1);
    assert_eq!(claimed["messages"][0]["text"], "original");
    let rest = cli(&["inbox", "--session", "worker", "--json"]);
    assert_eq!(rest["messages"].as_array().unwrap().len(), 1);
    assert_eq!(rest["messages"][0]["id"], "unique");
    assert_eq!(std::fs::read_to_string(fx.home().join(".everett/inbox/worker.done")).unwrap(), "duplicate\nunique\n");
}
