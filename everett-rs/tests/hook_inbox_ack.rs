mod common;

use common::{fixture, jsonl};
use serde_json::{json, Value};
use std::fs;

fn assert_hook_retries_failed_acknowledgment(args: &[&str], stdin: &str) {
    let fx = fixture();
    let harness = if args[1] == "omp_inbox" { "omp" } else { "claude" };
    fx.write(".everett/inbox/worker.jsonl", &jsonl(&[json!({
        "id": "request", "kind": "message", "from": "caller", "to": "worker", "to_harness": harness,
        "text": "Check the build", "ts": everett::session::now()
    })]));
    let done = fx.home().join(".everett/inbox/worker.done");
    fs::create_dir(&done).unwrap();
    let hook = || {
        let out = fx.run_stdin(args, stdin, &[("CLAUDE_CODE_ENTRYPOINT", "")]);
        assert!(out.status.success(), "{out:?}");
        fx.stdout(&out)
    };
    let read_status = || fx.run_stdin(&["status", "request", "--json"], "", &[("EVERETT_SESSION_ID", "caller")]);
    let status = || {
        let out = read_status();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };

    let blocked = hook();
    assert!(blocked.is_empty(), "hook returned unacknowledged work: {blocked}");
    let unreadable = read_status();
    assert_eq!(unreadable.status.code(), Some(2));
    assert!(unreadable.stdout.is_empty());
    assert!(String::from_utf8_lossy(&unreadable.stderr).contains("cannot read inbox acknowledgements"));

    fs::remove_dir(&done).unwrap();
    let queued = status();
    assert_eq!(queued["state"], "queued", "{queued}");
    assert_eq!(queued["picked_up"], false, "{queued}");
    let delivered = hook();
    assert_eq!(delivered.matches("Check the build").count(), 1, "{delivered}");
    let picked_up = status();
    assert_eq!(picked_up["state"], "picked_up", "{picked_up}");
    assert_eq!(picked_up["picked_up"], true, "{picked_up}");
    assert!(hook().is_empty());
    assert_eq!(fs::read_to_string(&done).unwrap(), "request\n");
}

#[test]
fn claude_hook_retries_failed_acknowledgment() {
    assert_hook_retries_failed_acknowledgment(
        &["hook", "claude_inbox"],
        r#"{"session_id":"worker","hook_event_name":"PostToolUse","tool_name":"Bash"}"#,
    );
}

#[test]
fn omp_hook_retries_failed_acknowledgment() {
    assert_hook_retries_failed_acknowledgment(&["hook", "omp_inbox", "worker"], "");
}

#[test]
fn pi_hook_preserves_acknowledgments_while_queue_is_absent() {
    let fx = fixture();
    let queue = fx.write(".everett/inbox/worker.jsonl", &jsonl(&[
        json!({"id":"claimed","to":"worker","to_harness":"pi","text":"Already delivered","ts":everett::session::now()}),
        json!({"id":"pending","to":"worker","to_harness":"pi","text":"Still waiting","ts":everett::session::now()}),
    ]));
    let done = fx.write(".everett/inbox/worker.done", "claimed\n");
    let backup = queue.with_extension("backup");
    let hook = || {
        let out = fx.run(&["hook", "pi_inbox", "worker"]);
        assert!(out.status.success(), "{out:?}");
        fx.stdout(&out)
    };

    fs::rename(&queue, &backup).unwrap();
    assert!(hook().is_empty());
    let queue_was_absent = !queue.exists();
    let preserved_acknowledgments = fs::read_to_string(&done).unwrap();

    fs::rename(&backup, &queue).unwrap();
    let delivered = hook();
    assert!(delivered.contains("Still waiting"), "{delivered}");
    assert!(!delivered.contains("Already delivered"), "{delivered}");
    assert_eq!(preserved_acknowledgments, "claimed\n");
    assert!(queue_was_absent);
    assert!(hook().is_empty());
}

#[test]
fn pi_hook_reaps_stale_live_records_without_a_queue() {
    use std::time::{Duration, SystemTime};

    let fx = fixture();
    let stale = fx.write(".everett/inbox/live/stale.json", "{}");
    let fresh = fx.write(".everett/inbox/live/fresh.json", "{}");
    fs::File::options()
        .write(true)
        .open(&stale)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs_f64(everett::inbox::LIVE_TTL + 60.0))
        .unwrap();
    let queue = fx.home().join(".everett/inbox/worker.jsonl");
    assert!(!queue.exists());

    let out = fx.run(&["hook", "pi_inbox", "worker"]);
    assert!(out.status.success(), "{out:?}");
    assert!(fx.stdout(&out).is_empty());
    assert!(!stale.exists(), "hook left the stale live record on disk");
    assert!(fresh.is_file());
    assert!(!queue.exists());
}

fn run_claude_inbox_hook(fx: &common::Fixture) -> String {
    let out = fx.run_stdin(
        &["hook", "claude_inbox"],
        r#"{"session_id":"worker","hook_event_name":"PostToolUse","tool_name":"Bash"}"#,
        &[("CLAUDE_CODE_ENTRYPOINT", "")],
    );
    assert!(out.status.success(), "{out:?}");
    fx.stdout(&out)
}

#[cfg(unix)]
#[test]
fn claude_hook_preserves_queue_and_acknowledgments_when_queue_read_fails() {
    use std::os::unix::fs::symlink;

    let fx = fixture();
    let queue = jsonl(&[
        json!({"id":"claimed","to":"worker","to_harness":"claude","text":"Already delivered","ts":everett::session::now()}),
        json!({"id":"pending","to":"worker","to_harness":"claude","text":"Still waiting","ts":everett::session::now()}),
    ]);
    let backing = fx.write("backing.jsonl", &queue);
    let done = fx.write(".everett/inbox/worker.done", "claimed\n");
    let inbox = fx.home().join(".everett/inbox/worker.jsonl");
    symlink(&backing, &inbox).unwrap();

    let hook = || run_claude_inbox_hook(&fx);
    assert!(hook().is_empty());
    assert_eq!(
        (fs::read_link(&inbox).ok(), fs::read_to_string(&done).unwrap()),
        (Some(backing.clone()), "claimed\n".to_owned()),
    );
    assert_eq!(fs::read_to_string(&backing).unwrap(), queue);

    fs::remove_file(&inbox).unwrap();
    fs::rename(&backing, &inbox).unwrap();
    let delivered = hook();
    assert!(delivered.contains("Still waiting"), "{delivered}");
    assert!(!delivered.contains("Already delivered"), "{delivered}");
    assert!(hook().is_empty());
}

#[cfg(unix)]
#[test]
fn claude_hook_preserves_queue_and_acknowledgments_when_ack_read_fails() {
    use std::os::unix::fs::symlink;

    let fx = fixture();
    let queue = jsonl(&[json!({
        "id":"expired", "to":"worker","to_harness":"claude","text":"Already delivered",
        "ts":everett::session::now() - everett::inbox::TTL - 60.0
    })]);
    let inbox = fx.write(".everett/inbox/worker.jsonl", &queue);
    let backing = fx.write("backing.done", "expired\n");
    let done = fx.home().join(".everett/inbox/worker.done");
    symlink(&backing, &done).unwrap();

    assert!(run_claude_inbox_hook(&fx).is_empty());
    assert_eq!(fs::read_to_string(&inbox).unwrap(), queue);
    assert_eq!(fs::read_link(&done).unwrap(), backing);
    assert_eq!(fs::read_to_string(&backing).unwrap(), "expired\n");
}

#[test]
fn pi_hook_reports_inbox_read_errors() {
    let fx = fixture();
    let queue = fx.write(".everett/inbox/worker.jsonl", "");
    let hook = || fx.run_stdin(&["hook", "pi_inbox", "worker"], "", &[]);

    fs::remove_file(&queue).unwrap();
    fs::create_dir(&queue).unwrap();
    let out = hook();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && out.stdout.is_empty(), "{out:?}");
    assert!(stderr.contains("cannot read inbox for worker"), "{stderr}");
    assert!(stderr.contains(&*queue.to_string_lossy()), "{stderr}");

    fs::remove_dir(&queue).unwrap();
    let mut bytes = b"\"\xff\"\n".to_vec();
    bytes.extend(jsonl(&[json!({
        "id": "request", "kind": "message", "from": "caller", "to": "worker", "to_harness": "pi",
        "text": "Check the build", "ts": everett::session::now()
    })]).as_bytes());
    fs::write(&queue, &bytes).unwrap();
    let out = hook();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{out:?}");
    assert!(fx.stdout(&out).contains("Check the build"), "{out:?}");
    assert!(stderr.contains("invalid UTF-8 on line 1"), "{stderr}");
    assert!(stderr.contains(&*queue.to_string_lossy()), "{stderr}");
    assert_eq!(fs::read(&queue).unwrap(), bytes);
    assert!(hook().stdout.is_empty());
}

#[test]
fn round_fourteen_pi_hook_preserves_malformed_inbox_and_ack() {
    let fx = fixture();
    let valid = jsonl(&[json!({
        "id": "request", "kind": "message", "from": "caller", "to": "worker", "to_harness": "pi",
        "text": "Check the build", "ts": everett::session::now()
    })]);
    let body = format!("\n{{\"id\":\n{valid}");
    let queue = fx.write(".everett/inbox/worker.jsonl", &body);
    let done = fx.write(".everett/inbox/worker.done", "retired\n");
    let hook = || fx.run_stdin(&["hook", "pi_inbox", "worker"], "", &[]);

    let out = hook();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{out:?}");
    assert!(fx.stdout(&out).contains("Check the build"), "{out:?}");
    assert_eq!(fs::read_to_string(&queue).unwrap(), body);
    assert_eq!(fs::read_to_string(&done).unwrap(), "retired\nrequest\n");
    assert!(stderr.contains("malformed record on line 2"), "{stderr}");
    assert!(stderr.contains(&*queue.to_string_lossy()), "{stderr}");
    assert!(hook().stdout.is_empty());

    fs::write(&queue, valid).unwrap();
    assert!(hook().stdout.is_empty(), "repair must preserve the claim");
}

#[test]
fn claude_hook_compaction_keeps_inbox_files_private() {
    use std::os::unix::fs::PermissionsExt;

    for stale_temps in [false, true] {
        let fx = fixture();
        let inbox = ".everett/inbox/worker.jsonl";
        let done = ".everett/inbox/worker.done";
        fx.write(inbox, &jsonl(&[json!({
            "id": "request", "kind": "message", "from": "caller", "to": "worker", "to_harness": "claude",
            "text": "Check the build", "ts": everett::session::now()
        })]));
        fx.write(done, "retired\n");
        for path in [inbox, done] {
            fs::set_permissions(fx.home().join(path), fs::Permissions::from_mode(0o600)).unwrap();
            if stale_temps {
                let tmp = format!("{path}.tmp");
                fx.write(&tmp, "stale\n");
                fs::set_permissions(fx.home().join(tmp), fs::Permissions::from_mode(0o644)).unwrap();
            }
        }

        let hook = || run_claude_inbox_hook(&fx);
        assert_eq!(hook().matches("Check the build").count(), 1);
        let modes = [inbox, done].map(|path| {
            fs::metadata(fx.home().join(path)).unwrap().permissions().mode() & 0o777
        });
        assert_eq!(modes, [0o600, 0o600], "stale temps: {stale_temps}");
        assert_eq!(fs::read_to_string(fx.home().join(done)).unwrap(), "request\n");
        assert!(fs::read_to_string(fx.home().join(inbox)).unwrap().contains("Check the build"));
        if stale_temps {
            for path in [inbox, done] {
                let tmp = fx.home().join(format!("{path}.tmp"));
                assert_eq!(fs::read_to_string(tmp).unwrap(), "stale\n");
            }
        }
        assert!(hook().is_empty());
    }
}

#[cfg(unix)]
#[test]
fn idle_hook_keeps_a_current_private_queue_but_prunes_retired_acknowledgments() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let fx = fixture();
    let body = jsonl(&[json!({
        "id":"request", "kind":"message", "from":"caller", "to":"worker", "to_harness":"claude",
        "text":"Check the build", "ts":everett::session::now()
    })]);
    let queue = fx.write(".everett/inbox/worker.jsonl", &body);
    fs::set_permissions(&queue, fs::Permissions::from_mode(0o600)).unwrap();
    let done = fx.write(".everett/inbox/worker.done", "request\nretired\n");
    let original = fs::File::open(&queue).unwrap();

    for _ in 0..2 {
        assert!(run_claude_inbox_hook(&fx).is_empty());
        assert_eq!(fs::read_to_string(&done).unwrap(), "request\n");
        assert_eq!(fs::read_to_string(&queue).unwrap(), body);
        assert_eq!(fs::metadata(&queue).unwrap().ino(), original.metadata().unwrap().ino());
    }

    fs::set_permissions(&queue, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(run_claude_inbox_hook(&fx).is_empty());
    assert_eq!(fs::metadata(&queue).unwrap().mode() & 0o777, 0o600);
}

#[test]
fn idle_hook_still_removes_expired_messages_and_their_receipts() {
    let fx = fixture();
    let row = |id, ts| json!({
        "id":id, "kind":"message", "from":"caller", "to":"worker", "to_harness":"claude",
        "text":"Check the build", "ts":ts
    });
    let current = row("current", everett::session::now());
    let queue = fx.write(".everett/inbox/worker.jsonl", &jsonl(&[row("old", 1.0), current.clone()]));
    let done = fx.write(".everett/inbox/worker.done", "old\ncurrent\n");
    assert!(run_claude_inbox_hook(&fx).is_empty());
    assert_eq!(fs::read_to_string(done).unwrap(), "current\n");
    let retained: Value = serde_json::from_slice(&fs::read(queue).unwrap()).unwrap();
    assert_eq!(retained, current);
}
