//! Faults found in the 2026-12-23 review, one test each.
#![cfg(unix)]
mod common;

use common::{fixture, fixture_command, jsonl, Fixture};
use fs2::FileExt;
use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::process::{Output, Stdio};
use std::time::{Duration, Instant};

/// Runs a command that must not wait on anything another session holds.
fn run_within(fx: &Fixture, args: &[&str], input: &str, env: &[(&str, &str)], limit: Duration) -> Option<Output> {
    let mut command = fixture_command(&fx.home());
    command.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    for (key, value) in env {
        command.env(key, value);
    }
    let mut child = command.spawn().unwrap();
    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    let started = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if started.elapsed() > limit {
            child.kill().unwrap();
            child.wait().unwrap();
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Some(child.wait_with_output().unwrap())
}

const LIMIT: Duration = Duration::from_secs(10);
const TOOL_CALL: &str = r#"{"session_id":"worker","hook_event_name":"PostToolUse","tool_name":"Bash"}"#;

fn queue(fx: &Fixture, id: &str) {
    fx.write(".everett/inbox/worker.jsonl", &jsonl(&[json!({
        "id": id, "kind": "message", "from": "caller", "to": "worker", "to_harness": "claude",
        "text": "Check the build", "ts": everett::session::now()
    })]));
}

fn hold_live_record(fx: &Fixture, age: Duration) -> fs::File {
    let record = fx.write(".everett/inbox/live/other.json",
        &json!({"pid": 1, "harness": "codex", "state": "turn", "ts": 0}).to_string());
    fs::File::options().write(true).open(&record).unwrap()
        .set_modified(std::time::SystemTime::now() - age).unwrap();
    let lock = fs::File::create(record.with_extension("lock")).unwrap();
    lock.lock_exclusive().unwrap();
    lock
}

fn hook_shows_message_beside_busy_record(age: Duration) {
    let fx = fixture();
    queue(&fx, "request");
    let _held = hold_live_record(&fx, age);
    let out = run_within(&fx, &["hook", "claude_inbox"], TOOL_CALL, &[], LIMIT)
        .expect("the hook waited on another session's lock after taking the message");
    assert!(String::from_utf8_lossy(&out.stdout).contains("Check the build"), "{out:?}");
}

#[test]
fn pickup_does_not_wait_on_a_fresh_live_record() {
    hook_shows_message_beside_busy_record(Duration::ZERO);
}

#[test]
fn pickup_does_not_wait_on_a_stale_live_record() {
    hook_shows_message_beside_busy_record(Duration::from_secs(7 * 86_400));
}

#[test]
fn stale_live_records_are_still_removed() {
    let fx = fixture();
    queue(&fx, "request");
    drop(hold_live_record(&fx, Duration::from_secs(7 * 86_400)));
    run_within(&fx, &["hook", "claude_inbox"], TOOL_CALL, &[], LIMIT).unwrap();
    assert!(!fx.home().join(".everett/inbox/live/other.json").exists());
}

/// Opening a FIFO blocks, so this proves the transcripts were not opened.
#[test]
fn read_messages_do_not_reopen_every_transcript() {
    let fx = fixture();
    queue(&fx, "request");
    fx.write(".everett/inbox/worker.done", "request\n");
    let fifo = fx.home().join(".claude/projects/p/blocker.jsonl");
    fs::create_dir_all(fifo.parent().unwrap()).unwrap();
    assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
    let out = run_within(&fx, &["hook", "claude_inbox"], TOOL_CALL, &[], LIMIT)
        .expect("a hook with nothing to deliver read the transcripts");
    assert!(out.stdout.is_empty(), "{out:?}");
}

fn idle_claude(reply: &str) -> (Fixture, String) {
    let fx = fixture();
    let cwd = fx.home().join("work");
    fs::create_dir_all(&cwd).unwrap();
    let transcript = fx.write(".claude/projects/work/idle-target.jsonl", &jsonl(&[json!({
        "type": "user", "sessionId": "idle-target", "cwd": cwd, "timestamp": "2026-12-23T00:00:00Z",
        "message": {"content": "Look after the build"}
    })]));
    fs::File::options().write(true).open(transcript).unwrap()
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(600)).unwrap();
    let stub = fx.write("stub/claude", &format!("#!/bin/sh\nprintf '%s' '{reply}'\n"));
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", fx.home().join("stub").display(), common::HERMETIC_PATH);
    (fx, path)
}

fn send_cli(fx: &Fixture, path: &str, extra: &[&str]) -> Value {
    let mut args = vec!["send", "Check the build", "--to", "idle-target", "--json"];
    args.extend(extra);
    let out = run_within(fx, &args, "", &[("PATH", path)], Duration::from_secs(30)).unwrap();
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

fn call_mcp(fx: &Fixture, path: &str, tool: &str, arguments: Value) -> Value {
    common::claude_inbox_owner(&fx.home(), "sender");
    let env = [("PATH", path), ("EVERETT_SESSION_ID", "sender")];
    let input = jsonl(&[
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},
            "clientInfo":{"name":"t","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":tool,"arguments":arguments}}),
    ]);
    let out = run_within(fx, &["mcp"], &input, &env, Duration::from_secs(30)).unwrap();
    let reply = String::from_utf8_lossy(&out.stdout).lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|row| row["id"] == 2).unwrap_or_else(|| panic!("{out:?}"));
    let text = reply["result"]["content"][0]["text"].as_str().unwrap_or_else(|| panic!("{reply}"));
    serde_json::from_str(text).unwrap_or_else(|_| panic!("{text}"))
}

#[test]
fn a_silent_exit_is_not_reported_as_delivered() {
    let (fx, path) = idle_claude("");
    let ping = send_cli(&fx, &path, &[]);
    assert_eq!((&ping["delivered"], &ping["process_exited"]), (&json!(false), &json!(true)), "{ping}");
    let resume = send_cli(&fx, &path, &["--mode", "resume"]);
    assert_eq!((&resume["delivered"], &resume["process_exited"]), (&json!(false), &json!(true)), "{resume}");
    let text = run_within(&fx, &["send", "Check", "--to", "idle-target", "--mode", "resume"], "",
        &[("PATH", &path)], Duration::from_secs(30)).unwrap();
    let text = String::from_utf8_lossy(&text.stdout).into_owned();
    assert!(text.contains("NO REPLY") && !text.contains("SENT"), "{text}");
}

#[test]
fn a_reply_is_reported_as_delivered() {
    let (fx, path) = idle_claude("done");
    for mode in ["ping", "resume"] {
        let sent = send_cli(&fx, &path, &["--mode", mode]);
        assert_eq!((&sent["delivered"], &sent["reply"]), (&json!(true), &json!("done")), "{sent}");
    }
}

/// The same request must produce the same receipt from the CLI and from MCP.
#[test]
fn cli_and_mcp_receipts_agree() {
    for reply in ["", "done"] {
        for mode in ["ping", "resume", "inbox"] {
            let (fx, path) = idle_claude(reply);
            let cli = send_cli(&fx, &path, &["--mode", mode]);
            let (fx, path) = idle_claude(reply);
            let mcp = call_mcp(&fx, &path, "everett_send", json!({"text":"Check the build","to":"idle-target","mode":mode}));
            for key in ["delivered", "process_exited", "pinged", "queued", "reply", "wake"] {
                            assert_eq!(cli[key], mcp[key], "{mode} reply={reply:?} {key}\ncli {cli}\nmcp {mcp}");
            }
        }
    }
}

#[test]
fn cli_and_mcp_list_the_same_sessions() {
    let (fx, path) = idle_claude("");
    let ids = |rows: &Value| {
        let rows = rows.as_array().or_else(|| rows["sessions"].as_array()).unwrap_or_else(|| panic!("{rows}"));
        rows.iter().map(|row| (row["harness"].clone(), row["id"].clone())).map(|row| format!("{row:?}")).collect::<Vec<_>>()
    };
    let mcp = ids(&call_mcp(&fx, &path, "everett_ls", json!({})));
    assert_eq!(mcp.len(), 2);
    assert_eq!(ids(&Value::Array(fx.ls_json())), mcp);
}

fn doctor_with_sign_in(days: f64) -> String {
    let fx = fixture();
    common::native_mcp_account(&fx.home());
    let path = fx.home().join(".everett/cloudflare-auth.json");
    let mut stored: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    stored["expires_at"] = json!(((everett::session::now() + days * 86_400.0) * 1000.0) as u64);
    fs::write(&path, stored.to_string()).unwrap();
    let out = fx.run(&["setup", "doctor"]);
    fx.stdout(&out)
}

#[test]
fn doctor_warns_before_the_sign_in_expires() {
    let soon = doctor_with_sign_in(3.5);
    let line = soon.lines().find(|line| line.contains("account:")).unwrap();
    assert!(line.starts_with("[warn]") && line.contains("expires in 3 days") && line.contains("everett account login"), "{line}");
    let later = doctor_with_sign_in(20.0);
    let line = later.lines().find(|line| line.contains("account:")).unwrap();
    assert!(!line.starts_with("[warn]"), "{line}");
}

#[test]
fn capabilities_name_the_wakes_that_exist() {
    let fx = fixture();
    let out = fx.run(&["ls", "capabilities"]);
    let text = fx.stdout(&out);
    assert!(out.status.success(), "{out:?}");
    for wake in ["codex queue", "Pi extension watcher", "Hermes plugin watcher", "asyncRewake"] {
        assert!(text.contains(wake), "missing {wake}: {text}");
    }
}

/// Agents learn from doctor which Everett each access point starts.
#[test]
fn doctor_flags_an_access_point_on_another_version() {
    let fx = fixture();
    let old = fx.write("old/everett", "#!/bin/sh\necho 'everett 2.3.2'\n");
    fs::set_permissions(&old, fs::Permissions::from_mode(0o755)).unwrap();
    fx.write(".claude/settings.json", &json!({"hooks": {"Stop": [{"hooks": [{"type": "command",
        "command": format!("{} hook claude_stop", old.display())}]}]}}).to_string());
    fx.write(".codex/config.toml", &format!("[mcp_servers.everett]\ncommand = {:?}\nargs = [\"mcp\"]\n", env!("CARGO_BIN_EXE_everett")));
    let out = fx.run(&["setup", "doctor"]);
    let text = fx.stdout(&out);
    let row = |name: &str| text.lines().find(|line| line.contains(name)).unwrap_or_else(|| panic!("no {name}: {text}")).to_owned();
    let hooks = row("claude hooks:");
    assert!(hooks.starts_with("[warn]") && hooks.contains("2.3.2") && hooks.contains(&*old.to_string_lossy()), "{hooks}");
    let mcp = row("codex mcp:");
    assert!(mcp.starts_with("[ok") && mcp.contains(env!("CARGO_PKG_VERSION")), "{mcp}");
}

/// Tidying rewrites the inbox, so it must not run while a sender holds the lock.
#[test]
fn messages_sent_while_hooks_run_arrive_exactly_once() {
    const SENDERS: usize = 4;
    const EACH: usize = 10;
    let (fx, path) = idle_claude("");
    let hook = || {
        let input = TOOL_CALL.replace("worker", "idle-target");
        let out = run_within(&fx, &["hook", "claude_inbox"], &input, &[], LIMIT).unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let done = std::sync::atomic::AtomicUsize::new(0);
    let mut shown = String::new();
    std::thread::scope(|scope| {
        for sender in 0..SENDERS {
            let (fx, path, done) = (&fx, &path, &done);
            scope.spawn(move || {
                for n in 0..EACH {
                    let text = format!("unique-{sender}-{n}-end");
                    let out = run_within(fx, &["send", &text, "--to", "idle-target", "--mode", "inbox"], "", &[("PATH", path)], LIMIT).unwrap();
                    assert!(out.status.success(), "{out:?}");
                }
                done.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            });
        }
        let hooks: Vec<_> = (0..2).map(|_| scope.spawn(|| {
            let mut shown = String::new();
            while done.load(std::sync::atomic::Ordering::SeqCst) < SENDERS {
                shown.push_str(&hook());
            }
            shown
        })).collect();
        for hook in hooks {
            shown.push_str(&hook.join().unwrap());
        }
    });
    for _ in 0..SENDERS * EACH {
        shown.push_str(&hook());
    }
    for sender in 0..SENDERS {
        for n in 0..EACH {
            let text = format!("unique-{sender}-{n}-end");
            assert_eq!(shown.matches(&text).count(), 1, "{text} was lost or repeated");
        }
    }
}

/// A newly started agent follows the same rule as a resumed one, from both access points.
#[test]
fn starting_a_new_agent_reports_the_same_receipt_everywhere() {
    for reply in ["", "done"] {
        let started = || {
            let (fx, path) = idle_claude(reply);
            fs::remove_dir_all(fx.home().join(".claude/projects")).unwrap();
            (fx, path)
        };
        let send = ["send", "Check the build", "--router", "local", "--spawn", "--harness", "claude"];
        let (fx, path) = started();
        let text = run_within(&fx, &send, "", &[("PATH", &path)], Duration::from_secs(30)).unwrap();
        let text = String::from_utf8_lossy(&text.stdout).into_owned();
        assert_eq!(text.contains("NO REPLY"), reply.is_empty(), "{text}");
        let (fx, path) = started();
        let out = run_within(&fx, &[&send[..], &["--json"]].concat(), "", &[("PATH", &path)], Duration::from_secs(30)).unwrap();
        let cli: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{out:?}"));
        let (fx, path) = started();
        let mcp = call_mcp(&fx, &path, "everett_send", json!({"text":"Check the build","spawn":true,"harness":"claude"}));
        assert_eq!(cli["delivered"], json!(!reply.is_empty()), "{cli}");
        for key in ["delivered", "process_exited", "reply", "note"] {
            assert_eq!(cli[key], mcp[key], "{key} differs\nCLI {cli}\nMCP {mcp}");
        }
    }
}
