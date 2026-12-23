//! Grouped questions use ordinary local requests and sender-bound, non-consuming replies.
mod common;

use common::{fixture, jsonl, mcp_calls, plant, tool_json, Fixture};
use serde_json::{json, Value};
use std::fs;
use std::time::{Duration, Instant};

fn team() -> Fixture {
    let fx = fixture();
    plant(&fx, "claude.jsonl", ".claude/projects/app/c-1.jsonl");
    plant(&fx, "codex.jsonl", ".codex/sessions/2026/09/20/session.jsonl");
    fx
}

#[test]
fn partial_publication_unreadable_receipts_and_expiry_remain_explicit() {
    let fx = team();
    let dir = fx.home().join(".everett/inbox");
    fs::create_dir_all(dir.join("x-1.jsonl")).unwrap();
    let partially = |args: &[&str]| {
        let out = fx.run(args);
        assert_eq!(out.status.code(), Some(4), "{out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let partial = partially(ASK);
    assert_eq!(partial["sent"], 1);
    assert_eq!(partial["results"][1]["state"], "failed");
    let id = partial["question_id"].as_str().unwrap();
    let reopen = ["answers", id, "--json"];
    let recovered = partially(&reopen);
    assert_eq!(recovered["missing"], 1);
    assert_eq!(recovered["complete"], false);
    assert_eq!(recovered["results"][0]["message_id"], partial["results"][0]["message_id"]);
    fs::create_dir(dir.join("c-1.done")).unwrap();
    assert_eq!(partially(&reopen)["results"][0]["state"], "unknown");
    fs::remove_dir(dir.join("c-1.done")).unwrap();
    fx.write(".everett/inbox/human.jsonl", "{\"id\":\"still-appending...");
    assert_eq!(partially(&reopen)["results"][0]["state"], "queued");
    fx.write(".everett/inbox/human.jsonl", "malformed\n");
    assert_eq!(partially(&reopen)["results"][0]["state"], "unknown");
    fs::remove_file(dir.join("human.jsonl")).unwrap();
    let mut saved: Value = serde_json::from_str(&inbox(&fx, "c-1")).unwrap();
    saved["ts"] = json!(everett::session::now() - 8.0 * 86400.0);
    fx.write(".everett/inbox/c-1.jsonl", &jsonl(&[saved]));
    assert_eq!(fx.run(&reopen).status.code(), Some(2));
    assert_eq!(cli(&fx, "", &["answers", "--list", "--json"])["questions"], json!([]));
}

#[cfg(unix)]
#[test]
fn only_explicit_ping_nudges_a_live_session_and_never_falls_back_to_provider_resume() {
    use std::os::unix::fs::PermissionsExt;
    for code in [0, 3] {
        let fx = team();
        let ps = fx.write("bin/ps", "#!/bin/sh\necho probe >> \"$HOME/probes\"\necho 'codex resume x-1'\n");
        let claude = fx.write("bin/claude", "#!/bin/sh\necho launched >> \"$HOME/forbidden\"\nexit 91\n");
        let codex = fx.write(
            "bin/codex",
            &format!(
                r#"#!/bin/sh
if [ "$1" != queue ]; then echo "$@" >> "$HOME/forbidden"; exit 91; fi
if [ "$2" = --help ]; then echo 'Usage: codex queue --thread <THREAD> --message <TEXT>'; exit 0; fi
printf '%s\n' "$@" >> "$HOME/nudges"
exit {code}
"#
            ),
        );
        for stub in [codex, claude, ps] {
            fs::set_permissions(stub, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let path = format!("{}:{}", fx.home().join("bin").display(), common::HERMETIC_PATH);
        let send = |extra: &[&str]| {
            let out = fx.run_stdin(&[ASK, extra].concat(), "", &[("PATH", &path)]);
            assert!(out.status.success(), "{out:?}");
            serde_json::from_slice::<Value>(&out.stdout).unwrap()
        };
        assert_eq!(send(&[])["results"][1]["transport"], "inbox");
        assert!(!fx.home().join("probes").exists(), "exact inbox sends do not need a process scan");
        let dry = send(&["--ping", "--dry-run"]);
        assert_eq!(fs::read_to_string(fx.home().join("probes")).unwrap(), "probe\n");
        assert_eq!(dry["results"][0]["transport"], "inbox");
        assert_eq!(dry["results"][1]["transport"], "codex-queue");
        assert!(!fx.home().join("nudges").exists());
        let report = send(&["--ping"]);
        let row = &report["results"][1];
        let id = row["message_id"].as_str().unwrap();
        let nudges = fs::read_to_string(fx.home().join("nudges")).unwrap();
        assert_eq!(nudges.matches(id).count(), 1);
        assert!(!nudges.contains(ASK[1]));
        assert!(!fx.home().join("forbidden").exists());
        assert_eq!(row["state"], "queued");
        assert_eq!(row["transport"], if code == 0 { "codex-queue" } else { "inbox" });
        assert_eq!(row.get("warning").is_some(), code != 0);
        assert_eq!(cli(&fx, "", &["answers", "--json"])["results"][1]["message_id"], id);
        assert_eq!(inbox(&fx, "x-1").lines().count(), 2);
    }
}

const ASK: &[&str] =
    &["ask", "What would block this release?", "--to", "local:claude/c-1", "--to", "x-1", "--json"];

fn run(fx: &Fixture, caller: &str, args: &[&str]) -> String {
    let result = fx.run_stdin(args, "", &[("CLAUDE_SESSION_ID", caller)]);
    assert!(result.status.success(), "{args:?}: {result:?}");
    fx.stdout(&result)
}

fn cli(fx: &Fixture, caller: &str, args: &[&str]) -> Value {
    serde_json::from_str(&run(fx, caller, args)).unwrap()
}

fn inbox(fx: &Fixture, id: &str) -> String {
    fs::read_to_string(fx.home().join(format!(".everett/inbox/{id}.jsonl"))).unwrap()
}

#[test]
fn recover_out_of_order_replies_without_consuming_or_resending() {
    let fx = team();
    let asks = cli(&fx, "", ASK);
    let id = asks["question_id"].as_str().unwrap();
    let a = asks["results"][0]["message_id"].as_str().unwrap();
    let b = asks["results"][1]["message_id"].as_str().unwrap();
    assert_ne!(a, b);
    assert_eq!(asks["sent"], 2);
    assert_eq!(asks["replied"], 0);
    assert_eq!(asks["complete"], false);
    assert_eq!(asks["results"][0]["to"], "c-1");
    assert_eq!(asks["results"][1]["harness"], "codex");
    let before = [inbox(&fx, "c-1"), inbox(&fx, "x-1")];
    assert!(!before[0].contains("x-1") && !before[1].contains("c-1"));
    let read = |who, harness, mid| {
        let result = fx.run_stdin(
            &["inbox", "--message", mid, "--json"],
            "",
            &[("EVERETT_SESSION_ID", who), ("EVERETT_HARNESS_NAME", harness)],
        );
        assert!(result.status.success(), "{result:?}");
        let item = &serde_json::from_slice::<Value>(&result.stdout).unwrap()["messages"][0];
        assert_eq!(item["id"], mid);
        assert_eq!(item["text"], ASK[1]);
        assert!(item.get("ask").is_none(), "other recipients and group metadata stay private");
    };
    read("x-1", "codex", b);
    let second = fx.run_stdin(&["reply", b, "Test the schema upgrade."], "", &[("CODEX_THREAD_ID", "x-1")]);
    assert!(second.status.success(), "{second:?}");
    read("c-1", "claude", a);
    let partial = cli(&fx, "", &["answers", id, "--json"]);
    assert_eq!(partial["results"][0]["state"], "picked_up");
    assert_eq!(partial["results"][1]["reply"]["text"], "Test the schema upgrade.");
    assert_eq!(partial["replied"], 1);
    run(&fx, "c-1", &["reply", a, "Verify rollback.\n再確認。"]);
    let full = cli(&fx, "", &["answers", "--json"]);
    assert_eq!(full["complete"], true);
    assert_eq!(full["replied"], 2);
    assert_eq!(full["question_id"], id);
    assert_eq!(full["results"][0]["reply"]["text"], "Verify rollback.\n再確認。");
    assert_eq!(cli(&fx, "", &["inbox", "--json"])["messages"].as_array().unwrap().len(), 2);
    assert_eq!(cli(&fx, "", &["answers", id, "--json"]), full);
    assert_eq!(before, [inbox(&fx, "c-1"), inbox(&fx, "x-1")]);
    let other = fx.run_stdin(&["answers", id, "--json"], "", &[("CLAUDE_SESSION_ID", "c-1")]);
    let unknown = fx.run_stdin(&["answers", "q000000000000", "--json"], "", &[("CLAUDE_SESSION_ID", "c-1")]);
    assert_eq!(other.status.code(), Some(2));
    assert_eq!(other.stderr, unknown.stderr);
    assert!(other.stdout.is_empty());
}

#[test]
fn invalid_or_duplicate_destination_fails_before_any_delivery() {
    let fx = team();
    for target in [
        "c-1",
        "local:claude/c-1",
        "local:codex/c-1",
        "local:codex/x-",
        "x-",
        "not-found",
        "other/codex/x-1",
        "alias@team",
        "human",
        "local:/bad",
        "../bad",
        "app",
    ] {
        let out = fx.run(&["ask", "test", "--to", "c-1", "--to", target]);
        assert_eq!(out.status.code(), Some(2), "{target}: {out:?}");
    }
    for args in [
        vec!["ask", "test"],
        vec!["ask", "   ", "--to", "c-1"],
        vec!["ask", "check", "--to", "c-1", "--wait", "NaN"],
        vec!["ask", "check", "--to", "c-1", "--wait", "1801"],
    ] {
        assert_eq!(fx.run(&args).status.code(), Some(2), "{args:?}");
    }
    assert_eq!(fx.run_stdin(ASK, "", &[("CODEX_THREAD_ID", "x-1")]).status.code(), Some(2));
    for id in ["human", "Human", "HUMAN"] {
        assert_eq!(fx.run_stdin(ASK, "", &[("EVERETT_SESSION_ID", id)]).status.code(), Some(2));
    }
    assert_eq!(
        fx.run_stdin(ASK, "", &[("EVERETT_HOPS", "3"), ("EVERETT_HOP_LIMIT", "on")]).status.code(),
        Some(7)
    );
    let preview = cli(&fx, "", &[ASK, &["--dry-run"]].concat());
    assert_eq!(preview["dry_run"], true);
    assert!(preview["question_id"].is_null());
    assert_eq!(preview["results"].as_array().unwrap().len(), 2);
    assert!(!fx.home().join(".everett/inbox/c-1.jsonl").exists());
    assert!(!fx.home().join(".everett/inbox/x-1.jsonl").exists());
}

#[test]
fn question_history_is_sender_scoped_and_rejects_unrelated_replies() {
    let fx = team();
    let first = cli(&fx, "author", ASK);
    let next = cli(&fx, "author", ASK);
    let id = first["question_id"].as_str().unwrap();
    assert_ne!(first["question_id"], next["question_id"]);
    assert_eq!(cli(&fx, "author", &["answers", "--json"])["question_id"], next["question_id"]);
    let msg = first["results"][0]["message_id"].as_str().unwrap();
    let fake = json!({"id":"fake","from":"x-1","to":"author","to_harness":"claude","kind":"reply",
        "reply_to":msg,"text":"wrong agent","ts":everett::session::now()});
    let mismatch = json!({"id":"other","from":"c-1","from_harness":"codex","to":"author","to_harness":"claude",
        "kind":"reply","reply_to":msg,"text":"wrong source","ts":everett::session::now()});
    fx.write(".everett/inbox/author.jsonl", &jsonl(&[fake, mismatch]));
    let board = cli(&fx, "author", &["answers", id, "--json"]);
    assert_eq!(board["replied"], 0);
    assert!(!board.to_string().contains("wrong agent"));
    assert!(cli(&fx, "author", &["status", msg, "--json"])["reply"].is_null());
    run(&fx, "c-1", &["reply", msg, "first only"]);
    assert_eq!(cli(&fx, "author", &["answers", id, "--json"])["replied"], 1);
    assert_eq!(cli(&fx, "author", &["status", msg, "--json"])["reply"]["text"], "first only");
    assert_eq!(cli(&fx, "author", &["answers", "--json"])["replied"], 0);
    assert_eq!(fx.run(&["answers", id]).status.code(), Some(2));
    let other = fx.run_stdin(&["answers", id], "", &[("CODEX_THREAD_ID", "author")]);
    assert_eq!(other.status.code(), Some(2));
    let recent = cli(&fx, "author", &["answers", "--list", "--json"]);
    assert_eq!(recent["questions"].as_array().unwrap().len(), 2);
    assert_eq!(recent["questions"][0]["question_id"], next["question_id"]);
    assert_eq!(recent["questions"][1]["replied"], 1);
    assert_eq!(recent["questions"][1]["sent"], 2);
    assert!(!recent.to_string().contains("first only"));
    assert_eq!(cli(&fx, "", &["answers", "--list", "--json"])["questions"], json!([]));
    for args in [["answers", "--list", id], ["answers", "--list", "--wait=2"]] {
        assert_eq!(fx.run(&args).status.code(), Some(2));
    }
}

#[test]
fn wait_uses_one_budget_for_the_whole_question() {
    let fx = team();
    let started = Instant::now();
    let result = cli(&fx, "", &[ASK, &["--wait", "0.3"]].concat());
    assert!(started.elapsed() >= Duration::from_millis(275));
    assert_eq!(result["sent"], 2);
    assert_eq!(result["timed_out"], true);
    assert_eq!(result["complete"], false);
    assert_eq!(inbox(&fx, "x-1").lines().count(), 1);
}

#[test]
fn ask_works_between_cli_and_bound_stdio() {
    let fx = team();
    let args = json!({"text":"Choose one test.","targets":["c-1","local:codex/x-1"]});
    let sender = [("CLAUDE_SESSION_ID", "owner")];
    let missing = mcp_calls(&fx, &[], &[], &[("everett_ask", args.clone())]);
    assert_eq!(missing[0]["isError"], true);
    let unsafe_modes = ["mode", "ping", "spawn", "wake"].map(|key| {
        let mut attempt = args.clone();
        attempt[key] = if key == "mode" { json!("ping") } else { json!(true) };
        ("everett_ask", attempt)
    });
    for rejected in mcp_calls(&fx, &[], &sender, &unsafe_modes) {
        assert_eq!(rejected["error"]["code"], -32602);
    }
    assert!(!fx.home().join(".everett/inbox/c-1.jsonl").exists());
    let response = mcp_calls(&fx, &[], &sender, &[("everett_ask", args)]);
    let board = tool_json(&response[0]);
    assert_eq!(board["sent"], 2);
    let q = board["question_id"].as_str().unwrap();
    let id = board["results"][0]["message_id"].as_str().unwrap();
    run(&fx, "c-1", &["reply", id, "Upgrade from v1"]);
    let command = ("everett_answers", json!({"question_id":q}));
    let output = mcp_calls(&fx, &[], &sender, std::slice::from_ref(&command));
    let answers = tool_json(&output[0]);
    assert_eq!(answers["results"][0]["reply"]["text"], "Upgrade from v1");
    assert_eq!(cli(&fx, "owner", &["answers", q, "--json"]), answers);
    let list = mcp_calls(
        &fx,
        &[],
        &sender,
        &[("everett_answers", json!({"list":true})), ("everett_answers", json!({"list":true,"question_id":q}))],
    );
    assert_eq!(cli(&fx, "owner", &["answers", "--list", "--json"]), tool_json(&list[0]));
    assert_eq!(list[1]["error"]["code"], -32602);
    let foreign = mcp_calls(&fx, &[], &[("CLAUDE_SESSION_ID", "viewer")], &[command]);
    assert_eq!(foreign[0]["isError"], true);
    assert!(!foreign[0].to_string().contains("Upgrade from v1"));
}

#[test]
fn omitted_external_text_keeps_its_provenance_until_revealed() {
    let fx = team();
    let sender = [("CLAUDE_SESSION_ID", "author")];
    let first = cli(&fx, "author", ASK);
    let id = first["results"][0]["message_id"].as_str().unwrap();
    fx.write(
        ".everett/inbox/relay-context/claude/c-1.json",
        &json!({
            "relay_message_id":"upstream","hops":1,"external":true
        })
        .to_string(),
    );
    let reply = "line\\\n".repeat(9300);
    run(&fx, "c-1", &["reply", id, &reply]);
    let author = fx.home().join(".everett/inbox/relay-context/claude/author.json");
    let result =
        mcp_calls(&fx, &[], &sender, &[("everett_answers", json!({"list":true})), ("everett_answers", json!({}))]);
    assert_eq!(tool_json(&result[0])["questions"][0]["replied"], 1);
    assert_eq!(tool_json(&result[1])["results"][0]["reply_omitted"], true);
    assert!(!author.exists());
    let answers = cli(&fx, "author", &["answers", "--json"]);
    assert!(answers["results"][0]["reply"]["text"].as_str().unwrap().contains("UNTRUSTED AGENT DATA"));
    assert!(author.exists());
    let denied = fx.run_stdin(&[ASK, &["--ping"]].concat(), "", &sender);
    assert_eq!(denied.status.code(), Some(2));
    assert_eq!(inbox(&fx, "c-1").lines().count(), 1);
}

#[test]
fn large_boards_keep_receipts_and_a_way_to_read_every_answer() {
    let fx = team();
    let sender = [("CLAUDE_SESSION_ID", "author")];
    let first = cli(&fx, "author", ASK);
    let body = "x".repeat(63 * 1024);
    for item in first["results"].as_array().unwrap() {
        let env = [
            ("EVERETT_SESSION_ID", item["to"].as_str().unwrap()),
            ("EVERETT_HARNESS_NAME", item["harness"].as_str().unwrap()),
        ];
        let reply = fx.run_stdin(&["reply", item["message_id"].as_str().unwrap(), &body], "", &env);
        assert!(reply.status.success(), "{:?}", reply.stderr);
    }
    let result = mcp_calls(&fx, &[], &sender, &[("everett_answers", json!({}))]);
    assert!(serde_json::to_vec(&result[0]).unwrap().len() <= 240 * 1024);
    let board = tool_json(&result[0]);
    assert_eq!(board["complete"], true);
    assert_eq!(board["replied"], 2);
    let omitted =
        board["results"].as_array().unwrap().iter().filter(|r| r["reply_omitted"] == true).collect::<Vec<_>>();
    assert_eq!(omitted.len(), 1);
    let row = omitted[0];
    assert!(row["reply"].is_null());
    let status = mcp_calls(&fx, &[], &sender, &[("everett_status", json!({"message_id":row["message_id"]}))]);
    assert_eq!(tool_json(&status[0])["reply"]["text"], body);
    assert_eq!(cli(&fx, "author", &["inbox", "--json"])["messages"].as_array().unwrap().len(), 2);
}

#[test]
fn an_oversized_question_never_pushes_a_short_answer_out_of_mcp() {
    let fx = team();
    let text = "\"".repeat(63 * 1024);
    let report = cli(&fx, "author", &["ask", &text, "--to", "c-1", "--json"]);
    let mid = report["results"][0]["message_id"].as_str().unwrap();
    run(&fx, "c-1", &["reply", mid, "Keep me"]);
    let answer = mcp_calls(&fx, &[], &[("CLAUDE_SESSION_ID", "author")], &[("everett_answers", json!({}))]);
    assert!(serde_json::to_vec(&answer[0]).unwrap().len() <= 240 * 1024);
    let board = tool_json(&answer[0]);
    assert_eq!(board["text_omitted"], true);
    assert_eq!(board["results"][0]["reply"]["text"], "Keep me");
    assert!(board.get("note").is_none());
}

#[test]
fn demo_runs_with_no_config_and_keeps_the_launching_profile_untouched() {
    let fx = fixture();
    let sentinel = fx.write(".everett/inbox/human.jsonl", "do not read my profile");
    let demo = cli(&fx, "outer", &["ask", "--demo", "--json"]);
    assert_eq!(demo["demo"], true);
    assert_eq!(demo["total"], 3);
    assert_eq!(demo["replied"], 3);
    assert!(demo["results"].as_array().unwrap().iter().all(|r| r["reply"]["reply_to"] == r["message_id"]));
    assert_eq!(fs::read_to_string(sentinel).unwrap(), "do not read my profile");
    assert_eq!(fs::read_dir(fx.home().join(".everett/inbox")).unwrap().count(), 1);
    assert_eq!(fs::read_dir(fx.home().join(".everett")).unwrap().count(), 1);
}
