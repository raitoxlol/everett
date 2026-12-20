mod common;

use common::{fixture, jsonl, mcp_calls, tool_json, Fixture};
use serde_json::{json, Value};

#[test]
fn remote_default_ping_never_falls_back_to_a_queue() {
    let fx = fixture();
    let out = fx.run(&["send", "ping now", "--to", "id:agent/claude/remote"]);
    assert_eq!(out.status.code(), Some(4));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Nothing was queued"));
    let result = mcp_calls(&fx, &[], &[("EVERETT_SESSION_ID", "sender")], &[("everett_send",
        json!({"to":"id:agent/claude/remote","text":"ping now"}))]);
    assert_eq!(result[0]["isError"], true);
    assert!(result[0].to_string().contains("Nothing was queued"));
    assert!(!fx.home().join(".everett/peer/outgoing").exists());
    assert!(!fx.home().join(".everett/inbox/remote.jsonl").exists());
}

#[test]
fn remote_auto_needs_an_explicit_inbox_before_preview_or_dispatch() {
    let fx = fixture();
    for target in ["desktop/claude/remote", "dev@team"] {
        let preview = fx.run(&["send", "request", "--to", target, "--mode", "auto", "--dry-run", "--json"]);
        assert_eq!(preview.status.code(), Some(4), "{preview:?}");
        assert!(preview.stdout.is_empty());
        assert!(String::from_utf8_lossy(&preview.stderr).contains("Nothing was queued"));
        let result = mcp_calls(&fx, &[], &[("EVERETT_SESSION_ID", "sender")], &[("everett_send",
            json!({"to":target,"text":"request","mode":"auto"}))]);
        assert_eq!(result[0]["isError"], true);
        assert!(result[0].to_string().contains("Nothing was queued"), "{result:?}");
        let explicit = fx.run(&["send", "request", "--to", target, "--mode", "inbox", "--dry-run", "--json"]);
        assert!(explicit.status.success(), "{explicit:?}");
        assert_eq!(serde_json::from_slice::<Value>(&explicit.stdout).unwrap()["mode"], "inbox");
    }
    assert!(!fx.home().join(".everett/peer/outgoing").exists());
    assert!(!fx.home().join(".everett/inbox/remote.jsonl").exists());
}

#[test]
fn oversized_ping_is_rejected_even_if_only_an_inbox_is_available() {
    let fx = fixture();
    fx.write(".everett/external/desk.json", &json!({
        "id":"desk", "harness":"grok-bot", "title":"Desk", "cwd":"", "updated":everett::session::now()
    }).to_string());
    let text = "x".repeat(64 * 1024 + 1);
    for preview in [true, false] {
        let mut args = vec!["send", text.as_str(), "--to", "desk", "--json"];
        if preview { args.push("--dry-run"); }
        let cli = fx.run(&args);
        assert_eq!(cli.status.code(), Some(2), "preview={preview}");
        assert!(String::from_utf8_lossy(&cli.stderr).contains("64 KiB"));
    }
    let result = mcp_calls(&fx, &[], &[("EVERETT_SESSION_ID", "sender")], &[("everett_send",
        json!({"to":"desk","text":text}))]);
    assert_eq!(result[0]["isError"], true);
    assert!(result[0].to_string().contains("64 KiB"));
    assert!(!fx.home().join(".everett/inbox/desk.jsonl").exists());
}

#[test]
fn exposure_cannot_use_an_unbound_or_forged_mcp_caller() {
    let fx = fixture();
    let unbound = mcp_calls(&fx, &[], &[], &[("everett_agent_relay", json!({"action":"expose"}))]);
    assert!(unbound[0].to_string().contains("host-bound"));
    let forged = mcp_calls(&fx, &[], &[("EVERETT_SESSION_ID", "sender")], &[("everett_agent_relay",
        json!({"action":"expose","session_id":"victim"}))]);
    assert_eq!(forged[0]["isError"], true, "{}", forged[0]);
    assert!(forged[0].to_string().contains("conflicts"), "{}", forged[0]);
    assert!(!fx.home().join(".everett/relay").exists());
}

fn live_target() -> Fixture {
    let fx = fixture();
    fx.write(
        ".claude/projects/p/policy-target.jsonl",
        &jsonl(&[json!({
            "type":"user", "sessionId":"policy-target", "cwd":fx.home(),
            "timestamp":chrono::Utc::now().to_rfc3339(),
            "message":{"role":"user", "content":"Review the policy task"}
        })]),
    );
    fx.write(
        ".everett/inbox/live/policy-target.json",
        &json!({"pid":std::process::id(), "harness":"claude", "ts":everett::session::now()})
            .to_string(),
    );
    fx
}

#[test]
fn attached_claude_preview_names_native_transport_without_a_resume_command() {
    let fx = fixture();
    let sid = "11111111-1111-4111-8111-111111111111";
    fx.write(&format!(".claude/projects/p/{sid}.jsonl"), &jsonl(&[json!({
        "type":"user", "sessionId":sid, "cwd":fx.home(),
        "timestamp":chrono::Utc::now().to_rfc3339(),
        "message":{"role":"user", "content":"Review the task"}
    })]));
    fx.write(&format!(".everett/inbox/live/{sid}.json"),
        &json!({"pid":std::process::id(),"harness":"claude","ts":everett::session::now()}).to_string());
    use std::os::unix::fs::PermissionsExt;
    fx.write("agents.json", &json!([{
        "sessionId":sid, "kind":"background", "state":"done", "status":"busy",
        "pid":std::process::id(), "cwd":fx.home(),
    }]).to_string());
    let claude = fx.write("bin/claude", r#"#!/bin/sh
case "$1" in
  --version) echo '2.1.285 (Claude Code)' ;;
  agents) cat "$HOME/agents.json" ;;
  *) exit 99 ;;
esac
"#);
    std::fs::set_permissions(claude, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = format!("{}:{}", fx.home().join("bin").display(), common::HERMETIC_PATH);
    let out = fx.run_stdin(&["send", "request", "--to", sid, "--dry-run", "--json"], "", &[("PATH", &path)]);
    assert!(out.status.success(), "{out:?}");
    let preview: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(preview["transport"], "claude-bg");
    assert_eq!(preview["mode"], "ping");
    assert_eq!(preview["blocked_running"], false);
    assert_eq!(preview["queued"], false);
    assert_eq!(preview["delivered"], false);
    assert!(preview["command"].is_null(), "{preview}");
    assert!(preview["manual_command"].is_null(), "{preview}");
    assert!(!fx.home().join(format!(".everett/inbox/{sid}.jsonl")).exists());
}

#[test]
fn invalid_attached_claude_preview_shows_the_inbox_fallback_without_queueing() {
    let fx = live_target();
    let out = fx.run(&["send", "request", "--to", "policy-target", "--dry-run", "--json"]);
    assert!(out.status.success(), "{out:?}");
    let preview: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(preview["fallback"], "inbox", "{preview}");
    assert_eq!(preview["pinged"], false, "{preview}");
    assert_eq!(preview["queued"], false, "{preview}");
    assert!(!fx.home().join(".everett/inbox/policy-target.jsonl").exists());
}

#[test]
fn automatic_cli_ping_without_a_live_path_queues_and_says_not_pinged() {
    let fx = live_target();
    let out = fx.run(&[
        "send",
        "Review this request",
        "--to",
        "policy-target",
        "--json",
    ]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let receipt: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(receipt["fallback"], "inbox", "{receipt}");
    assert_eq!(receipt["requested_mode"], "ping", "{receipt}");
    assert_eq!(receipt["pinged"], false, "{receipt}");
    assert_eq!(receipt["queued"], true, "{receipt}");
    assert!(receipt["note"].as_str().unwrap().starts_with("Not pinged"), "{receipt}");
    assert!(fx.home().join(".everett/inbox/policy-target.jsonl").exists());
    let text = fx.run(&["send", "Second request", "--to", "policy-target"]);
    assert!(String::from_utf8_lossy(&text.stdout).contains("QUEUED, NOT PINGED"), "{text:?}");
    // auto keeps refusing: only ping falls back.
    let auto = fx.run(&["send", "Third request", "--to", "policy-target", "--mode", "auto"]);
    assert_eq!(auto.status.code(), Some(4), "{auto:?}");
    assert!(String::from_utf8_lossy(&auto.stderr).contains("Nothing was queued"));
}

#[test]
fn automatic_mcp_ping_without_a_live_path_queues_and_says_not_pinged() {
    let fx = live_target();
    let results = mcp_calls(
        &fx,
        &[],
        &[("EVERETT_SESSION_ID", "policy-sender")],
        &[(
            "everett_send",
            json!({"to":"policy-target", "text":"Review this request"}),
        )],
    );
    assert_eq!(results[0]["isError"], false, "{}", results[0]);
    let receipt = &results[0]["structuredContent"];
    assert_eq!(receipt["fallback"], "inbox", "{receipt}");
    assert_eq!(receipt["pinged"], false, "{receipt}");
    assert_eq!(receipt["queued"], true, "{receipt}");
    assert!(fx.home().join(".everett/inbox/policy-target.jsonl").exists());
}

#[test]
fn explicit_queue_is_truthful_and_mcp_read_clears_it_once() {
    let fx = live_target();
    let out = fx.run(&[
        "send",
        "Review this request",
        "--to",
        "policy-target",
        "--mode",
        "inbox",
        "--json",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let queued: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(queued["queued"], true);
    assert_eq!(queued["delivered"], false);
    assert_eq!(queued["wake"], false);
    let calls = mcp_calls(
        &fx,
        &[],
        &[("CLAUDE_SESSION_ID", "policy-target")],
        &[
            ("everett_inbox", json!({"peek":true})),
            ("everett_inbox", json!({})),
            ("everett_inbox", json!({})),
        ],
    );
    assert_eq!(
        tool_json(&calls[0])["messages"][0]["id"],
        queued["message_id"]
    );
    assert_eq!(
        tool_json(&calls[1])["messages"][0]["text"],
        "Review this request"
    );
    assert_eq!(tool_json(&calls[2])["messages"], json!([]));
}

#[test]
fn explicit_queue_dry_run_never_publishes_or_claims_pickup() {
    let fx = live_target();
    let out = fx.run(&[
        "send",
        "Review this request",
        "--to",
        "policy-target",
        "--mode",
        "inbox",
        "--wait",
        "60",
        "--dry-run",
        "--json",
    ]);
    assert!(out.status.success());
    let data: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(data["dry_run"], true);
    assert_eq!(data["queued"], false);
    assert_eq!(data["delivered"], false);
    assert!(!fx
        .home()
        .join(".everett/inbox/policy-target.jsonl")
        .exists());
}

#[test]
fn invalid_inbox_requests_fail_before_preview_or_publication() {
    let fx = live_target();
    for (text, wait, reason) in [
        ("Check", "--wait=-1", "--wait"),
        ("Check", "--wait=NaN", "--wait"),
        ("Check", "--wait=inf", "--wait"),
        (" \t", "--wait=0", "empty"),
    ] {
        for extra in [Some("--dry-run"), None] {
            let mut args = vec!["send", text, "--to", "policy-target", "--mode", "inbox", wait];
            args.extend(extra);
            let out = fx.run(&args);
            assert_eq!(out.status.code(), Some(2), "{args:?} {out:?}");
            assert!(String::from_utf8_lossy(&out.stderr).contains(reason), "{out:?}");
        }
    }
    assert!(!fx.home().join(".everett/inbox/policy-target.jsonl").exists());
}

#[test]
fn explicit_queue_wait_reports_observed_pickup_and_reply() {
    let fx = live_target();
    std::thread::scope(|scope| {
        let sending = scope.spawn(|| {
            fx.run(&[
                "send",
                "Review this request",
                "--to",
                "policy-target",
                "--mode",
                "inbox",
                "--wait",
                "5",
                "--json",
            ])
        });
        let path = fx.home().join(".everett/inbox/policy-target.jsonl");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::fs::read_to_string(&path)
            .unwrap_or_default()
            .trim()
            .is_empty()
        {
            assert!(
                std::time::Instant::now() < deadline,
                "send did not publish its explicit request"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let read = fx.run(&["inbox", "--session", "policy-target", "--json"]);
        assert!(read.status.success());
        let read: Value = serde_json::from_slice(&read.stdout).unwrap();
        let mid = read["messages"][0]["id"].as_str().unwrap();
        assert_eq!(read["messages"][0]["text"], "Review this request");
        let reply = fx.run_stdin(
            &["reply", mid, "Reviewed"],
            "",
            &[("CLAUDE_SESSION_ID", "policy-target")],
        );
        assert!(reply.status.success());
        let out = sending.join().unwrap();
        assert!(out.status.success());
        let sent: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(sent["message_id"], mid);
        assert_eq!(sent["reply"], "Reviewed");
        assert_eq!(sent["delivered"], true);
        assert_eq!(sent["queued"], false);
        assert_eq!(sent["wake"], false);
        assert!(fx.stdout(&fx.run(&["inbox"])).contains("empty"));
    });
}

#[test]
fn armed_claude_wake_watcher_makes_ping_immediate_and_its_exit_drops_the_arm() {
    let fx = live_target();
    let dir = fx.home().join(".everett/inbox/claude-wake");
    std::fs::create_dir_all(&dir).unwrap();
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true)
        .open(dir.join("policy-target.lock")).unwrap();
    fs2::FileExt::lock_exclusive(&lock).unwrap();
    let out = fx.run(&["send", "Review this request", "--to", "policy-target", "--json"]);
    assert!(out.status.success(), "{out:?}");
    let receipt: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(receipt["transport"], "claude-rewake", "{receipt}");
    assert_eq!(receipt["pinged"], true, "{receipt}");
    assert_eq!(receipt["wake"]["state"], "watcher_armed", "{receipt}");
    assert!(receipt.get("fallback").is_none(), "{receipt}");
    // A released lock is no arm: the ping falls back to the inbox and says so.
    drop(lock);
    let out = fx.run(&["send", "Second request", "--to", "policy-target", "--json"]);
    let receipt: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!((receipt["fallback"].as_str(), receipt["pinged"].as_bool()), (Some("inbox"), Some(false)), "{receipt}");
}

#[cfg(unix)]
#[test]
fn claude_ping_ignores_a_symlink_to_a_held_lock() {
    let fx = live_target();
    let dir = fx.home().join(".everett/inbox/claude-wake");
    std::fs::create_dir_all(&dir).unwrap();
    let unrelated = fx.write("unrelated.lock", "");
    let lock = std::fs::File::open(&unrelated).unwrap();
    fs2::FileExt::lock_exclusive(&lock).unwrap();
    std::os::unix::fs::symlink(unrelated, dir.join("policy-target.lock")).unwrap();

    let out = fx.run(&["send", "Review this request", "--to", "policy-target", "--json"]);
    assert!(out.status.success(), "{out:?}");
    let receipt: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(receipt["fallback"], "inbox", "{receipt}");
    assert_eq!(receipt["pinged"], false, "{receipt}");
}

#[test]
fn claude_wake_hook_requires_an_attended_session() {
    let fx = live_target();
    // No watcher is armed, so this ping falls back to the inbox, marked for a later watcher.
    let out = fx.run(&["send", "Review this request", "--to", "policy-target"]);
    assert!(out.status.success(), "{out:?}");
    let input = r#"{"session_id":"policy-target"}"#;
    let args = ["hook", "claude_wake_watch"];
    for env in [
        vec![("CLAUDE_CODE_ENTRYPOINT", "cli")],
        vec![("CLAUDE_CODE_ENTRYPOINT", "cli"), ("CLAUDE_CODE_SESSION_ATTENDED", "0")],
        vec![("CLAUDE_CODE_ENTRYPOINT", "sdk-cli"), ("CLAUDE_CODE_SESSION_ATTENDED", "1")],
    ] {
        let out = fx.run_stdin(&args, input, &env);
        assert!(out.status.success(), "{out:?}");
        assert!(!fx.home().join(".everett/inbox/claude-wake").exists());
    }

    let out = fx.run_stdin(&args, input, &[("CLAUDE_CODE_ENTRYPOINT", "cli"), ("CLAUDE_CODE_SESSION_ATTENDED", "1")]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("Everett: 1 new message"), "{out:?}");
}

#[test]
fn explicit_inbox_send_is_never_marked_for_a_wake_watcher() {
    let fx = live_target();
    let dir = fx.home().join(".everett/inbox/claude-wake");
    std::fs::create_dir_all(&dir).unwrap();
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true)
        .open(dir.join("policy-target.lock")).unwrap();
    fs2::FileExt::lock_exclusive(&lock).unwrap();
    let out = fx.run(&["send", "Just file this", "--to", "policy-target", "--mode", "inbox", "--json"]);
    assert!(out.status.success(), "{out:?}");
    let receipt: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(receipt["wake"], false, "{receipt}");
    assert!(receipt.get("pinged").is_none_or(|p| p == false), "{receipt}");
    let out = fx.run(&["send", "Ping this", "--to", "policy-target", "--json"]);
    assert!(out.status.success(), "{out:?}");
    let rows = std::fs::read_to_string(fx.home().join(".everett/inbox/policy-target.jsonl")).unwrap();
    let rows: Vec<Value> = rows.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let marked = |text: &str| rows.iter().find(|r| r["text"] == text).map(|r| r["ping_wake"] == true).unwrap();
    assert!(!marked("Just file this"), "an explicit inbox send must never wake: {rows:?}");
    assert!(marked("Ping this"), "a ping must be marked for the armed watcher: {rows:?}");
}

#[cfg(unix)]
#[test]
fn open_codex_tui_is_pinged_through_codex_queue_with_an_ids_only_nudge() {
    use std::os::unix::fs::PermissionsExt;
    for works in [true, false] {
        let fx = fixture();
        common::plant(&fx, "codex.jsonl", ".codex/sessions/2026/09/20/session.jsonl");
        fx.write(".everett/inbox/live/x-1.json", &json!({
            "pid": std::process::id(), "harness": "codex", "ts": everett::session::now(),
        }).to_string());
        let exit = if works { 0 } else { 3 };
        let codex = fx.write("bin/codex", &format!(r#"#!/bin/sh
if [ "$1" = queue ] && [ "$2" = --help ]; then
    touch "$HOME/queue-probed"
    echo 'Usage: codex queue [OPTIONS] --thread <THREAD> --message <TEXT>'
    exit 0
fi
printf '%s\n' "$@" > "$HOME/queue-args"
echo "Queued message q1 for thread $3."
exit {exit}
"#));
        std::fs::set_permissions(codex, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = format!("{}:{}", fx.home().join("bin").display(), common::HERMETIC_PATH);
        let inbox = fx.run_stdin(&["send", "inbox only", "--to", "x-1", "--mode", "inbox"], "", &[("PATH", &path)]);
        assert!(inbox.status.success(), "{inbox:?}");
        assert!(!fx.home().join("queue-probed").exists(), "inbox delivery must not launch Codex");
        let out = fx.run_stdin(&["send", "secret sender text", "--to", "x-1", "--json"], "", &[("PATH", &path)]);
        assert!(out.status.success(), "{out:?}");
        let receipt: Value = serde_json::from_slice(&out.stdout).unwrap();
        let mid = receipt["message_id"].as_str().unwrap();
        let args = std::fs::read_to_string(fx.home().join("queue-args")).unwrap();
        assert!(args.starts_with("queue\n--thread\nx-1\n--message\n"), "{args}");
        assert!(args.contains(mid) && !args.contains("secret sender text"), "{args}");
        if works {
            assert_eq!(receipt["transport"], "codex-queue", "{receipt}");
            assert_eq!(receipt["pinged"], true, "{receipt}");
            assert_eq!(receipt["wake"]["state"], "prompt_queued", "{receipt}");
        } else {
            // A failed queue keeps the inbox copy and says it was not pinged.
            assert_eq!(receipt["fallback"], "inbox", "{receipt}");
            assert_eq!(receipt["pinged"], false, "{receipt}");
            assert!(receipt["note"].as_str().unwrap().contains("codex queue exited 3"), "{receipt}");
        }
        assert!(fx.home().join(".everett/inbox/x-1.jsonl").exists());
    }
}

#[cfg(unix)]
#[test]
fn codex_ping_selects_the_queue_once_before_dispatch() {
    use std::os::unix::fs::PermissionsExt;
    let fx = fixture();
    common::plant(&fx, "codex.jsonl", ".codex/sessions/2026/09/20/session.jsonl");
    let ps = fx.write("bin/ps", "#!/bin/sh\necho ps >> \"$HOME/probes\"\necho 'codex resume x-1'\n");
    let codex = fx.write("bin/codex", r#"#!/bin/sh
[ "$1" = queue ] || exit 91
if [ "$2" = --help ]; then
  echo probe >> "$HOME/probes"
  echo 'Usage: codex queue --thread <THREAD> --message <TEXT>'
else
  echo nudge >> "$HOME/probes"
fi
"#);
    for file in [ps, codex] {
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let path = format!("{}:{}", fx.home().join("bin").display(), common::HERMETIC_PATH);
    let out = fx.run_stdin(&["send", "check", "--to", "x-1", "--mode", "auto", "--json"], "", &[("PATH", &path)]);
    assert!(out.status.success(), "{out:?}");
    let receipt: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(receipt["transport"], "codex-queue");
    // One registry snapshot, one transport selection. Never reselect the transport mid-send.
    assert_eq!(std::fs::read_to_string(fx.home().join("probes")).unwrap(), "ps\nps\nprobe\nnudge\n");
}

#[cfg(unix)]
#[test]
fn open_codex_process_without_a_live_record_is_pinged_but_recent_activity_alone_is_not() {
    use std::os::unix::fs::PermissionsExt;
    let fx = fixture();
    let rollout = common::plant(&fx, "codex.jsonl", ".codex/sessions/2026/09/20/session.jsonl");
    // A freshly written transcript looks recent, but no live record or process names it.
    std::fs::File::options().append(true).open(&rollout).unwrap().set_modified(std::time::SystemTime::now()).unwrap();
    let codex = fx.write("bin/codex", r#"#!/bin/sh
if [ "$1" = queue ] && [ "$2" = --help ]; then echo 'Usage: codex queue --thread <THREAD> --message <TEXT>'; exit 0; fi
if [ "$1" = resume ]; then sleep 30; exit 0; fi
printf '%s\n' "$@" > "$HOME/queue-args"
exit 0
"#);
    std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = format!("{}:{}", fx.home().join("bin").display(), common::HERMETIC_PATH);
    // Without one, the send takes the closed-session path (here a resume this fixture cannot run).
    let out = fx.run_stdin(&["send", "request", "--to", "x-1", "--json"], "", &[("PATH", &path)]);
    let receipt: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    assert_ne!(receipt["transport"], "codex-queue", "recent activity is not an open TUI: {out:?}");
    assert!(!fx.home().join("queue-args").exists(), "{out:?}");

    // An open `codex resume x-1` TUI names the session in its argv: queue the nudge.
    let mut tui = std::process::Command::new(&codex).args(["resume", "x-1"]).spawn().unwrap();
    let out = fx.run_stdin(&["send", "request two", "--to", "x-1", "--json"], "", &[("PATH", &path)]);
    let _ = tui.kill();
    let _ = tui.wait();
    assert!(out.status.success(), "{out:?}");
    let receipt: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(receipt["transport"], "codex-queue", "{receipt}");
    assert_eq!(receipt["pinged"], true, "{receipt}");
}

#[test]
fn routed_remote_spawn_is_refused_in_preview_and_dispatch() {
    let fx = fixture();
    let title = "Database backup reports";
    fx.write(".everett/external/desk.json", &json!({
        "id":"desk", "harness":"grok-bot", "title":title, "cwd":"",
        "updated":everett::session::now(), "device":"test/grok-bot/remote"
    }).to_string());
    for extra in [Some("--dry-run"), None] {
        let mut args = vec!["send", title, "--router", "local", "--mode", "inbox", "--spawn"];
        args.extend(extra);
        let out = fx.run(&args);
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("no spawn"), "{out:?}");
    }
    assert!(!fx.home().join(".everett/peer/outgoing").exists());
    assert!(!fx.home().join(".everett/inbox/desk.jsonl").exists());
}

#[cfg(unix)]
#[test]
fn a_session_attaching_after_selection_blocks_the_headless_ping() {
    use std::os::unix::fs::PermissionsExt;
    let fx = live_target();
    let live = fx.home().join(".everett/inbox/live/policy-target.json");
    std::fs::rename(&live, fx.home().join("pending")).unwrap();
    let transcript = fx.home().join(".claude/projects/p/policy-target.jsonl");
    std::fs::File::options().write(true).open(transcript).unwrap()
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(1200)).unwrap();
    // Registration arrives during the process check, just after the initial live lookup.
    let ps = fx.write("bin/ps", r#"#!/bin/sh
if [ -e "$HOME/seen" ] && [ -e "$HOME/pending" ]; then
    mv "$HOME/pending" "$HOME/.everett/inbox/live/policy-target.json"
fi
touch "$HOME/seen"
"#);
    let claude = fx.write("bin/claude", "#!/bin/sh\ntouch \"$HOME/resumed\"\n");
    for file in [ps, claude] {
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let path = format!("{}:{}", fx.home().join("bin").display(), common::HERMETIC_PATH);
    let out = fx.run_stdin(&["send", "hello", "--to", "local:claude/policy-target"], "", &[("PATH", &path)]);
    assert!(live.exists());
    assert_eq!(out.status.code(), Some(4), "{out:?}");
    assert!(!fx.home().join("resumed").exists());
    assert!(!fx.home().join(".everett/inbox/policy-target.jsonl").exists());
}
