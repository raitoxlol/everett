//! Claude Code keeps the old transcript when a conversation moves to another folder.
//! Everett must treat both files as one session, and still refuse unrelated sessions
//! that share an ID.
#![cfg(unix)]
mod common;

use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Output, time::{Duration, SystemTime}};

use common::{fixture, fixture_command, jsonl, Fixture};
use serde_json::{json, Value};

const ID: &str = "moved-session";

fn transcript(fx: &Fixture, folder: &str, first: &str, extra: &[&str], age: u64) {
    let cwd = fx.home().join(folder);
    fs::create_dir_all(&cwd).unwrap();
    let rows: Vec<Value> = std::iter::once(&first).chain(extra).enumerate().map(|(n, uuid)| json!({
        "type": "user", "uuid": uuid, "sessionId": ID, "cwd": cwd, "timestamp": format!("2026-12-23T00:00:0{n}Z"),
        "message": {"content": format!("Task {uuid}")}
    })).collect();
    let path = fx.write(&format!(".claude/projects/{folder}/{ID}.jsonl"), &jsonl(&rows));
    fs::File::options().write(true).open(path).unwrap().set_modified(SystemTime::now() - Duration::from_secs(age)).unwrap();
}

fn run(fx: &Fixture, args: &[&str]) -> Output {
    let stub = fx.write("stub/claude", "#!/bin/sh\npwd\n");
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", fx.home().join("stub").display(), common::HERMETIC_PATH);
    fixture_command(&fx.home()).env("PATH", path).args(args).output().unwrap()
}

fn sent(fx: &Fixture, mode: &str) -> Value {
    let out = run(fx, &["send", "Check the build", "--to", ID, "--mode", mode, "--json"]);
    assert!(out.status.success(), "{mode}: {out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

fn same_folder(reply: &Value, expected: &Path) -> bool {
    fs::canonicalize(reply.as_str().unwrap_or_default()).ok() == fs::canonicalize(expected).ok()
}

#[test]
fn a_moved_conversation_is_one_session_in_its_latest_folder() {
    for (old, new) in [("a", "b"), ("b", "a")] {
        let fx = fixture();
        transcript(&fx, old, "root", &[], 7200);
        transcript(&fx, new, "root", &["later"], 600);

        assert_eq!(fx.ls_json().iter().filter(|session| session["id"] == ID).count(), 1);

        for mode in ["ping", "resume"] {
            let receipt = sent(&fx, mode);
            assert!(same_folder(&receipt["reply"], &fx.home().join(new)), "{mode} used the old folder: {receipt}");
        }

        // A hook marks the session as live, so it runs last.
        sent(&fx, "inbox");
        let event = json!({"session_id": ID, "hook_event_name": "PostToolUse", "tool_name": "Bash"}).to_string();
        let hook = fx.run_stdin(&["hook", "claude_inbox"], &event, &[]);
        assert!(String::from_utf8_lossy(&hook.stdout).contains("Check the build"), "{hook:?}");
    }
}

#[test]
fn unrelated_sessions_with_one_id_are_still_refused() {
    let fx = fixture();
    transcript(&fx, "a", "root", &[], 7200);
    transcript(&fx, "b", "another", &["root"], 600);
    for mode in ["inbox", "ping"] {
        let out = run(&fx, &["send", "Check the build", "--to", ID, "--mode", mode, "--json"]);
        assert!(!out.status.success(), "{mode}: {out:?}");
    }
}
